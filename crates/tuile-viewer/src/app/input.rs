// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Turning window events into camera gestures.
//!
//! Everything here is deliberately thin: a gesture becomes a call on the
//! render-agnostic [`tuile_camera::CameraController`], and the on-screen control
//! gets first refusal on every pointer event so that the globe never also acts
//! on one the widget has taken.

use super::setup::configure_surface;
use super::App;
use crate::steer::Command;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};

/// Where the pointer is and what it is doing.
///
/// The button flags say who owns the current gesture, which matters because
/// the on-screen control gets first refusal on every press: what it declines
/// becomes a globe drag, and what it takes must not also move the globe.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Pointer {
    /// Last seen position, in device pixels. Deltas are taken between two
    /// *events*, not two frames.
    pub(super) cursor: (f64, f64),
    pub(super) dragging: bool,
    pub(super) tilting: bool,
    /// Whether Command, Control or Option is held: a key pressed with one is
    /// not one of the application's bare keys.
    pub(super) chord: bool,
    /// Whether Option alone is held: the wheel then racks the lens rather
    /// than zooming the globe (`crate::lens`). Kept apart from `chord`,
    /// which is any of the three and says only that a key is not a bare one.
    pub(super) racking: bool,
}

/// The detail a page asks for (`Command::Detail`), as the views keep it:
/// within [0.25, 4]; `None` for one that is no number above 0, the
/// profile's own rule.
#[cfg(any(target_arch = "wasm32", test))]
pub(super) fn detail_asked(times: f64) -> Option<f64> {
    (times.is_finite() && times > 0.0).then_some(times.clamp(0.25, 4.0))
}

/// The scale a view's need is counted in: the display's, over the detail
/// asked for — twice the detail, each pixel counting as two.
pub(super) fn need_scale(display: f64, detail: Option<f64>) -> f64 {
    display / detail.unwrap_or(1.0)
}

/// What the debug keys have switched on.
///
/// Named on every status line rather than only when it changes: a diagnostic
/// view left on is indistinguishable from a broken globe for anyone reading the
/// log later.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Views {
    pub(super) wireframe: bool,
    /// Which diagnostic the shader is drawing. See [`super::DIAGNOSTICS`].
    pub(super) diagnostic: usize,
    /// Whether the traversal is frozen, which is what makes `F` a test of the
    /// renderer against a fixed selection.
    pub(super) freeze: bool,
    /// Whether the budget's line is shown over the view (`Command::BudgetLine`).
    pub(super) budget_line: bool,
    /// Whether the ground is lit (`Command::Lighting`, `crate::lighting`):
    /// off, the real picture is the imagery as sampled.
    pub(super) lighting: crate::lighting::Lighting,
    /// The person's sea (`Command::Sea`, `crate::sea`).
    pub(super) sea: crate::sea::Sea,
    /// How finely the ground is chosen (`Command::Detail`); `None`, as the
    /// profile says.
    pub(super) detail: Option<f64>,
    /// How far beside each eye's view the ground is chosen too, in radians
    /// (`Command::Margin`).
    pub(super) margin: f64,
    /// How directions become image points (`Command::Lens`, `crate::lens`,
    /// L-8): the rectilinear mapping every session opens at, or the fisheye
    /// the person asked for.
    ///
    /// The *focal length* is not here, and must not be: a focal length is
    /// the camera's field of view in other units (L-1), so it lives on the
    /// camera and is read back off it. A mapping is the one part of a lens
    /// that is not the field of view, which is exactly why it needs a home.
    pub(super) projection: tuile_camera::optics::LensProjection,
}

impl App {
    pub(super) fn on_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        if self.active.is_none() {
            return;
        }
        self.note_the_input(&event);
        // A hand on the mouse, the keys or the glass: the turns come at the
        // display's rate while it acts, so what it changes is drawn at once.
        if matches!(
            event,
            WindowEvent::CursorMoved { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::KeyboardInput { .. }
                | WindowEvent::ModifiersChanged(_)
                | WindowEvent::Touch(_)
                | WindowEvent::PinchGesture { .. }
                | WindowEvent::RotationGesture { .. }
        ) {
            self.demand.poke();
        }
        match event {
            WindowEvent::CloseRequested => {
                self.ended_by = Some("the window was closed");
                event_loop.exit();
            }
            // Dragging the window to a display of a different density changes
            // how many device pixels a point is worth, and so how deep the
            // imagery should go. Winit sends the new size straight after, so
            // there is nothing to rebuild here.
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.rescaled(scale_factor),
            // On a phone, a rotation: the drawable turns, and with it the
            // safe area the controls keep to.
            WindowEvent::Resized(new) => self.resized((new.width, new.height)),
            WindowEvent::Touch(touch) => self.on_touch(touch),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.logical_key {
                    // One table for the keys and the menu: see `crate::menu`.
                    // A key held with Command, Control or Option is a
                    // shortcut of the system's or the menu's, not one of
                    // these.
                    Key::Character(ref c) if !self.pointer.chord => {
                        let mut typed = c.chars();
                        if let (Some(only), None) = (typed.next(), typed.next()) {
                            self.typed(only);
                        }
                    }
                    Key::Named(NamedKey::Escape) if self.profile.owns_its_window => {
                        self.ended_by = Some("Esc was pressed");
                        event_loop.exit();
                    }
                    _ => {}
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                let held = modifiers.state();
                self.pointer.chord = held.super_key() || held.control_key() || held.alt_key();
                self.pointer.racking = held.alt_key() && !held.super_key() && !held.control_key();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.button(button, state == ElementState::Pressed);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer_moved((position.x, position.y));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 50.0,
                };
                if self.pointer.racking {
                    self.rack_the_lens(amount);
                } else {
                    self.wheel(amount);
                }
            }
            // The display slept, the window was minimized or another window
            // covers it; on a phone, the application left the front; in a
            // browser, the tab was hidden.
            WindowEvent::Occluded(occluded) => self.hidden(occluded),
            WindowEvent::RedrawRequested => self.render(),
            _ => {}
        }
    }

    /// A key typed alone: the application's key table, the menu's
    /// (`crate::menu`). A key it has no entry for does nothing.
    pub(crate) fn typed(&mut self, only: char) {
        if let Some(ask) = crate::menu::key(only) {
            let command = ask.command(&self.published());
            self.apply(command);
        }
    }

    /// A mouse button pressed or let go: the left drags the globe, the
    /// right tilts and turns it — once the on-screen control has declined
    /// the press.
    pub(crate) fn button(&mut self, button: MouseButton, pressed: bool) {
        // A hand on the globe ends any glide, and any coast; let go, the
        // camera coasts on what the hand was doing.
        if pressed {
            self.flight = None;
        }
        if matches!(button, MouseButton::Left | MouseButton::Right) {
            if pressed {
                self.controller.press();
            } else {
                self.controller.let_go();
            }
        }
        match button {
            MouseButton::Left if pressed => {
                // The control gets first refusal; only what it declines
                // becomes a globe drag.
                let ui = self.ui_frame();
                let cursor = ui.to(self.pointer.cursor);
                self.pointer.dragging =
                    !(self.controls && self.nav.press(cursor, ui.size, &mut self.controller));
            }
            MouseButton::Left => {
                self.pointer.dragging = false;
                // A ring let go where it was pressed was clicked, not
                // turned — and a click on a compass means north up.
                if self.nav.release() == Some(tuile_ui::Part::Ring) {
                    self.apply(Command::NorthUp);
                }
            }
            MouseButton::Right => self.pointer.tilting = pressed,
            _ => {}
        }
    }

    /// The pointer moved to `cur`, device pixels: the gesture a held
    /// button is making goes on.
    pub(crate) fn pointer_moved(&mut self, cur: (f64, f64)) {
        let vp = self.viewport();
        let ui = self.ui_frame();
        let prev = self.pointer.cursor;
        if self.controls
            && self
                .nav
                .drag(ui.to(prev), ui.to(cur), ui.size, &mut self.controller)
        {
            // The control owns this gesture.
        } else if self.pointer.dragging {
            // Drag the globe: the grabbed point follows the cursor.
            self.controller.drag(prev, cur, vp);
        } else if self.pointer.tilting {
            // Right-drag: vertical = tilt, horizontal = heading.
            self.controller.tilt((cur.1 - prev.1) * 0.005, vp);
            self.controller.rotate_heading((cur.0 - prev.0) * 0.005, vp);
        }
        self.nav.hover(ui.to(cur), ui.size);
        self.pointer.cursor = cur;
    }

    /// Something the person did that a frame must show at once: the turns
    /// come at the display's rate while a hand acts.
    #[cfg(feature = "offscreen")]
    pub(crate) fn acted(&mut self) {
        self.demand.poke();
    }

    /// The display's density changed: how many device pixels a point is
    /// worth, and so how deep the imagery should go. A window is sent its
    /// new size straight after, so there is nothing to rebuild here.
    pub(crate) fn rescaled(&mut self, scale_factor: f64) {
        if let Some(active) = self.active.as_mut() {
            active.scale = scale_factor.max(1.0);
            tracing::info!(scale = active.scale, "display density changed");
        }
        self.repaint.forget();
    }

    /// The drawable has a new size, in device pixels — on a phone, a
    /// rotation, which turns the safe area the controls keep to with it.
    pub(crate) fn resized(&mut self, size: (u32, u32)) {
        if let Some(active) = self.active.as_mut() {
            active.size = (size.0.max(1), size.1.max(1));
            active.safe = active.screen.safe_area(active.size);
            // A released surface is configured when it is made again.
            if !active.screen.is_released() {
                configure_surface(active);
                active.targets.resize(&active.gpu, active.size);
            }
            active.screen.request_redraw();
        }
        // A surface configured again holds no picture yet.
        self.repaint.forget();
        self.demand.poke();
    }

    /// The wheel turned by `amount` lines, at the pointer: a zoom about the
    /// ground under it. A hand on the globe ends any glide.
    /// Option with the wheel: the lens racked, not the globe zoomed.
    ///
    /// The one genuinely continuous control of the lens, and it is where a
    /// lens is actually racked — under a hand, with the frame changing as it
    /// moves. A ratio per notch, not a step, so it racks the same at 14 mm
    /// and at 600 mm ([`crate::lens::RACK_PER_NOTCH`]); a flick of a
    /// trackpad is a few dozen notches and therefore a smooth rack, and a
    /// single notch of a wheel is a tenth of a stop.
    ///
    /// L-3 is what makes this affordable to put under a hand: the tile count
    /// on screen does not follow the focal length, so a rack asks for
    /// different tiles and not for more of them, and the coarse ancestors it
    /// is refining away from are the ones still resident — the frame is
    /// served while the finer cut arrives, and never by nothing.
    pub(crate) fn rack_the_lens(&mut self, amount: f64) {
        if amount == 0.0 {
            return;
        }
        let was = crate::lens::Lens::of_fovy(self.controller.target().fovy);
        self.apply(crate::steer::Command::Lens(
            was.racked_by(crate::lens::RACK_PER_NOTCH.powf(amount)),
        ));
    }

    pub(crate) fn wheel(&mut self, amount: f64) {
        self.flight = None;
        // Instrumented on request: a view that turns under a zoom has
        // survived two rounds of tests that reproduce the gesture and
        // pass, so the gesture being reproduced is evidently not the one
        // being made. Log the input and the camera, per wheel event, and
        // read it rather than reason about it.
        let before = *self.controller.target();
        let picked = self.controller.pick(self.pointer.cursor, self.viewport());
        self.controller
            .zoom(amount, self.pointer.cursor, self.viewport());
        let after = *self.controller.target();
        let turn = {
            let d = (after.heading() - before.heading()).abs();
            d.min(std::f64::consts::TAU - d).to_degrees()
        };
        let at = |c: &tuile_camera::GlobeCamera| {
            let g = tuile_core::geo::ecef_to_geodetic(c.position);
            (g.lat.to_degrees(), g.lon.to_degrees(), g.height)
        };
        let (lat0, lon0, alt0) = at(&before);
        let (lat1, lon1, alt1) = at(&after);
        tracing::info!(
            "WHEEL {amount:+.2} at cursor {:.0},{:.0} of {:?} | picked {} | \
                     alt {alt0:.0} -> {alt1:.0} m | pos {lat0:.5},{lon0:.5} -> \
                     {lat1:.5},{lon1:.5} | heading {:.2} -> {:.2} (TURN {turn:.2} deg) | \
                     pitch {:.2} -> {:.2}",
            self.pointer.cursor.0,
            self.pointer.cursor.1,
            self.viewport(),
            match picked {
                Some(p) => {
                    let g = tuile_core::geo::ecef_to_geodetic(p);
                    format!("{:.5},{:.5}", g.lat.to_degrees(), g.lon.to_degrees())
                }
                None => "NOTHING — fell back to the point below the eye".to_owned(),
            },
            before.heading().to_degrees(),
            after.heading().to_degrees(),
            before.pitch().to_degrees(),
            after.pitch().to_degrees(),
        );
    }

    /// Puts the pointer at `at`, in device pixels, as a mouse moving there
    /// with no button held does.
    #[cfg(feature = "control")]
    pub(crate) fn point_at(&mut self, at: (f64, f64)) {
        self.pointer.cursor = at;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page's detail is kept within [0.25, 4], and one that is no number
    /// above 0 gives the profile's rule back.
    #[test]
    fn a_pages_detail_is_bounded() {
        assert_eq!(detail_asked(2.0), Some(2.0));
        assert_eq!(detail_asked(100.0), Some(4.0));
        assert_eq!(detail_asked(0.01), Some(0.25));
        for refused in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(detail_asked(refused), None, "{refused}");
        }
    }

    /// Twice the detail counts each pixel as two: the need's scale halves;
    /// none asked, the display's.
    #[test]
    fn detail_divides_the_needs_scale() {
        assert_eq!(need_scale(2.0, None), 2.0);
        assert_eq!(need_scale(2.0, Some(2.0)), 1.0);
        assert_eq!(need_scale(1.0, detail_asked(0.5)), 2.0);
    }
}
