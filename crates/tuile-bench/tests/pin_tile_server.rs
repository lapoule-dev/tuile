// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The bench keeps two small copies of the tile server's conventions, so that
//! its binary links none of the tile server's stack: the archive coordinate a
//! tile address is stored at, and the archive writer. A convention copied in
//! two crates drifts in silence; these tests are what holds the copies to the
//! originals (`tuile-tile-server` is a dev-dependency of the bench for this
//! and nothing else).

use std::collections::BTreeMap;

use bytes::Bytes;
use pmtiles::{Compression, TileType};
use tuile_bench::corridor::{archive_coord, open_reader, write_archive, Role, MAX_LEVEL};
use tuile_tile_server::{archive, Grid};

/// Addresses of a level of a grid of `(width, height)` tiles: the corners, the
/// edges, the middle, the antimeridian columns (first and last), and one past
/// each edge.
fn sample(width: u64, height: u64) -> Vec<(u64, u64)> {
    let xs = [0, 1, width / 2, width - 2, width - 1, width];
    let ys = [0, 1, height / 2, height - 2, height - 1, height];
    let mut out = Vec::new();
    for &x in &xs {
        for &y in &ys {
            out.push((x.min(u64::from(u32::MAX)), y.min(u64::from(u32::MAX))));
        }
    }
    out
}

fn same_mapping(role: Role, grid: Grid) {
    for level in 0..=MAX_LEVEL + 1 {
        let n = 1u64 << level.min(31);
        let (w, h) = match grid {
            Grid::WebMercator => (n, n),
            Grid::Geographic => (2 * n, n),
        };
        for (x, y) in sample(w.max(2), h.max(2)) {
            let ours = archive_coord(role, level, x, y);
            let theirs = u8::try_from(level)
                .ok()
                .zip(u32::try_from(x).ok())
                .zip(u32::try_from(y).ok())
                .and_then(|((l, x), y)| grid.to_archive(l, x, y).ok());
            assert_eq!(
                ours.map(|c| (c.z(), c.x(), c.y())),
                theirs.map(|c| (c.z(), c.x(), c.y())),
                "{role:?} {level}/{x}/{y}"
            );
        }
    }
}

/// The bench's `archive_coord` is the tile server's `Grid::to_archive`, for
/// every level up to the cap and past it, on the edges and the antimeridian
/// columns, and refuses what the tile server refuses.
#[test]
fn archive_coord_is_the_tile_servers_mapping() {
    same_mapping(Role::Terrain, Grid::Geographic);
    same_mapping(Role::Imagery, Grid::WebMercator);
}

/// A few tiles of each role, at addresses that exercise the mapping.
fn tiles(role: Role) -> Vec<((u32, u64, u64), Vec<u8>)> {
    let mut out = Vec::new();
    for level in [0u32, 1, 5, 12] {
        let n = 1u64 << level;
        let (w, h) = match role {
            Role::Terrain => (2 * n, n),
            Role::Imagery => (n, n),
        };
        for (x, y) in [(0, 0), (w - 1, h - 1), (w / 2, h / 2), (w - 1, 0)] {
            let bytes = format!("{role:?}-{level}-{x}-{y}").into_bytes();
            if !out.iter().any(|(k, _)| *k == (level, x, y)) {
                out.push(((level, x, y), bytes));
            }
        }
    }
    out
}

fn kind(role: Role) -> (Grid, TileType) {
    match role {
        Role::Terrain => (Grid::Geographic, TileType::Unknown),
        Role::Imagery => (Grid::WebMercator, TileType::Jpeg),
    }
}

/// What the bench's writer writes, the tile server's reader reads, tile for
/// tile, at the addresses the tile server's grid gives.
#[tokio::test]
async fn an_archive_the_bench_writes_reads_through_the_tile_server() {
    for role in [Role::Terrain, Role::Imagery] {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.pmtiles");
        let held = tiles(role);
        write_archive(&path, role, "pin", held.clone()).expect("written");
        let reader = archive::open_local(&path)
            .await
            .expect("the tile server opens it");
        let (grid, _) = kind(role);
        for ((level, x, y), bytes) in &held {
            let coord = grid
                .to_archive(*level as u8, *x as u32, *y as u32)
                .expect("on the grid");
            let got = reader.get_tile(coord).await.expect("read").expect("held");
            assert_eq!(&got[..], &bytes[..], "{role:?} {level}/{x}/{y}");
        }
        assert_eq!(reader.get_header().tile_type, kind(role).1);
    }
}

/// And what the tile server's `write_raw` writes, the bench's reader reads.
#[tokio::test]
async fn an_archive_the_tile_server_writes_reads_through_the_bench() {
    for role in [Role::Terrain, Role::Imagery] {
        let (grid, tile_type) = kind(role);
        let held = tiles(role);
        let mut by_id: BTreeMap<u64, Bytes> = BTreeMap::new();
        for ((level, x, y), bytes) in &held {
            let id = grid
                .to_id(*level as u8, *x as u32, *y as u32)
                .expect("on the grid");
            by_id.insert(id, Bytes::from(bytes.clone()));
        }
        let file = archive::write_raw("{}", tile_type, Compression::None, by_id).expect("written");
        let reader = open_reader(Bytes::from(std::fs::read(file.path()).expect("read")))
            .await
            .expect("the bench opens it");
        for ((level, x, y), bytes) in &held {
            let coord = archive_coord(role, *level, *x, *y).expect("on the grid");
            let got = reader.get_tile(coord).await.expect("read").expect("held");
            assert_eq!(&got[..], &bytes[..], "{role:?} {level}/{x}/{y}");
        }
    }
}
