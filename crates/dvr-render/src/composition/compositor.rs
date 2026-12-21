//! The GPU half of composition: a persistent intermediate target that makes partial frames possible.
//!
//! A swapchain image cannot be read back on the next frame — `get_current_texture` hands out a fresh,
//! undefined attachment every time — so "draw only the damaged rectangles" is impossible against the surface
//! directly. [`Compositor`] owns one viewport-sized texture that *can* be preserved: a partial frame opens a
//! `LoadOp::Load` pass, scissor-clips to each damaged region and rebuilds just that box, then
//! [`Compositor::blit`] copies the whole target onto the swapchain image with a blend-free fullscreen quad.
//!
//! Two properties matter for correctness:
//! * **Bounded memory by construction** — exactly one target, sized to the viewport. Resizing reallocates it
//!   and invalidates its contents, which the scheduler reads as "no reusable frame" and answers with a full
//!   redraw.
//! * **No blending on the blit** — the target's pixels *are* the presented pixels, so a region rebuilt
//!   incrementally and a region painted by a full redraw are byte-identical (asserted offscreen in
//!   `tests/incremental_pixels.rs`).
//!
//! This is the only module in the composition pipeline that names wgpu types.

use crate::renderer::quad_layout;

const BLIT_SHADER: &str = include_str!("../../shaders/blit.wgsl");

/// RGBA bytes read back from the intermediate target, with compact (unpadded) rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Pixels {
    /// The texel at `(x, y)` as `(r, g, b, a)`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }

    /// Texels that differ between two readbacks; sizes differing reports `usize::MAX` rather than a count.
    pub fn differing_texels(&self, other: &Pixels) -> usize {
        if self.width != other.width || self.height != other.height {
            return usize::MAX;
        }
        self.data
            .chunks_exact(4)
            .zip(other.data.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count()
    }
}

/// The work the GPU was actually asked to do for one incremental frame.
///
/// Reported by [`crate::Renderer::present_incremental`] so a benchmark can distinguish "the scheduler asked for
/// a partial update and got one" from "the scheduler asked for a partial update and the target had to be
/// repainted". A partial frame that never lands here was never rendered partially.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuWork {
    /// The target already held the frame; only the blit ran.
    NoOp,
    /// `regions` scissored load-and-patch passes ran.
    Partial { regions: usize },
    /// The whole target was cleared and repainted.
    Full,
    /// No frame was submitted (transient swapchain failure).
    Skipped,
}

impl GpuWork {
    pub fn is_partial(&self) -> bool {
        matches!(self, GpuWork::Partial { .. })
    }
    pub fn is_full(&self) -> bool {
        matches!(self, GpuWork::Full)
    }
}

/// What one [`crate::Renderer::present_incremental`] call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IncrementalReport {
    /// Whether commands were submitted to a surface (`false` offscreen or on a skipped frame).
    pub presented: bool,
    pub work: GpuWork,
    /// The plan asked for partial work but the target could not provide it, so everything was repainted.
    pub fell_back: bool,
}

/// A viewport-sized render-to-texture target plus the pipeline that copies it to the surface.
pub struct Compositor {
    format: wgpu::TextureFormat,
    size: (u32, u32),
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    // Retained so the layouts and sampler outlive the bind group and pipeline that reference them.
    #[allow(dead_code)]
    globals_bgl: wgpu::BindGroupLayout,
    #[allow(dead_code)]
    texture_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    blit_bind: wgpu::BindGroup,
    blit_pipe: wgpu::RenderPipeline,
    /// Whether `texture` holds a complete, presentable frame.
    valid: bool,
}

impl Compositor {
    /// Allocate the target for `size` and build the blit pipeline against `format`.
    ///
    /// `globals_bgl`, `texture_bgl` and `sampler` come from the renderer so the blit shares the existing
    /// group layouts (resolution uniform; texture + sampler) instead of declaring near-duplicates.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        globals_bgl: &wgpu::BindGroupLayout,
        texture_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> Self {
        let (texture, view, blit_bind) = make_target(device, format, size, texture_bgl, sampler);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dvr.blit.layout"),
            bind_group_layouts: &[globals_bgl, texture_bgl],
            push_constant_ranges: &[],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dvr.blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT_SHADER.into()),
        });
        let blit_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("dvr.blit.pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[quad_layout()],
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
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                // No blend state: the target replaces the surface pixels exactly.
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        Compositor {
            format,
            size,
            texture,
            view,
            globals_bgl: globals_bgl.clone(),
            texture_bgl: texture_bgl.clone(),
            sampler: sampler.clone(),
            blit_bind,
            blit_pipe,
            valid: false,
        }
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
    /// The attachment that full and partial passes render into.
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }
    /// Whether the target currently holds a frame that may be re-presented or patched.
    pub fn is_valid(&self) -> bool {
        self.valid
    }
    /// Drop the reusable-frame flag: the next frame must be painted in full.
    pub fn invalidate(&mut self) {
        self.valid = false;
    }
    /// Record that the target now holds a complete frame.
    pub fn mark_valid(&mut self) {
        self.valid = true;
    }

    /// Resize the target. The old pixels are gone, so the frame stops being reusable.
    pub fn resize(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        if size.0 == self.size.0 && size.1 == self.size.1 {
            return;
        }
        let (texture, view, blit_bind) =
            make_target(device, self.format, size, &self.texture_bgl, &self.sampler);
        self.texture = texture;
        self.view = view;
        self.blit_bind = blit_bind;
        self.size = size;
        self.valid = false;
    }

    /// Copy the target onto `destination` (a swapchain view, or the same target in a test).
    ///
    /// `globals_bind` and `quad_buf` are the renderer's shared resolution uniform and unit quad, so the blit
    /// costs one extra render pass and four vertices.
    pub fn blit(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        destination: &wgpu::TextureView,
        globals_bind: &wgpu::BindGroup,
        quad_buf: &wgpu::Buffer,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dvr.blit.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
                resolve_target: None,
                ops: wgpu::Operations {
                    // The quad covers every texel, so the load value is irrelevant; clearing is the portable
                    // choice because swapchain contents are undefined on load.
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.blit_pipe);
        pass.set_bind_group(0, globals_bind, &[]);
        pass.set_bind_group(1, &self.blit_bind, &[]);
        pass.set_vertex_buffer(0, quad_buf.slice(..));
        pass.draw(0..4, 0..1);
    }

    /// Read the target back to the CPU as compact RGBA bytes. A validation aid, not a per-frame path.
    pub fn read_back(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Pixels, String> {
        let row_bytes = self.size.0 * 4;
        // Buffer-to-texture copies require 256-byte row alignment; the result is compacted afterwards.
        let stride = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dvr.readback"),
            size: u64::from(stride) * u64::from(self.size.1.max(1)),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("dvr.readback.encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(self.size.1),
                },
            },
            wgpu::Extent3d {
                width: self.size.0,
                height: self.size.1,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = sender.send(r);
        });
        let _ = device.poll(wgpu::Maintain::Wait);
        receiver
            .recv()
            .map_err(|_| "readback: mapping callback dropped".to_string())?
            .map_err(|e| format!("readback: {e}"))?;

        let mut data = Vec::with_capacity((row_bytes as usize) * self.size.1 as usize);
        {
            let mapped = slice.get_mapped_range();
            for row in 0..self.size.1 {
                let start = usize::try_from(u64::from(row) * u64::from(stride)).unwrap_or(0);
                let end = start + row_bytes as usize;
                data.extend_from_slice(&mapped[start..end]);
            }
        }
        staging.unmap();
        Ok(Pixels {
            width: self.size.0,
            height: self.size.1,
            data,
        })
    }
}

/// One target texture, its view and the bind group the blit samples through.
fn make_target(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    texture_bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
) -> (wgpu::Texture, wgpu::TextureView, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("dvr.target"),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("dvr.blit.bind"),
        layout: texture_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, view, bind)
}
