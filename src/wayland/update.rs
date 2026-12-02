use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::wl_region::{self, WlRegion},
};

use crate::scale::ScaleFactor;
use crate::{InputArea, LayerWindow};

use super::{
    WaylandState,
    layer::{self, Settings},
    surface::{Content, OpenWindow, Role},
};

impl OpenWindow {
    // settings changed by input or services reach the compositor before anything is drawn
    pub fn update_surface(&mut self, content: &Content) {
        // a normal window's title and size are only read when it opens
        let Content::Layer(window) = content else {
            return;
        };

        self.update_input_region(window);

        // the compositor sizes lock screens itself, and never lets them hide
        let Role::Layer {
            surface: layer_surface,
            settings: current,
        } = &mut self.role
        else {
            return;
        };

        let settings = Settings::from(window);

        if settings == *current {
            return;
        }

        let was_visible = current.visible;
        let was_transparent = current.transparent_input;

        *current = settings;

        // the rest waits until the window shows again, which sends every setting
        if !settings.visible {
            if was_visible {
                self.hide();
            }

            return;
        }

        // switching between GPU and transparent shm backing recreates the surface cleanly
        if was_visible && settings.transparent_input != was_transparent {
            self.hide();

            return;
        }

        // a hidden window whose layer surface was destroyed will be materialized by WaylandState
        let Some(layer_surface) = layer_surface.as_ref() else {
            return;
        };

        /*
         * a commit without a buffer also shows a hidden window again,
         * the compositor answers with a configure and drawing starts there
         */
        layer::apply(layer_surface, &settings, self.scale_factor);

        self.role.commit();
    }

    // only a changed region is sent, it takes effect with the next commit like the rest
    pub fn update_input_region(&mut self, window: &LayerWindow) {
        if window.input_region == self.input_region {
            return;
        }

        self.input_region = window.input_region.clone();

        self.apply_input_region();
    }

    pub fn apply_input_region(&self) {
        let Some(surface) = self.role.wl_surface() else {
            return;
        };

        // no region set means the whole window takes the pointer again
        let Some(areas) = &self.input_region else {
            surface.set_input_region(None);

            return;
        };

        let region = self.compositor.create_region(&self.qh, ());

        for area in areas {
            let area = scaled_region(*area, self.scale_factor);
            region.add(area.x, area.y, area.width, area.height);
        }

        surface.set_input_region(Some(&region));

        // the surface keeps its own copy, so the region can go right away
        region.destroy();
    }

    fn hide(&mut self) {
        /*
         * destroy the gpu surface, fractional scale, and layer surface in order;
         * unmapping with attach(None) while keeping zwlr_layer_surface_v1 alive races
         * with in-flight configures that sctk unconditionally acks after wlroots clears
         * its configure list, causing fatal INVALID_SURFACE_STATE protocol errors
         */
        self.gpu = None;
        self.transparent = None;
        self.fractional = None;
        if let Role::Layer { surface, .. } = &mut self.role {
            *surface = None;
        }

        // nothing is drawn until showing the window recreates the surface and configures it
        self.width = 0;
        self.height = 0;

        // a frame callback asked for before hiding will never come
        self.frame_requested = false;
        self.on_key = None;
        self.pointer = crate::input::Pointer::default();
    }
}

// round outward so a fractional scale does not leave the edge of a clickable area out
fn scaled_region(area: InputArea, scale_factor: ScaleFactor) -> InputArea {
    let factor = f64::from(scale_factor.get());
    let x = (f64::from(area.x) * factor).floor() as i32;
    let y = (f64::from(area.y) * factor).floor() as i32;
    let right = ((f64::from(area.x) + f64::from(area.width)) * factor).ceil() as i32;
    let bottom = ((f64::from(area.y) + f64::from(area.height)) * factor).ceil() as i32;

    InputArea {
        x,
        y,
        width: if area.width > 0 {
            right.saturating_sub(x)
        } else {
            0
        },
        height: if area.height > 0 {
            bottom.saturating_sub(y)
        } else {
            0
        },
    }
}

// a region never sends events, but wayland-client still needs somewhere to send them
impl Dispatch<WlRegion, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &WlRegion,
        _: wl_region::Event,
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
    fn fractional_input_regions_cover_their_edges_and_preserve_empty_areas() {
        let area = InputArea {
            x: 1,
            y: -1,
            width: 3,
            height: 2,
        };

        assert_eq!(scaled_region(area, ScaleFactor::default()), area);
        assert_eq!(
            scaled_region(area, ScaleFactor::new(1.5)),
            InputArea {
                x: 1,
                y: -2,
                width: 5,
                height: 4
            },
        );

        let empty = InputArea {
            width: 0,
            height: 0,
            ..area
        };
        let scaled = scaled_region(empty, ScaleFactor::new(1.5));
        assert_eq!((scaled.width, scaled.height), (0, 0));
    }
}
