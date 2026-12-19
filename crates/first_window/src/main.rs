//! `first_window` — the DVR Milestone-1 demonstration.
//!
//! It opens a native [winit] window through `dvr-window` and paints every pixel itself through `dvr-render`'s
//! wgpu/WGSL pipeline: a rounded panel, a sharp rectangle, a PNG image, runs of text and a button that
//! highlights under the cursor and counts clicks. Nothing here uses HTML, CSS, a DOM, a WebView or a browser —
//! this is the "one representation, native GPU presentation" premise of DVR running for real.
//!
//! This is deliberately the *only* crate that names both `dvr-window` and `dvr-render`: it is the composition
//! root that wires a window to a renderer, exactly as the future UAR application shell will. It depends on
//! neither winit nor wgpu directly.
//!
//! ## Assets, chosen to keep the repository free of binaries
//!
//! * Font — loaded from the Windows font directory (validation target) at runtime, so no `.ttf` is committed.
//! * Image — a PNG is synthesised in memory and fed through the real decode → texture → sample path, so the
//!   image pipeline is exercised without committing a `.png` either.
//!
//! [winit]: https://docs.rs/winit

use std::time::Instant;

use dvr_core::{Color, Corners, Error, Rect, Result, RuntimeConfig, Size, Vec2};
use dvr_render::{ImageHandle, Renderer};
use dvr_window::{InputEvent, MouseButton, WindowContext, WindowDelegate, run};

/// The example's whole state: a lazily-built renderer plus the GPU resources and a little interaction state.
struct Demo {
    config: RuntimeConfig,
    renderer: Option<Renderer>,
    font: u32,
    image: Option<ImageHandle>,
    cursor: Vec2,
    /// The button's rect in logical pixels, recomputed each draw and read back by the click handler.
    button: Rect,
    clicks: u32,
    // A crude frame-rate report so Milestone 1 has a real performance number to record.
    frames: u32,
    entered: bool,
    announced: bool,
    report_at: Instant,
}

impl Demo {
    fn new(config: RuntimeConfig) -> Self {
        Demo {
            config,
            renderer: None,
            font: 0,
            image: None,
            cursor: Vec2::ZERO,
            button: Rect::ZERO,
            clicks: 0,
            frames: 0,
            entered: false,
            announced: false,
            report_at: Instant::now(),
        }
    }

    /// First system font we can read. Segoe UI is present on every Windows 10/11 install; the rest are fallbacks.
    fn system_font() -> Option<(&'static str, Vec<u8>)> {
        let root = std::env::var("WINDIR")
            .or_else(|_| std::env::var("SystemRoot"))
            .unwrap_or_else(|_| "C:\\Windows".to_string());
        let dir = std::path::Path::new(&root).join("Fonts");
        for name in [
            "segoeui.ttf",
            "arial.ttf",
            "tahoma.ttf",
            "calibri.ttf",
            "verdana.ttf",
            "georgia.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(dir.join(name)) {
                return Some((name, bytes));
            }
        }
        None
    }

    /// Encode a `w x h` RGBA gradient to PNG bytes in memory, exercising the real decoder path on upload.
    fn gradient_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            let r = (x as f32 / w as f32 * 255.0) as u8;
            let g = (y as f32 / h as f32 * 255.0) as u8;
            image::Rgba([r, g, 200, 255])
        });
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            use image::ImageEncoder;
            let _ = image::codecs::png::PngEncoder::new(&mut cursor).write_image(
                img.as_raw(),
                w,
                h,
                image::ExtendedColorType::Rgba8,
            );
        }
        cursor.into_inner()
    }
}

impl WindowDelegate for Demo {
    fn on_ready(&mut self, ctx: &WindowContext) -> Result<()> {
        // The loop may call `resumed` more than once; build the GPU stack exactly once.
        if self.renderer.is_some() {
            return Ok(());
        }
        let phys = ctx.physical_size();
        // Hand the renderer the shared `Arc<Window>`; wgpu turns it into a `Surface<'static>` without ever
        // seeing winit, which is why `dvr-render` stays free of the windowing backend.
        let mut renderer = Renderer::new(ctx.window().clone(), phys, &self.config)?;

        let (font_name, bytes) = Demo::system_font().ok_or_else(|| {
            Error::io(
                "system font",
                std::io::Error::new(std::io::ErrorKind::NotFound, "no readable system font"),
            )
        })?;
        self.font = renderer.load_font(bytes)?;
        self.image = Some(renderer.upload_image(&Demo::gradient_png(128, 128))?);

        println!("DVR first_window: GPU surface up at {phys:?}, font = {font_name}");
        self.renderer = Some(renderer);
        Ok(())
    }

    fn on_resize(&mut self, ctx: &WindowContext) -> Result<()> {
        if let Some(r) = self.renderer.as_mut() {
            let (w, h) = ctx.physical_size();
            r.resize(w, h);
        }
        Ok(())
    }

    fn on_scale_factor(&mut self, ctx: &WindowContext) -> Result<()> {
        self.on_resize(ctx)
    }

    fn on_input(&mut self, _ctx: &WindowContext, event: InputEvent) -> Result<()> {
        match event {
            InputEvent::CursorMoved { pos } => self.cursor = pos,
            InputEvent::MousePress {
                button: MouseButton::Left,
            } if self.button.contains(self.cursor) => {
                self.clicks += 1;
            }
            _ => {}
        }
        Ok(())
    }

    fn on_draw(&mut self, ctx: &WindowContext) -> Result<()> {
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(());
        };
        let size = ctx.logical_size();
        if self.frames == 0 && !self.entered {
            self.entered = true;
            println!("DVR first_window: on_draw entered");
        }
        renderer.clear_frame();

        // Background is the configured clear colour; draw a rounded card panel on top of it.
        let m = 32.0;
        let card = Rect::new(
            m,
            m,
            (size.width - 2.0 * m).max(1.0),
            (size.height - 2.0 * m).max(1.0),
        );
        renderer.rrect(card, Color::rgb8(38, 40, 48), Corners::uniform(18.0));

        // Two runs of text.
        let title_y = card.y + 28.0;
        renderer.text(
            self.font,
            "Hello from DVR",
            card.x + 28.0,
            title_y,
            34.0,
            Color::WHITE,
        );
        renderer.text(
            self.font,
            "native GPU rendering - no HTML, no WebView",
            card.x + 28.0,
            title_y + 44.0,
            18.0,
            Color::rgb8(170, 178, 196),
        );

        // A sharp rectangle next to the decoded PNG image.
        let row_y = title_y + 96.0;
        let box_h = 128.0;
        renderer.rect(
            Rect::new(card.x + 28.0, row_y, box_h, box_h),
            Color::rgb8(70, 130, 240),
        );
        if let Some(image) = self.image {
            renderer.image(
                image,
                Rect::new(card.x + 28.0 + box_h + 20.0, row_y, box_h, box_h),
            );
        }

        // A pill button: rounded rect + label, highlighted while the cursor is inside it.
        let bw = 220.0;
        let bh = 48.0;
        let btn = Rect::new(card.x + 28.0, row_y + box_h + 28.0, bw, bh);
        self.button = btn;
        let hovered = btn.contains(self.cursor);
        let fill = if hovered {
            Color::rgb8(70, 190, 92)
        } else {
            Color::rgb8(46, 160, 67)
        };
        renderer.rrect(btn, fill, Corners::uniform(12.0));
        let label = format!("Clicked {} times", self.clicks);
        renderer.text(
            self.font,
            &label,
            btn.x + 24.0,
            btn.y + 14.0,
            20.0,
            Color::WHITE,
        );

        let drew = renderer.present()?;

        // Report throughput about once a second, and announce the first frame that actually presented.
        self.frames += 1;
        if !self.announced && drew {
            self.announced = true;
            println!("DVR first_window: first frame presented");
        }
        let now = Instant::now();
        let dt = now.duration_since(self.report_at).as_secs_f32();
        if dt >= 1.0 {
            println!(
                "DVR first_window: {:.1} fps @ {}x{}",
                self.frames as f32 / dt,
                size.width as u32,
                size.height as u32
            );
            self.frames = 0;
            self.report_at = now;
        }
        Ok(())
    }
}

fn main() {
    let config = RuntimeConfig::new("DVR - first_window", Size::new(900.0, 600.0))
        .with_clear_color(Color::rgb8(24, 24, 28));
    let mut demo = Demo::new(config.clone());
    if let Err(e) = run(config, &mut demo) {
        eprintln!("DVR error: {e}");
        std::process::exit(1);
    }
}
