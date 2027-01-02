// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How many steps a relief source's terrain tiles take along a side: the
//! declaration is `tuile-contracts`'s, what a tile of it costs is here.

pub use tuile_contracts::tile_steps::*;

/// What a tile whose mesh is a grid of `vertices_per_side²` vertices costs a
/// consumer, by the budget's shared estimator: its surface and a skirt along
/// each side, interleaved at [`VERTEX_STRIDE`], with the CPU copy a ground
/// tile is kept with for stitching ([`DecodedTileContent::cost`]). What the
/// budget counts a tile at before it lands, when its source declares its
/// grid; once it lands, the mesh's own count.
///
/// A skirt is counted whether or not the consumer hangs one: before it
/// lands, a tile is counted at no less than it may cost.
///
/// [`VERTEX_STRIDE`]: crate::content::VERTEX_STRIDE
/// [`DecodedTileContent::cost`]: crate::content::DecodedTileContent::cost
pub fn grid_mesh_cost(vertices_per_side: u64) -> crate::budget::cost::Cost {
    let n = vertices_per_side.max(2);
    let steps = n - 1;
    let vertices = n * n + 4 * n;
    let indices = 6 * steps * steps + 4 * 6 * steps;
    crate::budget::cost::mesh_cost(vertices, crate::content::VERTEX_STRIDE, indices, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A denser grid costs more: a 153-vertex side (152 steps) about four
    /// times the default's, a 257-vertex side about ten times; a grid's
    /// mesh costs at least what the decoded grid itself does.
    #[test]
    fn a_denser_grid_costs_more() {
        let at = |n: u64| grid_mesh_cost(n).gpu.0;
        let default = at(77);
        assert!(
            at(153) > 3 * default && at(153) < 5 * default,
            "{}",
            at(153)
        );
        assert!(
            at(257) > 9 * default && at(257) < 12 * default,
            "{}",
            at(257)
        );
        let surface = crate::budget::cost::mesh_cost(
            77 * 77,
            crate::content::VERTEX_STRIDE,
            76 * 76 * 6,
            true,
        );
        assert!(default >= surface.gpu.0);
    }
}
