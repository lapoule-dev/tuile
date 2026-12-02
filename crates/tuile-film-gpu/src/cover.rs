// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Surfaces that cover the ground: see `shaders/cover.wgsl`.
//!
//! A frame with no covering tile never comes here, and is drawn as it
//! always was. One with some marks the pixels they cover, at the frame's
//! supersampled size, and rasters the ground around them.

/// What a pixel the covering surface reaches is marked in.
const MARK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// What a tile is, as the frame draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Surface {
    /// The globe's ground: drawn wherever it is nearest.
    #[default]
    Ground,
    /// A surface laid over the ground — a 3D Tiles tileset — that replaces
    /// it wherever it is drawn. `unlit` when its material carries its own
    /// light (`KHR_materials_unlit`): it is then lit by the local vertical,
    /// not by its facets.
    Covering { unlit: bool },
}

/// The tile frame's flags for a covering surface: `COVERS` and `UNLIT` in
/// `common.wgsl`.
pub(crate) const COVERS: u32 = 16;
pub(crate) const UNLIT: u32 = 32;
/// The probe of the base level: a covering tile's texture sampled at its
/// finest level, never a coarser one ([`crate::FilmGpu::probe_base_level`]).
pub(crate) const BASE_LEVEL: u32 = 64;

impl Surface {
    /// Its flags in the tile frame.
    pub(crate) fn flags(self) -> u32 {
        match self {
            Surface::Ground => 0,
            Surface::Covering { unlit: false } => COVERS,
            Surface::Covering { unlit: true } => COVERS | UNLIT,
        }
    }
}

/// Whether a tile of these flags covers the ground.
pub(crate) fn covers(flags: u32) -> bool {
    flags & COVERS != 0
}

/// The two pipelines, and the mark made the first time a frame needs it.
pub(crate) struct Cover {
    mark: wgpu::RenderPipeline,
    uncovered: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    target: Option<(wgpu::TextureView, wgpu::BindGroup)>,
}

impl Cover {
    /// Both pipelines over `raster_bgl` and `tile_bgl`, as the visibility
    /// raster's own.
    pub(crate) fn new(
        device: &wgpu::Device,
        raster_bgl: &wgpu::BindGroupLayout,
        tile_bgl: &wgpu::BindGroupLayout,
        module: &wgpu::ShaderModule,
        vis_format: wgpu::TextureFormat,
        depth: wgpu::DepthStencilState,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("film cover"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let mark = pipeline(
            device,
            "film cover mark",
            &[raster_bgl, tile_bgl],
            module,
            ("fs_mark", MARK_FORMAT),
            None,
        );
        let uncovered = pipeline(
            device,
            "film ground uncovered",
            &[raster_bgl, tile_bgl, &layout],
            module,
            ("fs_uncovered", vis_format),
            Some(depth),
        );
        Self {
            mark,
            uncovered,
            layout,
            target: None,
        }
    }

    /// The mark, `width × height`, made once.
    fn target(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> &(wgpu::TextureView, wgpu::BindGroup) {
        self.target.get_or_insert_with(|| {
            let view = device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("film cover mark"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: MARK_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("film cover"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            });
            (view, bind)
        })
    }

    /// Marks the pixels `covering` reaches, and hands back what the
    /// ground's raster reads them from.
    pub(crate) fn marked<'a>(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        size: (u32, u32),
        raster_bg: &wgpu::BindGroup,
        covering: impl Iterator<Item = (&'a wgpu::BindGroup, u32, u32)>,
    ) -> wgpu::BindGroup {
        let mark = self.mark.clone();
        let (view, bind) = self.target(device, size.0, size.1);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("film cover mark"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&mark);
        pass.set_bind_group(0, raster_bg, &[]);
        for (tile, indices, slot) in covering {
            pass.set_bind_group(1, tile, &[]);
            pass.draw(0..indices, slot..slot + 1);
        }
        bind.clone()
    }

    /// The pipeline the ground is rastered with when something covers it.
    pub(crate) fn uncovered(&self) -> &wgpu::RenderPipeline {
        &self.uncovered
    }
}

/// A visibility-like raster of `module`'s vertex stage and `fragment`.
fn pipeline(
    device: &wgpu::Device,
    label: &'static str,
    layouts: &[&wgpu::BindGroupLayout],
    module: &wgpu::ShaderModule,
    (entry, format): (&'static str, wgpu::TextureFormat),
    depth: Option<wgpu::DepthStencilState>,
) -> wgpu::RenderPipeline {
    let layouts: Vec<Option<&wgpu::BindGroupLayout>> = layouts.iter().map(|l| Some(*l)).collect();
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(
            &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts,
                immediate_size: 0,
            }),
        ),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: depth,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ground carries no flag of its own; a covering surface covers,
    /// and an unlit one says so besides.
    #[test]
    fn a_surface_s_flags() {
        assert_eq!(Surface::Ground.flags(), 0);
        assert!(!covers(Surface::Ground.flags()));
        assert!(covers(Surface::Covering { unlit: false }.flags()));
        assert_eq!(Surface::Covering { unlit: true }.flags() & UNLIT, UNLIT);
        assert_eq!(Surface::Covering { unlit: false }.flags() & UNLIT, 0);
    }
}
