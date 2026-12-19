//! The wgpu painting backend.
//!
//! [`Renderer`] owns the GPU objects a DVR frame needs — instance, adapter, device, queue, surface, the four
//! pipelines (rect, rounded-rect, image, text) and the glyph atlas — and exposes a record-then-present model:
//! the app calls [`Renderer::rect`], [`Renderer::rrect`], [`Renderer::image`] and [`Renderer::text`] to build a
//! display list for one frame, then [`Renderer::present`] encodes it into a single render pass and submits it.
//! Transient swapchain failures (surface lost / out of date / timeout) are absorbed by reconfiguring and
//! skipping the frame, so the caller's loop keeps running across window moves and driver resets.

use std::collections::HashMap;

use dvr_core::{Color, Corners, Error, Rect, Result, RuntimeConfig};
use wgpu::util::DeviceExt;

use crate::instance::{Globals, RRectInstance, RectInstance, TexInstance, TextInstance, UNIT_QUAD};
use crate::text::GlyphAtlas;

const RECT_SHADER: &str = include_str!("../shaders/rect.wgsl");
const RRECT_SHADER: &str = include_str!("../shaders/rrect.wgsl");
const IMAGE_SHADER: &str = include_str!("../shaders/image.wgsl");
const TEXT_SHADER: &str = include_str!("../shaders/text.wgsl");

const ATLAS_W: u32 = 1024;
const ATLAS_H: u32 = 1024;

/// An opaque handle to an uploaded image, returned by [`Renderer::upload_image`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageHandle(u32);

struct ImageTex {
    // Kept alive so the texture outlives the bind group that samples it; the view is owned by the bind group.
    #[allow(dead_code)]
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// A GPU renderer bound to one window surface.
pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    clear: Color,

    globals_buf: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    quad_buf: wgpu::Buffer,

    rect_pipe: wgpu::RenderPipeline,
    rrect_pipe: wgpu::RenderPipeline,
    image_pipe: wgpu::RenderPipeline,
    text_pipe: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,

    rects: Vec<RectInstance>,
    rrects: Vec<RRectInstance>,
    images: Vec<(ImageHandle, Rect)>,
    texts: Vec<TextInstance>,

    image_bgl: wgpu::BindGroupLayout,
    images_map: HashMap<u32, ImageTex>,
    next_image: u32,

    fonts: Vec<fontdue::Font>,
    atlas: GlyphAtlas,
    atlas_bind: wgpu::BindGroup,
}

impl Renderer {
    /// Bring up the GPU stack for a window surface: instance → surface → adapter → device/queue → pipelines.
    ///
    /// `surface_target` is any `'static` value convertible into a [`wgpu::SurfaceTarget`] — in practice the
    /// `Arc<Window>` handed over by `dvr-window`. Naming only a wgpu type here (never winit) is what keeps
    /// the painting backend independent of the windowing backend.
    pub fn new(
        surface_target: impl Into<wgpu::SurfaceTarget<'static>>,
        window_size: (u32, u32),
        config: &RuntimeConfig,
    ) -> Result<Renderer> {
        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(surface_target)
            .map_err(|e| Error::Surface(e.to_string()))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
        }))
        .ok_or(Error::NoAdapter)?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("dvr.device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults(),
                ..Default::default()
            },
            None,
        ))
        .map_err(|e| Error::Device(e.to_string()))?;

        // Surface configuration: prefer a non-sRGB unorm format so authored colours reach the display
        // without a double gamma transform; fall back to the first supported format.
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !is_srgb(*f))
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| Error::Surface("surface reports no supported formats".into()))?;
        let present_mode = pick_present_mode(&caps.present_modes, config.present_mode);
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);

        let size = window_size;
        let sc = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &sc);

        // Static resources: the shared resolution uniform and the reusable unit quad.
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dvr.globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dvr.globals.bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Globals>() as u64),
                },
                count: None,
            }],
        });
        let globals_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dvr.globals.bind"),
            layout: &globals_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals_buf.as_entire_binding(),
            }],
        });
        let quad_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dvr.quad"),
            contents: bytemuck::cast_slice(&UNIT_QUAD),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("dvr.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // Group-1 layouts. Images sample an RGBA texture; text samples the R8 atlas. Both are float-filterable.
        let texture_bgl = make_texture_bgl(&device, Some("dvr.image.bgl"));
        let atlas_bgl = make_texture_bgl(&device, Some("dvr.atlas.bgl"));

        // rect and rrect read only the globals uniform, so their layout declares just group 0 — a pipeline
        // whose layout lists group 1 would demand a bind group there even though the solid-fill shaders never
        // sample a texture. image and text each add their own group 1 (texture / atlas).
        let plain_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dvr.layout.plain"),
            bind_group_layouts: &[&globals_bgl],
            push_constant_ranges: &[],
        });
        let image_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dvr.layout.image"),
            bind_group_layouts: &[&globals_bgl, &texture_bgl],
            push_constant_ranges: &[],
        });
        let text_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dvr.layout.text"),
            bind_group_layouts: &[&globals_bgl, &atlas_bgl],
            push_constant_ranges: &[],
        });

        let module = |label: &str, source: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let rect_mod = module("dvr.rect", RECT_SHADER);
        let rrect_mod = module("dvr.rrect", RRECT_SHADER);
        let image_mod = module("dvr.image", IMAGE_SHADER);
        let text_mod = module("dvr.text", TEXT_SHADER);

        let targets = &[Some(wgpu::ColorTargetState {
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let rect_pipe = build_pipeline(
            &device,
            &plain_layout,
            &rect_mod,
            targets,
            &[quad_layout(), rect_instance_layout()],
        );
        let rrect_pipe = build_pipeline(
            &device,
            &plain_layout,
            &rrect_mod,
            targets,
            &[quad_layout(), rrect_instance_layout()],
        );
        let image_pipe = build_pipeline(
            &device,
            &image_layout,
            &image_mod,
            targets,
            &[quad_layout(), tex_instance_layout()],
        );
        let text_pipe = build_pipeline(
            &device,
            &text_layout,
            &text_mod,
            targets,
            &[quad_layout(), text_instance_layout()],
        );

        let atlas = GlyphAtlas::new(&device, ATLAS_W, ATLAS_H);
        let atlas_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dvr.atlas.bind"),
            layout: &atlas_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(atlas.view()),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        Ok(Renderer {
            surface,
            device,
            queue,
            config: sc,
            clear: config.clear_color,
            globals_buf,
            globals_bind,
            quad_buf,
            rect_pipe,
            rrect_pipe,
            image_pipe,
            text_pipe,
            sampler,
            rects: Vec::new(),
            rrects: Vec::new(),
            images: Vec::new(),
            texts: Vec::new(),
            image_bgl: texture_bgl,
            images_map: HashMap::new(),
            next_image: 0,
            fonts: Vec::new(),
            atlas,
            atlas_bind,
        })
    }

    /// The surface format shapes must target.
    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
    pub fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    /// Reconfigure the swapchain after a resize. Zero-size (minimised) clamps to 1x1; the frame loop skips
    /// drawing while the framebuffer is empty, so nothing renders at the degenerate size.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }

    /// Load a font (TTF/OTF bytes); returns its id for [`Renderer::text`].
    pub fn load_font(&mut self, bytes: Vec<u8>) -> Result<u32> {
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
            .map_err(|e| Error::Config(format!("bad font: {e}")))?;
        self.fonts.push(font);
        Ok((self.fonts.len() - 1) as u32)
    }

    /// Decode and upload a PNG/JPEG into a texture; returns a handle for [`Renderer::image`].
    pub fn upload_image(&mut self, bytes: &[u8]) -> Result<ImageHandle> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| Error::io("image", std::io::Error::other(e.to_string())))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dvr.image"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // Rgba8 rows need 256-byte alignment for a buffer->texture copy. image's tight rows generally satisfy
        // it for common widths; write_texture uses wgpu's copy staging so the bytes_per_row we pass is honoured.
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &img,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dvr.image.bind"),
            layout: &self.image_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let id = self.next_image;
        self.next_image += 1;
        self.images_map.insert(
            id,
            ImageTex {
                texture,
                bind_group,
            },
        );
        Ok(ImageHandle(id))
    }

    // ---- Display-list recording (logical pixel coordinates, top-left origin) ----

    /// Queue a sharp rectangle.
    pub fn rect(&mut self, rect: Rect, color: Color) {
        if !rect.is_empty() {
            self.rects.push(RectInstance::new(rect, color));
        }
    }

    /// Queue a rounded rectangle.
    pub fn rrect(&mut self, rect: Rect, color: Color, corners: Corners) {
        if !rect.is_empty() {
            self.rrects.push(RRectInstance::new(rect, color, corners));
        }
    }

    /// Queue a previously-uploaded image stretched to `rect`.
    pub fn image(&mut self, handle: ImageHandle, rect: Rect) {
        if !rect.is_empty() && self.images_map.contains_key(&handle.0) {
            self.images.push((handle, rect));
        }
    }

    /// Queue a run of text with its top-left corner at `(x, y)`.
    ///
    /// Milestone-1 layout is a single horizontal run: glyphs advance by `advance_width`. No kerning/shaping
    /// (see [`crate::text`]); the baseline is offset by the pixel size rather than true font ascent.
    pub fn text(&mut self, font: u32, s: &str, x: f32, y: f32, px: f32, color: Color) {
        let font_idx = font as usize;
        if font_idx >= self.fonts.len() {
            return;
        }
        let mut pen_x = x;
        for ch in s.chars() {
            let g = match self.atlas.glyph(&self.fonts[font_idx], font, ch, px) {
                Some(g) => g,
                None => continue, // atlas full: skip this glyph rather than dropping the whole run
            };
            if g.w > 0.0 && g.h > 0.0 {
                let gx = pen_x + g.left;
                let gy = y + (px - g.top); // top is above baseline; baseline sits ~px below the box top
                self.texts.push(TextInstance {
                    rect: [gx, gy, g.w, g.h],
                    uv: g.uv,
                    color: [color.r, color.g, color.b, color.a],
                });
            }
            pen_x += g.advance;
        }
    }

    /// Encode the accumulated display list into one render pass, submit and present.
    ///
    /// Returns `Ok(true)` if a frame was drawn, `Ok(false)` if it was skipped (a transient swapchain error
    /// handled by reconfiguring). Any hard error is returned for the caller to decide on.
    pub fn present(&mut self) -> Result<bool> {
        let output = match self.surface.get_current_texture() {
            Ok(o) => o,
            Err(e) => return self.handle_surface_error(&e).map(|()| false),
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        self.atlas.upload_if_dirty(&self.queue);
        let globals = Globals::new(self.config.width, self.config.height);
        self.queue
            .write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));

        // Upload instance data as owned buffers before opening the pass, so the pass borrows locals rather
        // than `&mut self` — wgpu buffers are immutable once created and a pass holds its buffer bindings.
        let rect_buf = self.upload_instances(&self.rects);
        let rrect_buf = self.upload_instances(&self.rrects);
        let text_buf = self.upload_instances(&self.texts);
        let image_insts: Vec<TexInstance> = self
            .images
            .iter()
            .map(|(_, r)| TexInstance::new(*r, [0.0, 0.0, 1.0, 1.0]))
            .collect();
        let image_buf = self.upload_instances(&image_insts);

        let clear = to_wgpu_color(self.clear);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("dvr.encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dvr.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            if let Some(buf) = rect_buf.as_ref() {
                pass.set_pipeline(&self.rect_pipe);
                pass.set_bind_group(0, &self.globals_bind, &[]);
                pass.set_vertex_buffer(0, self.quad_buf.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(0..4, 0..self.rects.len() as u32);
            }
            if let Some(buf) = rrect_buf.as_ref() {
                pass.set_pipeline(&self.rrect_pipe);
                pass.set_bind_group(0, &self.globals_bind, &[]);
                pass.set_vertex_buffer(0, self.quad_buf.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(0..4, 0..self.rrects.len() as u32);
            }
            if let Some(buf) = text_buf.as_ref() {
                pass.set_pipeline(&self.text_pipe);
                pass.set_bind_group(0, &self.globals_bind, &[]);
                pass.set_bind_group(1, &self.atlas_bind, &[]);
                pass.set_vertex_buffer(0, self.quad_buf.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(0..4, 0..self.texts.len() as u32);
            }
            if !image_insts.is_empty() {
                if let Some(buf) = image_buf.as_ref() {
                    pass.set_pipeline(&self.image_pipe);
                    pass.set_bind_group(0, &self.globals_bind, &[]);
                    pass.set_vertex_buffer(0, self.quad_buf.slice(..));
                    let stride = std::mem::size_of::<TexInstance>() as u64;
                    for (idx, (handle, _)) in self.images.iter().enumerate() {
                        if let Some(tex) = self.images_map.get(&handle.0) {
                            pass.set_vertex_buffer(
                                1,
                                buf.slice(idx as u64 * stride..(idx as u64 + 1) * stride),
                            );
                            pass.set_bind_group(1, &tex.bind_group, &[]);
                            pass.draw(0..4, 0..1);
                        }
                    }
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));
        // wgpu 24's `present` is infallible; swapchain failures surface on the next `get_current_texture`,
        // which the frame loop already routes through `handle_surface_error`.
        output.present();
        Ok(true)
    }

    /// Forget the previous frame's display list; call before recording the next.
    pub fn clear_frame(&mut self) {
        self.rects.clear();
        self.rrects.clear();
        self.images.clear();
        self.texts.clear();
    }

    // ---- Internals ----

    fn upload_instances<T: bytemuck::Pod>(&self, data: &[T]) -> Option<wgpu::Buffer> {
        if data.is_empty() {
            return None;
        }
        Some(
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dvr.instances"),
                    contents: bytemuck::cast_slice(data),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
        )
    }

    fn handle_surface_error(&mut self, e: &wgpu::SurfaceError) -> Result<()> {
        match e {
            // Recoverable every frame: reconfigure and try again next tick.
            wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                self.surface.configure(&self.device, &self.config);
                Ok(())
            }
            // No frame budget consumed / presented imperfectly: not fatal.
            wgpu::SurfaceError::Timeout => Ok(()),
            wgpu::SurfaceError::OutOfMemory => Err(Error::OutOfMemory),
            // Any other variant (instance lost, validation): surface a recoverable rebuild the next frame.
            other => Err(Error::Surface(other.to_string())),
        }
    }
}

/// A bind group layout for one filterable float texture plus a filtering sampler (group 1).
fn make_texture_bgl(device: &wgpu::Device, label: Option<&str>) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

fn build_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    targets: &[Option<wgpu::ColorTargetState>],
    buffers: &[wgpu::VertexBufferLayout],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("dvr.pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets,
        }),
        multiview: None,
        cache: None,
    })
}

// ---- Vertex buffer layouts (must mirror the WGSL @location inputs and the Pod structs) ----

fn quad_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: 8, // vec2<f32>
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 0,
            shader_location: 0,
        }],
    }
}

fn rect_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<RectInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
            ]
        },
    }
}

fn rrect_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<RRectInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
            ]
        },
    }
}

fn tex_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<TexInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
            ]
        },
    }
}

fn text_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<TextInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &const {
            [
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 2,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 32,
                    shader_location: 3,
                },
            ]
        },
    }
}

// ---- Format / present-mode / colour helpers ----

fn is_srgb(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb
    )
}

fn pick_present_mode(
    available: &[wgpu::PresentMode],
    want: dvr_core::PresentMode,
) -> wgpu::PresentMode {
    let pref = match want {
        dvr_core::PresentMode::Vsync => wgpu::PresentMode::Fifo,
        dvr_core::PresentMode::Immediate => wgpu::PresentMode::Immediate,
        dvr_core::PresentMode::Mailbox => wgpu::PresentMode::Mailbox,
    };
    if available.contains(&pref) {
        pref
    } else if available.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        available
            .first()
            .copied()
            .unwrap_or(wgpu::PresentMode::Fifo)
    }
}

/// Convert a DVR colour (authored, 0..1) to wgpu's clear colour. For a non-sRGB surface the values reach the
/// framebuffer directly, matching what the shaders emit.
fn to_wgpu_color(c: Color) -> wgpu::Color {
    wgpu::Color {
        r: c.r as f64,
        g: c.g as f64,
        b: c.b as f64,
        a: c.a as f64,
    }
}
