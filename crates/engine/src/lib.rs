//! The renderer. It owns every wgpu object and builds for wasm32 and native.
//!
//! - `scene`   the engine's mirror of one page, refreshed from `Dirty`.
//! - `camera`  orbit camera, rays, frusta, and the off-axis projection.
//! - `pick`    exact ray picking and work-plane snapping.
//! - `face`    box faces in world space and on screen.
//! - `encode`  cull and encode one frame on the CPU.
//! - `render`  the GPU passes. Draws into any texture view.
//! - `text`    label layout, the glyph atlas, and glyph placement.
//! - `holo`    the hologram look's tunables.
//! - `demo`    fixture documents, built through a `Replica`.

use std::fmt;

pub mod camera;
pub mod demo;
pub mod encode;
pub mod face;
mod holo;
mod mesh;
pub mod pick;
mod render;
mod route;
pub mod scene;
mod text;

#[cfg(not(target_arch = "wasm32"))]
mod headless;
#[cfg(not(target_arch = "wasm32"))]
pub use headless::{
    Headless, Offscreen, RenderError, TARGET_FORMAT, render_rgba, render_to_png, write_png,
};

pub use camera::{Camera, Projection, View};
pub use encode::DrawList;
pub use face::Rect;
pub use holo::HoloParams;
pub use render::{Frame, Marker, Output, Pane, Renderer, Style};
pub use scene::Scene;

/// A configured device and surface, ready to draw a frame.
#[derive(Debug)]
pub struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// Built on the first `draw`, so a page that only clears pays nothing.
    renderer: Option<Renderer>,
    list: DrawList,
}

#[derive(Debug)]
pub enum InitError {
    Surface(wgpu::CreateSurfaceError),
    Adapter(wgpu::RequestAdapterError),
    Device(wgpu::RequestDeviceError),
    UnsupportedSurface,
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InitError::Surface(e) => write!(f, "surface: {e}"),
            InitError::Adapter(e) => write!(f, "adapter: {e}"),
            InitError::Device(e) => write!(f, "device: {e}"),
            InitError::UnsupportedSurface => f.write_str("surface not supported by adapter"),
        }
    }
}

impl std::error::Error for InitError {}

impl Gpu {
    /// Picks WebGPU when the browser exposes it and WebGL2 otherwise.
    pub async fn new(
        target: impl Into<wgpu::SurfaceTarget<'static>>,
        width: u32,
        height: u32,
    ) -> Result<Gpu, InitError> {
        let instance = wgpu::util::new_instance_with_webgpu_detection(
            wgpu::InstanceDescriptor::new_without_display_handle(),
        )
        .await;
        let surface = instance
            .create_surface(target)
            .map_err(InitError::Surface)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(InitError::Adapter)?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("lightdraw"),
                // WebGL2 cannot meet wgpu's default limits.
                required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                    .using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await
            .map_err(InitError::Device)?;
        let config = surface
            .get_default_config(&adapter, width.max(1), height.max(1))
            .ok_or(InitError::UnsupportedSurface)?;
        surface.configure(&device, &config);
        Ok(Gpu {
            surface,
            device,
            queue,
            config,
            renderer: None,
            list: DrawList::default(),
        })
    }

    #[cfg(target_arch = "wasm32")]
    pub async fn from_canvas(canvas: web_sys::HtmlCanvasElement) -> Result<Gpu, InitError> {
        let (w, h) = (canvas.width(), canvas.height());
        Gpu::new(wgpu::SurfaceTarget::Canvas(canvas), w, h).await
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }

    /// The next surface texture. None skips the frame: the surface is not
    /// ready, or it was stale and has been reconfigured.
    fn acquire(&self) -> Option<wgpu::SurfaceTexture> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => Some(t),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                None
            }
            _ => None,
        }
    }

    /// Fills the surface with one color.
    pub fn clear(&self, color: wgpu::Color) {
        let Some(frame) = self.acquire() else { return };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("clear"),
            });
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(color),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
    }

    /// Triangles the last `draw` drew across its panes. Zero before the
    /// first.
    pub fn triangles(&self) -> u64 {
        self.renderer.as_ref().map_or(0, Renderer::triangles)
    }

    /// The remote cursors every later `draw` shows, replacing the last set.
    pub fn set_markers(&mut self, markers: &[Marker]) {
        self.renderer().set_markers(markers);
    }

    fn renderer(&mut self) -> &mut Renderer {
        self.renderer
            .get_or_insert_with(|| Renderer::new(&self.device, self.config.format))
    }

    /// Draws each pane of `scene` into its rect and presents once. `holo`
    /// tunes the hologram style. A pane not wholly on the surface is
    /// skipped: its viewport would fail validation.
    pub fn draw(&mut self, scene: &Scene, panes: &[Pane<'_>], holo: &HoloParams) {
        let (w, h) = (self.config.width, self.config.height);
        let panes: Vec<Pane<'_>> = panes
            .iter()
            .filter(|p| {
                let [x, y, pw, ph] = p.rect;
                pw > 0 && ph > 0 && x.saturating_add(pw) <= w && y.saturating_add(ph) <= h
            })
            .copied()
            .collect();
        // Only a drawn pane clears the frame, so with none there is nothing
        // worth presenting.
        if panes.is_empty() {
            return;
        }
        let Some(frame) = self.acquire() else { return };
        let view = frame.texture.create_view(&Default::default());
        let renderer = self
            .renderer
            .get_or_insert_with(|| Renderer::new(&self.device, self.config.format));
        renderer.draw_panes(
            &self.device,
            &self.queue,
            &view,
            &mut self.list,
            scene,
            &panes,
            holo,
        );
        self.queue.present(frame);
    }
}
