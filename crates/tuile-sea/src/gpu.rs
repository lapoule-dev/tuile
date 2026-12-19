// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The derivation of a tile's sea texture on a wgpu device: the two compute
//! passes of `derive.wgsl` ([`crate::derive_wgsl`]), made once per device
//! and recorded again for every tile, the same for the viewer and a film.
//!
//! Compute rather than a render pass on purpose: Apple's Metal driver leaks
//! in proportion to the render passes created (gfx-rs/wgpu#8768), and a
//! coast refining under a camera derives hundreds of tiles.

use wgpu::util::DeviceExt;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use crate::{
    SeaDeriveParams, SeaNeighbour, DERIVE_BAKED_BINDING, DERIVE_BLIND_BINDING, DERIVE_GAIN_BINDING,
    DERIVE_IMAGERY_BINDING_0, DERIVE_MASK_BINDING, DERIVE_NEIGHBOUR_BINDING_0, DERIVE_OUT_BINDING,
    DERIVE_PARAMS_BINDING, DERIVE_SAMPLER_BINDING, DERIVE_TABLE_BINDING,
};

/// How many water texels a derivation found no colour about, read back
/// from the GPU once it has run: the count of [`DERIVE_BLIND_BINDING`].
/// Mapped after the submit that ran the derivation ([`SeaDerive::run`]);
/// the map calls back on a later submit or poll, and [`Self::take`] gives
/// the count once, then nothing.
pub struct SeaBlind {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    texels: u32,
}

const BLIND_UNMAPPED: u8 = 0;
const BLIND_MAPPING: u8 = 1;
const BLIND_READY: u8 = 2;
const BLIND_TAKEN: u8 = 3;

impl SeaBlind {
    /// Asks the GPU for the count: after the submit that ran the
    /// derivation and copied it.
    pub fn map(&self) {
        if self.state.load(Ordering::Acquire) != BLIND_UNMAPPED {
            return;
        }
        self.state.store(BLIND_MAPPING, Ordering::Release);
        let state = Arc::clone(&self.state);
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |done| {
                state.store(
                    if done.is_ok() {
                        BLIND_READY
                    } else {
                        BLIND_TAKEN
                    },
                    Ordering::Release,
                );
            });
    }

    /// The count, once: `None` until the GPU has answered, and after it
    /// was taken.
    pub fn take(&self) -> Option<u32> {
        if self.state.load(Ordering::Acquire) != BLIND_READY {
            return None;
        }
        let count = self
            .buffer
            .slice(..)
            .get_mapped_range()
            .ok()
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        self.buffer.unmap();
        self.state.store(BLIND_TAKEN, Ordering::Release);
        count
    }

    /// How many texels the derivation wrote: what the count is out of.
    pub fn texels(&self) -> u32 {
        self.texels
    }
}

/// The format of a tile's sea texture — the derived one's, a land texel's
/// and, on a device that cannot derive, the mask's: plain bytes, the colour
/// display-encoded (the shader decodes it), the alpha the depth ladder. Not
/// sRGB, which a storage texture cannot be.
pub const SEA_TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The levels of a derived sea texture: the colour and depth, and under
/// them at half the side the gain the imagery seen through the water is
/// read by (`sea_gain_of`), written by the same pass.
pub const SEA_TEXTURE_LEVELS: u32 = 2;

const WORKGROUP: u32 = 8;

/// A tile's water mask as a texture: one texel a mask texel, the coverage.
/// One channel where the device derives from it; RGBA with the coverage in
/// alpha where it cannot, bound as the sea texture then, which reads it as
/// a depth. Returns the texture, its view, its side and its bytes.
pub fn mask_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mask: &tuile_core::ground::WaterMask,
    one_channel: bool,
) -> (wgpu::Texture, wgpu::TextureView, u32, usize) {
    use tuile_core::ground::WaterMask;
    // The coverage as it is where one channel holds it; in the alpha of
    // texels with no colour where four do — written in place, no vector a
    // texel.
    let texels_of = |coverage: &[u8]| -> Vec<u8> {
        if one_channel {
            return coverage.to_vec();
        }
        let mut texels = vec![0u8; coverage.len() * 4];
        for (texel, c) in texels.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
            texel[3] = *c;
        }
        texels
    };
    let (side, texels): (u32, Vec<u8>) = match mask {
        WaterMask::Uniform(coverage) => (1, texels_of(&[*coverage])),
        WaterMask::Grid { side, coverage } => (*side, texels_of(coverage)),
    };
    let format = if one_channel {
        wgpu::TextureFormat::R8Unorm
    } else {
        SEA_TEXTURE_FORMAT
    };
    let texture = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("tuile sea mask"),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &texels,
    );
    let bytes = texels.len();
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view, side, bytes)
}

/// One tile's derivation: what the passes read.
pub struct SeaDeriveJob<'a> {
    /// A filtering sampler: the imagery's own, anisotropy and all.
    pub sampler: &'a wgpu::Sampler,
    /// Bound where a slot has nothing — an imagery slot past the batch's
    /// textures, a side with no neighbour: any filterable texture, never
    /// read.
    pub placeholder: &'a wgpu::TextureView,
    /// The tile's mask (`mask_texture`), `mask_side` texels a side.
    pub mask: &'a wgpu::TextureView,
    pub mask_side: u32,
    /// The imagery the tile wears, batch by batch: each a placement table
    /// ([`tuile_core::raster::placement_table`] over the derivation's
    /// slot count) and the textures of its slots, in order. None: the mask
    /// alone.
    pub batches: &'a [(&'a wgpu::Buffer, &'a [&'a wgpu::TextureView])],
    /// The neighbours' masks lent, west, east, north, south.
    pub neighbours: [Option<(&'a wgpu::TextureView, SeaNeighbour)>; 4],
    /// The texture derived, texels a side ([`crate::SeaDeriveParams::side_for`]).
    pub side: u32,
    /// How far across the tile is, metres.
    pub tile_metres: f32,
}

/// The derivation's pipelines on one device.
pub struct SeaDerive {
    bgl: wgpu::BindGroupLayout,
    bake: wgpu::ComputePipeline,
    derive: wgpu::ComputePipeline,
    slots: u32,
    empty_table: wgpu::Buffer,
}

impl SeaDerive {
    /// For a device with compute and storage textures, with `slots` imagery
    /// textures bound per batch; `None` without (WebGL2), where a tile binds
    /// its mask alone and the sea keeps the mask's own shoreline.
    pub fn new(device: &wgpu::Device, slots: u32) -> Option<Self> {
        let limits = device.limits();
        if limits.max_compute_workgroup_size_x < WORKGROUP
            || limits.max_compute_workgroups_per_dimension == 0
            || limits.max_storage_textures_per_shader_stage == 0
        {
            return None;
        }
        let uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let mut entries = vec![
            uniform(DERIVE_PARAMS_BINDING),
            wgpu::BindGroupLayoutEntry {
                binding: DERIVE_SAMPLER_BINDING,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            uniform(DERIVE_TABLE_BINDING),
            texture(DERIVE_MASK_BINDING),
            wgpu::BindGroupLayoutEntry {
                binding: DERIVE_OUT_BINDING,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: SEA_TEXTURE_FORMAT,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
            texture(DERIVE_BAKED_BINDING),
        ];
        entries.extend((0..4).map(|side| texture(DERIVE_NEIGHBOUR_BINDING_0 + side)));
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: DERIVE_GAIN_BINDING,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: SEA_TEXTURE_FORMAT,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
            count: None,
        });
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: DERIVE_BLIND_BINDING,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        });
        entries.extend((0..slots).map(|slot| texture(DERIVE_IMAGERY_BINDING_0 + slot)));
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tuile sea derive"),
            entries: &entries,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tuile sea derive"),
            source: wgpu::ShaderSource::Wgsl(crate::derive_wgsl(0, slots).into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tuile sea derive"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        // With nothing to bind, one table of empty coverage: the bake then
        // writes the mask alone.
        let empty_table = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tuile sea derive, no imagery"),
            contents: bytemuck::cast_slice(&tuile_core::raster::placement_table(
                std::iter::empty(),
                slots,
            )),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        Some(Self {
            bgl,
            bake: pipeline("sea_bake"),
            derive: pipeline("sea_derive"),
            slots,
            empty_table,
        })
    }

    /// How many imagery textures a batch binds.
    pub fn slots(&self) -> u32 {
        self.slots
    }

    /// The placement table of one batch of `placements`, as a buffer this
    /// derivation binds: as many slots as it was made with.
    pub fn table(
        &self,
        device: &wgpu::Device,
        placements: impl IntoIterator<Item = tuile_core::raster::Placement>,
    ) -> wgpu::Buffer {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tuile sea derive imagery"),
            contents: bytemuck::cast_slice(&tuile_core::raster::placement_table(
                placements, self.slots,
            )),
            usage: wgpu::BufferUsages::UNIFORM,
        })
    }

    /// Records the derivation of one tile's sea texture onto `encoder` and
    /// returns the texture with its view — its [`SEA_TEXTURE_LEVELS`], the
    /// colour and depth over the gain: complete once the encoder's
    /// commands have run, before anything submitted after them binds it —
    /// and the count of its blind texels, to map once that submit is made
    /// ([`SeaBlind::map`]).
    pub fn record(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        job: &SeaDeriveJob<'_>,
    ) -> (wgpu::Texture, wgpu::TextureView, SeaBlind) {
        let side = job.side;
        // The blind count: zero before the passes, copied out after them.
        let blind = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tuile sea derive blind"),
            contents: &[0u8; 4],
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let blind_read = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tuile sea derive blind, read back"),
            size: 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let texture = |label, levels, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: side,
                    height: side,
                    depth_or_array_layers: 1,
                },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SEA_TEXTURE_FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let baked = texture(
            "tuile sea baked",
            1,
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let out = texture(
            "tuile sea derived",
            SEA_TEXTURE_LEVELS,
            wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let baked_view = baked.create_view(&wgpu::TextureViewDescriptor::default());
        let out_view = out.create_view(&wgpu::TextureViewDescriptor::default());
        // The passes write a level each through a view of it alone.
        let level_view = |level| {
            out.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let colour_view = level_view(0);
        let gain_view = level_view(1);
        let none: [&wgpu::TextureView; 0] = [];
        let batches: Vec<(&wgpu::Buffer, &[&wgpu::TextureView])> = if job.batches.is_empty() {
            vec![(&self.empty_table, &none[..])]
        } else {
            job.batches.to_vec()
        };
        let lent = job.neighbours.map(|n| n.map(|(_, where_)| where_));
        let params = |first: bool| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("tuile sea derive"),
                contents: bytemuck::bytes_of(
                    &SeaDeriveParams::of(side, job.tile_metres, job.mask_side, first)
                        .with_neighbours(lent),
                ),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let bind = |params: &wgpu::Buffer,
                    table: &wgpu::Buffer,
                    textures: &[&wgpu::TextureView],
                    out: &wgpu::TextureView,
                    baked: &wgpu::TextureView| {
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: DERIVE_PARAMS_BINDING,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_SAMPLER_BINDING,
                    resource: wgpu::BindingResource::Sampler(job.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_TABLE_BINDING,
                    resource: table.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_MASK_BINDING,
                    resource: wgpu::BindingResource::TextureView(job.mask),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_OUT_BINDING,
                    resource: wgpu::BindingResource::TextureView(out),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_BAKED_BINDING,
                    resource: wgpu::BindingResource::TextureView(baked),
                },
                // Bound to both passes; the bake writes nothing to it.
                wgpu::BindGroupEntry {
                    binding: DERIVE_GAIN_BINDING,
                    resource: wgpu::BindingResource::TextureView(&gain_view),
                },
                wgpu::BindGroupEntry {
                    binding: DERIVE_BLIND_BINDING,
                    resource: blind.as_entire_binding(),
                },
            ];
            // A side with no neighbour binds the tile's own mask, unread:
            // the parameters say it was not lent.
            entries.extend(job.neighbours.iter().enumerate().map(|(side, n)| {
                wgpu::BindGroupEntry {
                    binding: DERIVE_NEIGHBOUR_BINDING_0 + side as u32,
                    resource: wgpu::BindingResource::TextureView(
                        n.map(|(view, _)| view).unwrap_or(job.mask),
                    ),
                }
            }));
            entries.extend((0..self.slots).map(|slot| {
                wgpu::BindGroupEntry {
                    binding: DERIVE_IMAGERY_BINDING_0 + slot,
                    resource: wgpu::BindingResource::TextureView(
                        textures
                            .get(slot as usize)
                            .copied()
                            .unwrap_or(job.placeholder),
                    ),
                }
            }));
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tuile sea derive"),
                layout: &self.bgl,
                entries: &entries,
            })
        };
        let groups = side.div_ceil(WORKGROUP);
        // Kept until the encoder is finished: a bind group is used by name.
        let mut held = Vec::with_capacity(batches.len() + 1);
        for (index, (table, textures)) in batches.iter().enumerate() {
            let p = params(index == 0);
            let bg = bind(&p, table, textures, &baked_view, job.placeholder);
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("tuile sea bake"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.bake);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(groups, groups, 1);
            }
            held.push((p, bg));
        }
        {
            let p = params(false);
            let bg = bind(&p, batches[0].0, &[], &colour_view, &baked_view);
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("tuile sea derive"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.derive);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(groups, groups, 1);
            }
            held.push((p, bg));
        }
        drop(held);
        encoder.copy_buffer_to_buffer(&blind, 0, &blind_read, 0, 4);
        (
            out,
            out_view,
            SeaBlind {
                buffer: blind_read,
                state: Arc::new(AtomicU8::new(BLIND_UNMAPPED)),
                texels: side * side,
            },
        )
    }

    /// [`Self::record`] in an encoder of its own, submitted before this
    /// returns: what binds the texture next draws the result. The blind
    /// count is asked for; it comes with a later submit.
    pub fn run(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        job: &SeaDeriveJob<'_>,
    ) -> (wgpu::Texture, wgpu::TextureView, SeaBlind) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tuile sea derive"),
        });
        let out = self.record(device, &mut encoder, job);
        queue.submit([encoder.finish()]);
        out.2.map();
        out
    }
}
