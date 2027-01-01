// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How long the card spent on a frame's passes, measured on the card.
//!
//! A frame's wall-clock time says how long the frame took; it does not say
//! **where** it went. A run over survey terrain that settles at 70 ms a
//! frame may be spending that time on the scene's triangles, on the sun's
//! maps, or on the picture's grid, and the three are fixed by different
//! means. So each pass writes a timestamp at its beginning and its end, into
//! a query set the device fills, and the frame after reads them back.
//!
//! Three spans, one a pass ([`Span`]):
//!
//! - [`Span::Shadow`] — the sun's own encoder, which draws the ground again
//!   from the sun's side ([`crate::renderer`]).
//! - [`Span::Scene`] — the frame's pass: everything the camera sees.
//! - [`Span::Picture`] — the scene through the tone grid into the display's
//!   target, where the local tone is on ([`crate::tone`]).
//!
//! **Nothing is waited for.** A pass records its stamps; the encoder that
//! carries the last of them resolves the set into a buffer and copies it to
//! one the host can map; the map is asked for after the submit and answered
//! whenever the card is done. A frame therefore reads the numbers of a frame
//! a little behind it, which is what a moving measurement wants anyway, and
//! no frame ever blocks on the card to be measured.
//!
//! The price of never waiting is that a frame drawn while the last one's
//! numbers are still coming back stamps nothing, so roughly every other
//! frame carries a measurement. A mean over half the frames is still the
//! mean; what it is not is a per-frame trace, and nothing here pretends to
//! be one.
//!
//! Without [`wgpu::Features::TIMESTAMP_QUERY`] there is no query set and no
//! measurement: [`FrameTiming::new`] answers `None`, every call is a no-op,
//! and the timers stay empty rather than holding a made-up number.

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

/// One measured pass. Two queries each: `2 * n` begins it, `2 * n + 1` ends
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    Shadow = 0,
    Scene = 1,
    Picture = 2,
}

/// The spans, in order.
const SPANS: [Span; 3] = [Span::Shadow, Span::Scene, Span::Picture];

/// Two queries a span.
const QUERIES: u32 = 2 * SPANS.len() as u32;

/// Eight bytes a query.
const BYTES: u64 = 8 * QUERIES as u64;

/// Nothing recorded yet: the next frame's passes may write.
const IDLE: u8 = 0;
/// Written by passes not yet submitted.
const RECORDED: u8 = 1;
/// Submitted, the read-back buffer being mapped.
const MAPPING: u8 = 2;
/// Mapped: the numbers are there to be read.
const READY: u8 = 3;

/// The card's stopwatch over a frame's passes. See the module.
pub(crate) struct FrameTiming {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// Which spans the frame being recorded wrote, a bit a [`Span`]: a
    /// frame without the local tone writes no picture span, and one in
    /// flat light no shadow span.
    written: AtomicU32,
    /// Nanoseconds a tick, as the queue reports them.
    period_ns: f32,
}

impl FrameTiming {
    /// The stopwatch, or `None` where the device cannot stamp a pass.
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        Some(Self {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("tuile frame passes"),
                ty: wgpu::QueryType::Timestamp,
                count: QUERIES,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tuile frame timestamps"),
                size: BYTES,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            readback: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tuile frame timestamps, read back"),
                size: BYTES,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            state: Arc::new(AtomicU8::new(IDLE)),
            written: AtomicU32::new(0),
            period_ns: queue.get_timestamp_period(),
        })
    }

    /// What `span`'s pass writes at its beginning and its end, or `None`
    /// while the last frame's numbers are still on their way back — a
    /// frame measures or it draws, never half-overwrites.
    pub(crate) fn writes(&self, span: Span) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let state = self.state.load(Ordering::Acquire);
        if state != IDLE && state != RECORDED {
            return None;
        }
        let at = span as u32;
        self.written.fetch_or(1 << at, Ordering::AcqRel);
        self.state.store(RECORDED, Ordering::Release);
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(2 * at),
            end_of_pass_write_index: Some(2 * at + 1),
        })
    }

    /// Resolves what this frame's passes wrote into the buffer the host
    /// maps. Recorded on the frame's last encoder, after every pass that
    /// writes — and does nothing when none did.
    pub(crate) fn resolve_into(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.state.load(Ordering::Acquire) != RECORDED {
            return;
        }
        encoder.resolve_query_set(&self.set, 0..QUERIES, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, BYTES);
    }

    /// The frame's encoder went to the card: ask for the numbers, to be
    /// answered when the card is done with them. Nothing is waited for.
    pub(crate) fn submitted(&self) {
        if self.state.load(Ordering::Acquire) != RECORDED {
            return;
        }
        self.state.store(MAPPING, Ordering::Release);
        let state = Arc::clone(&self.state);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |done| {
                state.store(if done.is_ok() { READY } else { IDLE }, Ordering::Release);
            });
    }

    /// Reads back a measured frame, if one is ready, into the metrics: one
    /// timer a span and one for the three together. Does nothing until the
    /// card has answered, and never blocks on it.
    pub(crate) fn collect(&self) {
        if self.state.load(Ordering::Acquire) != READY {
            return;
        }
        let written = self.written.swap(0, Ordering::AcqRel);
        let seconds = self
            .readback
            .slice(..)
            .get_mapped_range()
            .ok()
            .map(|range| {
                let stamps: &[u64] = bytemuck::cast_slice(&range[..BYTES as usize]);
                SPANS.map(|span| {
                    let at = span as usize;
                    if written & (1 << at) == 0 {
                        return 0.0;
                    }
                    let ticks = stamps[2 * at + 1].saturating_sub(stamps[2 * at]);
                    ticks as f64 * f64::from(self.period_ns) * 1e-9
                })
            });
        self.readback.unmap();
        self.state.store(IDLE, Ordering::Release);
        let Some(seconds) = seconds else {
            return;
        };
        let metrics = tuile_core::metrics::metrics();
        let [shadow, scene, picture] = seconds;
        // Each timer holds its own pass, so the three add up to the card's
        // frame and a reader can see which of them grew.
        for (seconds, timer) in [
            (shadow, &metrics.gpu_shadow_seconds),
            (scene, &metrics.gpu_frame_seconds),
            (picture, &metrics.gpu_picture_seconds),
        ] {
            if seconds > 0.0 {
                timer.record(std::time::Duration::from_secs_f64(seconds));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **One span, two queries, in the order the spans are listed**: the
    /// read-back reads `2n` and `2n + 1` and would read another span's
    /// numbers if these moved apart.
    #[test]
    fn a_span_owns_two_queries_of_its_own() {
        let mut seen = Vec::new();
        for span in SPANS {
            let at = span as u32;
            seen.push(2 * at);
            seen.push(2 * at + 1);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..QUERIES).collect::<Vec<u32>>());
        assert_eq!(BYTES, 48);
    }
}
