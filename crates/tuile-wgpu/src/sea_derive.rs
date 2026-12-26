// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A tile's sea texture, derived on the GPU from its water mask and the
//! imagery it wears: `tuile_sea`'s compute passes ([`tuile_sea::gpu`]),
//! the pipelines made once per context and run again for a drape each
//! time its sea is derived, over this renderer's imagery passes.

use std::sync::Arc;

use tuile_sea::gpu::SeaDeriveJob;
use tuile_sea::SeaNeighbour;

use crate::context::{GpuContext, GpuImagery};
use crate::prepare::ImageryPass;

pub(crate) use tuile_sea::gpu::SEA_TEXTURE_FORMAT;

/// The derivation's pipelines, with as many imagery slots as the ground
/// binds per pass: a pass's table and textures bind as they are.
pub(crate) struct SeaDerive(tuile_sea::gpu::SeaDerive);

/// What a tile's sea is derived over: its mask, `mask_side` texels a side,
/// and the texture to make, `side` texels over `tile_metres` of ground.
pub(crate) struct SeaDeriveOver<'a> {
    pub mask: &'a wgpu::TextureView,
    pub mask_side: u32,
    pub side: u32,
    pub tile_metres: f32,
}

impl SeaDerive {
    /// For a device with compute and storage textures; `None` without
    /// (WebGL2), where a tile binds its mask alone and the sea keeps the
    /// mask's own shoreline.
    pub(crate) fn new(device: &wgpu::Device, slots: u32) -> Option<Self> {
        tuile_sea::gpu::SeaDerive::new(device, slots).map(Self)
    }

    /// Derives the sea texture `over` says — a tile's mask, and the side
    /// and ground of the texture to make — from the imagery `passes` bind
    /// and the `neighbours`' masks lent past the tile's west, east, north
    /// and south edges, and returns it with its view.
    /// Submitted before this returns: what binds it next draws the result.
    /// What it reads — the passes' tables, imagery uploaded this frame —
    /// may still be in the frame's batched uploads
    /// ([`GpuContext::flush_uploads`]): they are submitted first, or the
    /// derivation would read empty tables and no imagery.
    pub(crate) fn run(
        &self,
        gpu: &GpuContext,
        over: &SeaDeriveOver<'_>,
        passes: &[ImageryPass],
        neighbours: [Option<(&wgpu::TextureView, SeaNeighbour)>; 4],
    ) -> (wgpu::Texture, wgpu::TextureView, tuile_sea::gpu::SeaBlind) {
        let views: Vec<Vec<&wgpu::TextureView>> = passes
            .iter()
            .map(|p| {
                p.textures
                    .iter()
                    .map(|t: &Arc<GpuImagery>| &t.view)
                    .collect()
            })
            .collect();
        let batches: Vec<(&wgpu::Buffer, &[&wgpu::TextureView])> = passes
            .iter()
            .zip(&views)
            .map(|(p, v)| (&p.table, &v[..]))
            .collect();
        gpu.flush_uploads();
        self.0.run(
            &gpu.device,
            &gpu.queue,
            &SeaDeriveJob {
                sampler: &gpu.sampler,
                placeholder: &gpu.white_view,
                mask: over.mask,
                mask_side: over.mask_side,
                batches: &batches,
                neighbours,
                side: over.side,
                tile_metres: over.tile_metres,
            },
        )
    }
}
