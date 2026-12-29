// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The hosts' passes over the picture (`tuile_extension`), in the viewer.
//!
//! The application's host ([`crate::ViewerHost::extensions`]) and a frame
//! host ([`crate::frame_host::FrameHost::extensions`]) each name theirs; the
//! session holds them to the contract once, as a viewer's span (a first
//! picture, no last), and draws them on every device it gets: a desktop's
//! window, a phone's, a page's canvas, a headless run's texture. A pass that
//! reads the distance has the frame's depth kept for it and is drawn after
//! the frame's pass (`tuile_wgpu::PicturePasses`). What cannot be drawn is
//! said, naming the extension, and the session goes on without the passes:
//! never left out in silence.

use glam::{DMat3, DVec3};
use tuile_extension::{Clock, Light, Lit, Registry, Span, Used, View};
use tuile_wgpu::{FrameTargets, GpuContext, PassFrame, PicturePasses};

/// The hosts' uses, the application's first, held to the contract; none,
/// said, where they are refused.
pub(super) fn registered(
    mut uses: Vec<Used>,
    frame_host: Option<&dyn crate::frame_host::FrameHost>,
) -> Registry {
    uses.extend(frame_host.map(|host| host.extensions()).unwrap_or_default());
    if uses.is_empty() {
        return Registry::default();
    }
    let span = Span {
        first: Clock::default(),
        last: None,
    };
    Registry::of(uses, &span).unwrap_or_else(|refused| {
        tracing::error!("the host's passes over the picture are refused: {refused}");
        Registry::default()
    })
}

/// The passes on one device, and the clock they are handed.
pub(super) struct OnDevice {
    passes: PicturePasses,
    /// The scene's instant at the first picture, and when that was shown.
    first: Option<(f64, web_time::Instant)>,
    frame: u32,
}

/// The passes of `registry` for the frame drawn into `targets`; none, said,
/// where the device cannot draw them.
pub(super) fn on_device(gpu: &GpuContext, targets: &FrameTargets, registry: &Registry) -> OnDevice {
    let passes = if registry.is_empty() {
        PicturePasses::none()
    } else {
        PicturePasses::new(gpu, targets.scene_format(), registry).unwrap_or_else(|refused| {
            tracing::error!("the host's passes over the picture are not drawn: {refused}");
            PicturePasses::none()
        })
    };
    OnDevice {
        passes,
        first: None,
        frame: 0,
    }
}

/// What the passes are asked for a frame: the eye, what it sees through, the
/// sun and the Moon.
pub(super) struct Seen {
    pub camera: tuile_camera::GlobeCamera,
    pub aspect: f32,
    pub viewport: (u32, u32),
    /// Where the picture's top-left corner sits in the frame.
    pub origin: (u32, u32),
    /// The projection from positions relative to the eye: the ground's.
    pub view_proj: [f32; 16],
    pub instant: f64,
    pub to_sun: DVec3,
}

impl OnDevice {
    /// Whether the frame keeps its depth for them and draws them after its
    /// pass.
    pub(super) fn reads_distance(&self) -> bool {
        self.passes.reads_distance()
    }

    /// Asks each pass for this frame. A pass waiting keeps what it drew; a
    /// refusal is said and the passes are dropped for the session's rest.
    pub(super) fn frame(&mut self, gpu: &GpuContext, seen: &Seen) {
        if self.passes.is_empty() {
            return;
        }
        let now = web_time::Instant::now();
        let (scene_start_s, shown_at) = *self.first.get_or_insert((seen.instant, now));
        let clock = Clock {
            scene_s: seen.instant,
            scene_start_s,
            shown_s: now.duration_since(shown_at).as_secs_f64(),
            frame: self.frame,
        };
        self.frame = self.frame.saturating_add(1);
        let camera = view_of(seen);
        let light = Light {
            to_sun: seen.to_sun,
            to_moon: tuile_atmosphere::Moon::at_unix_seconds(seen.instant)
                .map_or(DVec3::ZERO, |moon| moon.position_ecef.normalize_or_zero()),
        };
        let frame = PassFrame {
            clock,
            camera: &camera,
            eyes: None,
            light,
            lit: Lit::default(),
            quality: 1.0,
            rows: None,
        };
        self.passes.set_view(gpu, seen.view_proj);
        self.passes.set_picture(gpu, seen.origin, seen.viewport);
        if let Err(refused) = self.passes.frame(gpu, &frame) {
            tracing::error!("the host's passes over the picture stop: {refused}");
            self.passes = PicturePasses::none();
        }
    }

    /// Inside the frame's pass, where none reads the distance.
    pub(super) fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.passes.render(pass);
    }

    /// After the frame's pass, where one reads the distance.
    pub(super) fn render_after(
        &self,
        gpu: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &tuile_wgpu::FramePass<'_>,
    ) {
        self.passes.render_after(gpu, encoder, frame);
    }
}

/// The eye as the passes see it: right, up and back, and the picture's
/// sides as tangents of the camera's field.
fn view_of(seen: &Seen) -> View {
    let camera = &seen.camera;
    let back = -camera.direction.normalize();
    let right = camera.direction.cross(camera.up).normalize();
    let up = back.cross(right);
    let top = (camera.fovy * 0.5).tan();
    let side = top * f64::from(seen.aspect);
    View {
        eye: camera.position,
        axes: DMat3::from_cols(right, up, back),
        sides: [-side, side, -top, top],
        viewport: [seen.viewport.0.max(1), seen.viewport.1.max(1)],
    }
}
