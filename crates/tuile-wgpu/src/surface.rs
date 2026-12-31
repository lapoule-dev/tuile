// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Driving one frame onto a surface the host created.
//!
//! The crate still creates no window and no surface — that needs a raw window
//! handle and belongs to whoever owns the event loop. But *using* a surface the
//! host hands over is not the same thing, and the sequence around it is
//! identical in every host: acquire a drawable, deal with the four ways that can
//! fail, draw into the multisampled target, resolve into the drawable, submit,
//! and present.
//!
//! Two of the mistakes in that sequence are silent, which is why it is worth
//! owning rather than documenting:
//!
//! - **not handling `Outdated` / `Lost`** — the application dies at the first
//!   resize or display change, in a place that looks nothing like a resize;
//! - **not pairing the multisampled target with the drawable as its resolve
//!   target** — or worse, sizing it with a sample count the pipelines were not
//!   built for, which fails validation on the first draw. Four test harnesses in
//!   this repository were failing exactly that check for weeks, each reporting a
//!   wgpu panic rather than whatever it was there to measure. [`FrameTargets`]
//!   removed half of that trap; this removes the other half.

use crate::context::GpuContext;
use crate::host::{HostFrame, HostPass, Kept, TargetLayout};
use crate::readback::Readback;
use crate::targets::FrameTargets;

/// What became of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    /// Drawn and handed to the compositor.
    Yes,
    /// The surface needs reconfiguring; `on_lost` has been called and the frame
    /// was skipped. Not an error — a resize looks exactly like this.
    Reconfigured,
    /// Nothing to draw into this time — occluded, or the compositor timed out.
    /// Try again next frame.
    Skipped,
    /// The surface refused the request. Rare, and worth saying out loud.
    ///
    /// Returned rather than logged because this crate takes no logging
    /// dependency: it is the host that has a subscriber, and the host that knows
    /// whether one dropped frame matters in its session.
    Invalid,
}

/// Where a frame is going, and what it should be cleared to.
///
/// A struct rather than five more arguments: the three references are always
/// the same three, and naming them at the call site is what makes it obvious
/// that the multisampled target and the surface belong together.
pub struct FrameOnSurface<'a, 'w> {
    pub gpu: &'a GpuContext,
    pub surface: &'a wgpu::Surface<'w>,
    pub targets: &'a FrameTargets,
    pub clear: wgpu::Color,
    /// When given, the drawn frame is copied into it before the submit.
    pub trace: Option<&'a mut Readback>,
    /// When given, the drawn frame is copied into a slot of the ring,
    /// tagged with the number beside it, and mapped once submitted: a
    /// recording that never waits for its pictures
    /// ([`crate::ReadbackRing`]).
    pub record: Option<(&'a mut crate::ReadbackRing, u64)>,
}

/// The attachments the frame's own pass used, for a pass that follows it on
/// the same encoder.
///
/// A second pass over the same picture — one that needs a depth attachment
/// the frame's own cannot be, such as overlays tested against overlays alone
/// — draws into `colour` and resolves into `resolve` exactly as the frame's
/// pass did, loading rather than clearing. Every attachment of a pass shares
/// its sample count, so the multisampled target is the one to draw into and
/// not the drawable.
pub struct FramePass<'a> {
    /// The multisampled colour target the frame was drawn into.
    pub colour: &'a wgpu::TextureView,
    /// What it resolves into.
    pub resolve: &'a wgpu::TextureView,
    /// The frame in device pixels.
    pub size: (u32, u32),
    /// The frame's depth, read as a multisampled depth texture, where the
    /// targets keep it ([`FrameTargets::with_distance`]).
    pub depth: Option<&'a wgpu::TextureView>,
}

/// What follows a frame when nothing does: the `after` of [`draw_to_surface`]
/// and [`draw_to_texture`] for a host with no second pass.
pub type After = fn(&mut wgpu::CommandEncoder, &FramePass<'_>);

/// No pass after the frame: its samples are discarded once resolved.
pub const NOTHING_AFTER: Option<After> = None;

/// What is drawn over the picture once it is written, the display's own:
/// the `over` of [`draw_to_surface`] and [`draw_to_texture`]. Under the
/// local tone ([`crate::TonePath::Local`]) it is drawn after the tone, in
/// the display's format, and no exposure is its; without, it is drawn last
/// in the frame's one pass, as `paint`'s last draws were.
pub type Over = fn(&mut wgpu::RenderPass<'_>);

/// Nothing over the picture.
pub const NOTHING_OVER: Option<Over> = None;

/// Draws one frame onto the surface and presents it.
///
/// `paint` receives a render pass whose colour attachment is the multisampled
/// target, resolving into the drawable, and whose depth attachment is the
/// matching depth buffer. Both are cleared: colour to `clear`, depth to 1.
///
/// `on_lost` reconfigures the surface. It is a callback because only the host
/// knows the configuration it wants — usage flags, present mode, size.
///
/// `after`, when given, runs on the same encoder once the frame's pass has
/// closed, with the attachments it used ([`FramePass`]): that is where a
/// second pass belongs. A host with none passes [`NOTHING_AFTER`] — and it
/// matters which: the frame's samples are kept for a pass after it and
/// discarded otherwise (see [`FrameTargets`]).
///
/// `before_present` is the one place a windowing library still gets a word in:
/// winit's `pre_present_notify`, which lets the compositor start its own work.
/// A host with nothing to say there passes `|| {}`.
///
/// `trace`, when given, has the drawn frame copied into it before the submit —
/// which is the only moment it can be, since afterwards the texture belongs to
/// the surface again. Reading the pixels back is left to the caller, after this
/// returns, because that is the part that blocks.
pub fn draw_to_surface(
    into: FrameOnSurface<'_, '_>,
    on_lost: impl FnOnce(),
    before_present: impl FnOnce(),
    paint: impl FnOnce(&mut wgpu::RenderPass<'_>),
    over: Option<impl FnOnce(&mut wgpu::RenderPass<'_>)>,
    after: Option<impl FnOnce(&mut wgpu::CommandEncoder, &FramePass<'_>)>,
) -> Presented {
    let FrameOnSurface {
        gpu,
        surface,
        targets,
        clear,
        trace,
        record,
    } = into;
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
        wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
            on_lost();
            return Presented::Reconfigured;
        }
        wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => {
            return Presented::Skipped;
        }
        wgpu::CurrentSurfaceTexture::Validation => return Presented::Invalid,
    };
    // Viewed in the format the frame is drawn in, which is the surface's own
    // format everywhere but a browser: there the canvas is linear and the
    // frame is resolved into an sRGB view of it. See [`surface_format`].
    //
    // Where the surface can be neither, the frame is resolved into a texture
    // of its own and encoded into the surface by one more pass.
    let surface_view = targets.encode.as_ref().map(|_| {
        frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default())
    });
    let mut encoder = encode_frame(
        gpu,
        targets,
        &frame.texture,
        surface_view.as_ref(),
        clear,
        (paint, over, after),
    );
    // Before the frame is handed to the compositor: afterwards the texture
    // belongs to the surface again and there is nothing left to copy.
    if let Some(trace) = trace {
        trace.capture(gpu, &mut encoder, &frame.texture, targets.size());
    }
    let record = record.map(|(ring, tag)| {
        ring.capture(gpu, &mut encoder, &frame.texture, targets.size(), tag);
        ring
    });
    gpu.queue.submit([encoder.finish()]);
    if let Some(timing) = gpu.frame_timing.as_ref() {
        timing.submitted();
        timing.collect();
    }
    if let Some(ring) = record {
        ring.submitted();
    }
    before_present();
    gpu.queue.present(frame);
    Presented::Yes
}

/// Where a frame drawn off screen goes: a texture the host owns.
///
/// The same frame as [`FrameOnSurface`]'s, pass for pass — the multisampled
/// target, its depth, the resolve — with a texture in place of the drawable.
/// That is the whole difference between a window and a headless run, and it
/// is meant to be: a test that draws through a renderer of its own is testing
/// a renderer nobody runs.
pub struct FrameOnTexture<'a> {
    pub gpu: &'a GpuContext,
    /// Resolved into: one sample, the targets' size and
    /// [format](FrameTargets::format), `RENDER_ATTACHMENT` — and `COPY_SRC`
    /// when it is to be read back.
    pub texture: &'a wgpu::Texture,
    pub targets: &'a FrameTargets,
    pub clear: wgpu::Color,
    /// When given, the drawn frame is copied into it before the submit; the
    /// caller reads it back with [`Readback::take`].
    pub capture: Option<&'a mut Readback>,
}

/// Draws one frame into a texture: [`draw_to_surface`] without a surface to
/// acquire, so without the ways acquiring one fails — and without a present.
/// `paint` receives the same pass.
pub fn draw_to_texture(
    into: FrameOnTexture<'_>,
    paint: impl FnOnce(&mut wgpu::RenderPass<'_>),
    over: Option<impl FnOnce(&mut wgpu::RenderPass<'_>)>,
    after: Option<impl FnOnce(&mut wgpu::CommandEncoder, &FramePass<'_>)>,
) {
    let FrameOnTexture {
        gpu,
        texture,
        targets,
        clear,
        capture,
    } = into;
    let mut encoder = encode_frame(gpu, targets, texture, None, clear, (paint, over, after));
    if let Some(capture) = capture {
        capture.capture(gpu, &mut encoder, texture, targets.size());
    }
    gpu.queue.submit([encoder.finish()]);
    if let Some(timing) = gpu.frame_timing.as_ref() {
        timing.submitted();
        timing.collect();
    }
}

/// The frame's passes, into `targets` and resolved into `drawable` — or
/// into the targets' own resolve texture and encoded into `encoded`, where
/// the drawable can be neither sRGB nor viewed as sRGB. One pass without
/// the local tone; with it, the scene's, the grid's and the picture's
/// ([`crate::tone`]). Returns the encoder, for whatever the host copies
/// before submitting it.
fn encode_frame(
    gpu: &GpuContext,
    targets: &FrameTargets,
    drawable: &wgpu::Texture,
    encoded: Option<&wgpu::TextureView>,
    clear: wgpu::Color,
    (paint, over, after): (
        impl FnOnce(&mut wgpu::RenderPass<'_>),
        Option<impl FnOnce(&mut wgpu::RenderPass<'_>)>,
        Option<impl FnOnce(&mut wgpu::CommandEncoder, &FramePass<'_>)>,
    ),
) -> wgpu::CommandEncoder {
    let drawable_view;
    let resolve = match targets.encode.as_ref() {
        Some(encode) => &encode.resolved,
        None => {
            drawable_view = drawable.create_view(&wgpu::TextureViewDescriptor {
                format: Some(targets.format()),
                ..Default::default()
            });
            &drawable_view
        }
    };
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let size = targets.size();
    // The scene's pass: into the frame's own target and resolved into the
    // drawable, or — under the local tone — into the float scene and
    // resolved into the texture the grid reads.
    let (colour, scene_resolve, format) = match targets.tone.as_ref() {
        None => (
            targets.samples(gpu, after.is_some()),
            resolve,
            targets.format(),
        ),
        Some(tone) => (tone.samples(gpu, after.is_some()), &tone.scene, tone.format),
    };
    // Without the local tone what is over the picture is the frame's one
    // pass's last draws, as it always was; with it, the picture pass's.
    let (over_scene, over_picture) = if targets.tone.is_none() {
        (over, None)
    } else {
        (None, over)
    };
    // Our own frame is a host like any other: the pass a host's frame gets is
    // this one. It lends its depth's stencil, so the pass is drawn straight
    // into it, and it asks for a fresh frame.
    let (depth, depth_kept) = targets.frame_depth();
    // The card's own stopwatch over this frame's passes, read back a frame
    // later ([`crate::frame_timing`]).
    let timing = gpu.frame_timing.as_ref();
    let scene_stamps = timing.and_then(|t| t.writes(crate::frame_timing::Span::Scene));
    HostPass::new(gpu, TargetLayout::own(format)).encode_kept(
        gpu,
        &mut encoder,
        HostFrame {
            // Draw into the multisampled target and resolve: the samples are
            // averaged on the way out, which is where the staircase on the
            // limb disappears.
            colour,
            resolve: Some(scene_resolve),
            depth,
            size,
            clear: Some(clear),
        },
        // Nothing reads the depth after the frame but a host's pass that
        // reads the distance, where the targets keep it; any other pass
        // after it brings its own ([`FramePass`]).
        Kept {
            samples: after.is_some(),
            depth: depth_kept,
        },
        scene_stamps,
        |pass| {
            paint(pass);
            if let Some(over) = over_scene {
                over(pass);
            }
        },
    );
    // A pass of its own, on the same encoder: what needs a depth attachment
    // the frame's own pass cannot offer. See [`FramePass`].
    if let Some(after) = after {
        after(
            &mut encoder,
            &FramePass {
                colour,
                resolve: scene_resolve,
                size,
                depth: targets.distance(),
            },
        );
    }
    if let Some(tone) = targets.tone.as_ref() {
        tone.grid.record(&mut encoder);
        // The picture: the scene through the grid, into the display's
        // target, then what is drawn over it. Both attachments are the
        // frame's transient ones, cleared, resolved and discarded here.
        let picture_stamps = timing.and_then(|t| t.writes(crate::frame_timing::Span::Picture));
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("tuile picture"),
            timestamp_writes: picture_stamps,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &targets.colour,
                resolve_target: Some(resolve),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0),
                    store: wgpu::StoreOp::Discard,
                }),
            }),
            ..Default::default()
        });
        tone.draw(&mut pass);
        if let Some(over) = over_picture {
            over(&mut pass);
        }
    }
    if let (Some(encode), Some(view)) = (targets.encode.as_ref(), encoded) {
        encode.encode(&mut encoder, view);
    }
    // After every pass that may have stamped, on the encoder the frame is
    // submitted with: the sun's own encoder went first, so its stamps are
    // in the set by now.
    if let Some(timing) = timing {
        timing.resolve_into(&mut encoder);
    }
    encoder
}

/// The surface format to configure with: the first sRGB one on offer.
///
/// Worth a function because getting it wrong is silent and looks like an
/// opinion. Taking `caps.formats[0]` — the obvious thing — yields a linear
/// format on most backends, every colour is then written without the transfer
/// curve, and the globe comes out washed out and flat. Nothing errors; it just
/// looks slightly wrong for ever.
pub fn preferred_format(caps: &wgpu::SurfaceCapabilities) -> wgpu::TextureFormat {
    caps.formats
        .iter()
        .copied()
        .find(wgpu::TextureFormat::is_srgb)
        .unwrap_or(caps.formats[0])
}

/// The formats a host configures a surface with, and draws in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceFormat {
    /// What the surface is configured with.
    pub surface: wgpu::TextureFormat,
    /// What the frame is drawn in: the pipelines and [`FrameTargets`] are
    /// built for it. When it differs from [`SurfaceFormat::surface`] it is the
    /// sRGB counterpart of it: viewed as such through the configuration's
    /// `view_formats`, or — when [`SurfaceFormat::encode`] — reached through
    /// an encoding pass.
    pub render: wgpu::TextureFormat,
    /// The surface is linear and cannot be viewed as sRGB: the frame is
    /// resolved into a texture of its own and the transfer curve applied by
    /// one more pass ([`FrameTargets::for_surface`] builds it).
    pub encode: bool,
    /// How the compositor blends the surface with what is behind it:
    /// [`opaque_alpha`].
    pub alpha: wgpu::CompositeAlphaMode,
}

impl SurfaceFormat {
    /// The `view_formats` the surface configuration must carry.
    pub fn view_formats(&self) -> Vec<wgpu::TextureFormat> {
        if self.render == self.surface || self.encode {
            Vec::new()
        } else {
            vec![self.render]
        }
    }
}

/// [`preferred_format`], for surfaces that offer no sRGB format at all.
///
/// A browser's canvas is one: WebGPU configures it as `bgra8unorm` or
/// `rgba8unorm` and nothing else, and drawing into that linear format writes
/// every colour without its transfer curve — the washed-out globe
/// [`preferred_format`] exists to prevent. The answer there is to keep the
/// linear surface and draw into its sRGB *view*.
///
/// A view in another format needs `SURFACE_VIEW_FORMATS`, which `downlevel`
/// (the adapter's) says whether the device has. OpenGL ES without an sRGB
/// colour space for its window (the Android emulator's) has neither an sRGB
/// format nor the view: there the curve is applied by an encoding pass.
pub fn surface_format(
    caps: &wgpu::SurfaceCapabilities,
    downlevel: wgpu::DownlevelFlags,
) -> SurfaceFormat {
    let surface = preferred_format(caps);
    let render = surface.add_srgb_suffix();
    SurfaceFormat {
        surface,
        render,
        encode: render != surface
            && !downlevel.contains(wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS),
        alpha: opaque_alpha(caps),
    }
}

/// The surface is opaque wherever the platform offers it: a window's
/// compositor (macOS, Windows, Wayland, X11) then copies the frame rather
/// than blending it over the desktop, and a canvas is configured
/// `alphaMode: "opaque"`.
///
/// Nothing is behind the globe to show through: a frame covers every pixel —
/// sky, ground, the clear of the bars around a held aspect — and a pixel the
/// ground left uncovered is a bug, not a window onto the desktop. Where a
/// surface does not offer `Opaque`, wgpu's own choice ([`Auto`]) stands.
///
/// [`Auto`]: wgpu::CompositeAlphaMode::Auto
pub fn opaque_alpha(caps: &wgpu::SurfaceCapabilities) -> wgpu::CompositeAlphaMode {
    if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
        wgpu::CompositeAlphaMode::Opaque
    } else {
        wgpu::CompositeAlphaMode::Auto
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(formats: &[wgpu::TextureFormat]) -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats: formats.to_vec(),
            ..Default::default()
        }
    }

    /// Where an sRGB format is on offer it is used as it is: the desktop and
    /// the phone configure exactly what they always did.
    #[test]
    fn an_offered_srgb_format_is_drawn_in_directly() {
        let chosen = surface_format(
            &caps(&[
                wgpu::TextureFormat::Bgra8Unorm,
                wgpu::TextureFormat::Bgra8UnormSrgb,
            ]),
            wgpu::DownlevelFlags::empty(),
        );
        assert_eq!(chosen.surface, wgpu::TextureFormat::Bgra8UnormSrgb);
        assert_eq!(chosen.render, chosen.surface);
        assert!(chosen.view_formats().is_empty());
        assert!(!chosen.encode);
    }

    /// A canvas that only offers linear formats is drawn into through its
    /// sRGB view, never written linear.
    #[test]
    fn a_linear_only_surface_is_drawn_through_its_srgb_view() {
        let chosen = surface_format(
            &caps(&[
                wgpu::TextureFormat::Bgra8Unorm,
                wgpu::TextureFormat::Rgba16Float,
            ]),
            wgpu::DownlevelFlags::SURFACE_VIEW_FORMATS,
        );
        assert_eq!(chosen.surface, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(chosen.render, wgpu::TextureFormat::Bgra8UnormSrgb);
        assert!(chosen.render.is_srgb());
        assert_eq!(chosen.view_formats(), [wgpu::TextureFormat::Bgra8UnormSrgb]);
        assert!(!chosen.encode);
    }

    /// OpenGL ES without an sRGB window (the Android emulator's): no sRGB
    /// format and no view of one. Still drawn in sRGB — through an encoding
    /// pass, with nothing asked of the surface's configuration that the
    /// device would refuse.
    #[test]
    fn a_linear_surface_without_views_is_encoded_by_a_pass() {
        let chosen = surface_format(
            &caps(&[
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureFormat::Bgra8Unorm,
            ]),
            wgpu::DownlevelFlags::empty(),
        );
        assert_eq!(chosen.surface, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(chosen.render, wgpu::TextureFormat::Rgba8UnormSrgb);
        assert!(chosen.encode);
        assert!(chosen.view_formats().is_empty());
        // An sRGB surface needs no pass, whatever the device lacks.
        let srgb = surface_format(
            &caps(&[wgpu::TextureFormat::Rgba8UnormSrgb]),
            wgpu::DownlevelFlags::empty(),
        );
        assert!(!srgb.encode);
    }

    /// Opaque whenever it is on offer, whatever order the platform lists
    /// its modes in; wgpu's own choice only where it is not.
    #[test]
    fn the_surface_is_opaque_wherever_it_can_be() {
        let with = |modes: &[wgpu::CompositeAlphaMode]| {
            surface_format(
                &wgpu::SurfaceCapabilities {
                    formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
                    alpha_modes: modes.to_vec(),
                    ..Default::default()
                },
                wgpu::DownlevelFlags::empty(),
            )
            .alpha
        };
        use wgpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};
        // Metal's list, and a compositor that lists blending first.
        assert_eq!(with(&[Opaque, PostMultiplied]), Opaque);
        assert_eq!(with(&[PreMultiplied, PostMultiplied, Opaque]), Opaque);
        // A surface that cannot be opaque is left to wgpu.
        assert_eq!(with(&[Inherit, PreMultiplied]), Auto);
    }
}
