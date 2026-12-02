use std::io::Write;
use std::os::fd::AsFd;
use std::rc::Rc;

use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_shm::{Format, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::WlSurface,
    },
};

use super::WaylandState;

/// Process-wide 1×1 fully transparent `ARGB8888` `wl_shm` buffer (4 bytes)
/// shared by all `LayerWindow::transparent_input()` surfaces.
pub struct TransparentPixel {
    buffer: WlBuffer,
    pool: WlShmPool,
}

impl TransparentPixel {
    pub fn new(shm: &WlShm, qh: &QueueHandle<WaylandState>) -> Option<Self> {
        let mut file = tempfile::tempfile().ok()?;
        file.write_all(&[0u8; 4]).ok()?;
        file.flush().ok()?;

        let pool = shm.create_pool(file.as_fd(), 4, qh, ());
        let buffer = pool.create_buffer(0, 1, 1, 4, Format::Argb8888, qh, ());

        Some(Self { buffer, pool })
    }
}

impl Drop for TransparentPixel {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

/// Zero-GPU backing for a transparent input-capture layer surface: stretches a
/// 1×1 transparent `wl_shm` pixel across `(width, height)` via `wp_viewport`.
pub struct TransparentSurface {
    viewport: WpViewport,
    pixel: Rc<TransparentPixel>,
    committed_size: Option<(u32, u32)>,
}

impl TransparentSurface {
    pub fn new(viewport: WpViewport, pixel: Rc<TransparentPixel>) -> Self {
        Self {
            viewport,
            pixel,
            committed_size: None,
        }
    }

    pub fn present(&mut self, surface: &WlSurface, width: u32, height: u32) -> bool {
        if !should_present_size(width, height) {
            return false;
        }

        if needs_buffer_attach(self.committed_size, width, height) {
            self.viewport.set_destination(width as i32, height as i32);
            surface.attach(Some(&self.pixel.buffer), 0, 0);
            surface.damage_buffer(0, 0, 1, 1);
            self.committed_size = Some((width, height));
        }

        surface.commit();
        true
    }
}

// Destroy the viewport before the `wl_surface` it belongs to.
impl Drop for TransparentSurface {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}

fn should_present_size(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && i32::try_from(width).is_ok() && i32::try_from(height).is_ok()
}

fn needs_buffer_attach(committed_size: Option<(u32, u32)>, width: u32, height: u32) -> bool {
    committed_size != Some((width, height))
}

impl WaylandState {
    pub fn make_transparent(&mut self, surface: &WlSurface) -> Option<TransparentSurface> {
        let viewporter = self.viewporter.as_ref()?;
        let pixel = match &self.transparent_pixel {
            Some(existing) => Rc::clone(existing),
            None => {
                let created = Rc::new(TransparentPixel::new(self.shm.wl_shm(), &self.qh)?);
                self.transparent_pixel = Some(Rc::clone(&created));
                created
            }
        };
        let viewport = viewporter.get_viewport(surface, &self.qh, ());
        Some(TransparentSurface::new(viewport, pixel))
    }
}

impl Dispatch<WlShmPool, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_guards_reject_zero_and_dedupe_buffer_attaches() {
        assert!(!should_present_size(0, 1080));
        assert!(!should_present_size(1920, 0));
        assert!(should_present_size(2560, 1406));

        assert!(needs_buffer_attach(None, 2560, 1406));
        assert!(!needs_buffer_attach(Some((2560, 1406)), 2560, 1406));
        assert!(needs_buffer_attach(Some((2560, 1406)), 1920, 1046));
    }
}
