// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The budget's behaviour, by hand: one scenario per behaviour, through the
//! public API only, on a stepped clock.
//!
//! Each test names the invariant (I1–I15, `graphics-budget-to-be-and-spec.md`)
//! and the checklist item (C1–C30, `graphics-budget-independent-practices.md`
//! §8) it pins down.

#![allow(clippy::unwrap_used, clippy::panic)]

use tuile_budget_fixtures as budget_common;

use budget_common::*;
use tuile_budget::cost::Cost;
use tuile_budget::{
    Budget, BudgetConfig, Bytes, CancelReason, Class, ConfigError, Decisions, Failure,
    FailurePolicy, LayerId, Micros, NeedSet, PerClass, Pressure, Protection, ResourceId,
    ResourceState, Role, SeaYield, SessionError, Source, Thermal, Tier, Urgency,
};

const RED: &str = "the budget core regressed";

fn mesh(id: tuile_budget::TileId) -> ResourceId {
    ResourceId::Mesh(id)
}

/// The role `tile`'s mesh is drawn in by one more step of `need`.
fn d_role(r: &mut Rig, need: &NeedSet, tile: tuile_budget::TileId) -> Option<Role> {
    let d = r.step(need);
    d.draw.get(mesh(tile)).map(|i| i.role)
}

/// Every step of `ds` asked to start `r`?
fn started(ds: &[tuile_budget::Decisions], r: ResourceId) -> bool {
    ds.iter().any(|d| d.start.iter().any(|s| s.resource == r))
}

fn small(target_meshes: u64) -> BudgetConfig {
    let mut c = Rig::interactive_config();
    c.target[Class::TerrainMesh] = Bytes(MESH.0 * target_meshes);
    c.overflow[Class::TerrainMesh] = Bytes::ZERO;
    c.hard_limit[Class::TerrainMesh] = Bytes::mib(512);
    c.decoded_target = Bytes::ZERO;
    c
}

/// The present need's reserve follows its pending bytes exactly
/// (`regulator`, E2): once it is served, the envelope's line is the target,
/// as the low watermark at 100 % was.
fn no_reserve(r: &mut Rig) {
    let mut s = tuile_budget::spec::Specification::interactive();
    s.params.envelope.fall_permille = 1_000;
    r.b.specify(s).expect("a valid specification");
}

mod config {
    use super::*;

    /// The network loads in flight per class are the profiles' unless a
    /// specification asks its own, which none does by default: a viewer's
    /// 16 for each mesh class, 128 drapes, 4 for overlays and seas; a
    /// film's 64, 32, 64, 8 and 8.
    #[test]
    fn the_loads_in_flight_default_to_the_profiles() {
        let viewer = BudgetConfig::interactive(Bytes::gib(2));
        assert_eq!(viewer.max_in_flight, PerClass([16, 16, 128, 4, 4]));
        let film = BudgetConfig::batch();
        assert_eq!(film.max_in_flight, PerClass([64, 32, 64, 8, 8]));
        for cfg in [viewer, film] {
            let b = Budget::new(cfg.clone()).expect("a valid profile");
            assert_eq!(b.max_in_flight(), cfg.max_in_flight);
        }
        for k in tuile_budget::SpecKind::ALL {
            assert_eq!(
                tuile_budget::Specification::of_kind(k).params.max_in_flight,
                PerClass::splat(None)
            );
        }
    }

    /// I13, C1: films run unbounded, exact, and end on failure.
    #[test]
    fn a_batch_budget_is_unbounded_and_ends_the_session_on_failure() {
        let c = BudgetConfig::batch();
        for class in Class::ALL {
            assert_eq!(c.target[class], Bytes::MAX);
        }
        assert_eq!(c.upload_bytes_per_frame, Bytes::MAX);
        assert_eq!(c.failure, FailurePolicy::EndSession);
        assert!(Budget::new(c).is_ok());
    }

    /// I13: a batch budget that would retry is refused.
    #[test]
    fn a_batch_budget_that_retries_is_refused() {
        let mut c = BudgetConfig::batch();
        c.failure = FailurePolicy::RetryBackoff {
            first: Micros::from_millis(10),
            max: Micros::from_secs(1),
        };
        assert_eq!(
            Budget::new(c).err(),
            Some(ConfigError::BatchMustEndOnFailure)
        );
    }

    /// C1: the interactive split never exceeds the total: the pool's
    /// target and the targets of the classes outside it (a member's own
    /// target is its ceiling within the pool, not a share of the device).
    #[test]
    fn the_interactive_split_never_exceeds_the_total() {
        let total = Bytes::mib(300);
        let c = BudgetConfig::interactive(total);
        let sum = c
            .target
            .iter()
            .filter(|(k, _)| !c.pool.holds(*k))
            .fold(c.pool.target, |a, (_, b)| a.plus(b));
        assert!(sum <= total);
        assert!(c.target.iter().all(|(_, b)| b > Bytes::ZERO));
    }

    /// D-A3 (decided 2026-10-20) and D3, spec §15.1, and 3D Tiles in the
    /// ledger (2026-11-02): the scene is one pool, trimmed to 70 % of 82 % of
    /// the device and never over 97 % — terrain between 25 % and 60 % of the
    /// 82 %, imagery between 40 % and 75 %, 3D Tiles from nothing to what the
    /// ground's floors leave (35 %) — and no class but the overlays has a
    /// share of the device of its own: a tileset's room follows the view.
    /// Red with 3D Tiles outside the pool, on 15 % of the device of their
    /// own.
    #[test]
    fn the_scene_is_one_pool_and_3d_tiles_have_no_fixed_share() {
        let total = Bytes::gib(1);
        let c = BudgetConfig::interactive(total);
        let ground = total.scaled(82, 100);
        let p = c.pool;
        assert!(
            p.holds(Class::TerrainMesh) && p.holds(Class::Drape),
            "{RED}"
        );
        assert!(
            p.holds(Class::Tiles3dMesh),
            "{RED}: 3D Tiles keep a fixed share of the device"
        );
        assert!(!p.holds(Class::Overlay));
        assert_eq!(p.target, ground.scaled(70, 100));
        assert_eq!(p.overflow, ground.scaled(15, 100));
        assert_eq!(p.hard_limit, total.scaled(97, 100));
        assert_eq!(c.hard_limit[Class::TerrainMesh], ground.scaled(60, 100));
        assert_eq!(c.hard_limit[Class::Drape], ground.scaled(75, 100));
        assert_eq!(c.hard_limit[Class::Tiles3dMesh], ground.scaled(35, 100));
        assert_eq!(
            (
                p.floor_percent[Class::TerrainMesh],
                p.floor_percent[Class::Drape],
                p.floor_percent[Class::Tiles3dMesh],
            ),
            (25, 40, 0)
        );
        let all = c.hard_limit[Class::Overlay].plus(p.hard_limit);
        assert!(
            all <= total && total.minus(all) < Bytes(4),
            "the pool and the overlays share the whole device"
        );
        assert_eq!(
            Class::ALL.len(),
            5,
            "no class for stand-ins: the scene's four and the optional sea"
        );
    }

    /// Engineering bar: a pool whose floors exceed the whole is refused.
    #[test]
    fn a_pool_whose_floors_exceed_the_whole_is_refused() {
        let mut c = BudgetConfig::interactive(Bytes::mib(256));
        c.pool.floor_percent[Class::Drape] = 90;
        assert_eq!(Budget::new(c).err(), Some(ConfigError::Pool));
    }

    /// The sea's yield backoff: 1 s the first time, doubling to 16 s, in
    /// either mode by default; the wait doubles at most `max_doublings`
    /// times and never passes `max`.
    #[test]
    fn the_sea_yield_doubles_to_its_ceiling() {
        let d = SeaYield::DEFAULT;
        assert_eq!(BudgetConfig::interactive(Bytes::mib(256)).sea_yield, d);
        assert_eq!(BudgetConfig::batch().sea_yield, d);
        let waits: Vec<u64> = (0..7).map(|n| d.wait(n).0 / 1_000_000).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 16, 16]);
        assert_eq!(d.wait(u32::MAX), Micros::from_secs(16));
        let few = SeaYield {
            first: Micros::from_millis(10),
            max: Micros::from_secs(60),
            max_doublings: 2,
        };
        assert_eq!(few.wait(5), Micros::from_millis(40));
        let all = SeaYield {
            first: Micros(u64::MAX / 2),
            max: Micros::NEVER,
            max_doublings: 63,
        };
        assert_eq!(all.wait(63), Micros::NEVER, "saturates");
    }

    /// Engineering bar: an incoherent sea yield backoff is refused.
    #[test]
    fn an_incoherent_sea_yield_is_refused() {
        let bad = [
            SeaYield {
                first: Micros::ZERO,
                ..SeaYield::DEFAULT
            },
            SeaYield {
                first: Micros::from_secs(2),
                max: Micros::from_secs(1),
                ..SeaYield::DEFAULT
            },
            SeaYield {
                max_doublings: 64,
                ..SeaYield::DEFAULT
            },
        ];
        for y in bad {
            let mut c = BudgetConfig::interactive(Bytes::mib(256));
            c.sea_yield = y;
            assert_eq!(Budget::new(c).err(), Some(ConfigError::SeaYield), "{y:?}");
        }
    }
}

mod specification {
    use super::*;
    use tuile_budget::{Measured, SpecKind, Specification, TierSample};

    /// A budget starts on its policy's specification; another is taken at
    /// the next step, an invalid one refused and the one in force kept.
    #[test]
    fn a_specification_is_taken_at_the_next_step_and_an_invalid_one_refused() {
        let mut r = Rig::interactive();
        assert_eq!(r.b.specification().kind, SpecKind::Interactive);
        assert_eq!(Rig::batch().b.specification().kind, SpecKind::Film);
        r.b.specify(Specification::fpv()).unwrap();
        assert_eq!(
            r.b.specification().kind,
            SpecKind::Interactive,
            "{RED}: not before the next step"
        );
        r.step(&drawn(&[t(3, 2, 2)]));
        assert_eq!(r.b.specification().kind, SpecKind::Fpv);
        let mut bad = Specification::interactive();
        bad.params.margin_permille = 1_000_000;
        assert!(r.b.specify(bad).is_err());
        r.step(&drawn(&[t(3, 2, 2)]));
        assert_eq!(
            r.b.specification().kind,
            SpecKind::Fpv,
            "the one in force stays"
        );
    }

    /// Measured samples are smoothed at the step they are given for, once
    /// per interval.
    #[test]
    fn measured_samples_are_smoothed_at_the_next_step() {
        let mut r = Rig::interactive();
        let m = Measured {
            interval: 1,
            network: TierSample {
                latency_us: 80_000,
                bytes_per_ms: 4_000,
                failures_permille: 0,
                samples: 12,
            },
            ..Measured::default()
        };
        r.b.measure(m);
        assert_eq!(r.b.smoothed().network.latency_us.get(), None, "{RED}");
        r.step(&drawn(&[t(3, 2, 2)]));
        assert_eq!(r.b.smoothed().network.latency_us.get(), Some(80_000));
    }
}

mod pool {
    use super::*;

    /// A ground of `pool` meshes' worth, terrain and imagery pooled, the
    /// classes' ceilings at the pool's, floors at 25 % and 40 %.
    fn pooled(pool: u64) -> BudgetConfig {
        let mut c = Rig::interactive_config();
        let whole = Bytes(MESH.0 * pool);
        c.pool.target = whole;
        c.pool.overflow = Bytes::ZERO;
        c.pool.hard_limit = Bytes::mib(512);
        for k in [Class::TerrainMesh, Class::Drape] {
            c.target[k] = whole;
            c.overflow[k] = Bytes::ZERO;
            c.hard_limit[k] = Bytes::mib(512);
        }
        c.decoded_target = Bytes::ZERO;
        c
    }

    /// D-A3: a member grows into what the other leaves — terrain alone may
    /// take the whole pool, up to its ceiling, with no drape to share it.
    #[test]
    fn a_member_grows_into_what_the_other_leaves() {
        let mut r = Rig::new(pooled(8));
        let tiles: Vec<_> = (0..8).map(|x| t(4, x, 0)).collect();
        let d = r.settle(&drawn(&tiles), 30);
        assert_eq!(
            d.stats.target[Class::TerrainMesh],
            Bytes(MESH.0 * 8),
            "{RED}"
        );
        assert!(d.evict.is_empty());
        assert_eq!(d.stats.exact, 8);
    }

    /// D-A3: one sweep over the pool, in the one eviction order: what is
    /// least needed goes, whatever its class, down to the pool's low
    /// watermark — and a member is not swept below its floor.
    #[test]
    fn one_sweep_trims_the_pool_and_spares_a_member_at_its_floor() {
        let mut c = pooled(8);
        c.pool.floor_percent[Class::Drape] = 40;
        let mut r = Rig::new(c);
        let draped: Vec<_> = (0..3).map(|x| t(3, x, 0)).collect();
        r.settle(&drawn_draped(&draped, 3), 30);
        let old: Vec<_> = (0..4).map(|x| t(4, x, 9)).collect();
        r.settle(&drawn(&old), 30);
        let new: Vec<_> = (0..4).map(|x| t(4, x, 12)).collect();
        let d = r.settle(&drawn(&new), 40);
        let used = d.stats.gpu[Class::TerrainMesh].plus(d.stats.gpu[Class::Drape]);
        assert!(used <= Bytes(MESH.0 * 8), "{RED}: the pool over its target");
        assert!(
            d.stats.gpu[Class::Drape] > Bytes::ZERO,
            "the drapes, at their floor, are spared"
        );
    }

    /// D-A3: the members together never cross the pool's hard limit, even
    /// when each alone is under its own.
    #[test]
    fn the_members_together_never_cross_the_pools_hard_limit() {
        let mut c = pooled(64);
        c.pool.hard_limit = Bytes(MESH.0 * 6 + drape().0 * 2);
        c.pool.target = c.pool.hard_limit;
        let mut r = Rig::new(c.clone());
        let tiles: Vec<_> = (0..8).map(|x| t(4, x, 0)).collect();
        for _ in 0..40 {
            let d = r.step(&drawn_draped(&tiles, 4));
            let used = d.stats.gpu[Class::TerrainMesh].plus(d.stats.gpu[Class::Drape]);
            assert!(used <= c.pool.hard_limit, "{RED}: {used:?}");
            r.complete(&d);
        }
    }
}

mod ledger {
    use super::*;
    use tuile_budget::cost::{drape_cost, mesh_cost, within_drift, Cost, TextureFormat};

    /// C2: a drape costs its full mip chain, level by level; its staging
    /// copy aligns every row to 256 bytes.
    #[test]
    fn a_drape_costs_its_mip_chain_and_its_aligned_staging() {
        assert_eq!(
            drape_cost(256, 256, TextureFormat::Rgba8),
            Cost::new(Bytes(349_524), Bytes(360_192))
        );
        assert_eq!(
            drape_cost(256, 256, TextureFormat::Block16),
            Cost::new(Bytes(87_408), Bytes(90_368))
        );
    }

    /// C2: a 100-texel row of RGBA stages as 512 bytes, not 400.
    #[test]
    fn an_unaligned_row_stages_at_the_next_256_bytes() {
        let c = drape_cost(100, 1, TextureFormat::Rgba8);
        // 100, 50, 25, 12, 6, 3, 1 texels wide, one row each.
        assert_eq!(c.gpu, Bytes((100 + 50 + 25 + 12 + 6 + 3 + 1) * 4));
        assert_eq!(c.staging, Bytes(512 + 256 * 6));
    }

    /// C2: buffers align to 4, the per-tile uniform to 256.
    #[test]
    fn buffers_and_the_uniform_are_aligned() {
        let c = mesh_cost(3, 6, 3, false);
        assert_eq!(c.gpu, Bytes(20 + 12 + 8_448));
        assert_eq!(c.staging, c.gpu);
    }

    /// C2: on unified memory the CPU copy kept for stitching is paid for,
    /// but never staged.
    #[test]
    fn a_mesh_costs_its_cpu_copy_on_unified_memory() {
        let without = mesh_cost(1_000, 16, 6_000, false);
        let with = mesh_cost(1_000, 16, 6_000, true);
        assert_eq!(with.gpu.0 - without.gpu.0, 16_000 + 24_000);
        assert_eq!(with.staging, without.staging);
    }

    /// D5, C2: the worst-case drape per profile, at its cap and side.
    #[test]
    fn the_worst_drape_per_profile_is_bounded() {
        for (cap, side, worst) in [
            (3, 2_048, 22_369_620),
            (2, 1_024, 5_592_404),
            (1, 512, 1_398_100),
        ] {
            let mut c = BudgetConfig::interactive(Bytes::mib(512));
            c.imagery_over_terrain_cap = cap;
            c.max_drape_side = side;
            let tiles = 1u32 << c.imagery_cap();
            let cost = drape_cost(256 * tiles, 256 * tiles, TextureFormat::Rgba8);
            assert_eq!(cost.gpu, Bytes(worst), "cap {cap}, side {side}");
        }
    }

    /// C2: an estimate more than 5 % off the actual bytes is detected.
    #[test]
    fn an_estimate_drift_above_five_percent_is_detected() {
        assert!(within_drift(Bytes(1_000), Bytes(1_050)));
        assert!(!within_drift(Bytes(1_000), Bytes(1_051)));
    }

    /// I2, C2: in transit the estimate is charged; once drawable, the actual.
    #[test]
    fn the_ledger_charges_the_estimate_in_transit_and_the_actual_once_drawable() {
        let mut r = Rig::interactive();
        let a = t(0, 0, 0);
        let need = drawn(&[a]);
        let d = r.step(&need);
        assert_eq!(d.start.len(), 1, "{RED}");
        r.load(&d);
        let d = r.step(&need);
        assert_eq!(d.deliver.len(), 1);
        assert_eq!(r.b.ledger().gpu[Class::TerrainMesh], MESH);
        assert_eq!(r.b.ledger().in_transit, MESH);
        let (_, g) = d.deliver[0];
        r.b.on_drawable(mesh(a), g, Bytes(MESH.0 + 1_000));
        r.step(&need);
        assert_eq!(r.b.ledger().gpu[Class::TerrainMesh], Bytes(MESH.0 + 1_000));
        assert_eq!(r.b.ledger().in_transit, Bytes::ZERO);
    }

    /// I2, C28: the ledger equals the sum of the states after every step.
    #[test]
    fn the_ledger_equals_the_sum_of_the_states_after_every_step() {
        let mut r = Rig::interactive();
        let tiles: Vec<_> = (0..4)
            .flat_map(|x| (0..4).map(move |y| t(2, x, y)))
            .collect();
        let need = drawn_draped(&tiles, 4);
        for _ in 0..20 {
            let d = r.step(&need);
            r.b.audit().unwrap();
            r.complete(&d);
        }
        assert!(r.b.tracked() >= 32, "{RED}");
        assert!(r.b.ledger().gpu[Class::Drape] > Bytes::ZERO);
    }

    /// I2: an eviction gives its bytes back.
    #[test]
    fn an_eviction_gives_its_bytes_back() {
        let mut r = Rig::new(small(4));
        let first = children(t(1, 0, 0));
        r.settle(&drawn(&first), 20);
        let second = children(t(1, 1, 1));
        let mut evicted = 0;
        for _ in 0..20 {
            let d = r.step(&drawn(&second));
            evicted += d.evict.len();
            r.complete(&d);
        }
        assert!(evicted > 0, "{RED}");
        let drawable = first
            .iter()
            .chain(&second)
            .filter(|&&id| r.b.residency().drawable(id))
            .count() as u64;
        assert_eq!(
            r.b.ledger().gpu[Class::TerrainMesh],
            Bytes(MESH.0 * drawable)
        );
    }
}

/// A 3D Tiles tileset beside the globe in one budget: its tiles under a
/// source tag of their own, class `Tiles3dMesh`, no imagery.
mod three_d_tiles {
    use super::*;

    /// The tileset's tile `(level, x, y)`, under tag 1.
    fn s(level: u32, x: u64, y: u64) -> tuile_budget::TileId {
        t(level, x, y).with_tag(1)
    }

    /// Its need: a 3D Tiles mesh, no imagery.
    fn mesh_need(id: tuile_budget::TileId) -> tuile_budget::Need {
        let mut n = need(id);
        n.class = Class::Tiles3dMesh;
        n
    }

    /// **The floor is the ground's**: a tileset's coarsest tiles, at the
    /// pinned levels, are neither wanted as the floor nor protected as it,
    /// and are let go once the view has left them like any other tile. Red
    /// with the floor read from the level alone: the tileset's root is
    /// protected as the floor and never evicted.
    #[test]
    fn a_tilesets_coarse_tiles_are_no_floor() {
        let mut c = small(1);
        c.pinned_level = Some(1);
        c.target[Class::Tiles3dMesh] = Bytes::ZERO;
        c.overflow[Class::Tiles3dMesh] = Bytes::ZERO;
        let mut r = Rig::new(c);
        let ground = t(0, 0, 0);
        let root = s(0, 0, 0);
        let mut need = drawn(&[ground]);
        need.drawn.push((root, mesh_need(root)));
        r.settle(&need, 20);
        assert!(
            r.b.residency().drawable(root),
            "the tileset's root is drawn"
        );
        assert_eq!(
            r.b.resource(mesh(ground)).and_then(|v| v.protected),
            Some(Protection::Floor),
            "the ground's root is the floor"
        );
        // The view leaves the tileset: its root is let go.
        let mut evicted = false;
        for _ in 0..20 {
            let d = r.settle(&drawn(&[ground]), 10);
            evicted |= d.evict.contains(&mesh(root));
        }
        assert_ne!(
            r.b.resource(mesh(root)).and_then(|v| v.protected),
            Some(Protection::Floor),
            "{RED}: a tileset's root protected as the floor"
        );
        assert!(evicted, "{RED}: the tileset's root never evicted");
        assert!(r.b.residency().drawable(ground), "the floor stays");
    }

    /// **A source that left the scene is let go of at once**: once its
    /// tiles have left the need, `release_source` drops both copies of what
    /// the budget holds of it — the globe's untouched, a tile of it still
    /// wanted kept — and the budget tracks none of it once the prune has
    /// freed the empty slots, which is when its tag may name another
    /// source's tiles. Red with nothing released (`Released` empty: the
    /// tileset's bytes held until the pool needs their room).
    #[test]
    fn a_source_that_left_is_released_and_then_untracked() {
        let mut r = Rig::interactive();
        let ground = t(1, 0, 0);
        let tiles = [s(1, 0, 0), s(1, 1, 0), s(2, 0, 0)];
        let mut need = drawn(&[ground]);
        need.drawn
            .extend(tiles.iter().map(|&id| (id, mesh_need(id))));
        r.settle(&need, 20);
        assert!(tiles.iter().all(|t| r.b.residency().drawable(*t)));
        assert!(r.b.tracks_source(1));
        let before = r.b.ledger().gpu[Class::Tiles3dMesh];
        assert!(before > Bytes::ZERO);
        // The source goes: its tiles leave the need, but one of them,
        // still wanted, stays.
        let mut left = drawn(&[ground]);
        left.drawn.push((tiles[2], mesh_need(tiles[2])));
        r.step(&left);
        let released = r.b.release_source(1);
        assert_eq!(
            released.gpu,
            vec![mesh(tiles[0]), mesh(tiles[1])],
            "{RED}: the source's GPU copies held"
        );
        assert!(!released.gpu.contains(&mesh(ground)));
        assert!(r.b.residency().drawable(tiles[2]), "a wanted tile kept");
        assert_eq!(
            r.b.ledger().gpu[Class::Tiles3dMesh],
            before.minus(Bytes(MESH.0 * 2)),
            "the ledger gives the bytes back"
        );
        r.b.audit().expect("the ledger is the states'");
        // Gone from the need too: released, then untracked after a prune.
        r.step(&drawn(&[ground]));
        r.b.release_source(1);
        for _ in 0..16 {
            r.step(&drawn(&[ground]));
        }
        assert!(!r.b.tracks_source(1), "{RED}: the source still tracked");
        assert!(r.b.tracks_source(0), "the globe's tracked");
        assert!(r.b.residency().drawable(ground));
    }

    /// **A tileset's tile not drawn yet loses no ground (P1.1)**: with the
    /// floor not in, ground drawable as itself is drawn as itself while a
    /// tileset's tile waits for its load — no ground is lost, so nothing is
    /// capped to the floor. Red with every class lost alike: the tileset's
    /// tile counted lost, and the ground capped to a floor that is not in,
    /// so lost as well.
    #[test]
    fn a_tileset_tile_not_drawn_yet_loses_no_ground() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let floor = t(0, 0, 0);
        let ground = t(2, 1, 1);
        let tile = s(2, 1, 1);
        let mut view = drawn(&[ground]);
        view.drawn.push((tile, mesh_need(tile)));
        view.ancestors.push((floor, need(floor)));
        let need = view;
        // The ground's mesh arrives; the floor's and the tileset's never do.
        let mut d = r.step(&need);
        for _ in 0..10 {
            r.load_where(|x| x == mesh(ground));
            r.upload(&d);
            d = r.step(&need);
        }
        assert!(r.b.residency().drawable(ground));
        assert!(!r.b.residency().drawable(floor), "the floor is not in");
        assert_eq!(
            d.stats.lost, 0,
            "{RED}: a tileset's tile not drawn counted lost ground"
        );
        assert!(
            d.draw
                .items
                .iter()
                .any(|i| i.mesh == mesh(ground) && i.role == Role::Exact),
            "{RED}: the ground was capped while no ground was lost"
        );
    }

    /// **While ground is lost, the ground alone is capped (P1.1)**: the
    /// ground's draw holds to the floor until the floor is in, and a
    /// tileset's tile that is drawable is drawn as itself meanwhile. Red with
    /// every tile capped: the tileset's tile, finer than the floor, not
    /// drawn.
    #[test]
    fn while_ground_is_lost_the_ground_alone_is_capped() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let floor = t(0, 0, 0);
        let lost = t(2, 2, 2);
        let tile = s(2, 1, 1);
        let mut view = drawn(&[lost]);
        view.drawn.push((tile, mesh_need(tile)));
        view.ancestors.push((floor, need(floor)));
        let need = view;
        let mut d = r.step(&need);
        for _ in 0..10 {
            r.load_where(|x| x == mesh(tile));
            r.upload(&d);
            d = r.step(&need);
        }
        assert!(r.b.residency().drawable(tile));
        assert!(d.stats.lost > 0, "the fixture: ground is lost");
        assert!(
            d.draw
                .items
                .iter()
                .any(|i| i.mesh == mesh(tile) && i.role == Role::Exact),
            "{RED}: the tileset's tile was capped to the ground's floor"
        );
    }
}

mod requests {
    use super::*;

    /// C7, C11: the pinned floor goes first.
    #[test]
    fn the_floor_is_requested_before_anything_else() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(1);
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let deep = t(3, 5, 5);
        let mut need = drawn(&[deep]);
        need.ancestors = vec![
            (t(0, 0, 0), need_of(t(0, 0, 0))),
            (t(1, 1, 1), need_of(t(1, 1, 1))),
        ];
        let mut order = Vec::new();
        for _ in 0..10 {
            let d = r.step(&need);
            order.extend(d.start.iter().map(|s| s.resource));
            r.complete(&d);
        }
        assert_eq!(
            order.get(..2),
            Some(&[mesh(t(0, 0, 0)), mesh(t(1, 1, 1))][..]),
            "{RED}"
        );
        assert_eq!(
            r.b.resource(mesh(t(0, 0, 0))).and_then(|v| v.protected),
            Some(Protection::Floor)
        );
    }

    fn need_of(id: tuile_budget::TileId) -> tuile_budget::Need {
        need(id)
    }

    /// C11, C12: a hole outranks a blocker, which outranks a pose's candidate, which
    /// outranks a preloaded ancestor.
    #[test]
    fn a_hole_outranks_a_blocker_which_outranks_a_candidate_then_ancestors() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (h, b, g, a) = (t(3, 0, 0), t(3, 1, 0), t(3, 2, 0), t(3, 3, 0));
        let need = NeedSet {
            drawn: vec![(h, need(h))],
            blockers: vec![(b, need(b))],
            candidates: vec![(g, posed(need(g)))],
            ancestors: vec![(a, need(a))],
            reach: vec![],
        };
        let mut order = Vec::new();
        for _ in 0..8 {
            let d = r.step(&need);
            order.extend(d.start.iter().map(|s| s.resource));
            r.complete(&d);
        }
        assert_eq!(order, vec![mesh(h), mesh(b), mesh(g), mesh(a)], "{RED}");
    }

    /// C12: on a zoom-out, the coarser tile whose absence forces over-detail
    /// is urgent.
    #[test]
    fn a_zoom_out_ancestor_is_urgent() {
        let mut r = Rig::interactive();
        let p = t(2, 1, 1);
        r.settle(&drawn(&children(p)), 20);
        r.step(&drawn(&[p]));
        let v = r.b.resource(mesh(p)).expect(RED);
        assert_eq!(v.urgency, Some(Urgency::Hole));
    }

    /// C14: one request per resource, whatever lists it appears in.
    #[test]
    fn requests_are_deduplicated_by_resource() {
        let mut r = Rig::interactive();
        let a = t(3, 3, 3);
        let need = NeedSet {
            drawn: vec![(a, need(a)), (a, need(a).with_sse_excess(4.0))],
            blockers: vec![(a, need(a))],
            ancestors: vec![(a, need(a))],
            candidates: vec![],
            reach: vec![],
        };
        let d = r.step(&need);
        assert_eq!(d.start.len(), 1, "{RED}");
        assert_eq!(
            r.b.resource(mesh(a)).and_then(|v| v.urgency),
            Some(Urgency::Hole)
        );
    }

    /// C14, S2: a resource loading is not started again.
    #[test]
    fn a_resource_never_has_two_loads_in_flight() {
        let mut c = Rig::interactive_config();
        c.load_timeout = Micros::from_secs(60);
        let mut r = Rig::new(c);
        let a = t(3, 3, 3);
        let need = drawn(&[a]);
        let ds = r.idle_for(&need, Micros::from_secs(5));
        let starts: usize = ds.iter().map(|d| d.start.len()).sum();
        assert_eq!(starts, 1, "{RED}");
        assert!(ds.iter().all(|d| d.stats.duplicates_in_flight == 0));
    }

    /// C16: network loads never exceed the class quota.
    #[test]
    fn network_loads_never_exceed_the_class_quota() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 3;
        let mut r = Rig::new(c);
        let tiles: Vec<_> = (0..8)
            .flat_map(|x| (0..8).map(move |y| t(3, x, y)))
            .collect();
        let ds = r.idle_for(&drawn(&tiles), Micros::from_secs(1));
        assert_eq!(ds[0].start.len(), 3, "{RED}");
        assert!(ds
            .iter()
            .all(|d| d.stats.in_flight[Class::TerrainMesh] <= 3));
    }

    /// C16: a specification's network loads in flight
    /// (`in_flight_<class>=`) are the class's quota, above the profile's or
    /// below it: that many start, and never more fly; the thermal state
    /// divides them as it divides the profile's. Red with the profile's
    /// quota read instead.
    #[test]
    fn the_specified_loads_in_flight_are_the_class_quota() {
        use tuile_budget::spec::Specification;
        let tiles: Vec<_> = (0..8)
            .flat_map(|x| (0..8).map(move |y| t(3, x, y)))
            .collect();
        let asking = |n: u32| {
            Specification::from_query(&format!("in_flight_terrain_mesh={n}"))
                .expect("a valid specification")
        };
        for (asked, profile) in [(5u32, 3u32), (2, 3)] {
            let mut c = Rig::interactive_config();
            c.max_in_flight[Class::TerrainMesh] = profile;
            let mut r = Rig::new(c);
            r.b.specify(asking(asked)).expect("a valid specification");
            let ds = r.idle_for(&drawn(&tiles), Micros::from_secs(1));
            assert_eq!(ds[0].start.len(), asked as usize, "{RED}");
            assert!(ds
                .iter()
                .all(|d| d.stats.in_flight[Class::TerrainMesh] <= asked));
            assert_eq!(r.b.max_in_flight()[Class::TerrainMesh], asked);
            assert_eq!(r.b.config().max_in_flight[Class::TerrainMesh], profile);
        }
        let mut r = Rig::new(Rig::interactive_config());
        r.b.specify(asking(6)).expect("a valid specification");
        r.b.set_thermal(Thermal::Serious);
        let d = r.step(&drawn(&tiles));
        assert_eq!(d.stats.in_flight[Class::TerrainMesh], 3, "{RED}");
    }

    /// The decoded room bounds the present need's network starts under
    /// the quota: with room for all of them, the whole quota of 128 flies;
    /// with little, fewer start, and never fewer than one — the ground
    /// slows, it never stops; and the thermal state still divides the
    /// quota over it. Red without the gate
    /// (`present_has_decoded_room`): the tier with no room starts the whole
    /// quota.
    #[test]
    fn the_decoded_room_bounds_the_loads_in_flight() {
        let tiles: Vec<_> = (0..16)
            .flat_map(|x| (0..16).map(move |y| t(4, x, y)))
            .collect();
        let starts = |decoded: Bytes, thermal: Thermal| {
            let mut c = Rig::interactive_config();
            c.max_in_flight[Class::TerrainMesh] = 128;
            c.decoded_target = decoded;
            let mut r = Rig::new(c);
            r.b.set_thermal(thermal);
            let d = r.step(&drawn(&tiles));
            d.stats.in_flight[Class::TerrainMesh]
        };
        assert_eq!(starts(Bytes::gib(64), Thermal::Nominal), 128);
        assert_eq!(starts(Bytes::ZERO, Thermal::Nominal), 1, "{RED}");
        let some = starts(Bytes::mib(2), Thermal::Nominal);
        assert!((1..128).contains(&some), "{some}");
        assert_eq!(starts(Bytes::gib(64), Thermal::Serious), 64);
    }

    /// C16: a 3D Tiles fly-over cannot starve the ground.
    #[test]
    fn three_d_tiles_cannot_starve_the_ground() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 2;
        c.max_in_flight[Class::Tiles3dMesh] = 2;
        let mut r = Rig::new(c);
        let mut need = NeedSet::new();
        for x in 0..10 {
            let id = t(4, x, 0);
            let mut n = need_of(id).with_sse_excess(10.0);
            n.class = Class::Tiles3dMesh;
            need.drawn.push((id, n));
            let g = t(4, x, 1);
            need.drawn.push((g, need_of(g).with_sse_excess(0.0)));
        }
        let d = r.step(&need);
        let terrain = d
            .start
            .iter()
            .filter(|s| s.class == Class::TerrainMesh)
            .count();
        let tiles = d
            .start
            .iter()
            .filter(|s| s.class == Class::Tiles3dMesh)
            .count();
        assert_eq!((terrain, tiles), (2, 2), "{RED}");
    }

    /// I7, C15: the wish list actually scheduled is bounded.
    #[test]
    fn the_wish_list_is_bounded_by_the_request_heap() {
        let mut c = Rig::interactive_config();
        c.request_heap = 64;
        let mut r = Rig::new(c);
        let tiles: Vec<_> = (0..64)
            .flat_map(|x| (0..64).map(move |y| t(6, x, y)))
            .collect();
        let d = r.step(&drawn(&tiles));
        assert!(d.stats.heap_len > 0, "{RED}");
        assert!(d.stats.heap_len <= 64);
    }

    /// I5, C13: a queued request that left the need set is dropped in the
    /// same step: it never starts.
    #[test]
    fn a_queued_request_that_left_the_need_set_never_starts() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (a, b, z) = (t(3, 0, 0), t(3, 1, 0), t(3, 7, 7));
        let mut first = drawn(&[a, b]);
        first.drawn[0].1.sse_excess = 5.0;
        let d = r.step(&first);
        assert_eq!(d.start.first().map(|s| s.resource), Some(mesh(a)), "{RED}");
        let mut later = Vec::new();
        for _ in 0..60 {
            let d = r.step(&drawn(&[z]));
            r.complete(&d);
            later.push(d);
        }
        assert!(!started(&later, mesh(b)));
        assert!(started(&later, mesh(z)));
    }

    /// C15: an urgent request takes a slot from in-flight preload rather
    /// than wait for it. With one slot, preload holds it (its share of the
    /// slots is at least one); preload never holds more than its share
    /// (`docs/explorations/budget-progressive-coarse-preload.md` §2).
    #[test]
    fn an_urgent_request_preempts_in_flight_preload_rather_than_wait() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (g1, g2, h) = (t(3, 0, 0), t(3, 1, 0), t(3, 5, 5));
        let ahead = NeedSet {
            candidates: vec![(g1, posed(need(g1))), (g2, posed(need(g2)))],
            ..NeedSet::new()
        };
        let d = r.step(&ahead);
        assert_eq!(d.start.len(), 1, "{RED}");
        let mut urgent = ahead.clone();
        urgent.drawn.push((h, need(h)));
        let d = r.step(&urgent);
        assert!(d.start.iter().any(|s| s.resource == mesh(h)));
        assert_eq!(d.cancel.len(), 1);
        assert!(d.stats.in_flight[Class::TerrainMesh] <= 1);
    }

    /// C27 (liveness): nothing waits while a slot is free.
    #[test]
    fn nothing_waits_while_a_slot_is_free() {
        let mut r = Rig::interactive();
        let tiles = children(t(1, 0, 0));
        let mut need = drawn(&tiles);
        need.candidates
            .push((t(2, 3, 3), posed(need_of(t(2, 3, 3)))));
        let d = r.step(&need);
        assert_eq!(d.start.len(), 5, "{RED}");
    }

    /// I14: the drape a drawn tile needs is requested at its own imagery
    /// need, not at its terrain level.
    #[test]
    fn a_drawn_tiles_drape_is_requested_at_its_imagery_need() {
        let mut r = Rig::interactive();
        let a = t(2, 1, 1);
        let d = r.step(&drawn_draped(&[a], 5));
        assert!(
            d.start.iter().any(|s| s.resource == dr(a, 5)),
            "{RED}: {:?}",
            d.start
        );
        assert_eq!(
            r.b.resource(dr(a, 5)).and_then(|v| v.urgency),
            Some(Urgency::Hole),
            "a missing tile's drape is as urgent as its mesh"
        );
    }

    /// C21: the cap holds in the requests: no drape more than three levels
    /// above its terrain.
    #[test]
    fn a_drape_is_never_requested_beyond_the_cap_over_terrain() {
        let mut r = Rig::interactive();
        let a = t(2, 1, 1);
        let d = r.step(&drawn_draped(&[a], 9));
        assert!(d.start.iter().any(|s| s.resource == dr(a, 5)), "{RED}");
        assert!(!d
            .start
            .iter()
            .any(|s| matches!(s.resource, ResourceId::Drape { level, .. } if level > 5)));
    }

    /// C11, §4: a drawn, drawable tile wearing a coarser drape asks for its
    /// own at the Drape tier — outside the screen's centre region. Within
    /// it, a drape worn two levels or more under its need is asked as
    /// urgently as a missing mesh (`Params::centre_region_permille`).
    #[test]
    fn a_drawable_tile_wearing_a_coarser_drape_asks_at_the_drape_tier() {
        let a = t(2, 1, 1);
        let at = |centrality: f32, level: u32| NeedSet {
            drawn: vec![(a, draped(a, level).with_centrality(centrality))],
            ..NeedSet::default()
        };
        let asked = |centrality: f32| {
            let mut r = Rig::interactive();
            r.settle(&at(centrality, 3), 20);
            r.step(&at(centrality, 5));
            r.b.resource(dr(a, 5)).and_then(|v| v.urgency)
        };
        assert_eq!(asked(0.0), Some(Urgency::Drape), "{RED}");
        assert_eq!(asked(1.0), Some(Urgency::Hole), "{RED}: at the centre");
    }
    /// D-A4, I16 by layer: two layers of one tile are two requests, one
    /// per layer, and one draw item wearing both.
    #[test]
    fn two_layers_of_one_tile_are_two_requests_and_one_draw_item() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let need = drawn_layered(&[a], 4, &[0, 1]);
        let d = r.step(&need);
        let mut drapes: Vec<_> = d
            .start
            .iter()
            .filter(|s| s.class == Class::Drape)
            .map(|s| s.resource)
            .collect();
        drapes.sort();
        assert_eq!(drapes, vec![dl(a, 0, 4), dl(a, 1, 4)], "{RED}");
        r.complete(&d);
        let d = r.settle(&need, 20);
        assert_eq!(d.draw.items.len(), 1);
        let worn: Vec<_> = d.draw.items[0].drapes.iter().map(|x| x.resource).collect();
        assert_eq!(worn, vec![dl(a, 0, 4), dl(a, 1, 4)], "in stacking order");
    }
    /// P2.3 (a): a drape change never reloads its mesh.
    #[test]
    fn a_drape_change_never_reloads_its_mesh() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 3), 20);
        let mut drapes = 0;
        for level in [5, 2, 6] {
            for _ in 0..10 {
                let d = r.step(&drawn_draped(&[a], level));
                assert!(
                    d.start.iter().all(|s| s.resource != mesh(a)),
                    "{RED}: the mesh reloaded for a drape"
                );
                drapes += d.start.len();
                r.complete(&d);
            }
        }
        assert!(drapes > 0, "the drapes were asked for");
    }

    /// P4.1 (c): a candidate entering the view is asked for as a hole, and
    /// takes a slot from the candidates' in-flight work.
    #[test]
    fn a_candidate_entering_the_view_is_requested_as_a_hole() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (g1, g2) = (t(3, 1, 1), t(3, 6, 6));
        let ahead = NeedSet {
            candidates: vec![(g1, posed(need(g1))), (g2, posed(need(g2)))],
            ..NeedSet::new()
        };
        let d = r.step(&ahead);
        assert_eq!(
            d.start.iter().map(|s| s.resource).collect::<Vec<_>>(),
            vec![mesh(g1)],
            "{RED}"
        );
        let entered = NeedSet {
            drawn: vec![(g2, need(g2))],
            candidates: vec![(g1, posed(need(g1)))],
            ..NeedSet::new()
        };
        let d = r.step(&entered);
        assert!(d.start.iter().any(|s| s.resource == mesh(g2)));
        assert!(
            d.cancel.iter().any(|(x, _)| *x == mesh(g1)),
            "the candidates gave their slot"
        );
        assert_eq!(
            r.b.resource(mesh(g2)).and_then(|v| v.urgency),
            Some(Urgency::Hole)
        );
    }
}

mod cancellation {
    use super::*;

    /// I5, S2 (M2.1): a still camera cancels nothing, however long the loads.
    #[test]
    fn a_still_camera_cancels_nothing() {
        let mut c = Rig::interactive_config();
        c.load_timeout = Micros::from_secs(60);
        let mut r = Rig::new(c);
        let tiles = children(t(1, 1, 0));
        let need = drawn_draped(&tiles, 3);
        let ds = r.idle_for(&need, Micros::from_secs(10));
        assert!(started(&ds, mesh(tiles[0])), "{RED}");
        assert!(ds.iter().all(|d| d.cancel.is_empty()));
    }

    /// I5: a load out of every need goes on while nothing waits for its
    /// slot: no timer cancels it.
    #[test]
    fn a_load_out_of_the_need_goes_on_while_nothing_waits_for_its_slot() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        assert!(started(&[d], mesh(a)), "{RED}");
        // Under the load timeout (4 s): only an exchange could cancel it.
        let ds = r.idle_for(&NeedSet::new(), Micros::from_secs(3));
        assert!(ds.iter().all(|d| d.cancel.is_empty()));
    }

    /// I5, C13: a load whose tile leaves the need and comes back before
    /// anything waits for its slot is never cancelled, its class's only
    /// slot taken: nothing is lost to a turn of the camera.
    #[test]
    fn a_load_whose_tile_returns_before_anything_waits_is_never_cancelled() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.start.len(), 1, "{RED}");
        let mut ds = r.idle_for(&NeedSet::new(), Micros::from_millis(1_500));
        ds.extend(r.idle_for(&drawn(&[a]), Micros::from_millis(1_500)));
        assert!(ds.iter().all(|d| d.cancel.is_empty()));
        assert!(!started(&ds, mesh(a)));
    }

    /// I5: its class's slots all taken, a load out of every need that will
    /// land before a load of the present need started now would keeps its
    /// slot: cancelling it would throw away what it has carried, and its
    /// tile, back in view, would be fetched whole again. It gives its slot
    /// in exchange the first step it outlasts the waiting load — once it
    /// has run the time a load of its class is expected to take, the
    /// restore cost from the network in force scaled to the class's size
    /// (here the reference size: nothing has landed) — and the waiting load
    /// starts in that step. Red with the exchange taking the slot at once:
    /// a's load cancelled the step after it started, one frame in.
    #[test]
    fn a_load_out_of_the_need_keeps_its_slot_until_it_would_land_after_a_needed_one() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 0, 0), t(3, 4, 4));
        let start = r.now;
        let ga = r
            .step(&drawn(&[a]))
            .start
            .first()
            .map(|s| s.gen)
            .expect(RED);
        let expected = r.b.restore_costs().remote;
        let timeout = r.b.config().load_timeout;
        let mut exchanged = None;
        while r.now < start.plus(timeout) {
            let at = r.now;
            let d = r.step(&drawn(&[b]));
            let b_started = d.start.iter().any(|s| s.resource == mesh(b));
            if d.cancel.is_empty() {
                assert!(!b_started, "b started with a's slot taken, at {at:?}");
                continue;
            }
            assert_eq!(d.cancel, vec![(mesh(a), ga)]);
            assert_eq!(d.stats.cancels[CancelReason::Exchanged as usize], 1);
            assert!(b_started, "b did not take the slot a gave");
            assert!(d.stats.in_flight[Class::TerrainMesh] <= 1);
            exchanged = Some(at);
            break;
        }
        let at = exchanged.expect("a's load never gave its slot to b's");
        assert!(
            at >= start.plus(expected),
            "{RED}: a's load, expected to land before b's, was exchanged at {at:?}"
        );
        assert!(
            at < start.plus(expected).plus(r.dt),
            "a's load outlasted b's from {:?} and kept its slot until {at:?}",
            start.plus(expected)
        );
    }

    /// I5: a delivery out of every need is withdrawn only when a delivery
    /// of the present need waits for its credit, and then at once; never
    /// while nothing waits.
    #[test]
    fn a_delivery_out_of_the_need_gives_its_credit_only_to_a_needed_one() {
        let mut c = Rig::interactive_config();
        // One delivery at a time.
        c.delivery_credit = Bytes(1);
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 0, 0), t(3, 4, 4));
        let d = r.step(&drawn(&[a]));
        r.load(&d);
        let d = r.step(&drawn(&[a]));
        let (_, ga) = *d.deliver.iter().find(|(x, _)| *x == mesh(a)).expect(RED);
        // Out of the need, nothing waiting: it stays in transit.
        let ds = r.idle_for(&NeedSet::new(), Micros::from_secs(2));
        assert!(ds.iter().all(|d| d.cancel.is_empty()), "withdrawn by time");
        // A needed delivery waits for the credit: a's is withdrawn for it.
        let d = r.step(&drawn(&[b]));
        r.load(&d);
        let d = r.step(&drawn(&[b]));
        assert!(d.cancel.contains(&(mesh(a), ga)), "{RED}: not exchanged");
        assert!(d.deliver.iter().any(|(x, _)| *x == mesh(b)));
        assert_eq!(d.stats.cancels[CancelReason::Exchanged as usize], 1);
    }

    /// I13: Batch never cancels.
    #[test]
    fn batch_never_cancels() {
        let mut r = Rig::batch();
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.start.len(), 1, "{RED}");
        let ds = r.idle_for(&NeedSet::new(), Micros::from_secs(10));
        assert!(ds.iter().all(|d| d.cancel.is_empty()));
    }

    /// C13, M2.7: a load that never answers is timed out and retried, so a
    /// stalled host holds no slot for ever.
    #[test]
    fn a_load_that_never_answers_is_timed_out_and_retried() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let need = drawn(&[a]);
        let first = r.step(&need).start.first().map(|s| s.gen).expect(RED);
        let ds = r.idle_for(&need, Micros::from_secs(15));
        assert!(ds.iter().any(|d| d.cancel.contains(&(mesh(a), first))));
        let retry = ds
            .iter()
            .flat_map(|d| &d.start)
            .find(|s| s.resource == mesh(a))
            .expect("retried");
        assert_ne!(retry.gen, first);
    }
}

mod generations {
    use super::*;

    /// I5, C25: a stale generation is never delivered.
    #[test]
    fn a_stale_generation_is_never_delivered() {
        // One slot: a's load gives it to b's, then b's back to a's again,
        // each once it would land after the one waiting (well within a
        // second, under the load timeout).
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 2, 2), t(3, 5, 5));
        let g1 = r
            .step(&drawn(&[a]))
            .start
            .first()
            .map(|s| s.gen)
            .expect(RED);
        let ds = r.idle_for(&drawn(&[b]), Micros::from_secs(1));
        assert!(started(&ds, mesh(b)), "b took a's slot");
        let g2 = r
            .idle_for(&drawn(&[a]), Micros::from_secs(1))
            .iter()
            .flat_map(|d| &d.start)
            .find(|s| s.resource == mesh(a))
            .map(|s| s.gen)
            .expect("restarted");
        assert_ne!(g1, g2);
        r.b.on_loaded(mesh(a), g1, est(mesh(a)));
        let d = r.step(&drawn(&[a]));
        assert!(d.deliver.is_empty());
        assert_eq!(d.stats.stale, 1);
        r.b.on_loaded(mesh(a), g2, est(mesh(a)));
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.deliver, vec![(mesh(a), g2)]);
    }

    /// I5, D5: a late result after eviction does not resurrect the tile.
    #[test]
    fn a_late_result_after_eviction_does_not_resurrect_the_tile() {
        let mut r = Rig::new(small(1));
        let (a, b) = (t(3, 0, 0), t(3, 5, 5));
        let g = r
            .step(&drawn(&[a]))
            .start
            .first()
            .map(|s| s.gen)
            .expect(RED);
        r.b.on_loaded(mesh(a), g, est(mesh(a)));
        r.settle(&drawn(&[a]), 10);
        r.settle(&drawn(&[b]), 10);
        assert!(!r.b.residency().drawable(a), "a was evicted");
        r.b.on_loaded(mesh(a), g, est(mesh(a)));
        let d = r.step(&drawn(&[b]));
        assert!(d.deliver.iter().all(|(x, _)| *x != mesh(a)));
        assert!(!matches!(
            r.b.resource(mesh(a)).map(|v| v.state),
            Some(ResourceState::Loaded | ResourceState::Drawable | ResourceState::InTransit)
        ));
    }

    /// C25, §4.5.5: arrivals between two steps apply in a canonical order,
    /// whatever order they came in.
    #[test]
    fn arrivals_apply_in_a_canonical_order() {
        let tiles: Vec<_> = (0..4).map(|x| t(2, x, 0)).collect();
        let need = drawn_draped(&tiles, 4);
        let run = |reverse: bool| {
            let mut r = Rig::interactive();
            let mut digests = Vec::new();
            for _ in 0..30 {
                let d = r.step(&need);
                digests.push(d.digest());
                let mut starts = d.start.clone();
                if reverse {
                    starts.reverse();
                }
                for s in starts {
                    r.b.on_loaded(s.resource, s.gen, est(s.resource));
                }
                let mut ups = d.upload_plan.items.clone();
                if reverse {
                    ups.reverse();
                }
                for u in ups {
                    let g = r.delivered[&u];
                    r.b.on_drawable(u, g, est(u).gpu);
                }
            }
            digests
        };
        let (a, b) = (run(false), run(true));
        assert!(a.iter().any(|d| *d != a[0]), "{RED}: nothing happened");
        assert_eq!(a, b);
    }

    /// C25, §4.5.5: two contradictory arrivals for one load (a result and a
    /// failure) resolve the same whatever order they came in: the result.
    #[test]
    fn contradictory_arrivals_resolve_the_same_whatever_their_order() {
        let run = |failure_first: bool| {
            let mut r = Rig::interactive();
            let a = t(3, 2, 2);
            let s = *r.step(&drawn(&[a])).start.first().expect(RED);
            if failure_first {
                r.b.on_failed(mesh(a), s.gen, Failure::Transient);
                r.b.on_loaded(mesh(a), s.gen, est(mesh(a)));
            } else {
                r.b.on_loaded(mesh(a), s.gen, est(mesh(a)));
                r.b.on_failed(mesh(a), s.gen, Failure::Transient);
            }
            let d = r.step(&drawn(&[a]));
            (d.digest(), r.b.resource(mesh(a)).map(|v| v.state))
        };
        let (a, b) = (run(true), run(false));
        assert_eq!(a, b);
        assert_eq!(a.1, Some(ResourceState::InTransit));
    }

    /// §3: an arrival changes nothing until the next step.
    #[test]
    fn an_arrival_changes_nothing_until_the_next_step() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        r.load(&d);
        let d = r.step(&drawn(&[a]));
        let (_, g) = *d.deliver.first().expect(RED);
        r.b.on_drawable(mesh(a), g, MESH);
        assert!(!r.b.residency().drawable(a));
        r.step(&drawn(&[a]));
        assert!(r.b.residency().drawable(a));
    }
}

mod tiers {
    use super::*;

    /// I14: a tile already on the GPU is never requested again.
    #[test]
    fn a_tile_already_on_the_gpu_is_never_requested_again() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn(&[a]), 10);
        assert_eq!(
            r.b.resource(mesh(a)).map(|v| v.tier),
            Some(Tier::Gpu),
            "{RED}"
        );
        let ds = r.idle_for(&drawn(&[a]), Micros::from_secs(60));
        assert!(!started(&ds, mesh(a)));
        assert!(ds.iter().all(|d| d.deliver.is_empty()));
    }

    /// A draped need whose texel footprint ratio is `ratio`: its ideal
    /// level is `ceil(log2 ratio)`.
    fn at_ratio(id: tuile_budget::TileId, ratio: f64) -> tuile_budget::Need {
        let fp = tuile_budget::TexelFootprint::new(1.0e6 / ratio, 1.0, 1.0e6, 1.0, 1.0)
            .expect("a valid footprint");
        need(id).with_imagery(tuile_budget::ImageryNeed::base(fp, 22))
    }

    /// `tiles` drawn, each at the footprint ratio `ratio`.
    fn drawn_at(tiles: &[tuile_budget::TileId], ratio: f64) -> NeedSet {
        NeedSet {
            drawn: tiles.iter().map(|&a| (a, at_ratio(a, ratio))).collect(),
            ..NeedSet::default()
        }
    }

    /// The base layer's level tile `a` asks for, as the budget keeps it.
    fn level_of(r: &Rig, a: tuile_budget::TileId) -> Option<u32> {
        r.b.snapshot()
            .imagery_prev
            .iter()
            .find(|e| e.0 == (a, LayerId(0)))
            .map(|e| e.1)
    }

    /// The base drape tile `a` wears in `d`.
    fn worn(d: &Decisions, a: tuile_budget::TileId) -> Option<ResourceId> {
        d.draw.get(mesh(a)).and_then(base_drape).map(|w| w.resource)
    }

    /// I15: a level held locally stands in for the need's own under a
    /// relaxation only. At scale one a tile's level is its need's own,
    /// fetched, though the level under it is in the store.
    #[test]
    fn at_scale_one_the_needs_own_level_is_fetched_not_a_stored_neighbour() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.store.0.insert(dr(a, 4));
        let d = r.settle(&drawn_draped(&[a], 5), 20);
        assert_eq!(d.sse_scale_milli, 1_000, "at scale one");
        assert_eq!(level_of(&r, a), Some(5), "{RED}: the need's own level");
        assert_eq!(worn(&d, a), Some(dr(a, 5)), "{RED}: fetched and worn");
    }

    /// I15: under a relaxation the stand-in holds: a drape held a level
    /// under the need is worn and nothing is sent to the network for the
    /// need's own.
    #[test]
    fn under_a_relaxation_a_coarser_drape_held_stands_in_for_the_need() {
        let mut r = Rig::new(small(1));
        let tiles: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
        r.settle(&drawn_draped(&tiles, 4), 60);
        let up = r.idle_for(&drawn_draped(&tiles, 4), Micros::from_secs(2));
        let scale = up.last().map(|d| d.sse_scale_milli).unwrap_or(0);
        assert!(scale > 1_000, "{RED}: relaxed, {scale}");
        let ds = r.idle_for(&drawn_draped(&tiles, 5), Micros::from_secs(1));
        for a in &tiles {
            assert!(
                !started(&ds, dr(*a, 5)),
                "{RED}: the need's own level is not fetched under a relaxation"
            );
            assert_eq!(
                ds.last().and_then(|d| worn(d, *a)),
                Some(dr(*a, 4)),
                "{RED}: the held one is worn"
            );
        }
    }

    /// The hysteresis remembers the level the footprint gave, never the
    /// stand-in worn in its place: back at scale one after a relaxation,
    /// a tile re-levels to its need. (Remembered, a stand-in a level under
    /// stays the tile's level through half of the need's level range.)
    #[test]
    fn a_stand_in_is_never_the_level_the_hysteresis_remembers() {
        let mut r = Rig::new(small(3));
        let tiles = [t(3, 0, 0), t(3, 1, 0)];
        r.settle(&drawn_draped(&tiles, 4), 30);
        // From level 6 to a ratio in the lower half of level 5's range:
        // the level is 5, held nowhere; level 4 is on the GPU.
        r.idle_for(&drawn_at(&tiles, 0.9 * 64.0), Micros::from_millis(100));
        let mid = drawn_at(&tiles, 0.6 * 32.0);
        r.idle_for(&mid, Micros::from_millis(100));
        // A short relaxation, under 1.7 where the relaxed level is still
        // 5: level 4 stands in.
        r.b.set_pressure(Pressure::Warning);
        let up = r.idle_for(&mid, Micros::from_millis(300));
        let peak = up.iter().map(|d| d.sse_scale_milli).max().unwrap_or(0);
        assert!(peak > 1_000 && peak < 1_700, "a short relaxation: {peak}");
        for a in &tiles {
            assert_eq!(level_of(&r, *a), Some(4), "level 4 stands in");
        }
        r.b.set_pressure(Pressure::Normal);
        let down = r.idle_for(&mid, Micros::from_secs(10));
        assert_eq!(
            down.last().map(|d| d.sse_scale_milli),
            Some(1_000),
            "back at scale one"
        );
        for a in &tiles {
            assert_eq!(level_of(&r, *a), Some(5), "{RED}: the need's level");
        }
    }

    fn evicted_but_decoded() -> (Rig, tuile_budget::TileId) {
        let mut c = small(1);
        c.decoded_target = Bytes::mib(64);
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 0, 0), t(3, 5, 5));
        r.settle(&drawn(&[a]), 10);
        r.settle(&drawn(&[b]), 10);
        (r, a)
    }

    /// I14, C10: evicting from the GPU keeps the decoded copy: a re-view
    /// costs an upload, not a fetch.
    #[test]
    fn a_decoded_tile_is_uploaded_again_not_refetched() {
        let (mut r, a) = evicted_but_decoded();
        assert_eq!(
            r.b.resource(mesh(a)).map(|v| v.tier),
            Some(Tier::Decoded),
            "{RED}"
        );
        let d = r.step(&drawn(&[a]));
        assert!(d.start.iter().all(|s| s.resource != mesh(a)));
        assert!(d.deliver.iter().any(|(x, _)| *x == mesh(a)));
        assert_eq!(d.stats.network_bytes_avoided, MESH);
    }

    /// C10: the decoded tier has its own budget.
    #[test]
    fn the_decoded_tier_stays_within_its_own_budget() {
        let mut c = small(1);
        c.decoded_target = Bytes(MESH.0 * 2);
        let mut r = Rig::new(c);
        for x in 0..6 {
            r.settle(&drawn(&[t(3, x, 0)]), 10);
            assert!(r.b.ledger().decoded <= Bytes(MESH.0 * 2));
        }
        let decoded = (0..6)
            .filter(|&x| {
                r.b.resource(mesh(t(3, x, 0)))
                    .is_some_and(|v| v.decoded > Bytes::ZERO)
            })
            .count();
        assert!(decoded <= 2, "{decoded} decoded copies");
        let first = r.b.resource(mesh(t(3, 0, 0))).map(|v| v.tier);
        assert!(
            matches!(first, None | Some(Tier::Remote)),
            "{RED}: {first:?}"
        );
    }

    /// C10, C4: the decoded tier's target follows `retarget` like the GPU
    /// limits do. A device whose available memory halves keeps half the
    /// decoded copies, not the configured quarter of a GPU it no longer
    /// has: the copies demoted by evictions are tracked state, and a
    /// budget retargeted to a fraction of its device would otherwise hold
    /// the whole configured tier of them.
    #[test]
    fn the_decoded_tier_is_retargeted_with_the_gpu_limits() {
        let mut c = small(1);
        c.decoded_target = Bytes(MESH.0 * 8);
        let mut r = Rig::new(c);
        for x in 0..6 {
            r.settle(&drawn(&[t(3, x, 0)]), 10);
        }
        let full = r.b.ledger().decoded;
        assert!(full > Bytes(MESH.0 * 4), "{RED}: {full:?} decoded");
        // Half the device (the configuration is 512 MiB in all).
        r.b.retarget(Bytes::mib(256));
        let d = r.step(&drawn(&[t(3, 5, 0)]));
        let half = r.b.ledger().decoded;
        assert!(
            half <= Bytes(MESH.0 * 4),
            "{RED}: {half:?} decoded after retargeting to half, target {:?}",
            Bytes(MESH.0 * 4)
        );
        assert_eq!(d.stats.decoded, half);
        assert!(d.release.len() >= 2, "{RED}: {} released", d.release.len());
        // Retargeted back, the tier grows again to what it is configured.
        r.b.retarget(Bytes::mib(512));
        for x in 6..9 {
            r.settle(&drawn(&[t(3, x, 0)]), 10);
        }
        assert!(r.b.ledger().decoded > Bytes(MESH.0 * 4), "{RED}");
        assert!(r.b.ledger().decoded <= Bytes(MESH.0 * 8), "{RED}");
    }

    /// The decoded tier over its target releases what a preload holds
    /// before what the view waits to upload: the view's loads give way to
    /// nothing held ahead of it. A draped view of two tiles arrives at once
    /// and goes to the GPU one resource a step (the delivery credit): its
    /// other copies wait decoded, beside a candidate's mesh parked there for
    /// room, in a tier with room for the view's copies alone. Red when the
    /// tier releases by value per byte alone: a drape the view waits on —
    /// three and a half meshes, so worth less per byte than a likely mesh —
    /// goes before the candidate's, and is fetched again.
    #[test]
    fn the_decoded_tier_releases_a_preloads_copy_before_the_views() {
        let view = [t(6, 9, 9), t(6, 10, 9)];
        let copies = Bytes(2 * (MESH.0 + est(dr(view[0], 6)).transfer.0));
        let mut c = small(1);
        c.decoded_target = copies;
        c.delivery_credit = MESH;
        let mut r = Rig::new(c);
        let (a, ahead) = (t(6, 0, 0), t(3, 5, 5));
        let with_candidate = |mut ns: NeedSet| {
            ns.candidates.push((ahead, posed(need(ahead))));
            ns
        };
        // The first view's tile, then the candidate once the reserve its
        // load raised has fallen: parked decoded, the GPU's room taken.
        let before = with_candidate(drawn(&[a]));
        for _ in 0..30 {
            let d = r.step(&before);
            r.complete(&d);
        }
        let v = r.b.resource(mesh(ahead)).expect("the candidate is tracked");
        assert!(
            v.decoded > Bytes::ZERO && v.gpu == Bytes::ZERO,
            "the candidate waits decoded for room on the GPU: {v:?}"
        );
        let need = with_candidate(drawn_draped(&view, 6));
        let mut starts = std::collections::BTreeMap::<ResourceId, u32>::new();
        for _ in 0..12 {
            let d = r.step(&need);
            for s in &d.start {
                *starts.entry(s.resource).or_default() += 1;
            }
            r.complete(&d);
            assert!(r.b.ledger().decoded <= copies);
        }
        let drapes = starts.keys().filter(|r| r.layer().is_some()).count();
        assert_eq!(drapes, 2, "the view's drapes were asked for");
        let again: Vec<_> = starts.iter().filter(|(_, n)| **n > 1).collect();
        assert!(again.is_empty(), "fetched again: {again:?}");
        let v = r.b.resource(mesh(ahead)).map(|v| v.decoded);
        assert!(
            v.is_none_or(|b| b == Bytes::ZERO),
            "the candidate's copy is what the tier let go of"
        );
    }

    /// A copy the present need waits to upload, refused room on the GPU,
    /// is not released and read again at frame rate (#484): the GPU holds
    /// one mesh, drawn and protected; a second drawn tile, stored, is read
    /// locally and waits decoded in a tier whose target is a byte. Over a
    /// second at 60 steps, its reads are counted.
    #[test]
    fn a_present_copy_refused_the_gpu_is_not_read_again_within_a_second() {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = Bytes(1);
        let mut r = Rig::new(c);
        r.dt = Micros::from_millis(16);
        let (a, b) = (t(3, 0, 0), t(3, 1, 0));
        r.settle(&drawn(&[a]), 30);
        assert!(
            r.b.residency().drawable(a),
            "the GPU holds the first tile: {:?}",
            r.b.resource(mesh(a))
        );
        r.store.0.insert(mesh(b));
        let need = drawn(&[a, b]);
        let mut reads = 0;
        for _ in 0..60 {
            let d = r.step(&need);
            reads += d.start.iter().filter(|s| s.resource == mesh(b)).count();
            r.complete(&d);
        }
        assert!(
            !r.b.residency().drawable(b),
            "the second tile found room on the GPU: the test proves nothing"
        );
        assert!(
            reads <= 2,
            "{RED}: the waiting copy was read {reads} times in a second"
        );
    }

    /// A start of the present need waits for room in the decoded tier,
    /// counted with what is already in flight to it, whatever its source:
    /// a tier with room for two copies, the GPU full of a drawn tile, four
    /// more drawn tiles — two stored, read locally, two fetched — start
    /// two loads, not four.
    #[test]
    fn a_present_start_waits_for_decoded_room_counted_with_what_is_in_flight() {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = Bytes(MESH.0 * 2);
        let mut r = Rig::new(c);
        let a = t(3, 0, 0);
        r.settle(&drawn(&[a]), 30);
        let more = [t(3, 1, 0), t(3, 2, 0), t(3, 3, 0), t(3, 4, 0)];
        r.store.0.insert(mesh(more[0]));
        r.store.0.insert(mesh(more[1]));
        let mut tiles = vec![a];
        tiles.extend(more);
        let d = r.step(&drawn(&tiles));
        let started: Vec<_> = d
            .start
            .iter()
            .filter(|s| more.iter().any(|&m| s.resource == mesh(m)))
            .map(|s| (s.resource, s.source))
            .collect();
        assert!(
            started.len() <= 2,
            "{RED}: {} loads started for a decoded tier with room for two: {started:?}",
            started.len()
        );
    }

    /// A hole takes the decoded room of a copy waiting for the GPU at a
    /// lower urgency, and that copy is not read again while the room is
    /// taken: a tier with room for one copy holds a blocker's, refused the
    /// GPU (full of a drawn tile); a hole appears. The hole's load starts
    /// within the step, and over the next second the blocker is started at
    /// most once more.
    #[test]
    fn a_hole_takes_the_decoded_room_of_a_waiting_copy_of_lower_urgency() {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = MESH;
        let mut r = Rig::new(c);
        r.dt = Micros::from_millis(16);
        let (a, b, h) = (t(3, 0, 0), t(3, 1, 0), t(3, 5, 5));
        r.settle(&drawn(&[a]), 30);
        let mut waiting = drawn(&[a]);
        waiting.blockers.push((b, need(b)));
        for _ in 0..4 {
            let d = r.step(&waiting);
            r.complete(&d);
        }
        assert!(
            r.b.resource(mesh(b))
                .is_some_and(|v| v.decoded > Bytes::ZERO && v.gpu == Bytes::ZERO),
            "the blocker's copy waits decoded: {:?}",
            r.b.resource(mesh(b))
        );
        let mut with_hole = waiting.clone();
        with_hole.drawn.push((h, need(h)));
        let d = r.step(&with_hole);
        assert!(
            started(std::slice::from_ref(&d), mesh(h)),
            "{RED}: the hole waits"
        );
        r.complete(&d);
        let mut again = 0;
        for _ in 0..60 {
            let d = r.step(&with_hole);
            again += d.start.iter().filter(|s| s.resource == mesh(b)).count();
            r.complete(&d);
        }
        assert!(
            again <= 1,
            "{RED}: the blocker was read {again} times while the hole held its room"
        );
    }

    /// The gate's floor: a decoded tier of zero starts the present need's
    /// loads one at a time — with nothing decoded and nothing in flight,
    /// one starts — and the ground keeps coming: four drawn tiles, the GPU
    /// room for them all, are drawable once four loads have landed one
    /// after another, never two in flight at once.
    #[test]
    fn a_decoded_tier_of_zero_brings_the_ground_one_load_at_a_time() {
        let mut c = small(8);
        c.decoded_target = Bytes::ZERO;
        let mut r = Rig::new(c);
        let tiles = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0), t(3, 3, 0)];
        let need = drawn(&tiles);
        let mut most = 0;
        for _ in 0..(tiles.len() * 4) {
            let d = r.step(&need);
            most = most.max(d.stats.in_flight[Class::TerrainMesh]);
            r.complete(&d);
        }
        assert!(
            tiles.iter().all(|&x| r.b.residency().drawable(x)),
            "{RED}: the ground stopped coming under a decoded tier of zero"
        );
        assert_eq!(most, 1, "{RED}: {most} loads in flight at once");
    }

    /// A copy started under the decoded gate is never released for the
    /// tier's target: refused the GPU, it waits decoded for its upload,
    /// however far the target falls — a critical memory signal here — and
    /// is not read again (#484).
    #[test]
    fn a_present_copy_waiting_for_the_gpu_is_held_whatever_the_target() {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = MESH;
        let mut r = Rig::new(c);
        r.dt = Micros::from_millis(16);
        let (a, b) = (t(3, 0, 0), t(3, 1, 0));
        r.settle(&drawn(&[a]), 30);
        let need = drawn(&[a, b]);
        for _ in 0..4 {
            let d = r.step(&need);
            r.complete(&d);
        }
        assert!(
            r.b.resource(mesh(b))
                .is_some_and(|v| v.decoded > Bytes::ZERO && v.gpu == Bytes::ZERO),
            "the copy waits decoded: {:?}",
            r.b.resource(mesh(b))
        );
        r.b.set_pressure(tuile_budget::Pressure::Critical);
        let (mut released, mut read) = (0, 0);
        for _ in 0..60 {
            let d = r.step(&need);
            released += d.release.iter().filter(|x| **x == mesh(b)).count();
            read += d.start.iter().filter(|s| s.resource == mesh(b)).count();
            r.complete(&d);
        }
        assert_eq!(released, 0, "{RED}: the waiting copy was released");
        assert_eq!(read, 0, "{RED}: the waiting copy was read again");
    }

    /// The loads in flight that `sizes` names complete at the decoded size
    /// given, in its order; the others stay in flight.
    fn land_at(r: &mut Rig, sizes: &[(ResourceId, Cost)]) {
        for (res, cost) in sizes {
            if let Some(g) = r.pending.remove(res) {
                r.b.on_loaded(*res, g, *cost);
            }
        }
    }

    /// The RGBA8 a drape `up` imagery levels finer than its tile decodes
    /// to, with its chain, on 256-texel imagery tiles.
    fn drape_at(up: u32) -> Cost {
        use tuile_budget::cost::{drape_cost, TextureFormat};
        let side = 256u32 << up;
        drape_cost(side, side, TextureFormat::Rgba8)
    }

    /// #484: a drape's start is counted at the size its need implies, before
    /// any drape landed: one imagery level finer than its tile, its texture
    /// holds four times the base's texels. A tier with room for one such
    /// drape and one at the base's size, the meshes resident, two such
    /// drapes wanted: one starts, not two.
    #[test]
    fn a_drape_start_is_counted_at_the_size_its_need_implies() {
        let (base, finer) = (drape_at(0).transfer, drape_at(1).transfer);
        let mut c = Rig::interactive_config();
        c.decoded_target = finer.plus(base);
        let mut r = Rig::new(c);
        let tiles = [t(3, 0, 0), t(3, 1, 0)];
        r.settle(&drawn(&tiles), 30);
        let d = r.step(&drawn_draped(&tiles, 4));
        let drapes = d
            .start
            .iter()
            .filter(|s| matches!(s.resource, ResourceId::Drape { .. }))
            .count();
        assert_eq!(
            drapes, 1,
            "{RED}: {drapes} drapes four times the base's size started for a tier with room for one"
        );
    }

    /// #484: a mesh's size is only known once it lands, so a start and a
    /// load in flight are counted at the largest mesh landed lately, not
    /// at the class's mean: three meshes land at the estimate, a fourth at
    /// three times it (the mean moves an eighth of the way, the largest
    /// at once), in a tier of that one large size; two more meshes wanted
    /// with nothing held — the first starts on the floor clause, the
    /// second waits.
    #[test]
    fn a_mesh_in_flight_is_counted_at_the_largest_recent_landing() {
        let large = Bytes(MESH.0 * 3);
        let mut c = small(8);
        c.decoded_target = large;
        let mut r = Rig::new(c);
        let first = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0)];
        r.settle(&drawn(&first), 30);
        let a = t(3, 3, 0);
        let mut landed = first.to_vec();
        landed.push(a);
        let _ = r.step(&drawn(&landed));
        land_at(&mut r, &[(mesh(a), Cost::flat(large))]);
        r.settle(&drawn(&landed), 30);
        let more = [t(3, 4, 0), t(3, 5, 0)];
        let mut all = landed.clone();
        all.extend(more);
        let d = r.step(&drawn(&all));
        let started = d
            .start
            .iter()
            .filter(|s| more.iter().any(|&m| s.resource == mesh(m)))
            .count();
        assert_eq!(
            started, 1,
            "{RED}: {started} meshes started where the largest landed lately leaves room for one"
        );
    }

    /// A mesh whose need declares its cost — a source that makes its tiles
    /// from a grid of heights knows their vertices before they land — is
    /// counted at it, not at the meshes landed lately: four meshes landed at
    /// the estimate, a tier of three times it, two more wanted whose
    /// grids are three times as costly. The first starts on the floor
    /// clause, the second waits; counted at the meshes landed, both would.
    #[test]
    fn a_mesh_start_is_counted_at_the_cost_its_need_declares() {
        let declared = Bytes(MESH.0 * 3);
        let mut c = small(8);
        c.decoded_target = declared;
        let mut r = Rig::new(c);
        let first = [t(3, 0, 0), t(3, 1, 0), t(3, 2, 0), t(3, 3, 0)];
        r.settle(&drawn(&first), 30);
        let more = [t(3, 4, 0), t(3, 5, 0)];
        let mut all = first.to_vec();
        all.extend(more);
        let mut need = drawn(&all);
        for (id, n) in &mut need.drawn {
            if more.contains(id) {
                n.mesh_bytes = Some(declared);
            }
        }
        let d = r.step(&need);
        let started = d
            .start
            .iter()
            .filter(|s| more.iter().any(|&m| s.resource == mesh(m)))
            .count();
        assert_eq!(
            started, 1,
            "{RED}: {started} meshes started where their declared grids leave room for one"
        );
        // Undeclared, the same two are counted as the meshes landed: both
        // start.
        let mut r = Rig::new({
            let mut c = small(8);
            c.decoded_target = declared;
            c
        });
        r.settle(&drawn(&first), 30);
        let d = r.step(&drawn(&all));
        let undeclared = d
            .start
            .iter()
            .filter(|s| more.iter().any(|&m| s.resource == mesh(m)))
            .count();
        assert_eq!(undeclared, 2, "the control: nothing declared, both start");
    }

    /// #484: a resource that landed once is counted at that size. The GPU
    /// full of a drawn tile's drape, a second drape waits decoded at the
    /// base's size; a third, counted at the base's size, lands four times
    /// larger. Let go the step nothing wants it, it is wanted again at once
    /// (its slot kept): at its landed size it does not fit beside the
    /// waiting drape, and is not read again.
    #[test]
    fn a_resource_that_landed_once_is_counted_at_that_size() {
        let (base, finer) = (drape_at(0).transfer, drape_at(1));
        let mut c = Rig::interactive_config();
        c.target[Class::Drape] = drape();
        c.overflow[Class::Drape] = Bytes::ZERO;
        c.hard_limit[Class::Drape] = Bytes(drape().0 * 3 / 2);
        c.decoded_target = Bytes(base.0 * 3);
        let mut r = Rig::new(c);
        r.dt = Micros::from_millis(16);
        let (a, b, w) = (t(3, 0, 0), t(3, 1, 0), t(3, 2, 0));
        r.settle(&drawn(&[a, b, w]), 30);
        let mut first = drawn(&[b, w]);
        first.drawn.extend(drawn_draped(&[a], 3).drawn);
        r.settle(&first, 30);
        let mut with_w = drawn(&[b]);
        with_w.drawn.extend(drawn_draped(&[a, w], 3).drawn);
        for _ in 0..5 {
            let d = r.step(&with_w);
            r.complete(&d);
        }
        let v = r.b.resource(dr(w, 3)).expect("tracked");
        assert!(
            v.decoded > Bytes::ZERO && v.gpu == Bytes::ZERO,
            "the drape waits decoded for the GPU: {v:?}"
        );
        let all = drawn_draped(&[a, b, w], 3);
        let d = r.step(&all);
        assert!(
            d.start.iter().any(|s| s.resource == dr(b, 3)),
            "the third drape starts: {:?}",
            d.start
        );
        land_at(&mut r, &[(dr(b, 3), finer)]);
        let _ = r.step(&with_w);
        let v = r.b.resource(dr(b, 3)).expect("its slot is kept");
        assert_eq!(v.decoded, Bytes::ZERO, "the larger copy is let go: {v:?}");
        let mut started = 0;
        for _ in 0..10 {
            let d = r.step(&all);
            started += d.start.iter().filter(|s| s.resource == dr(b, 3)).count();
            r.complete(&d);
        }
        assert_eq!(
            started, 0,
            "{RED}: the drape was read again where its landed size does not fit"
        );
    }

    /// #484: a cached copy the need comes back to asks the gate for its
    /// room like a start, and is not held without it. A tier of two
    /// meshes, the GPU full of a drawn tile's: one tile's copy waits
    /// decoded, then nothing wants it (a cached copy); two more tiles
    /// start, taking the tier's room in flight; the cached tile is wanted
    /// again before they land — the gate has no room for it. Once they
    /// land the tier lets the cached copy go, never the two the gate
    /// admitted, and stays within its target.
    #[test]
    fn a_cached_copy_the_need_wants_again_is_held_only_with_the_gates_room() {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = Bytes(MESH.0 * 2);
        let target = c.decoded_target;
        let mut r = Rig::new(c);
        let (a, cached, b, f) = (t(3, 0, 0), t(3, 1, 0), t(3, 2, 0), t(3, 3, 0));
        r.settle(&drawn(&[a]), 30);
        let d = r.step(&drawn(&[a, cached]));
        r.load(&d);
        let _ = r.step(&drawn(&[a, cached]));
        let _ = r.step(&drawn(&[a]));
        let v = r.b.resource(mesh(cached)).expect("the copy is tracked");
        assert!(
            v.decoded > Bytes::ZERO && v.gpu == Bytes::ZERO,
            "the copy waits decoded, wanted by nothing: {v:?}"
        );
        let d = r.step(&drawn(&[a, b, f]));
        let flying: Vec<_> = d.start.iter().map(|s| s.resource).collect();
        assert!(
            flying.contains(&mesh(b)) && flying.contains(&mesh(f)),
            "both tiles start: {flying:?}"
        );
        let back = drawn(&[a, b, f, cached]);
        let _ = r.step(&back);
        land_at(&mut r, &[(mesh(b), est(mesh(b))), (mesh(f), est(mesh(f)))]);
        for _ in 0..3 {
            let d = r.step(&back);
            assert!(
                !d.release.contains(&mesh(b)) && !d.release.contains(&mesh(f)),
                "a copy the gate admitted was released: {:?}",
                d.release
            );
            assert!(
                d.stats.decoded <= target.plus(d.stats.in_transit),
                "{RED}: {:?} decoded over the target {target:?} ({:?} in transit): \
                 the cached copy was held without the gate's room",
                d.stats.decoded,
                d.stats.in_transit
            );
        }
    }

    /// #484, clause 2: the gate's admission is spent when the GPU
    /// acknowledges the copy, not when its upload begins. A copy admitted,
    /// delivered and discarded by the consumer waits decoded, still
    /// admitted: a tier retargeted below it does not release it.
    #[test]
    fn an_admitted_copy_whose_upload_is_discarded_stays_held() {
        let mut c = Rig::interactive_config();
        c.decoded_target = Bytes(MESH.0 * 2);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let kid = children(root)[1];
        let d = r.step(&drawn(&[kid]));
        assert!(d.start.iter().any(|s| s.resource == mesh(kid)), "{RED}");
        r.load(&d);
        let d = r.step(&drawn(&[kid]));
        let (_, g) = *d
            .deliver
            .iter()
            .find(|(x, _)| *x == mesh(kid))
            .expect("the copy is delivered");
        r.b.on_discarded(mesh(kid), g);
        r.b.retarget(Bytes::mib(64));
        let d = r.step(&drawn(&[kid]));
        assert!(
            !d.release.contains(&mesh(kid)),
            "{RED}: the admitted copy whose upload was discarded was released: {:?}",
            d.release
        );
        let v = r.b.resource(mesh(kid)).expect("the copy is tracked");
        assert!(v.decoded > Bytes::ZERO, "{RED}: {v:?}");
    }

    /// #484: a preload's load in flight does not hold the view's room —
    /// the copy it brings is one the tier lets go of first. A tier of one
    /// mesh, a candidate's load in flight: a drawn tile's load starts.
    #[test]
    fn a_preloads_load_in_flight_does_not_hold_back_the_view() {
        let mut c = small(4);
        c.decoded_target = MESH;
        let mut r = Rig::new(c);
        let (a, ahead) = (t(6, 0, 0), t(3, 5, 5));
        r.settle(&drawn(&[a]), 30);
        let with_candidate = |mut ns: NeedSet| {
            ns.candidates.push((ahead, posed(need(ahead))));
            ns
        };
        let mut flying = false;
        for _ in 0..30 {
            let d = r.step(&with_candidate(drawn(&[a])));
            if d.start.iter().any(|s| s.resource == mesh(ahead)) {
                flying = true;
                break;
            }
        }
        assert!(flying, "the candidate's load starts");
        let b = t(6, 1, 0);
        let d = r.step(&with_candidate(drawn(&[a, b])));
        assert!(
            d.start.iter().any(|s| s.resource == mesh(b)),
            "{RED}: the view's start waited behind a preload's load: {:?}",
            d.start
        );
    }

    /// #484: an admission is for the size the gate counted. A mesh that
    /// lands larger than it was counted lands as a claim and asks the gate
    /// at its own size: a tier of two and a half meshes, the GPU full of a
    /// drawn tile's, two tiles start at a mesh each; one lands at two. Its
    /// size does not fit beside the other, so it is the copy the tier lets
    /// go of, never the one the gate admitted. Wanted again, it is counted
    /// at the size it landed at, which does not fit: no resource lands over
    /// its count twice.
    #[test]
    fn a_copy_that_lands_larger_than_counted_waits_as_a_claim() {
        let large = Bytes(MESH.0 * 2);
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = Bytes(MESH.0 * 5 / 2);
        let target = c.decoded_target;
        let mut r = Rig::new(c);
        no_reserve(&mut r);
        let (a, b, f) = (t(3, 0, 0), t(3, 1, 0), t(3, 2, 0));
        r.settle(&drawn(&[a]), 30);
        let all = drawn(&[a, b, f]);
        let d = r.step(&all);
        let started: Vec<_> = d.start.iter().map(|s| s.resource).collect();
        assert!(
            started.contains(&mesh(b)) && started.contains(&mesh(f)),
            "both tiles start: {started:?}"
        );
        land_at(
            &mut r,
            &[(mesh(b), Cost::flat(large)), (mesh(f), est(mesh(f)))],
        );
        let d = r.step(&all);
        assert!(
            d.stats.decoded <= target.plus(d.stats.in_transit),
            "{RED}: {:?} decoded over the target {target:?}: the copy that landed larger \
             than counted was held",
            d.stats.decoded
        );
        assert!(
            d.release.contains(&mesh(b)) && !d.release.contains(&mesh(f)),
            "{RED}: the tier let go of {:?}",
            d.release
        );
        // Wanted again beside the copy the gate holds, it is counted at the
        // size it landed at: it does not fit, and is not started to land
        // over its count a second time.
        let mut again = 0;
        for _ in 0..10 {
            let d = r.step(&all);
            again += d.start.iter().filter(|s| s.resource == mesh(b)).count();
            r.complete(&d);
        }
        assert_eq!(
            again, 0,
            "{RED}: started again at a count it was seen to land over"
        );
    }

    /// #484: a copy that lands larger than counted, with room for it, is
    /// admitted at its own size: the gate counts it whole for the next
    /// start. A tier of two and a half meshes, the GPU full of a drawn
    /// tile's: a tile counted at one mesh lands at two and is held; the
    /// next tile finds no room beside it.
    #[test]
    fn a_copy_that_lands_larger_than_counted_is_admitted_at_its_size_when_it_fits() {
        let large = Bytes(MESH.0 * 2);
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 3 / 2);
        c.decoded_target = Bytes(MESH.0 * 5 / 2);
        let mut r = Rig::new(c);
        no_reserve(&mut r);
        let (a, b, f) = (t(3, 0, 0), t(3, 1, 0), t(3, 2, 0));
        r.settle(&drawn(&[a]), 30);
        let d = r.step(&drawn(&[a, b]));
        assert!(
            d.start.iter().any(|s| s.resource == mesh(b)),
            "the tile starts"
        );
        land_at(&mut r, &[(mesh(b), Cost::flat(large))]);
        for _ in 0..3 {
            let d = r.step(&drawn(&[a, b]));
            assert!(!d.release.contains(&mesh(b)), "{RED}: {:?}", d.release);
        }
        let d = r.step(&drawn(&[a, b, f]));
        assert!(
            d.start.iter().all(|s| s.resource != mesh(f)),
            "{RED}: a tile started beside a copy held at twice its count: {:?}",
            d.start
        );
    }

    /// I15: a stored tile is read locally, without a network slot.
    #[test]
    fn a_stored_tile_is_read_locally_without_a_network_slot() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.store.0.insert(mesh(a));
        let d = r.step(&drawn(&[a]));
        let s = d.start.first().expect(RED);
        assert_eq!(s.source, Source::Local);
        assert_eq!(d.stats.started_network, 0);
        assert_eq!(d.stats.in_flight[Class::TerrainMesh], 0);
        assert_eq!(d.stats.local_reads, 1);
    }

    /// I15: local reads never wait behind network work.
    #[test]
    fn local_reads_never_wait_behind_network_work() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let remote = t(3, 0, 0);
        let stored = [t(3, 1, 0), t(3, 2, 0), t(3, 3, 0)];
        for s in stored {
            r.store.0.insert(mesh(s));
        }
        let mut need = drawn(&[remote]);
        need.drawn[0].1.sse_excess = 8.0;
        for s in stored {
            need.candidates.push((s, need_posed(s)));
        }
        let d = r.step(&need);
        let local = d.start.iter().filter(|s| s.source == Source::Local).count();
        assert_eq!(local, 3, "{RED}");
    }

    fn need_posed(id: tuile_budget::TileId) -> tuile_budget::Need {
        posed(need(id))
    }

    /// §4b: a wrong `Stored` hint degrades to the network exactly once.
    #[test]
    fn a_wrong_store_hint_degrades_to_the_network_exactly_once() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.store.0.insert(mesh(a));
        let s = *r.step(&drawn(&[a])).start.first().expect(RED);
        assert_eq!(s.source, Source::Local);
        r.b.on_store_miss(mesh(a), s.gen);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.stats.store_misses, 1);
        let again = d.start.first().expect("refetched");
        assert_eq!(again.source, Source::Network);
        let ds = r.idle_for(&drawn(&[a]), Micros::from_secs(3));
        assert!(
            !started(&ds, mesh(a)),
            "no second local read, no second fetch"
        );
    }

    /// §4b: at equal urgency and score, the cheaper tier goes first.
    #[test]
    fn at_equal_urgency_and_score_the_cheaper_tier_goes_first() {
        let mut r = Rig::interactive();
        let (a, b) = (t(3, 0, 0), t(3, 1, 0));
        r.store.0.insert(mesh(b));
        r.step(&drawn(&[a, b]));
        let pa = r.b.resource(mesh(a)).and_then(|v| v.priority).expect(RED);
        let pb = r.b.resource(mesh(b)).and_then(|v| v.priority).expect(RED);
        assert!(mesh(a) < mesh(b));
        assert!(pb < pa);
    }
}

mod protection {
    use super::*;

    /// I11, C5: a drawn tile is never evicted, however far over budget.
    #[test]
    fn a_drawn_tile_is_never_evicted_even_far_over_budget() {
        let mut r = Rig::new(small(1));
        let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
        let need = drawn(&tiles);
        r.settle(&need, 30);
        assert!(
            tiles.iter().all(|&id| r.b.residency().drawable(id)),
            "{RED}"
        );
        for d in r.idle_for(&need, Micros::from_secs(5)) {
            assert!(d.evict.is_empty());
        }
    }

    /// I11, C6: the ancestor a missing tile stands on is never evicted.
    #[test]
    fn a_drawn_tiles_fallback_chain_is_never_evicted() {
        let mut r = Rig::new(small(1));
        let root = t(0, 0, 0);
        let stray = t(3, 7, 7);
        r.settle(&drawn(&[root]), 10);
        r.settle(&drawn(&[root, stray]), 10);
        let kids = children(root);
        let ds = r.idle_for(&drawn(&kids), Micros::from_secs(3));
        assert!(ds.iter().any(|d| d.evict.contains(&mesh(stray))), "{RED}");
        assert!(ds.iter().all(|d| !d.evict.contains(&mesh(root))));
        let last = ds.last().expect("steps");
        assert_eq!(
            last.draw.get(mesh(root)).map(|i| i.role),
            Some(Role::Fallback)
        );
    }

    /// I11, C6: the ancestor's drape a tile wears through a UV transform is
    /// never evicted.
    #[test]
    fn the_ancestor_drape_a_tile_wears_is_never_evicted() {
        let mut c = Rig::interactive_config();
        c.target[Class::Drape] = Bytes::ZERO;
        c.overflow[Class::Drape] = Bytes::ZERO;
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        r.settle(&drawn_draped(&[root], 2), 10);
        let kid = children(root)[0];
        // The child's mesh arrives, its own drape never does.
        let mut ds = Vec::new();
        for _ in 0..30 {
            let d = r.step(&drawn_draped(&[kid], 3));
            for s in &d.start {
                if matches!(s.resource, ResourceId::Mesh(_)) {
                    r.b.on_loaded(s.resource, s.gen, est(s.resource));
                }
            }
            r.upload(&d);
            ds.push(d);
        }
        let last = ds.last().expect("steps");
        let worn = last.draw.get(mesh(kid)).and_then(base_drape).expect(RED);
        assert_eq!(worn.resource, dr(root, 2));
        assert!(ds.iter().all(|d| !d.evict.contains(&dr(root, 2))));
    }

    /// I11, C7: the pinned floor is never evicted, needed or not.
    #[test]
    fn the_pinned_floor_is_never_evicted() {
        let mut c = small(0);
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        assert!(r.b.residency().drawable(root), "{RED}");
        for x in 0..8 {
            let d = r.settle(&drawn(&[t(3, x, 0)]), 10);
            assert!(!d.evict.contains(&mesh(root)));
        }
        assert!(r.b.residency().drawable(root));
    }

    /// **An upper ground layer is part of the floor**: a layer declared
    /// beside the base — the night lights, `LayerId(1)` — is ground. Its
    /// drapes at the pinned levels are wanted, brought in and protected as
    /// the floor with the base's, and never evicted while the view is
    /// elsewhere and the drapes' pool holds nothing more; so a root wanted
    /// again is drawn at once wearing both layers, never left undrawn for
    /// want of its upper drape. Red with the upper layer's drapes of an
    /// optional class, as the sea's: no floor, evicted with the view.
    #[test]
    fn an_upper_ground_layer_is_part_of_the_floor() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(0);
        c.target[Class::Drape] = Bytes::ZERO;
        c.overflow[Class::Drape] = Bytes::ZERO;
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        let both = drawn_layered(&[root], 0, &[0, 1]);
        let d = r.settle(&both, 10);
        assert!(d.stats.floor_in, "the floor is in");
        for drape in [dl(root, 0, 0), dl(root, 1, 0)] {
            assert_eq!(
                r.b.resource(drape).and_then(|v| v.protected),
                Some(Protection::Floor),
                "{RED}: {drape:?} is not the floor"
            );
        }
        // The view goes elsewhere, wanting both layers there too.
        for x in 0..8 {
            let d = r.settle(&drawn_layered(&[t(3, x, 0)], 3, &[0, 1]), 10);
            assert!(
                !d.evict.contains(&dl(root, 1, 0)),
                "{RED}: the root's upper drape evicted"
            );
            assert_eq!(d.stats.lost, 0, "no ground lost");
        }
        // Back to the root: drawn in the step, wearing both layers.
        let d = r.step(&both);
        let item = d.draw.get(mesh(root)).expect(RED);
        assert_eq!(item.role, Role::Exact);
        assert_eq!(
            item.drape(LayerId(1)).map(|x| x.resource),
            Some(dl(root, 1, 0)),
            "{RED}: the root drawn without its upper drape"
        );
        assert_eq!(
            item.drape(LayerId(0)).map(|x| x.resource),
            Some(dl(root, 0, 0))
        );
    }

    /// I11, C5: a resource in transit to the GPU is never evicted.
    #[test]
    fn a_resource_in_transit_is_never_evicted() {
        let mut r = Rig::new(small(0));
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        r.load(&d);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.deliver.len(), 1, "{RED}");
        let ds = r.idle_for(&NeedSet::new(), Micros::from_millis(200));
        assert!(ds.iter().all(|d| !d.evict.contains(&mesh(a))));
        assert_eq!(
            r.b.resource(mesh(a)).and_then(|v| v.protected),
            Some(Protection::InTransit)
        );
    }

    /// An upload acknowledged `late` after its delivery was withdrawn (a
    /// needed delivery took its credit while it crossed): the consumer
    /// holds it. Whether the
    /// budget still tracks it or not, it is charged or evicted, and never
    /// delivered again while the consumer holds it (a consumer a message
    /// late, the web's worker, uploads what it was handed before it reads
    /// the withdrawal).
    fn a_late_acknowledgement(late: Micros) {
        // The decoded tier holds next to nothing: an unneeded decoded copy
        // goes at once, so the GPU's copy is the only one left.
        let mut c = Rig::interactive_config();
        c.decoded_target = Bytes(1);
        // One delivery at a time: b's takes a's credit.
        c.delivery_credit = Bytes(1);
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 2, 2), t(3, 5, 5));
        let d = r.step(&drawn(&[a]));
        r.load(&d);
        let d = r.step(&drawn(&[a]));
        let (_, g) = *d
            .deliver
            .iter()
            .find(|(x, _)| *x == mesh(a))
            .expect("delivered");
        let d = r.step(&drawn(&[b]));
        r.load(&d);
        let mut ds = vec![d];
        ds.extend(r.idle_for(&drawn(&[b]), late));
        assert!(
            ds.iter().any(|d| d.cancel.contains(&(mesh(a), g))),
            "the delivery is withdrawn"
        );
        assert!(
            r.b.resource(mesh(a))
                .is_none_or(|v| v.decoded == Bytes::ZERO),
            "its decoded copy is gone: the test proves nothing"
        );
        // The consumer had uploaded it: its acknowledgement comes late.
        r.b.on_drawable(mesh(a), g, est(mesh(a)).gpu);
        let mut holds = true;
        let mut ds = vec![r.step(&drawn(&[a]))];
        let charged = r.b.resource(mesh(a)).map(|v| v.gpu) == Some(est(mesh(a)).gpu);
        assert!(
            charged || ds[0].evict.contains(&mesh(a)),
            "{RED}: the GPU holds it, the budget neither charges nor evicts it"
        );
        // Its loads complete; what is delivered is uploaded, as a consumer
        // that holds nothing twice.
        for _ in 0..120 {
            let d = ds.pop().unwrap_or_else(|| r.step(&drawn(&[a])));
            assert!(
                !(holds && d.deliver.iter().any(|(x, _)| *x == mesh(a))),
                "{RED}: delivered again while the consumer holds it"
            );
            if d.evict.contains(&mesh(a)) {
                holds = false;
            }
            if d.deliver.iter().any(|(x, _)| *x == mesh(a)) {
                holds = true;
            }
            r.complete(&d);
        }
        assert!(holds && r.b.residency().drawable(a), "{RED}: drawn again");
    }

    /// I11: just after the withdrawal, the slot still tracked: charged.
    #[test]
    fn an_upload_acknowledged_after_its_withdrawal_is_held() {
        a_late_acknowledgement(Micros::from_millis(100));
    }

    /// I11: long after, the slot gone: the copy nothing tracks is evicted.
    #[test]
    fn an_upload_acknowledged_after_its_slot_left_is_evicted() {
        a_late_acknowledgement(Micros::from_secs(60));
    }

    /// C8: eviction takes the longest-unneeded first, then the deepest.
    #[test]
    fn eviction_takes_the_longest_unneeded_first_then_the_deepest() {
        let mut r = Rig::new(small(100));
        let (x, shallow, deep) = (t(3, 0, 0), t(2, 3, 3), t(4, 15, 15));
        r.settle(&drawn(&[x]), 10);
        r.settle(&drawn(&[shallow, deep]), 10);
        r.idle_for(&drawn(&[t(3, 4, 0)]), Micros::from_secs(1));
        // Shrink the target to nothing: everything unprotected goes, in order.
        r.b.retarget(Bytes::ZERO);
        let d = r.step(&drawn(&[t(3, 4, 0)]));
        let order: Vec<_> = d
            .evict
            .iter()
            .copied()
            .filter(|e| *e != mesh(t(3, 4, 0)))
            .collect();
        assert_eq!(order, vec![mesh(x), mesh(deep), mesh(shallow)], "{RED}");
    }

    /// C8, S3 (M3.3): ancestors outlive their descendants.
    #[test]
    fn ancestors_outlive_their_descendants() {
        let mut r = Rig::new(small(3));
        no_reserve(&mut r);
        let p = t(2, 1, 1);
        let c = children(p)[0];
        r.settle(&drawn(&[p, c]), 10);
        let other = [t(3, 7, 7), t(3, 7, 6)];
        r.settle(&drawn(&other), 10);
        assert!(!r.b.residency().drawable(c), "{RED}");
        assert!(r.b.residency().drawable(p));
    }

    /// C3, E3 (`regulator`): the sweep makes room ahead of the present
    /// need — down to the target less what it has pending — under the
    /// target, only of what the need left and the camera cannot reach
    /// (`claim`); the rest is only brought back within the target. No
    /// hysteresis: each crossing that asks for two meshes makes their room
    /// (the watermarks waited for the high one).
    #[test]
    fn eviction_trims_to_the_line_the_present_need_leaves() {
        let mut r = Rig::new(small(10));
        let row = |y: u64, n: u64| (0..n).map(|x| t(4, x, y)).collect::<Vec<_>>();
        let held = Class::TerrainMesh;
        r.settle(&drawn(&row(0, 9)), 30);
        r.settle(&drawn(&row(1, 2)), 30);
        // Row 0 left the need: back to the target, not under it.
        assert_eq!(r.b.ledger().gpu[held], Bytes(MESH.0 * 10), "{RED}");
        // Out of the camera's reach, the next crossing makes its two
        // meshes' room ahead, as their loads start: row 0 trimmed to the
        // target less them.
        let d = r.step(&drawn(&row(2, 2)));
        assert_eq!(r.b.ledger().gpu[held], Bytes(MESH.0 * 8), "{RED}");
        r.complete(&d);
        // Served, the cache is back at the target: no room held once the
        // need has it.
        r.settle(&drawn(&row(2, 2)), 30);
        assert_eq!(r.b.ledger().gpu[held], Bytes(MESH.0 * 10), "{RED}");
    }

    /// The GPU meshes once a crossing's loads started, `idle` steps of `dt`
    /// after row 1 replaced row 0 in the need; `within`: the host says the
    /// camera can still reach row 0. 10 when row 0 was kept, 8 when the
    /// sweep made the crossing's room ahead.
    fn swept_after(within: bool, dt: Micros, idle: u64) -> Bytes {
        let mut r = Rig::new(small(10));
        r.dt = dt;
        let row = |y: u64, n: u64| (0..n).map(|x| t(4, x, y)).collect::<Vec<_>>();
        if within {
            r.reach = row(0, 9).into_iter().collect();
        }
        r.settle(&drawn(&row(0, 9)), 30);
        r.settle(&drawn(&row(1, 2)), 30);
        for _ in 0..idle {
            r.step(&drawn(&row(1, 2)));
        }
        // Row 2's first step starts its loads and makes their room ahead.
        let d = r.step(&drawn(&row(2, 2)));
        assert!(
            !d.evict.iter().any(|e| row(2, 2).contains(&e.tile())),
            "row 2 is wanted"
        );
        r.b.ledger().gpu[Class::TerrainMesh]
    }

    /// C3 (Laurent, 2026-11-30): what the view left stays while the camera
    /// can reach it — a law of the scene, no count of poses, no clock. A
    /// copy the need left a thousand poses ago, a second apart, is not
    /// swept for the crossing's room.
    #[test]
    fn a_copy_within_the_cameras_reach_is_not_swept_however_long_ago() {
        let held = swept_after(true, Micros::from_secs(1), 1_000);
        assert_eq!(held, Bytes(MESH.0 * 10), "{RED}");
    }

    /// C3: out of the camera's reach it is swept for the crossing's room at
    /// the next step, a millisecond later.
    #[test]
    fn a_copy_out_of_the_cameras_reach_is_swept_however_recently() {
        let held = swept_after(false, Micros(1_000), 0);
        assert_eq!(held, Bytes(MESH.0 * 8), "{RED}");
    }

    /// A crossing's first step — its two loads start, their room is made
    /// ahead — with `kept` meshes of a row the camera can still reach held
    /// from before, then three of a row it cannot, needed after them: the
    /// step's decisions, the GPU meshes after it, and the sweep's work.
    fn crossing_behind(kept: u64) -> (Decisions, Bytes, u32) {
        let mut r = Rig::new(small(kept + 5));
        let row = |y: u64, n: u64| (0..n).map(|x| t(6, x, y)).collect::<Vec<_>>();
        r.reach = row(0, kept).into_iter().collect();
        r.settle(&drawn(&row(0, kept)), 200);
        r.settle(&drawn(&row(1, 3)), 30);
        r.settle(&drawn(&row(2, 2)), 30);
        assert_eq!(
            r.b.ledger().gpu[Class::TerrainMesh],
            Bytes(MESH.0 * (kept + 5)),
            "the class sits at its target"
        );
        let d = r.step(&drawn(&row(3, 2)));
        let work = d.stats.work_by_pass[tuile_budget::Pass::Evict.index()];
        (d, r.b.ledger().gpu[Class::TerrainMesh], work)
    }

    /// C3: what the camera can reach is not on the sweep's path. A free
    /// copy needed after twenty-five kept ones — later in the order — goes
    /// for the crossing's room at the step that asks for it, none of the
    /// kept ones does, and the sweep's work is the same behind twenty-five
    /// kept copies or sixty (the release under the floor value looks at
    /// `release_visits` filed copies a step, 16, whatever is held: the same
    /// in both). Red with the kept copies walked and passed over: the walk
    /// stops on them (`release_visits`) and the free copy stays.
    #[test]
    fn the_sweep_reaches_a_free_copy_behind_what_the_reach_keeps() {
        let row1: Vec<ResourceId> = (0..3).map(|x| mesh(t(6, x, 1))).collect();
        let (d, held, work) = crossing_behind(25);
        assert_eq!(held, Bytes(MESH.0 * 28), "{RED}: the room of two meshes");
        assert_eq!(d.evict.len(), 2, "{RED}");
        assert!(
            d.evict.iter().all(|e| row1.contains(e)),
            "{RED}: a copy within reach went: {:?}",
            d.evict
        );
        let (_, more, work_more) = crossing_behind(60);
        assert_eq!(more, Bytes(MESH.0 * 63), "{RED}");
        assert_eq!(
            work, work_more,
            "{RED}: the sweep's work grew with what is kept"
        );
    }

    /// C3: the reach is followed as it changes. A row the view left, out
    /// of the camera's reach, is kept from the step the host lists it, and
    /// swept again for a crossing's room from the step it no longer does.
    #[test]
    fn a_copy_is_kept_from_the_step_its_tile_enters_the_reach_and_no_longer() {
        let mut r = Rig::new(small(10));
        let row = |y: u64, n: u64| (0..n).map(|x| t(4, x, y)).collect::<Vec<_>>();
        let held = |r: &Rig| r.b.ledger().gpu[Class::TerrainMesh];
        r.settle(&drawn(&row(0, 9)), 30);
        r.settle(&drawn(&row(1, 2)), 30);
        assert_eq!(held(&r), Bytes(MESH.0 * 10), "{RED}");
        // Row 0 enters the reach, its copies long on the GPU.
        r.reach = row(0, 9).into_iter().collect();
        r.step(&drawn(&row(1, 2)));
        let d = r.step(&drawn(&row(2, 2)));
        assert!(
            d.evict.is_empty(),
            "{RED}: within reach, swept: {:?}",
            d.evict
        );
        assert_eq!(held(&r), Bytes(MESH.0 * 10), "{RED}");
        r.settle(&drawn(&row(2, 2)), 30);
        // It leaves the reach: free, and swept for the next crossing's room.
        r.reach.clear();
        r.step(&drawn(&row(2, 2)));
        let d = r.step(&drawn(&row(3, 2)));
        assert!(
            d.evict.iter().any(|e| row(0, 9).contains(&e.tile())),
            "{RED}: out of reach, kept"
        );
        assert_eq!(held(&r), Bytes(MESH.0 * 8), "{RED}");
    }

    /// C9, I2: eviction outpaces admission: after every step, what is not
    /// protected fits in the target.
    #[test]
    fn eviction_outpaces_admission() {
        let mut r = Rig::new(small(4));
        let mut moved = 0;
        for x in 0..32 {
            for _ in 0..5 {
                let d = r.step(&drawn(&[t(5, x, 3), t(5, x, 4)]));
                let unprotected =
                    d.stats.gpu[Class::TerrainMesh].minus(d.stats.protected[Class::TerrainMesh]);
                assert!(unprotected <= d.stats.target[Class::TerrainMesh]);
                moved += d.start.len();
                r.complete(&d);
            }
        }
        assert!(moved > 0, "{RED}");
    }

    /// The room a delivery makes under a specification that weighs
    /// recency unevenly — the coarse levels more than the fine — is taken
    /// in the one eviction order: the room the arena keeps, split by
    /// recency weight, is checked against a sort of every grouped holder,
    /// order and bytes, wherever a step builds it and before every sweep
    /// (debug builds). The deliveries are seen to make room.
    #[test]
    fn a_delivery_under_uneven_recency_makes_room_in_the_one_order() {
        use tuile_budget::spec::{Predicate, Rule, Term};
        let mut c = small(4);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * 6);
        // The four tiles a step draws, decoded at once on their way to the
        // GPU: a tier of zero starts them one at a time (#484), and no
        // delivery would ever find the GPU over its target.
        c.decoded_target = Bytes(MESH.0 * 4);
        let mut r = Rig::new(c);
        let mut spec = tuile_budget::Specification::interactive();
        spec.rules.push(Rule {
            when: Predicate::LevelAtMost(3),
            term: Term::Recency,
            weight: 3_000,
        });
        r.b.specify(spec).expect("a valid specification");
        let mut admitted = 0;
        for x in 0..32 {
            for _ in 0..3 {
                let d = r.step(&drawn(&[
                    t(5, x, 3),
                    t(5, x, 4),
                    t(3, x / 4, 1),
                    t(2, (x / 8) % 4, 2),
                ]));
                admitted += d.stats.evictions[Class::TerrainMesh]
                    [tuile_budget::EvictReason::Admission as usize];
                r.complete(&d);
            }
        }
        assert!(admitted > 0, "{RED}: no delivery made room");
    }

    /// C9: needed-but-undrawn resources go only after unneeded ones.
    #[test]
    fn a_needed_blocker_is_evicted_only_after_unneeded_resources() {
        let mut r = Rig::new(small(3));
        no_reserve(&mut r);
        let (p, u) = (t(2, 0, 0), t(3, 7, 7));
        let b = children(p)[0];
        r.settle(&drawn(&[u]), 10);
        r.settle(&drawn(&[p, b]), 10);
        let need = NeedSet {
            drawn: vec![(p, need(p)), (t(3, 6, 6), need(t(3, 6, 6)))],
            blockers: vec![(b, need(b))],
            ..NeedSet::new()
        };
        let d = r.settle(&need, 10);
        let _ = d;
        assert!(!r.b.residency().drawable(u), "{RED}");
        assert!(r.b.residency().drawable(b));
    }

    /// C17: a failed load releases every pin and slot.
    #[test]
    fn a_failed_load_releases_every_pin() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let s = *r.step(&drawn(&[a])).start.first().expect(RED);
        r.b.on_failed(mesh(a), s.gen, Failure::Transient);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.stats.in_flight[Class::TerrainMesh], 0);
        let v = r.b.resource(mesh(a)).expect("tracked while needed");
        assert!(matches!(v.state, ResourceState::Failed { retries: 1, .. }));
        assert_eq!(v.protected, None);
    }
}

mod pressure {
    use super::*;

    fn over_budget(dt: Micros) -> u32 {
        let mut c = small(1);
        c.relax.up_per_second = 1_000;
        let mut r = Rig::new(c);
        r.dt = dt;
        let tiles: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
        let before = r.settle(&drawn(&tiles), 60).sse_scale_milli;
        let ds = r.idle_for(&drawn(&tiles), Micros::from_secs(1));
        ds.last()
            .map(|d| d.sse_scale_milli)
            .unwrap_or(0)
            .saturating_sub(before)
    }

    /// I2: the protected set may overflow; nothing else may.
    #[test]
    fn the_protected_set_may_overflow_but_nothing_else_may() {
        let mut r = Rig::new(small(2));
        let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
        let mut ds = Vec::new();
        for _ in 0..40 {
            let d = r.step(&drawn(&tiles));
            r.complete(&d);
            ds.push(d);
        }
        let last = ds.last().expect("steps");
        assert_eq!(
            last.stats.gpu[Class::TerrainMesh],
            Bytes(MESH.0 * 8),
            "{RED}"
        );
        for d in &ds {
            let s = &d.stats;
            assert!(
                s.gpu[Class::TerrainMesh].minus(s.protected[Class::TerrainMesh])
                    <= s.target[Class::TerrainMesh]
            );
        }
    }

    /// C26, I8: relaxation rises with time, not frames: 30 and 120 frames
    /// per second reach the same scale after one second.
    #[test]
    fn relaxation_rises_with_time_not_frames() {
        let slow = over_budget(Micros(33_333));
        let fast = over_budget(Micros(8_333));
        assert!(slow > 900, "{RED}: {slow}");
        assert!(slow.abs_diff(fast) <= 40, "{slow} vs {fast}");
    }

    /// C3, B4: relaxation decays back to 1 under the low watermark, holds in
    /// the band, and never ratchets.
    #[test]
    fn relaxation_decays_back_to_one_under_target_and_holds_in_the_band() {
        let mut r = Rig::new(small(1));
        let tiles: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
        r.settle(&drawn(&tiles), 60);
        let up = r.idle_for(&drawn(&tiles), Micros::from_secs(2));
        let peak = up.last().map(|d| d.sse_scale_milli).unwrap_or(0);
        assert!(peak > 1_000, "{RED}");
        r.b.retarget(Bytes::mib(512));
        let down = r.idle_for(&NeedSet::new(), Micros::from_secs(30));
        assert_eq!(down.last().map(|d| d.sse_scale_milli), Some(1_000));
        assert!(down
            .windows(2)
            .all(|w| w[1].sse_scale_milli <= w[0].sse_scale_milli));
    }

    /// A view that follows the scale as the traversal does, a step late:
    /// `near` alone from `at` thousandths up, `far` with it under.
    fn following(
        scale: u32,
        at: u32,
        near: &[tuile_budget::TileId],
        far: &[tuile_budget::TileId],
    ) -> NeedSet {
        if scale >= at {
            drawn(near)
        } else {
            drawn(&[near, far].concat())
        }
    }

    /// Steps `secs` seconds on the view that follows the scale, from
    /// `scale`, every load and upload completed: the scale and what each
    /// step delivered and evicted.
    fn follow(
        r: &mut Rig,
        mut scale: u32,
        secs: u64,
        near: &[tuile_budget::TileId],
        far: &[tuile_budget::TileId],
    ) -> Vec<(u32, usize)> {
        let end = r.now.plus(Micros::from_secs(secs));
        let mut out = Vec::new();
        while r.now < end {
            let d = r.step(&following(scale, 1_300, near, far));
            r.complete(&d);
            scale = d.sse_scale_milli;
            out.push((scale, d.deliver.len() + d.evict.len()));
        }
        out
    }

    /// How many times the scale came down from a rise.
    fn descents(steps: &[(u32, usize)]) -> usize {
        let mut n = 0;
        let mut rising = true;
        for w in steps.windows(2) {
            if w[1].0 < w[0].0 && rising {
                n += 1;
                rising = false;
            } else if w[1].0 > w[0].0 {
                rising = true;
            }
        }
        n
    }

    /// I3: the finer view a descent of the scale asks for does not fit.
    /// The scale comes down once, once more from the view seen to stand
    /// still, and then stays where it rose to: a still camera at its limit
    /// reaches rest. (Free to come down whenever calm, it came down, loaded
    /// and uploaded the finer view, was pushed back and evicted it, every
    /// few steps for as long as nothing moved.)
    #[test]
    fn a_descent_the_view_refuses_is_tried_twice_then_the_scale_stays() {
        let mut r = Rig::new(small(2));
        let near = [t(3, 0, 0)];
        let far: Vec<_> = (1..4).map(|x| t(3, x, 0)).collect();
        let steps = follow(&mut r, 1_000, 20, &near, &far);
        let peak = steps.iter().map(|s| s.0).max().unwrap_or(0);
        assert!(peak >= 1_300, "the view was relaxed: {peak}");
        assert_eq!(
            descents(&steps),
            2,
            "{RED}: a refused descent is tried once more from a still view, then held"
        );
        let rest = &steps[steps.len() - 600..];
        assert!(
            rest.iter().all(|s| s.0 == rest[0].0 && s.0 >= 1_300),
            "{RED}: the scale moves at rest"
        );
        assert!(
            rest.iter().all(|s| s.1 == 0),
            "{RED}: deliveries and evictions at rest"
        );
    }

    /// The hold is of one view: once the view moves, the scale comes down
    /// again, all the way when the new view fits.
    #[test]
    fn a_view_that_moves_frees_the_scale() {
        let mut r = Rig::new(small(2));
        let near = [t(3, 0, 0)];
        let far: Vec<_> = (1..4).map(|x| t(3, x, 0)).collect();
        let held = follow(&mut r, 1_000, 20, &near, &far);
        assert!(held.last().is_some_and(|s| s.0 >= 1_300), "held");
        let elsewhere = drawn(&[t(3, 7, 7)]);
        let mut last = r.step(&elsewhere);
        let end = r.now.plus(Micros::from_secs(10));
        while r.now < end {
            r.complete(&last);
            last = r.step(&elsewhere);
        }
        assert_eq!(
            last.sse_scale_milli, 1_000,
            "{RED}: the scale stays held on a view that moved"
        );
    }

    /// And of one set of limits: more room frees it too, the view unmoved.
    #[test]
    fn a_limit_that_moves_frees_the_scale() {
        let mut r = Rig::new(small(8));
        // Half the target under the warning: four meshes, for a finer view
        // of six.
        r.b.set_pressure(Pressure::Warning);
        let near = [t(3, 0, 0)];
        let far: Vec<_> = (1..6).map(|x| t(3, x, 0)).collect();
        let held = follow(&mut r, 1_000, 20, &near, &far);
        let from = held.last().map_or(1_000, |s| s.0);
        assert!(from >= 1_300, "held: {from}");
        assert!(held[held.len() - 600..].iter().all(|s| s.0 == from));
        r.b.set_pressure(Pressure::Normal);
        let after = follow(&mut r, from, 10, &near, &far);
        assert_eq!(
            after.last().map(|s| s.0),
            Some(1_000),
            "{RED}: the scale stays held under limits that moved"
        );
    }

    /// I8, I1: a memory warning brings bytes under the new target within a
    /// step, without a hole.
    #[test]
    fn a_memory_warning_trims_to_the_new_target_without_a_hole() {
        let mut r = Rig::new(small(16));
        let old: Vec<_> = (0..8).map(|x| t(4, x, 0)).collect();
        let new: Vec<_> = (0..8).map(|x| t(4, x, 9)).collect();
        r.settle(&drawn(&old), 30);
        r.settle(&drawn(&new), 30);
        r.b.set_pressure(Pressure::Warning);
        let d = r.step(&drawn(&new));
        assert_eq!(
            d.stats.target[Class::TerrainMesh],
            Bytes(MESH.0 * 8),
            "{RED}"
        );
        assert!(d.stats.gpu[Class::TerrainMesh] <= Bytes(MESH.0 * 8));
        assert_eq!(d.stats.lost, 0);
        assert_eq!(d.stats.exact, 8);
    }

    /// I8: in the background only the floor and the drawn set stay.
    #[test]
    fn background_keeps_only_the_floor_and_the_drawn_set() {
        let mut c = small(64);
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let old: Vec<_> = (0..8).map(|x| t(4, x, 0)).collect();
        r.settle(&drawn(&old), 30);
        let now = [t(4, 3, 3)];
        r.settle(&drawn(&now), 10);
        r.b.set_pressure(Pressure::Background);
        r.step(&drawn(&now));
        assert!(r.b.residency().drawable(root), "{RED}");
        assert!(r.b.residency().drawable(now[0]));
        assert!(old.iter().all(|&id| !r.b.residency().drawable(id)));
    }

    /// I8: thermal Serious halves uploads and quotas and coarsens the LOD.
    #[test]
    fn thermal_serious_slows_uploads_and_coarsens_the_lod() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = Bytes(MESH.0 * 4);
        let quota = c.max_in_flight[Class::TerrainMesh];
        let mut r = Rig::new(c);
        r.b.set_thermal(Thermal::Serious);
        let tiles: Vec<_> = (0..8)
            .flat_map(|x| (0..8).map(move |y| t(3, x, y)))
            .collect();
        let need = drawn(&tiles);
        let d = r.step(&need);
        assert_eq!(d.stats.in_flight[Class::TerrainMesh], quota / 2, "{RED}");
        assert!(d.sse_scale_milli >= 1_500);
        r.load(&d);
        let d = r.step(&need);
        assert!(d.upload_plan.bytes <= Bytes(MESH.0 * 2));
        assert_eq!(d.upload_plan.items.len(), 2);
    }

    /// C4, I8: the host re-derives the budget at runtime, platform-neutral,
    /// without a hole.
    #[test]
    fn a_runtime_retarget_shrinks_targets_without_a_hole() {
        let mut r = Rig::interactive();
        let tiles: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
        r.settle(&drawn(&tiles), 30);
        r.b.retarget(Bytes::mib(64));
        let d = r.step(&drawn(&tiles));
        // The pool's members each within the pool's target, which with the
        // classes outside it fits the new total (a member's target is what
        // the others leave it: the members' targets are not a split).
        let shrunk = BudgetConfig::interactive(Bytes::mib(64));
        let pool = r.b.config().pool;
        let outside = d
            .stats
            .target
            .iter()
            .filter(|(c, _)| !pool.holds(*c))
            .fold(Bytes::ZERO, |a, (_, b)| a.plus(b));
        assert!(
            d.stats
                .target
                .iter()
                .filter(|(c, _)| pool.holds(*c))
                .all(|(_, t)| t <= shrunk.pool.target && t > Bytes::ZERO),
            "{RED}"
        );
        assert!(outside.plus(shrunk.pool.target) <= Bytes::mib(64), "{RED}");
        assert_eq!(d.stats.lost, 0);
        assert_eq!(d.stats.exact, 4);
    }

    /// I2: Batch never relaxes, whatever the pressure.
    #[test]
    fn batch_never_relaxes() {
        let mut r = Rig::batch();
        r.b.set_pressure(Pressure::Critical);
        r.b.set_thermal(Thermal::Critical);
        let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
        let ds: Vec<_> = (0..30)
            .map(|_| {
                let d = r.step(&drawn(&tiles));
                r.complete(&d);
                d
            })
            .collect();
        assert!(ds.iter().any(|d| d.frame_ready), "{RED}");
        assert!(ds
            .iter()
            .all(|d| d.sse_scale_milli == 1_000 && d.evict.is_empty()));
    }
}

mod upload {
    use super::*;

    fn loaded(c: BudgetConfig, need: &NeedSet) -> (Rig, tuile_budget::Decisions) {
        let mut r = Rig::new(c);
        let d = r.step(need);
        r.load(&d);
        let d = r.step(need);
        (r, d)
    }

    /// C23: the plan never exceeds its bytes, except its first item.
    #[test]
    fn the_upload_plan_never_exceeds_its_bytes_except_its_first_item() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = Bytes(MESH.0 * 5 / 2);
        let tiles: Vec<_> = (0..10).map(|x| t(4, x, 0)).collect();
        let (_, d) = loaded(c.clone(), &drawn(&tiles));
        assert_eq!(d.upload_plan.items.len(), 2, "{RED}");
        assert!(d.upload_plan.bytes <= c.upload_bytes_per_frame);
        c.upload_bytes_per_frame = Bytes(1);
        let (_, d) = loaded(c, &drawn(&tiles));
        assert_eq!(d.upload_plan.items.len(), 1, "the first item always goes");
    }

    /// C23: a group larger than what is left of the frame's lane is passed
    /// over, not waited on — what is behind it and fits goes this frame —
    /// and it goes alone the frame it is first. Red with the plan stopping
    /// at it: the copies behind it waited for as long as more urgent work
    /// kept arriving ahead of it, and held the delivery credit meanwhile.
    #[test]
    fn the_upload_plan_passes_over_a_group_that_does_not_fit() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = Bytes(MESH.0 * 5 / 2);
        let tiles = [t(4, 0, 0), t(4, 1, 0), t(4, 2, 0)];
        let (first, large, last) = (mesh(tiles[0]), mesh(tiles[1]), mesh(tiles[2]));
        let view = drawn(&tiles);
        let mut r = Rig::new(c);
        let d = r.step(&view);
        // The second tile's mesh is four frames of the lane.
        for s in &d.start {
            let cost = if s.resource == large {
                Cost::flat(Bytes(MESH.0 * 10))
            } else {
                est(s.resource)
            };
            r.pending.remove(&s.resource);
            r.b.on_loaded(s.resource, s.gen, cost);
        }
        let d = r.step(&view);
        assert_eq!(d.upload_plan.items, [first, last], "{RED}");
        r.upload(&d);
        let d = r.step(&view);
        assert_eq!(d.upload_plan.items, [large], "first in the frame: alone");
    }

    /// C23, S2 (M2.6): the plan follows priority, not arrival.
    #[test]
    fn the_upload_plan_follows_priority_not_arrival() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = Bytes(1);
        let (a, h) = (t(3, 0, 0), t(3, 5, 5));
        let mut r = Rig::new(c);
        let pre = NeedSet {
            ancestors: vec![(a, need(a))],
            ..NeedSet::new()
        };
        let d = r.step(&pre);
        r.load(&d);
        let mut both = pre.clone();
        both.drawn.push((h, need(h)));
        let d = r.step(&both);
        r.load(&d);
        let d = r.step(&both);
        assert_eq!(d.upload_plan.items.first(), Some(&mesh(h)), "{RED}");
    }

    /// I5, S2: content no longer needed is dropped before upload, never
    /// uploaded ahead of needed work.
    #[test]
    fn content_no_longer_needed_is_dropped_before_upload() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = Bytes(1);
        // One delivery at a time: h's, needed, takes x's credit.
        c.delivery_credit = Bytes(1);
        let mut r = Rig::new(c);
        let (x, h) = (t(3, 0, 0), t(3, 5, 5));
        let d = r.step(&drawn(&[x]));
        r.load(&d);
        let d = r.step(&drawn(&[x]));
        assert_eq!(d.deliver.len(), 1, "{RED}");
        let d = r.step(&drawn(&[h]));
        r.load(&d);
        let mut ds = vec![d];
        ds.extend(r.idle_for(&drawn(&[h]), Micros::from_secs(1)));
        let cancelled_at = ds
            .iter()
            .position(|d| d.cancel.iter().any(|(r, _)| *r == mesh(x)))
            .expect("dropped from transit");
        assert!(ds[cancelled_at..]
            .iter()
            .all(|d| !d.upload_plan.items.contains(&mesh(x))));
        assert_eq!(r.b.resource(mesh(x)).map(|v| v.tier), Some(Tier::Decoded));
    }

    /// I9, C19: the children of a refining parent form one swap group.
    #[test]
    fn siblings_of_a_refining_parent_form_one_swap_group() {
        let p = t(2, 1, 1);
        let kids = children(p);
        let need = NeedSet {
            drawn: vec![(p, need(p))],
            blockers: kids.iter().map(|&k| (k, need(k))).collect(),
            ..NeedSet::new()
        };
        let (_, d) = loaded(Rig::interactive_config(), &need);
        let mut want: Vec<_> = kids.iter().map(|&k| mesh(k)).collect();
        want.sort();
        assert!(
            d.upload_plan.groups.iter().any(|g| g.members == want),
            "{RED}"
        );
    }

    /// I9, C19: a mesh and its drape form one swap group.
    #[test]
    fn a_mesh_and_its_drape_form_one_swap_group() {
        let a = t(3, 2, 2);
        let (_, d) = loaded(Rig::interactive_config(), &drawn_draped(&[a], 4));
        let want = vec![mesh(a), dr(a, 4)];
        assert!(
            d.upload_plan.groups.iter().any(|g| g.members == want),
            "{RED}"
        );
    }

    /// I7: delivery stays within the credit, except its first item.
    #[test]
    fn delivery_stays_within_the_credit() {
        let mut c = Rig::interactive_config();
        c.delivery_credit = Bytes(MESH.0 * 3);
        c.upload_bytes_per_frame = Bytes(1);
        let tiles: Vec<_> = (0..10).map(|x| t(4, x, 0)).collect();
        let mut r = Rig::new(c);
        let need = drawn(&tiles);
        let d = r.step(&need);
        r.load(&d);
        let d = r.step(&need);
        assert_eq!(d.deliver.len(), 3, "{RED}");
        assert!(r.b.ledger().in_transit <= Bytes(MESH.0 * 3));
    }
    /// I1 (D-A1): the floor's mesh and its drape form one swap group: the
    /// mesh, loaded first, waits for its drape, and both are delivered and
    /// uploaded together.
    #[test]
    fn a_floor_mesh_and_its_drape_upload_as_one_group() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        let need = drawn_draped(&[root], 0);
        r.step(&need);
        r.load_where(|x| x == mesh(root));
        let d = r.step(&need);
        assert!(
            d.deliver.is_empty(),
            "{RED}: the floor mesh delivered without its drape"
        );
        r.load_where(|x| x == dr(root, 0));
        let d = r.step(&need);
        let mut both: Vec<_> = d.deliver.iter().map(|x| x.0).collect();
        both.sort();
        assert_eq!(both, vec![mesh(root), dr(root, 0)]);
        assert!(d
            .upload_plan
            .groups
            .iter()
            .any(|g| g.members == vec![mesh(root), dr(root, 0)]));
    }
}

mod draw {
    use super::*;

    fn need_of_tile(id: tuile_budget::TileId) -> tuile_budget::Need {
        need(id)
    }

    /// I1: a drawable wanted tile is drawn as itself.
    #[test]
    fn a_drawable_wanted_tile_is_drawn_exact() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let d = r.settle(&drawn(&[a]), 10);
        let item = d.draw.get(mesh(a)).expect(RED);
        assert_eq!(item.role, Role::Exact);
        assert_eq!(item.serves.to_vec(), vec![a]);
        assert_eq!(d.stats.exact, 1);
    }

    /// I1, C6: a wanted tile that is not drawable stands on its nearest
    /// drawable ancestor.
    #[test]
    fn a_missing_tile_stands_on_its_nearest_drawable_ancestor() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let child = children(root)[0];
        let grandchild = children(child)[0];
        // The traversal lists the chain it walked down, as preload.
        let mut need = drawn(&[grandchild]);
        need.ancestors.push((child, need_of_tile(child)));
        let d = r.step(&need);
        let item = d.draw.get(mesh(root)).expect(RED);
        assert_eq!(item.role, Role::Fallback);
        assert_eq!(item.serves.to_vec(), vec![grandchild]);
        assert_eq!((d.stats.fallback, d.stats.lost), (1, 0));
    }

    /// An ancestor of what is drawn asks for its drapes: a drawn tile whose
    /// own drape is still loading wears its ancestor's, not nothing (nor,
    /// with a floor, the floor's). Red with `Budget::draped` listing drawn
    /// and blocking tiles only: the ancestor's drape is never asked for,
    /// and the tile is lost.
    #[test]
    fn a_drawn_tile_wears_its_ancestors_drape_while_its_own_loads() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let k = children(a)[0];
        let need = NeedSet {
            drawn: vec![(k, draped(k, 4))],
            ancestors: vec![(a, draped(a, 3))],
            ..NeedSet::new()
        };
        // Everything lands but the drawn tile's own drapes.
        let own = |res: ResourceId| matches!(res, ResourceId::Drape { tile, .. } if tile == k);
        let mut d = r.step(&need);
        for _ in 0..10 {
            r.load_where(|res| !own(res));
            r.upload(&d);
            d = r.step(&need);
        }
        assert!(r.b.residency().drawable(k), "the tile's mesh is drawable");
        assert!(
            r.pending.contains_key(&dr(k, 4)),
            "its own drape still loads"
        );
        let item = d.draw.get(mesh(k)).expect(RED);
        assert_eq!(item.role, Role::Exact);
        assert_eq!(
            base_drape(item).map(|c| c.resource),
            Some(dr(a, 3)),
            "{RED}: the ancestor's drape"
        );
        assert_eq!(d.stats.lost, 0);
    }

    /// The same stand-in on both sides of Greenwich: a geographic grid has
    /// two tiles at level 0, so a level-`l` tile's column runs to `2^(l+1)`
    /// and the eastern hemisphere's are `x ≥ 2^l`. A drawn tile wears its
    /// parent's drape while its own loads, east exactly as west — at the
    /// roots' level, the next, a middle one and a deep one, on the two
    /// columns either side of the meridian (`2^l - 1` and `2^l`) and on the
    /// antimeridian's eastern edge (`2^(l+1) - 1`). Red with the quadtree
    /// coordinate refusing `x ≥ 2^l`: the parent finds no children, asks
    /// for no stand-in, and the tile wears nothing better than what is
    /// resident far up the chain — the coarse squares seen east of
    /// Greenwich (2026-11-28).
    #[test]
    fn a_drawn_tile_wears_its_parents_drape_on_both_sides_of_the_meridian() {
        for l in [0u32, 1, 3, 17] {
            let n = 1u64 << l;
            for x in [n - 1, n, 2 * n - 1] {
                let a = t(l, x, 0);
                let mut r = Rig::interactive();
                let k = children(a)[1];
                let need = NeedSet {
                    drawn: vec![(k, draped(k, l + 1))],
                    ancestors: vec![(a, draped(a, l))],
                    ..NeedSet::new()
                };
                let own =
                    |res: ResourceId| matches!(res, ResourceId::Drape { tile, .. } if tile == k);
                let mut d = r.step(&need);
                for _ in 0..10 {
                    r.load_where(|res| !own(res));
                    r.upload(&d);
                    d = r.step(&need);
                }
                let at = format!("level {l}, column {x}");
                assert!(
                    r.pending.contains_key(&dr(k, l + 1)),
                    "{at}: its own drape still loads"
                );
                let item = d.draw.get(mesh(k));
                assert_eq!(
                    item.and_then(base_drape).map(|c| c.resource),
                    Some(dr(a, l)),
                    "{RED}: the parent's drape, {at}"
                );
                assert_eq!(d.stats.lost, 0, "{at}");
            }
        }
    }

    /// The ancestors' drapes are asked for **once**, then the step goes
    /// quiet: a still view that has everything (the drawn tile's drapes and
    /// its ancestor's) starts, cancels and evicts nothing, and the ancestor's
    /// drape stays on the GPU. What the measured preload this change is
    /// next to failed at (work every still step, loads cancelled on a still
    /// camera) is not asked here by a scenario: this pins it on the minimal
    /// shape. It does not cover the pressure case (`budget_sim`'s digests
    /// do, and they do not move).
    #[test]
    fn a_still_view_asks_for_its_ancestors_drapes_once_then_goes_quiet() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let k = children(a)[0];
        let need = NeedSet {
            drawn: vec![(k, draped(k, 4))],
            ancestors: vec![(a, draped(a, 3))],
            ..NeedSet::new()
        };
        let d = r.settle(&need, 40);
        assert!(d.start.is_empty(), "nothing left to start");
        assert!(d.cancel.is_empty(), "nothing cancelled on a still view");
        assert!(d.evict.is_empty(), "nothing evicted on a still view");
        for _ in 0..8 {
            let d = r.step(&need);
            assert!(d.start.is_empty() && d.cancel.is_empty() && d.evict.is_empty());
        }
        let d = r.step(&need);
        let item = d.draw.get(mesh(k)).expect("the tile is drawn");
        assert_eq!(
            base_drape(item).map(|c| c.resource),
            Some(dr(k, 4)),
            "the drawn tile wears its own drape"
        );
    }

    /// The stand-in is the parent's drape one level under the drawn tile's
    /// need; an ancestor further up asks for its own drape as a preload
    /// (the chain arrives with its imagery), at the level it needs once
    /// drawn and not the one its place asks now. Here the grandparent's
    /// place asks level 6 (an ancestor under the eye) three levels over its
    /// threshold: it loads level 3, never the finest its terrain allows (the
    /// whole chain asking at its places was a load per ancestor and per
    /// layer at the finest levels, which `budget_sim` measured as still
    /// views that never converge). Red where no ancestor's drape is asked
    /// but its children's stand-in, and red with the chain's drapes asked
    /// at their places.
    #[test]
    fn a_drawn_tile_wears_its_parents_drape_as_its_stand_in_and_the_chain_preloads_its_own() {
        let mut r = Rig::interactive();
        let g = t(3, 2, 2);
        let a = children(g)[0];
        let k = children(a)[0];
        let need = NeedSet {
            drawn: vec![(k, draped(k, 5))],
            ancestors: vec![(g, draped(g, 6).with_sse_excess(3.0)), (a, draped(a, 4))],
            ..NeedSet::new()
        };
        let own = |res: ResourceId| matches!(res, ResourceId::Drape { tile, .. } if tile == k);
        let mut started = Vec::new();
        let mut d = r.step(&need);
        for _ in 0..10 {
            started.extend(d.start.iter().map(|s| s.resource));
            r.load_where(|res| !own(res));
            r.upload(&d);
            d = r.step(&need);
        }
        assert!(
            started.contains(&dr(a, 4)),
            "{RED}: the parent's drape, one level under the need"
        );
        let further_up: Vec<ResourceId> = started
            .iter()
            .copied()
            .filter(|res| matches!(res, ResourceId::Drape { tile, .. } if *tile == g))
            .collect();
        assert_eq!(
            further_up,
            vec![dr(g, 3)],
            "{RED}: the ancestor further up preloads its drape at the level it needs once drawn"
        );
        let item = d.draw.get(mesh(k)).expect("the tile is drawn");
        assert_eq!(base_drape(item).map(|c| c.resource), Some(dr(a, 4)));
    }

    /// I9 (coarsening), C19: on a zoom-out the children stay drawn until the
    /// parent is drawable, then go in the same step.
    #[test]
    fn on_zoom_out_the_children_stay_until_the_parent_is_drawable() {
        let mut r = Rig::interactive();
        let p = t(2, 1, 1);
        let kids = children(p);
        r.settle(&drawn(&kids), 20);
        let d = r.step(&drawn(&[p]));
        for k in kids {
            assert_eq!(
                d.draw.get(mesh(k)).map(|i| i.role),
                Some(Role::Held),
                "{RED}"
            );
        }
        assert_eq!(d.stats.held, 4);
        let d = r.settle(&drawn(&[p]), 10);
        assert_eq!(d.draw.get(mesh(p)).map(|i| i.role), Some(Role::Exact));
        assert!(kids.iter().all(|&k| !d.draw.draws(k)));
    }

    /// I9 (refining), C19, all or nothing (Laurent, 2026-11-24): the parent
    /// stays drawn for all of its wanted children while any of them is
    /// missing — three children drawn beside their parent standing in for
    /// the fourth is two levels painted inside one parent — then gives way
    /// to all of them in one step.
    #[test]
    fn the_parent_stands_for_all_its_children_while_any_is_missing() {
        let mut r = Rig::interactive();
        let p = t(2, 1, 1);
        let kids = children(p);
        r.settle(&drawn(&[p]), 10);
        // Three children resident, waited on by their parent, not drawn.
        let hold = NeedSet {
            drawn: vec![(p, need_of_tile(p))],
            blockers: kids[..3].iter().map(|&k| (k, need_of_tile(k))).collect(),
            ..NeedSet::new()
        };
        r.settle(&hold, 10);
        let d = r.step(&drawn(&kids));
        let item = d.draw.get(mesh(p)).expect(RED);
        assert_eq!(item.role, Role::Fallback);
        let mut all = kids.to_vec();
        all.sort();
        assert_eq!(
            item.serves.to_vec(),
            all,
            "the parent stands for every child while one is missing"
        );
        for k in kids {
            assert!(
                !d.draw.draws(k),
                "{k:?} drawn beside its parent standing in for a sibling"
            );
        }
        assert_eq!((d.stats.exact, d.stats.lost), (0, 0));
        let d = r.settle(&drawn(&kids), 10);
        assert!(!d.draw.draws(p));
        for k in kids {
            assert_eq!(d.draw.get(mesh(k)).map(|i| i.role), Some(Role::Exact));
        }
    }

    /// All or nothing never costs ground: with no drawable parent to stand
    /// for them all, the children that are drawable are drawn, and only the
    /// missing one stands on a farther ancestor (blurry beats bare, and a
    /// grandparent standing for all four would be blurrier still).
    #[test]
    fn without_a_drawable_parent_the_ready_children_are_drawn() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let p = children(root)[3];
        let kids = children(p);
        r.settle(&drawn(&[root]), 10);
        r.settle(&drawn(&[root, kids[0], kids[1], kids[2]]), 10);
        let mut want = drawn(&kids);
        want.ancestors.push((p, need_of_tile(p)));
        r.step(&want);
        // The parent's mesh never arrives: only what was resident draws.
        let d = r.step(&want);
        assert!(!r.b.residency().drawable(p), "the parent is not drawable");
        for k in &kids[..3] {
            assert_eq!(
                d.draw.get(mesh(*k)).map(|i| i.role),
                Some(Role::Exact),
                "{RED}: {k:?}"
            );
        }
        let item = d
            .draw
            .get(mesh(root))
            .expect("the root stands for the fourth");
        assert_eq!(item.role, Role::Fallback);
        assert_eq!(item.serves.to_vec(), vec![kids[3]]);
        assert_eq!(d.stats.lost, 0);
    }

    /// Zoom-out, the fine until its replacement (Laurent, 2026-11-24): the
    /// finer tiles held on screen stay until the coarser tile wanted in
    /// their place wears a drape at its need. Its mesh dressed in an
    /// ancestor's coarser drape is no replacement: it would paint a blurry
    /// patch where sharp ground was drawn. Meanwhile it stands, as a
    /// fallback, for what the held tiles do not cover.
    #[test]
    fn held_children_stay_until_the_parent_wears_its_needed_drape() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let mid = children(root)[0];
        let p = children(mid)[3];
        let kids = children(p);
        // The coarse ancestors resident, meshes and drapes, then the
        // children drawn sharp.
        let ancestors = vec![(root, draped(root, 0)), (mid, draped(mid, 1))];
        let first = NeedSet {
            drawn: ancestors.clone(),
            ..NeedSet::new()
        };
        r.settle(&first, 20);
        let mut fine = drawn_draped(&kids, 3);
        fine.ancestors = ancestors.clone();
        r.settle(&fine, 20);
        for k in kids {
            assert_eq!(
                d_role(&mut r, &fine, k),
                Some(Role::Exact),
                "{k:?} drawn first"
            );
        }
        // Zoom-out: the parent is wanted at imagery level 2. Its mesh
        // arrives, its own drape does not; the ancestors' coarser drapes
        // would dress it.
        let mut out = drawn_draped(&[p], 2);
        out.ancestors = ancestors;
        r.step(&out);
        r.load_where(|x| x == mesh(p));
        for _ in 0..4 {
            let d = r.step(&out);
            r.upload(&d);
        }
        let d = r.step(&out);
        assert!(r.b.residency().drawable(p), "the parent's mesh is drawable");
        for k in kids {
            assert_eq!(
                d.draw.get(mesh(k)).map(|i| i.role),
                Some(Role::Held),
                "{RED}: {k:?} gave way to a parent dressed in an ancestor's coarser drape"
            );
        }
        assert_ne!(
            d.draw.get(mesh(p)).map(|i| i.role),
            Some(Role::Exact),
            "the parent drawn as itself in a drape under its need"
        );
        assert_eq!((d.stats.lost, d.stats.bare), (0, 0));
        // Its drape arrives: one swap, the children gone in the same step.
        r.load_where(|x| x == dr(p, 2));
        let d = r.settle(&out, 10);
        let item = d.draw.get(mesh(p)).expect("drawn");
        assert_eq!(item.role, Role::Exact);
        assert_eq!(base_drape(item).map(|x| x.resource), Some(dr(p, 2)));
        assert!(kids.iter().all(|&k| !d.draw.draws(k)));
    }

    /// I9, C20: the old drape is worn until the new one is drawable.
    #[test]
    fn the_old_drape_is_worn_until_the_new_one_is_drawable() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 3), 10);
        let d = r.step(&drawn_draped(&[a], 5));
        let worn = d.draw.get(mesh(a)).and_then(base_drape).expect(RED);
        assert_eq!(worn.resource, dr(a, 3));
        let d = r.settle(&drawn_draped(&[a], 5), 10);
        let worn = d.draw.get(mesh(a)).and_then(base_drape).expect("worn");
        assert_eq!(worn.resource, dr(a, 5));
    }

    /// I9, C20: on a zoom-out a finer drape already worn is kept until the
    /// needed one is drawable: never blurrier than necessary.
    #[test]
    fn a_finer_drape_is_kept_until_the_coarser_one_is_drawable() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let a = children(root)[1];
        r.settle(&drawn_draped(&[root], 1), 10);
        r.settle(&drawn_draped(&[a], 4), 10);
        let d = r.step(&drawn_draped(&[a], 2));
        let worn = d.draw.get(mesh(a)).and_then(base_drape).expect(RED);
        assert_eq!(worn.resource, dr(a, 4));
    }

    /// I1: a wanted tile with nothing to draw is counted lost.
    #[test]
    fn a_tile_with_no_drawable_cover_is_counted_lost() {
        let mut r = Rig::interactive();
        let d = r.step(&drawn(&[t(3, 2, 2)]));
        assert_eq!(d.stats.lost, 1, "{RED}");
        assert!(d.draw.items.is_empty());
    }

    /// C24: each mesh is drawn once, in one role; a fallback never serves a
    /// tile that is drawn as itself.
    #[test]
    fn each_mesh_is_drawn_once_in_one_role() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let kids = children(root);
        r.settle(&drawn(&[root, kids[0]]), 10);
        let d = r.step(&drawn(&kids));
        assert!(!d.draw.items.is_empty(), "{RED}");
        let meshes: Vec<_> = d.draw.items.iter().map(|i| i.mesh).collect();
        let mut sorted = meshes.clone();
        sorted.dedup();
        assert_eq!(meshes, sorted);
        for i in d.draw.items.iter().filter(|i| i.role == Role::Fallback) {
            assert!(i.serves.iter().all(|s| !d.draw.draws(*s)));
        }
    }

    /// I10, S3 (M3.1): a drawn tile's drape follows its need, both ways.
    #[test]
    fn a_drawn_tiles_drape_follows_its_need_both_ways() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        for level in [3, 6, 2, 5] {
            let d = r.settle(&drawn_draped(&[a], level), 20);
            let worn = d.draw.get(mesh(a)).and_then(base_drape).expect(RED);
            assert!(
                worn.level.abs_diff(level) <= 1,
                "need {level}, worn {}",
                worn.level
            );
            assert_eq!(d.stats.underdraped, 0);
        }
    }

    /// P5.1: a need widened by a resize or a rotation covers its new tiles
    /// in the step it widens, by a fallback on the nearest drawable
    /// ancestor, while what was drawn stays drawn.
    #[test]
    fn a_widened_need_covers_its_new_tiles_by_fallback_in_the_same_step() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let kids = children(root);
        let mut narrow = drawn(&[kids[0]]);
        narrow.ancestors.push((root, need_of_tile(root)));
        r.settle(&narrow, 20);
        let mut wide = drawn(&kids);
        wide.ancestors.push((root, need_of_tile(root)));
        let d = r.step(&wide);
        assert_eq!(d.draw.get(mesh(kids[0])).map(|i| i.role), Some(Role::Exact));
        let cover = d.draw.get(mesh(root)).expect(RED);
        assert_eq!(cover.role, Role::Fallback);
        let mut new_tiles = kids[1..].to_vec();
        new_tiles.sort();
        assert_eq!(cover.serves.to_vec(), new_tiles);
        assert_eq!((d.stats.lost, d.stats.fallback), (0, 3));
    }
    /// D-A4, M36: each layer falls back on its own: a tile whose base
    /// drape is drawable wears it, and wears its overlay through the
    /// nearest ancestor that has the overlay — never another layer's drape.
    #[test]
    fn each_layer_falls_back_on_its_own() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let a = children(root)[3];
        // The root wears both layers; `a` then gets its base drape only.
        let mut both = drawn_layered(&[root], 0, &[0, 1]);
        r.settle(&both, 20);
        both = drawn_layered(&[a], 1, &[0]);
        both.ancestors.push((root, layered(root, 0, &[0, 1])));
        r.settle(&both, 20);
        // Now `a` wants both layers at level 1: the overlay's own is not
        // loaded yet.
        let mut need = drawn_layered(&[a], 1, &[0, 1]);
        need.ancestors.push((root, layered(root, 0, &[0, 1])));
        let d = r.step(&need);
        let item = d.draw.get(mesh(a)).expect(RED);
        assert_eq!(item.role, Role::Exact);
        let base = item.drape(LayerId(0)).expect("the base layer worn");
        assert_eq!(base.resource, dl(a, 0, 1));
        let overlay = item.drape(LayerId(1)).expect("the overlay worn");
        assert_eq!(
            overlay.resource,
            dl(root, 1, 0),
            "the overlay's own ancestor"
        );
        assert_ne!(overlay.uv, tuile_budget::UvTransform::IDENTITY);
        assert_eq!(item.drapes.len(), 2, "one drape per layer");
    }

    /// I1 (D-A1), D-A4: on a layer switch the old layer stays worn until
    /// the new one is drawable, then the new one replaces it in one step.
    #[test]
    fn a_layer_switch_keeps_the_old_layer_worn_until_the_new_one_is_drawable() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_layered(&[a], 3, &[0]), 20);
        let switched = drawn_layered(&[a], 3, &[1]);
        let d = r.step(&switched);
        let item = d.draw.get(mesh(a)).expect(RED);
        assert_eq!(
            item.drapes.iter().map(|x| x.resource).collect::<Vec<_>>(),
            vec![dl(a, 0, 3)],
            "the old layer stays worn"
        );
        assert!(d.start.iter().any(|s| s.resource == dl(a, 1, 3)));
        let d = r.settle(&switched, 20);
        let item = d.draw.get(mesh(a)).expect("drawn");
        assert_eq!(
            item.drapes.iter().map(|x| x.resource).collect::<Vec<_>>(),
            vec![dl(a, 1, 3)],
            "the new layer replaced it"
        );
    }
    /// I1 (D-A1), P1.1, M25: the floor's mesh is drawn only with its drape:
    /// a floor mesh whose drape is not drawable is not drawn bare, and the
    /// floor is in only once both are.
    #[test]
    fn the_floor_is_drawn_only_with_its_drape() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(0);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        let need = drawn_draped(&[root], 0);
        r.step(&need);
        r.load_where(|x| x == mesh(root));
        for _ in 0..4 {
            let d = r.step(&need);
            r.upload(&d);
        }
        let d = r.step(&need);
        assert!(!d.draw.draws(root), "{RED}: the floor mesh drawn bare");
        assert_eq!(d.stats.bare, 0);
        assert!(!d.stats.floor_in);
        r.load_where(|x| x == dr(root, 0));
        let d = r.settle(&need, 10);
        let item = d.draw.get(mesh(root)).expect("drawn once dressed");
        assert_eq!(base_drape(item).map(|x| x.resource), Some(dr(root, 0)));
        assert!(d.stats.floor_in);
        assert_eq!(d.stats.bare, 0);
    }

    /// P1.1 (b): no area refines while wanted ground anywhere is lost or
    /// bare: a deep tile whose mesh and drape arrived first is not drawn
    /// while the floor elsewhere is still missing.
    #[test]
    fn nothing_refines_while_wanted_ground_is_lost_or_bare() {
        let mut c = Rig::interactive_config();
        c.pinned_level = Some(1);
        let mut r = Rig::new(c);
        let root = t(0, 0, 0);
        let kids = children(root);
        let mid = children(kids[0])[0];
        let deep = children(mid)[0];
        let need = NeedSet {
            drawn: std::iter::once((deep, draped(deep, 3)))
                .chain(kids[1..].iter().map(|&k| (k, draped(k, 1))))
                .collect(),
            ancestors: vec![
                (root, draped(root, 0)),
                (kids[0], draped(kids[0], 1)),
                (mid, draped(mid, 2)),
            ],
            ..NeedSet::new()
        };
        r.step(&need);
        r.load_where(|x| x.tile() == deep);
        for _ in 0..4 {
            let d = r.step(&need);
            r.upload(&d);
        }
        let d = r.step(&need);
        assert!(d.stats.lost > 0, "{RED}: the floor came in by itself");
        assert!(
            !d.draw.draws(deep),
            "a level-3 tile drawn while {} wanted tiles are lost",
            d.stats.lost
        );
        assert_eq!(d.stats.bare, 0);
    }

    /// P2.1, I1 (D-A1): a refining parent's children appear together, in
    /// one step, each dressed (here in the parent's drape, theirs not yet
    /// loaded), and the parent goes in that step.
    #[test]
    fn refining_children_appear_together_each_with_its_drapes() {
        let mut r = Rig::interactive();
        let p = t(2, 1, 1);
        let kids = children(p);
        r.settle(&drawn_draped(&[p], 2), 20);
        let mut hold = drawn_draped(&[p], 2);
        hold.blockers = kids.iter().map(|&k| (k, draped(k, 3))).collect();
        r.step(&hold);
        r.load_where(|x| matches!(x, ResourceId::Mesh(_)));
        for _ in 0..4 {
            let d = r.step(&hold);
            r.upload(&d);
        }
        let mut refined = drawn_draped(&kids, 3);
        refined.ancestors.push((p, draped(p, 2)));
        let d = r.step(&refined);
        for k in kids {
            let item = d.draw.get(mesh(k)).expect(RED);
            assert_eq!(item.role, Role::Exact);
            let worn = base_drape(item).expect("dressed");
            assert_eq!(worn.resource, dr(p, 2), "in the parent's drape");
        }
        assert!(!d.draw.draws(p), "the parent goes in the same step");
        assert_eq!(d.stats.bare, 0);
    }

    /// P3.1, I1 (D-A1), M35: on a zoom-out the held children go only once
    /// the parent is drawable and dressed: a parent whose mesh arrived
    /// before any drape it could wear does not replace them.
    #[test]
    fn held_children_go_only_once_the_parent_is_drawable_and_dressed() {
        let mut r = Rig::interactive();
        let p = t(2, 1, 1);
        let kids = children(p);
        r.settle(&drawn_draped(&kids, 3), 20);
        let need = drawn_draped(&[p], 2);
        r.step(&need);
        r.load_where(|x| x == mesh(p));
        for _ in 0..4 {
            let d = r.step(&need);
            r.upload(&d);
        }
        let d = r.step(&need);
        assert!(
            r.b.residency().drawable(p),
            "{RED}: the parent's mesh is drawable"
        );
        for k in kids {
            assert_eq!(
                d.draw.get(mesh(k)).map(|i| i.role),
                Some(Role::Held),
                "a held child went before its parent was dressed"
            );
        }
        assert!(!d.draw.draws(p), "the parent drawn bare");
        assert_eq!(d.stats.bare, 0);
        r.load_where(|x| x == dr(p, 2));
        let d = r.settle(&need, 10);
        assert_eq!(d.draw.get(mesh(p)).map(|i| i.role), Some(Role::Exact));
        assert!(kids.iter().all(|&k| !d.draw.draws(k)));
    }
    /// P1.2: a still need never draws coarser than it drew: whatever
    /// arrives, a tile drawn exactly stays drawn with a drape no coarser,
    /// until the need moves.
    #[test]
    fn a_still_need_never_draws_coarser_than_it_drew() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        let kids = children(root);
        let mut need = drawn_draped(&kids, 3);
        need.ancestors.push((root, draped(root, 1)));
        r.settle(&drawn_draped(&[root], 1), 20);
        let mut was: std::collections::BTreeMap<_, u32> = Default::default();
        for k in 0..40 {
            let d = r.step(&need);
            // Arrivals trickle in: one load in two, every other upload.
            if k % 2 == 0 {
                r.load(&d);
            }
            if k % 3 == 0 {
                r.upload(&d);
            }
            for (tile, img) in &was {
                let item = d.draw.get(mesh(*tile)).expect("still drawn");
                assert_eq!(item.role, Role::Exact, "{tile:?} gave way");
                let now = base_drape(item).expect("dressed").level;
                assert!(now >= *img, "{tile:?}: drape {img} → {now}");
            }
            for i in d.draw.items.iter().filter(|i| i.role == Role::Exact) {
                if let Some(x) = base_drape(i) {
                    was.insert(i.mesh.tile(), x.level);
                }
            }
        }
        assert!(!was.is_empty(), "{RED}");
    }
}

mod batch {
    use super::*;

    /// I13: a frame is ready only when every mesh and drape it needs is
    /// drawable, exactly.
    #[test]
    fn a_batch_frame_is_ready_only_when_complete_and_exact() {
        let mut r = Rig::batch();
        let tiles = children(t(1, 0, 0));
        let need = drawn_draped(&tiles, 5);
        let mut ready = None;
        for _ in 0..30 {
            let d = r.step(&need);
            if d.frame_ready {
                ready = Some(d);
                break;
            }
            r.complete(&d);
        }
        let d = ready.expect(RED);
        assert_eq!(d.draw.items.len(), 4);
        for i in &d.draw.items {
            assert_eq!(i.role, Role::Exact);
            assert_eq!(
                base_drape(i).map(|x| x.resource),
                Some(dr(i.mesh.tile(), 5))
            );
        }
    }

    /// I13: a batch frame's drapes are those of what it draws. A tile the
    /// need names while the selection is still settling — its mesh not yet
    /// in, the tile replaced by its children before it is — never has a
    /// drape loaded: batch never cancels a load it started, so a drape
    /// started for it would be read whatever the frame draws, and what a
    /// bake reads would depend on the order its meshes came in.
    #[test]
    fn a_batch_drape_waits_for_the_meshes_the_frame_draws() {
        let mut r = Rig::batch();
        let parent = t(3, 2, 2);
        let first = r.step(&drawn_draped(&[parent], 6));
        assert!(
            first
                .start
                .iter()
                .all(|s| matches!(s.resource, ResourceId::Mesh(_))),
            "a drape started before the frame's meshes were in: {:?}",
            first.start
        );
        // The parent's mesh is not in yet: the need moves to its children.
        let kids = children(parent);
        let need = drawn_draped(&kids, 7);
        let mut started: Vec<ResourceId> = first.start.iter().map(|s| s.resource).collect();
        let mut ready = false;
        for _ in 0..30 {
            let d = r.step(&need);
            started.extend(d.start.iter().map(|s| s.resource));
            if d.frame_ready {
                ready = true;
                break;
            }
            r.complete(&d);
        }
        assert!(ready, "the frame was made");
        assert!(
            !started
                .iter()
                .any(|s| matches!(s, ResourceId::Drape { tile, .. } if *tile == parent)),
            "a drape was loaded for a tile the frame never draws: {started:?}"
        );
        for k in kids {
            assert!(started.contains(&dr(k, 7)), "{k:?} wears its drape");
        }
    }

    /// I13 with the frames ahead: the need's candidates (what the views of the
    /// frames to come select, loaded beside the frame) loads meshes only.
    /// A frame ahead's selection is still settling, and batch never cancels
    /// a load it started, so a drape asked for it would be read whatever
    /// that frame draws; its drapes are asked when it is the frame. And the
    /// candidates' meshes, never drawn by this frame, do not hold the frame's own
    /// drapes back.
    #[test]
    fn a_batch_candidate_loads_meshes_only_and_holds_no_drape_back() {
        let mut r = Rig::batch();
        let here = t(3, 2, 2);
        let ahead = t(3, 4, 4);
        let mut need = drawn_draped(&[here], 6);
        need.candidates.push((ahead, posed(draped(ahead, 6))));
        let first = r.step(&need);
        assert!(
            first
                .start
                .iter()
                .all(|s| matches!(s.resource, ResourceId::Mesh(_))),
            "a drape started before the frame's meshes were in: {:?}",
            first.start
        );
        // The frame's mesh lands; the candidate's stays in flight.
        r.load_where(|res| res == mesh(here));
        let mut started: Vec<ResourceId> = first.start.iter().map(|s| s.resource).collect();
        for _ in 0..10 {
            let d = r.step(&need);
            started.extend(d.start.iter().map(|s| s.resource));
            r.load_where(|res| matches!(res, ResourceId::Drape { .. }) || res == mesh(here));
            r.upload(&d);
        }
        assert!(
            started.contains(&mesh(ahead)),
            "the candidate's mesh was loaded ahead"
        );
        assert!(
            started.contains(&dr(here, 6)),
            "the candidate's mesh in flight held the frame's drape back: {started:?}"
        );
        // The candidate's mesh lands too: still no drape for it.
        r.load_where(|res| res == mesh(ahead));
        for _ in 0..10 {
            let d = r.step(&need);
            started.extend(d.start.iter().map(|s| s.resource));
            r.complete(&d);
        }
        assert!(
            !started
                .iter()
                .any(|s| matches!(s, ResourceId::Drape { tile, .. } if *tile == ahead)),
            "a drape was asked for a frame ahead: {started:?}"
        );
    }

    /// I13: what a batch frame reads does not depend on the order its loads
    /// come back in. A stand-in for the traversal refines a tile once its
    /// mesh is in — holding it, its four children waited on, until they all
    /// are — as terrain is revealed pass by pass. Loads come back one at a
    /// time (a bake at one fetch in flight), in six orders. Every order reads
    /// the same drapes, and those are exactly the drapes the frame wears:
    /// batch never cancels a load it started, so a drape started for a pass
    /// the selection settles past is read anyway, and whether one is would
    /// depend on the order the meshes land in.
    #[test]
    fn a_batch_frame_reads_the_same_drapes_whatever_order_its_loads_land_in() {
        use std::cmp::Reverse;
        use std::collections::{BTreeMap, BTreeSet};
        use tuile_budget::{Generation, TileId};

        type Pick = fn(&BTreeMap<ResourceId, Generation>) -> ResourceId;
        let first: Pick = |p| *p.keys().next().expect("pending");
        let last: Pick = |p| *p.keys().next_back().expect("pending");
        let meshes_first: Pick = |p| {
            *p.keys()
                .find(|r| matches!(r, ResourceId::Mesh(_)))
                .or_else(|| p.keys().next())
                .expect("pending")
        };
        let drapes_first: Pick = |p| {
            *p.keys()
                .find(|r| matches!(r, ResourceId::Drape { .. }))
                .or_else(|| p.keys().next())
                .expect("pending")
        };
        let finest_first: Pick = |p| {
            *p.keys()
                .max_by_key(|r| (r.tile().terrain_coord().0, Reverse(**r)))
                .expect("pending")
        };
        let coarsest_first: Pick = |p| {
            *p.keys()
                .min_by_key(|r| (r.tile().terrain_coord().0, **r))
                .expect("pending")
        };
        let roots = [t(3, 2, 2), t(3, 4, 4)];
        let level = |tile: TileId| tile.terrain_coord().0 + 3;
        // The pass: a root whose mesh is not in is drawn; one whose mesh is
        // in is held, its children waited on, until every child's is in;
        // then the children are drawn.
        let pass = |loaded: &BTreeSet<ResourceId>| {
            let mut need = NeedSet::new();
            for root in roots {
                let kids = children(root);
                let wear = |k: &TileId| (*k, draped(*k, level(*k)));
                if !loaded.contains(&mesh(root)) {
                    need.drawn.push(wear(&root));
                } else if kids.iter().all(|k| loaded.contains(&mesh(*k))) {
                    need.drawn.extend(kids.iter().map(wear));
                } else {
                    need.drawn.push(wear(&root));
                    need.blockers.extend(kids.iter().map(wear));
                }
            }
            need
        };
        let orders: [(&str, Pick); 6] = [
            ("in order", first),
            ("in reverse", last),
            ("meshes first", meshes_first),
            ("drapes first", drapes_first),
            ("finest first", finest_first),
            ("coarsest first", coarsest_first),
        ];
        // Without a floor, and with the roots in it: a floor tile's own
        // drape is read whatever the order, the finer one it asks for while
        // a pass draws it is not.
        for pinned in [None, Some(3)] {
            let mut read: Vec<(&str, BTreeSet<ResourceId>)> = Vec::new();
            for (name, pick) in orders {
                // Slots saturated, as behind one fetch in flight: which
                // drapes find one while a pass still draws a tile then turns
                // on the order. Two drape slots, one per root, so the
                // floor's own drapes never wait on each other.
                let mut c = BudgetConfig::batch();
                c.pinned_level = pinned;
                c.max_in_flight[Class::TerrainMesh] = 1;
                c.max_in_flight[Class::Drape] = 2;
                let mut r = Rig::new(c);
                let mut loaded = BTreeSet::new();
                let mut started = BTreeSet::new();
                let mut worn = None;
                for _ in 0..200 {
                    let d = r.step(&pass(&loaded));
                    started.extend(
                        d.start
                            .iter()
                            .map(|s| s.resource)
                            .filter(|r| matches!(r, ResourceId::Drape { .. })),
                    );
                    if d.frame_ready {
                        worn = Some(
                            d.draw
                                .items
                                .iter()
                                .flat_map(|i| i.drapes.iter().map(|x| x.resource))
                                .collect::<BTreeSet<_>>(),
                        );
                        break;
                    }
                    r.upload(&d);
                    // One load comes back.
                    if !r.pending.is_empty() {
                        let done = pick(&r.pending);
                        let gen = r.pending.remove(&done).expect("pending");
                        r.b.on_loaded(done, gen, est(done));
                        loaded.insert(done);
                    }
                }
                let worn = worn.unwrap_or_else(|| {
                    panic!("{name}, floor {pinned:?}: the frame was never made")
                });
                let kids: BTreeSet<ResourceId> = roots
                    .iter()
                    .flat_map(|root| children(*root))
                    .map(|k| dr(k, level(k)))
                    .collect();
                assert_eq!(
                    worn, kids,
                    "{name}, floor {pinned:?}: the frame wears its children's drapes"
                );
                let floor: BTreeSet<ResourceId> = match pinned {
                    Some(p) => roots.iter().map(|root| dr(*root, p)).collect(),
                    None => BTreeSet::new(),
                };
                let expected: BTreeSet<ResourceId> = worn.union(&floor).copied().collect();
                assert_eq!(
                    started, expected,
                    "{name}, floor {pinned:?}: a drape was read that neither the frame \
                     nor the floor wears"
                );
                read.push((name, started));
            }
            for (name, drapes) in &read[1..] {
                assert_eq!(
                    drapes, &read[0].1,
                    "{name}, floor {pinned:?}: other drapes read than in order"
                );
            }
        }
    }

    /// I13: under Batch, the traversal sees loaded content as resident, so
    /// terrain selection does not wait on uploads.
    #[test]
    fn batch_residency_is_loaded_and_interactive_residency_is_drawable() {
        for (mut r, after_load) in [(Rig::batch(), true), (Rig::interactive(), false)] {
            let a = t(3, 2, 2);
            let d = r.step(&drawn(&[a]));
            r.load(&d);
            r.step(&drawn(&[a]));
            assert_eq!(r.b.residency().resident(a), after_load, "{RED}");
        }
    }

    /// I13: `release_beyond` keeps what the last frame needed and is
    /// deterministic.
    #[test]
    fn release_beyond_keeps_the_last_frame_and_is_deterministic() {
        let run = || {
            let mut r = Rig::batch();
            let one: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
            let two: Vec<_> = (2..6).map(|x| t(3, x, 0)).collect();
            r.settle(&drawn(&one), 20);
            r.settle(&drawn(&two), 20);
            (r.b.release_beyond(Bytes::ZERO), two)
        };
        let (a, two) = run();
        let (b, _) = run();
        assert_eq!(a.gpu, vec![mesh(t(3, 0, 0)), mesh(t(3, 1, 0))], "{RED}");
        assert_eq!(a, b);
        assert!(two.iter().all(|t| !a.gpu.contains(&mesh(*t))));
    }

    /// I13: what a release between frames lets go of, it lets go of whole —
    /// the decoded copy with the GPU's. A batch's decoded target is
    /// unbounded, so a copy left in the decoded tier would never go, and an
    /// in-process consumer's copy is the very allocation the decoded copy
    /// shares: releasing one and keeping the other bounds nothing.
    #[test]
    fn release_beyond_lets_go_of_the_decoded_copy_too() {
        let mut r = Rig::batch();
        let one: Vec<_> = (0..4).map(|x| t(3, x, 0)).collect();
        let two: Vec<_> = (2..6).map(|x| t(3, x, 0)).collect();
        r.settle(&drawn(&one), 20);
        r.settle(&drawn(&two), 20);
        let before = r.b.ledger().decoded;
        let released = r.b.release_beyond(Bytes::ZERO);
        assert!(!released.gpu.is_empty(), "{RED}");
        assert_eq!(released.decoded, released.gpu, "{RED}");
        for gone in &released.gpu {
            let held = r.b.resource(*gone).map_or(Bytes::ZERO, |v| v.decoded);
            assert_eq!(held, Bytes::ZERO, "{gone:?} kept its decoded copy");
        }
        assert!(r.b.ledger().decoded < before, "{RED}");
        // What the last frame needed keeps both.
        for kept in &two {
            assert!(r
                .b
                .resource(mesh(*kept))
                .is_some_and(|v| v.decoded > Bytes::ZERO));
        }
    }

    /// I13, D1: a Batch failure ends the session.
    #[test]
    fn a_batch_failure_ends_the_session() {
        let mut r = Rig::batch();
        let a = t(3, 2, 2);
        let s = *r.step(&drawn(&[a])).start.first().expect(RED);
        r.b.on_failed(mesh(a), s.gen, Failure::Transient);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.fatal, Some(SessionError::LoadFailed(mesh(a))));
        assert!(!d.frame_ready);
    }

    /// The end of a session names the resource that ended it, so the
    /// runtime can report it to the client.
    #[test]
    fn an_end_of_session_names_its_resource() {
        let mut r = Rig::batch();
        let a = t(3, 2, 2);
        let s = *r.step(&drawn(&[a])).start.first().expect(RED);
        r.b.on_failed(mesh(a), s.gen, Failure::Transient);
        let d = r.step(&drawn(&[a]));
        let fatal = d.fatal.expect(RED);
        assert_eq!(fatal.resource(), Some(mesh(a)), "{RED}");
    }
}

mod failures {
    use super::*;

    /// D1, C17: an interactive failure is retried after a doubling backoff.
    #[test]
    fn an_interactive_failure_is_retried_with_doubling_backoff() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let need = drawn(&[a]);
        let mut starts = Vec::new();
        for _ in 0..400 {
            let at = r.now;
            let d = r.step(&need);
            for s in &d.start {
                starts.push(at);
                r.b.on_failed(s.resource, s.gen, Failure::Transient);
            }
        }
        assert!(starts.len() >= 3, "{RED}");
        let gap1 = starts[1].since(starts[0]);
        let gap2 = starts[2].since(starts[1]);
        assert!(
            gap1 >= Micros::from_millis(500) && gap1 < Micros::from_millis(550),
            "{gap1:?}"
        );
        assert!(
            gap2 >= Micros::from_millis(1_000) && gap2 < Micros::from_millis(1_050),
            "{gap2:?}"
        );
    }

    /// D1, I1: a failed tile keeps its fallback drawn.
    #[test]
    fn a_failed_tile_keeps_its_fallback_drawn() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let kid = children(root)[2];
        for _ in 0..120 {
            let d = r.step(&drawn(&[kid]));
            for s in &d.start {
                r.b.on_failed(s.resource, s.gen, Failure::Permanent);
            }
            assert_eq!(d.stats.lost, 0, "{RED}");
            assert_eq!(d.draw.get(mesh(root)).map(|i| i.role), Some(Role::Fallback));
        }
    }

    /// D1: a permanent failure waits the full backoff.
    #[test]
    fn a_permanent_failure_waits_the_full_backoff() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let s = *r.step(&drawn(&[a])).start.first().expect(RED);
        r.b.on_failed(mesh(a), s.gen, Failure::Permanent);
        let ds = r.idle_for(&drawn(&[a]), Micros::from_secs(29));
        assert!(!started(&ds, mesh(a)));
        let ds = r.idle_for(&drawn(&[a]), Micros::from_secs(2));
        assert!(started(&ds, mesh(a)));
    }

    /// C17: a failure holds no slot.
    #[test]
    fn a_failure_holds_no_slot() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let (a, b) = (t(3, 0, 0), t(3, 1, 0));
        let mut need = drawn(&[a, b]);
        need.drawn[0].1.sse_excess = 5.0;
        let s = *r.step(&need).start.first().expect(RED);
        assert_eq!(s.resource, mesh(a));
        r.b.on_failed(mesh(a), s.gen, Failure::Transient);
        let d = r.step(&need);
        assert_eq!(d.start.first().map(|s| s.resource), Some(mesh(b)));
    }
}

mod determinism {
    use super::*;

    fn script(shuffle: bool) -> Vec<u64> {
        let mut r = Rig::interactive();
        let mut out = Vec::new();
        for step in 0u64..200 {
            let x = step / 20;
            let mut tiles: Vec<_> = (0..4).map(|k| t(4, x + k, (step / 50) % 4)).collect();
            if shuffle {
                tiles.reverse();
            }
            let mut need = drawn_draped(&tiles, 6);
            if shuffle {
                need.drawn.rotate_left(1);
            }
            let d = r.step(&need);
            out.push(d.digest());
            if step % 3 != 0 {
                r.complete(&d);
            }
        }
        out
    }

    /// I12, C25: the same inputs give the same decision stream, bit for bit.
    #[test]
    fn the_same_inputs_give_the_same_digest_stream() {
        let a = script(false);
        assert!(a.windows(2).any(|w| w[0] != w[1]), "{RED}: nothing decided");
        assert_eq!(a, script(false));
    }

    /// A step written into the step before's decisions (`decide_into`, the
    /// buffers kept and overwritten in place: lists, the plan's groups, the
    /// draw set's items with their drapes and tiles served) decides exactly
    /// what a step into fresh decisions does — statistics included — over a
    /// script whose view, and so the number of items and groups, grows and
    /// shrinks. Red with the buffers not emptied first, or the draw set's
    /// items beyond this step's kept.
    #[test]
    fn a_step_into_the_last_decisions_is_the_step_into_fresh_ones() {
        let (mut fresh, mut reused) = (Rig::interactive(), Rig::interactive());
        reused.reuse = Some(Decisions::default());
        let mut differed = 0;
        for step in 0u64..160 {
            // Four tiles, then eight, then two, drifting east.
            let x = step / 20;
            let n = [4usize, 8, 2, 6][(step / 40) as usize % 4];
            let tiles: Vec<_> = (0..n as u64).map(|k| t(4, x + k, 1 + k % 3)).collect();
            let need = drawn_draped(&tiles, 6);
            let (a, b) = (fresh.step(&need), reused.step(&need));
            assert_eq!(a, b, "{RED}: step {step}");
            differed += usize::from(step > 0 && a.draw.items.len() != n);
            if step % 3 != 0 {
                fresh.complete(&a);
                reused.complete(&b);
            }
        }
        assert!(differed > 0, "the draw set never changed size");
    }

    /// I12, C11: the decisions do not depend on the order of the need.
    #[test]
    fn the_decisions_do_not_depend_on_the_order_of_the_need() {
        let a = script(false);
        assert!(a.windows(2).any(|w| w[0] != w[1]), "{RED}: nothing decided");
        assert_eq!(a, script(true));
    }

    /// Engineering bar: a non-finite float counts as zero and is reported.
    #[test]
    fn a_non_finite_need_counts_as_zero_and_is_reported() {
        let a = t(3, 2, 2);
        let mut bad = drawn(&[a]);
        bad.drawn[0].1.sse_excess = f32::NAN;
        let mut zero = drawn(&[a]);
        zero.drawn[0].1.sse_excess = 0.0;
        let (mut r1, mut r2) = (Rig::interactive(), Rig::interactive());
        let (d1, d2) = (r1.step(&bad), r2.step(&zero));
        assert_eq!(d1.stats.rejected_inputs, 1, "{RED}");
        assert_eq!(d1.digest(), d2.digest());
    }
}

mod bounded {
    use super::*;

    /// I7, S2 (M2.5): tracked state stays bounded by what is needed and
    /// resident, however long the session.
    #[test]
    fn tracked_state_stays_bounded_over_a_long_pan() {
        let mut r = Rig::new(small(8));
        let mut peak = 0;
        for x in 0..512u64 {
            let tiles = [t(9, x, 100), t(9, x, 101)];
            let d = r.settle(&drawn(&tiles), 6);
            let resident = Class::ALL
                .iter()
                .map(|&c| d.stats.gpu[c].0 / MESH.0)
                .sum::<u64>() as usize;
            assert!(
                r.b.tracked() <= 4 * (resident + 2) + 16,
                "{}",
                r.b.tracked()
            );
            peak = peak.max(r.b.tracked());
        }
        assert!(peak > 0, "{RED}");
    }
}

mod stats {
    use super::*;

    /// C28: the stats report bytes per class against the target.
    #[test]
    fn the_stats_report_bytes_per_class_against_the_target() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let d = r.settle(&drawn_draped(&[a], 4), 10);
        assert_eq!(d.stats.gpu[Class::TerrainMesh], MESH, "{RED}");
        assert_eq!(d.stats.gpu[Class::Drape], drape());
        assert_eq!(d.stats.target, Rig::interactive_config().target);
        assert_eq!(d.stats.sse_scale_milli, 1_000);
    }

    /// The acceptance of the eviction/prefetch decider (spec §9.1, #251's
    /// measurement): a tile whose need moved up one level while it wore the
    /// level before — a camera approaching the ground a level at a time,
    /// then stopping — reaches its need within two seconds of rest, and
    /// stays there.
    #[test]
    fn a_tile_approached_a_level_at_a_time_reaches_its_need_within_two_seconds_of_rest() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        // The finer drape is in the local store, so no stand-in takes its
        // place (that rule is `fix/budget-standin-under-relaxation`'s): what
        // is left is the want's own ±1 tolerance.
        r.settle(&drawn_draped(&[a], 3), 20);
        r.store.0.insert(dr(a, 4));
        let need = drawn_draped(&[a], 4);
        let rest = r.now;
        let mut d = r.step(&need);
        while r.now.since(rest) < Micros::from_secs(2) {
            r.complete(&d);
            d = r.step(&need);
        }
        assert_eq!(
            d.stats.deficit.under_tiles(),
            0,
            "{RED}: a tile is still a level under its need two seconds after rest"
        );
        for _ in 0..120 {
            r.complete(&d);
            d = r.step(&need);
            assert_eq!(d.stats.deficit.under_tiles(), 0, "it stays at its need");
        }
    }

    /// The deficit's dwell is priced by the restore cost measured, and a
    /// tile waiting on it is read again when that price moves: measured
    /// over a network slow enough that a level under the need waits hours,
    /// then over a fast one, the tile reaches its need within two seconds,
    /// not when the slow price said.
    #[test]
    fn a_tile_waiting_on_its_deficit_is_read_again_when_the_network_measures_faster() {
        use tuile_budget::{Measured, TierSample};
        let network = |interval: u64, latency_us: u32| Measured {
            interval,
            network: TierSample {
                latency_us,
                bytes_per_ms: 0,
                failures_permille: 0,
                samples: 20,
            },
            ..Measured::default()
        };
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        // Over an hour a round trip: a level under the need waits far
        // longer than this test runs.
        r.b.measure(network(1, 4_000_000_000));
        r.settle(&drawn_draped(&[a], 3), 20);
        r.store.0.insert(dr(a, 4));
        let need = drawn_draped(&[a], 4);
        let rest = r.now;
        let mut d = r.step(&need);
        while r.now.since(rest) < Micros::from_secs(2) {
            r.complete(&d);
            d = r.step(&need);
        }
        assert_eq!(
            d.stats.deficit.under_tiles(),
            1,
            "the slow price holds the tile a level under its need"
        );
        // A fast network, measured a minute at a time: the smoothed price
        // falls under a second within five minutes, hours before the slow
        // price's time.
        let fast = r.now;
        let dt = r.dt;
        r.dt = Micros::from_secs(60);
        for i in 0..5 {
            r.b.measure(network(2 + i, 1_000));
            r.complete(&d);
            d = r.step(&need);
        }
        r.dt = dt;
        let remote = r.b.restore_costs().remote;
        assert!(
            remote < Micros::from_secs(1),
            "the fast network is measured: {remote:?}"
        );
        let measured = r.now;
        while r.now.since(measured) < Micros::from_secs(2) {
            r.complete(&d);
            d = r.step(&need);
        }
        assert_eq!(
            d.stats.deficit.under_tiles(),
            0,
            "{RED}: a level under its need {} s after the fast network was measured",
            r.now.since(fast).0 / 1_000_000
        );
    }

    /// A draped need of `tiles` at the footprint ratio `ratio`: the ideal
    /// level is `ceil(log2 ratio)`.
    fn drawn_at_ratio(tiles: &[tuile_budget::TileId], ratio: f64) -> NeedSet {
        let fp = tuile_budget::TexelFootprint::new(1.0e6 / ratio, 1.0, 1.0e6, 1.0, 1.0)
            .expect("a valid footprint");
        NeedSet {
            drawn: tiles
                .iter()
                .map(|&a| {
                    (
                        a,
                        need(a).with_imagery(tuile_budget::ImageryNeed::base(fp, 22)),
                    )
                })
                .collect(),
            ..NeedSet::default()
        }
    }

    /// The deficit's dwell counts from the last change of a tile's level,
    /// not of its place: under a camera that never stops — the long tail of
    /// an eased zoom — a tile a level under its need reaches it all the
    /// same, within two seconds.
    #[test]
    fn a_tile_a_level_under_its_need_reaches_it_while_the_camera_moves() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 3), 20);
        let began = r.now;
        // Ever closer, and level 4 all the way: past level 3's hysteresis
        // (2^3·√2 ≈ 11.3) and short of level 5.
        let need = |r: &Rig| {
            let s = r.now.since(began).0 as f64 / 1e6;
            drawn_at_ratio(&[a], 12. + 1.5 * s)
        };
        let mut d = r.step(&need(&r));
        assert_eq!(d.stats.deficit.under_tiles(), 1, "a level under its need");
        while r.now.since(began) < Micros::from_secs(2) {
            r.complete(&d);
            d = r.step(&need(&r));
        }
        let worn = d.draw.get(mesh(a)).and_then(base_drape).map(|w| w.resource);
        assert_eq!(
            worn,
            Some(dr(a, 4)),
            "{RED}: it waits for the camera to stop"
        );
    }

    /// A tile whose replacement is loading — its children wait as the
    /// blockers of its swap — serves only until they land: its own level,
    /// a level over the drape it wears, is not worth its restore for that
    /// time (spec §5.3), however long it has needed it.
    #[test]
    fn a_tile_whose_replacement_is_loading_does_not_fetch_its_own_level() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 3), 20);
        let kids = children(a);
        let need = NeedSet {
            blockers: kids.iter().map(|&k| (k, need(k))).collect(),
            ..drawn_at_ratio(&[a], 12.)
        };
        let began = r.now;
        let mut d = r.step(&need);
        assert_eq!(d.stats.deficit.under_tiles(), 1, "a level under its need");
        while r.now.since(began) < Micros::from_secs(2) {
            assert!(
                !d.start.iter().any(|s| s.resource == dr(a, 4))
                    && !d.deliver.iter().any(|(x, _)| *x == dr(a, 4)),
                "{RED}: its own level fetched while its children load"
            );
            // Its children's loads stay in flight: the swap waits.
            r.load_where(|x| x.tile() == a);
            r.upload(&d);
            d = r.step(&need);
        }
    }

    /// And a tile whose level moves is not fetched at every one: its dwell
    /// begins again.
    #[test]
    fn a_tile_whose_level_keeps_moving_is_not_fetched_at_every_one() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 4), 20);
        // Back and forth between levels 5 and 4, past the hysteresis both
        // ways, ten times a second for two seconds.
        for i in 0..20 {
            let need = drawn_at_ratio(&[a], if i % 2 == 0 { 30. } else { 9. });
            let until = r.now.plus(Micros::from_millis(100));
            while r.now < until {
                let d = r.step(&need);
                let finer = d.start.iter().any(|s| s.resource == dr(a, 5));
                assert!(!finer, "{RED}: fetched for a tenth of a second");
                r.complete(&d);
            }
        }
    }

    /// The mirror of the approach above, on a zoom-out (`T11 · I12→11` on
    /// the viewer's labels): a tile whose need moved down one level while
    /// it wore the level before — the hysteresis gives the coarser level
    /// only once the camera is past it — wears a drape one level finer than
    /// its need. The imagery being another acquisition per level, that is a
    /// patch of another colour: far under every memory limit, its own level
    /// is loaded within two seconds of rest, and it stays there.
    #[test]
    fn a_tile_worn_a_level_over_its_need_comes_back_to_its_own_level_after_rest() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 4), 20);
        // Ratio 5: ideal level 3, under level 4's hysteresis (2^3/√2 ≈ 5.66).
        let need = drawn_at_ratio(&[a], 5.0);
        let rest = r.now;
        let mut d = r.step(&need);
        while r.now.since(rest) < Micros::from_secs(2) {
            r.complete(&d);
            d = r.step(&need);
        }
        let worn = d.draw.get(mesh(a)).and_then(base_drape).map(|w| w.resource);
        assert_eq!(
            d.stats.deficit.imagery_over_tiles, 0,
            "{RED}: the tile still wears {worn:?}, a level over its need, two seconds after rest"
        );
        assert_eq!(worn, Some(dr(a, 3)), "it wears its own level");
        for _ in 0..120 {
            r.complete(&d);
            d = r.step(&need);
            assert_eq!(
                d.stats.deficit.imagery_over_tiles, 0,
                "it stays at its need"
            );
            assert_eq!(d.stats.deficit.under_tiles(), 0, "and not under it");
        }
    }

    /// A drape worn one level finer than its need is wanted at its own,
    /// coarser level the step the pressure leaves `Normal` (coarser is
    /// lighter), not after the deficit's dwell: the change of pressure
    /// reads again the tiles whose wants read it.
    #[test]
    fn a_drape_worn_finer_than_its_need_is_wanted_coarser_the_step_the_pressure_rises() {
        use tuile_budget::{Measured, TierSample};
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        // Over an hour a round trip: the deficit's dwell is hours, far
        // longer than this test runs.
        r.b.measure(Measured {
            interval: 1,
            network: TierSample {
                latency_us: 4_000_000_000,
                bytes_per_ms: 0,
                failures_permille: 0,
                samples: 20,
            },
            ..Measured::default()
        });
        r.settle(&drawn_draped(&[a], 4), 20);
        // Ratio 5: ideal level 3, under level 4's hysteresis (2^3/√2 ≈ 5.66).
        let need = drawn_at_ratio(&[a], 5.0);
        let own = |d: &Decisions| d.start.iter().any(|s| s.resource == dr(a, 3));
        for _ in 0..30 {
            let d = r.step(&need);
            assert!(!own(&d), "the dwell holds the tile's own level");
            assert_eq!(d.stats.deficit.imagery_over_tiles, 1, "worn a level over");
            r.complete(&d);
        }
        r.b.set_pressure(Pressure::Warning);
        let d = r.step(&need);
        assert!(
            own(&d),
            "{RED}: the step the pressure rose did not start the tile's own level"
        );
    }

    /// `BudgetStats::reread_pressure` counts the tiles read again because
    /// the pressure crossed `Normal`, on the step it does and on no other:
    /// a drape worn finer than its need reads the pressure, so its tile is
    /// counted the step the pressure leaves `Normal`, not the step after,
    /// and not at all when it moves from `Warning` to `Critical`. Red with
    /// the readers left uncounted (the first count 0), counted on every step
    /// under pressure (the second), or on every change of pressure (the
    /// change under `Normal`).
    #[test]
    fn the_pressures_readers_are_counted_the_step_it_crosses_normal() {
        use tuile_budget::{Measured, TierSample};
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        // The deficit's dwell is hours: the finer drape stays worn.
        r.b.measure(Measured {
            interval: 1,
            network: TierSample {
                latency_us: 4_000_000_000,
                bytes_per_ms: 0,
                failures_permille: 0,
                samples: 20,
            },
            ..Measured::default()
        });
        r.settle(&drawn_draped(&[a], 4), 20);
        let need = drawn_at_ratio(&[a], 5.0);
        for _ in 0..30 {
            let d = r.step(&need);
            assert_eq!(d.stats.reread_pressure, 0, "no change of pressure yet");
            r.complete(&d);
        }
        let mut change = |p: Pressure| {
            r.b.set_pressure(p);
            let d = r.step(&need);
            r.complete(&d);
            let first = d.stats.reread_pressure;
            let d = r.step(&need);
            r.complete(&d);
            (first, d.stats.reread_pressure)
        };
        let (first, after) = change(Pressure::Warning);
        assert!(
            first > 0,
            "{RED}: the pressure left Normal, no reader counted"
        );
        assert_eq!(after, 0, "{RED}: counted again the step after");
        assert_eq!(change(Pressure::Critical), (0, 0), "{RED}: under Normal");
    }

    /// The switch from the finer drape to the tile's own level never leaves
    /// a step without a drawable drape (I1, never black ground): the finer
    /// one is worn until the own level is drawable, the own level from the
    /// first step it is. Its load is a drape refinement's, never a hole's.
    #[test]
    fn the_switch_from_a_finer_drape_to_its_own_level_never_leaves_the_tile_bare() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 4), 20);
        let need = drawn_at_ratio(&[a], 5.0);
        let rest = r.now;
        let (mut wore_finer, mut wore_own) = (false, false);
        let mut d = r.step(&need);
        let mut before: Option<Decisions> = None;
        while r.now.since(rest) < Micros::from_secs(4) {
            assert_eq!(d.stats.bare, 0, "{RED}: drawn bare");
            let worn = d.draw.get(mesh(a)).and_then(base_drape).map(|w| w.resource);
            let own_drawable =
                r.b.resource(dr(a, 3))
                    .is_some_and(|v| v.state == ResourceState::Drawable);
            if let Some(u) = r.b.resource(dr(a, 3)).and_then(|v| v.urgency) {
                assert_eq!(u, Urgency::Drape, "{RED}: a refinement's urgency");
            }
            match worn {
                Some(w) if w == dr(a, 4) => {
                    assert!(!wore_own, "{RED}: back to the finer drape");
                    assert!(!own_drawable, "{RED}: the own level drawable, not worn");
                    wore_finer = true;
                }
                Some(w) if w == dr(a, 3) => wore_own = true,
                other => panic!("{RED}: the tile wears {other:?}"),
            }
            // Loads complete at once, uploads a step late: the finer drape
            // is worn in between.
            r.load(&d);
            if let Some(b) = before.take() {
                r.upload(&b);
            }
            before = Some(d);
            d = r.step(&need);
        }
        assert!(wore_finer, "{RED}: the finer drape was never worn");
        assert!(wore_own, "{RED}: the own level was never worn");
    }

    /// C28, audit: completed loads land in the latency histogram.
    #[test]
    fn completed_loads_land_in_the_latency_histogram() {
        let mut r = Rig::interactive();
        r.dt = Micros::from_millis(100);
        let a = t(3, 2, 2);
        let d = r.step(&drawn(&[a]));
        r.load(&d);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.stats.completed, 1, "{RED}");
        let mut want = [0; tuile_budget::stats::LATENCY_BUCKETS];
        want[7] = 1; // 100 ms ∈ [64, 128)
        assert_eq!(d.stats.latency_ms, want);
    }

    /// C28, B-anti-pattern: evict-then-request is counted as thrash.
    #[test]
    fn evict_then_request_is_counted_as_thrash() {
        let mut r = Rig::new(small(1));
        let (a, b) = (t(3, 0, 0), t(3, 5, 5));
        r.settle(&drawn(&[a]), 10);
        r.settle(&drawn(&[b]), 10);
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.stats.thrash, 1, "{RED}");
    }

    /// I14, review of Checkpoint B: an evicted resource read back from a
    /// local store is a demotion paying off, not thrash; only the network
    /// counts as thrash.
    #[test]
    fn a_local_reread_after_eviction_is_not_thrash() {
        let mut r = Rig::new(small(1));
        let (a, b) = (t(3, 0, 0), t(3, 5, 5));
        r.settle(&drawn(&[a]), 10);
        r.settle(&drawn(&[b]), 10);
        assert!(!r.b.residency().drawable(a), "a was evicted");
        r.store.0.insert(mesh(a));
        let d = r.step(&drawn(&[a]));
        assert_eq!(d.start.first().map(|s| s.source), Some(Source::Local));
        assert_eq!((d.stats.thrash, d.stats.rereads), (0, 1));
    }

    /// I3, C28: convergence is reported once everything is exact and idle.
    #[test]
    fn convergence_is_reported_once_everything_is_exact_and_idle() {
        let mut r = Rig::interactive();
        let tiles = children(t(1, 1, 1));
        let need = drawn_draped(&tiles, 4);
        let first = r.step(&need);
        assert!(!first.stats.converged);
        let d = r.settle(&need, 20);
        assert!(d.stats.converged, "{RED}");
        assert_eq!(d.stats.underdraped, 0);
        assert_eq!(d.stats.imagery_over_terrain[4 - 2 + 8], 4);
    }

    /// C28, audit: cancel and complete are counted, for the still-camera
    /// ratio.
    #[test]
    fn cancels_and_completions_are_counted() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 2;
        let mut r = Rig::new(c);
        let (a, b, x, y) = (t(3, 0, 0), t(3, 1, 0), t(3, 4, 4), t(3, 5, 5));
        let d = r.step(&drawn(&[a, b]));
        for s in d.start.iter().filter(|s| s.resource == mesh(a)) {
            r.b.on_loaded(s.resource, s.gen, est(s.resource));
        }
        // b left the need; x takes the free slot, y b's: one exchange.
        let ds = r.idle_for(&drawn(&[a, x, y]), Micros::from_secs(1));
        let completed: u32 = ds.iter().map(|d| d.stats.completed).sum();
        let cancelled: u32 = ds.iter().map(|d| d.stats.cancelled).sum();
        assert_eq!((completed, cancelled), (1, 1), "{RED}");
    }

    /// PerClass is what the observer serialises.
    #[test]
    fn per_class_indexes_by_class() {
        let mut p = PerClass::splat(0u32);
        p[Class::Drape] = 7;
        assert_eq!(p.0[Class::Drape.index()], 7);
        assert_eq!(p.iter().filter(|(_, v)| *v == 7).count(), 1);
    }
}

mod hard_limit {
    use super::*;

    fn ceiling(hard_meshes: u64) -> BudgetConfig {
        let mut c = small(1);
        c.hard_limit[Class::TerrainMesh] = Bytes(MESH.0 * hard_meshes);
        c.hard_reserve_percent = 25;
        c
    }

    /// I2, review of Checkpoint A: no delivery ever takes a class beyond its
    /// hard limit, not even a hole's.
    #[test]
    fn no_delivery_ever_crosses_the_hard_limit() {
        let mut r = Rig::new(ceiling(4));
        let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
        let mut exact = 0;
        for _ in 0..60 {
            let d = r.step(&drawn(&tiles));
            assert!(r.b.ledger().gpu[Class::TerrainMesh] <= Bytes(MESH.0 * 4));
            exact = d.stats.exact;
            r.complete(&d);
        }
        // Holes stop at the hard limit less its reserve: three of four.
        assert_eq!(exact, 3, "{RED}");
    }

    /// I8: at the hard limit the relaxation climbs faster than at mere
    /// overflow.
    #[test]
    fn at_the_hard_limit_the_relaxation_climbs_faster() {
        let rise = |hard: u64| {
            let mut r = Rig::new(ceiling(hard));
            let tiles: Vec<_> = (0..8).map(|x| t(3, x, 0)).collect();
            let before = r.settle(&drawn(&tiles), 30).sse_scale_milli;
            let ds = r.idle_for(&drawn(&tiles), Micros::from_secs(1));
            ds.last().map(|d| d.sse_scale_milli).unwrap_or(0) - before
        };
        let overflowing = rise(64);
        let at_ceiling = rise(4);
        assert!(overflowing > 0, "{RED}");
        assert!(
            at_ceiling >= 2 * overflowing,
            "{at_ceiling} vs {overflowing}"
        );
    }

    /// I1, I9: at the ceiling, a coarser parent replacing its drawn children
    /// uses the reserve, so a zoom-out always completes.
    #[test]
    fn a_coarsening_parent_uses_the_reserve_at_the_ceiling() {
        let mut r = Rig::new(ceiling(4));
        let p = t(2, 1, 1);
        let kids = children(p);
        // Three children fill the ceiling less its reserve.
        r.settle(&drawn(&kids[..3]), 30);
        assert_eq!(
            r.b.ledger().gpu[Class::TerrainMesh],
            Bytes(MESH.0 * 3),
            "{RED}"
        );
        let d = r.settle(&drawn(&[p]), 30);
        assert_eq!(d.draw.get(mesh(p)).map(|i| i.role), Some(Role::Exact));
        assert!(r.b.ledger().gpu[Class::TerrainMesh] <= Bytes(MESH.0 * 4));
    }
}

mod acknowledged {
    use super::*;

    /// I1, review of point 2: only acknowledged resources are drawn; a
    /// discarded upload is never drawn and its fallback stays.
    #[test]
    fn a_discarded_upload_is_never_drawn_and_its_fallback_stays() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let kid = children(root)[1];
        let d = r.step(&drawn(&[kid]));
        r.load(&d);
        let d = r.step(&drawn(&[kid]));
        let (_, g) = *d.deliver.first().expect(RED);
        r.b.on_discarded(mesh(kid), g);
        for _ in 0..10 {
            let d = r.step(&drawn(&[kid]));
            assert!(!d.draw.draws(kid));
            assert_eq!(d.draw.get(mesh(root)).map(|i| i.role), Some(Role::Fallback));
            assert_eq!(d.stats.lost, 0);
        }
    }

    /// I1: a delivered, uploaded but unacknowledged resource is not drawn.
    #[test]
    fn an_unacknowledged_upload_is_not_drawn() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let kid = children(root)[2];
        let d = r.step(&drawn(&[kid]));
        r.load(&d);
        let d = r.step(&drawn(&[kid]));
        assert!(!d.upload_plan.items.is_empty(), "{RED}");
        let d = r.step(&drawn(&[kid]));
        assert!(!d.draw.draws(kid));
        assert_eq!(d.draw.get(mesh(root)).map(|i| i.role), Some(Role::Fallback));
    }
}

mod refresh {
    use super::*;

    /// Review of point 7: an epoch change re-requests what is resident, at
    /// the Refresh urgency, and swaps new before old without a hole.
    #[test]
    fn an_epoch_change_refreshes_resident_drapes_without_a_hole() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let need = drawn_draped(&[a], 4);
        r.settle(&need, 10);
        let old = r.b.resource(dr(a, 4)).and_then(|v| v.gen);
        r.b.new_epoch(Class::Drape, None);
        let d = r.step(&need);
        assert!(d.start.iter().any(|s| s.resource == dr(a, 4)), "{RED}");
        assert_eq!(
            r.b.resource(dr(a, 4)).and_then(|v| v.urgency),
            Some(Urgency::Refresh)
        );
        r.complete(&d);
        for _ in 0..10 {
            let d = r.step(&need);
            let worn = d.draw.get(mesh(a)).and_then(base_drape).map(|x| x.resource);
            assert_eq!(worn, Some(dr(a, 4)), "never a hole");
            r.complete(&d);
        }
        let new = r.b.resource(dr(a, 4)).and_then(|v| v.gen);
        assert_ne!(new, old, "the new content replaced the old");
        assert_eq!(r.b.resource(dr(a, 4)).map(|v| v.urgency), Some(None));
    }

    /// Review of point 7: a refresh uses only free slots: floor, holes and
    /// blockers go first.
    #[test]
    fn a_refresh_never_starves_floor_hole_or_blocker() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::Drape] = 1;
        let mut r = Rig::new(c);
        let a = t(3, 2, 2);
        r.settle(&drawn_draped(&[a], 4), 10);
        r.b.new_epoch(Class::Drape, None);
        let h = t(3, 6, 6);
        let d = r.step(&drawn_draped(&[a, h], 4));
        let drapes: Vec<_> = d
            .start
            .iter()
            .filter(|s| s.class == Class::Drape)
            .map(|s| s.resource)
            .collect();
        assert_eq!(drapes, vec![dr(h, 4)], "{RED}");
    }

    /// Review of point 7: a refresh never preempts anything.
    #[test]
    fn a_refresh_never_preempts() {
        let mut c = Rig::interactive_config();
        c.max_in_flight[Class::TerrainMesh] = 1;
        let mut r = Rig::new(c);
        let a = t(3, 2, 2);
        r.settle(&drawn(&[a]), 10);
        let g = t(3, 5, 5);
        let mut need = drawn(&[a]);
        need.candidates.push((g, need_posed(g)));
        let d = r.step(&need);
        assert!(d.start.iter().any(|s| s.resource == mesh(g)), "{RED}");
        r.b.new_epoch(Class::TerrainMesh, None);
        let ds = r.idle_for(&need, Micros::from_secs(1));
        assert!(ds.iter().all(|d| d.cancel.is_empty()));
        assert!(!started(&ds, mesh(a)), "the candidate holds the only slot");
    }

    fn need_posed(id: tuile_budget::TileId) -> tuile_budget::Need {
        posed(need(id))
    }
    /// D-A4: a layer's epoch refreshes that layer's drapes only.
    #[test]
    fn an_epoch_refreshes_only_its_layer() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let need = drawn_layered(&[a], 4, &[0, 1]);
        r.settle(&need, 20);
        r.b.new_epoch(Class::Drape, Some(LayerId(1)));
        let d = r.step(&need);
        let drapes: Vec<_> = d
            .start
            .iter()
            .filter(|s| s.class == Class::Drape)
            .map(|s| s.resource)
            .collect();
        assert_eq!(drapes, vec![dl(a, 1, 4)], "{RED}");
        assert_eq!(
            r.b.resource(dl(a, 1, 4)).and_then(|v| v.urgency),
            Some(Urgency::Refresh)
        );
    }
    /// The epochs a snapshot's copies are of, against the current drape
    /// epoch: every copy, load or transit of an older one.
    fn old_drapes(r: &Rig) -> Vec<ResourceId> {
        let snap = r.b.snapshot();
        let now = snap.epochs[Class::Drape];
        snap.resources
            .iter()
            .filter(|x| x.class == Class::Drape)
            .filter(|x| {
                x.load.is_some_and(|l| l.3 < now)
                    || x.cpu.is_some_and(|c| c.2 < now)
                    || x.transit.is_some_and(|t| t.2 < now)
                    || x.gpu.is_some_and(|g| g.2 < now)
            })
            .map(|x| x.id)
            .collect()
    }

    /// A switch of imagery recycles everything of the old one: the drapes
    /// still resident but no longer needed (the warm ones the view left)
    /// and the loads still in flight are of the old picture and go, not
    /// only the drapes on screen. Switched ten times, the ledger and the
    /// tracked set come back to where they were, and no copy, load or
    /// transit of an older epoch is left.
    #[test]
    fn a_switch_recycles_every_copy_of_the_old_imagery() {
        let mut r = Rig::interactive();
        let (a, b, c) = (t(3, 2, 2), t(3, 5, 5), t(3, 6, 1));
        // `b` drawn then left: its mesh and drape stay warm.
        r.settle(&drawn_draped(&[a, b], 4), 20);
        let here = drawn_draped(&[a], 4);
        r.settle(&here, 20);
        assert!(
            r.b.resource(dr(b, 4)).is_some_and(|v| v.gpu.0 > 0),
            "the rig keeps a warm drape"
        );
        // Before any switch: `a` and `b` resident. After one: `a` only, as
        // after every later one.
        let before = r.b.ledger();
        let mut after_first = None;
        for n in 0..10 {
            // A load of the old picture is in flight when the switch lands.
            let d = r.step(&drawn_draped(&[a, c], 4));
            r.load_where(|x| x != dr(c, 4));
            r.upload(&d);
            r.b.new_epoch(Class::Drape, None);
            r.settle(&here, 40);
            // The old picture's load answers late.
            r.load_where(|_| true);
            r.settle(&here, 40);
            assert_eq!(
                old_drapes(&r),
                Vec::new(),
                "{RED}: switch {n} kept the old imagery"
            );
            let d = r.step(&here);
            let worn = d.draw.get(mesh(a)).and_then(base_drape).map(|x| x.resource);
            assert_eq!(worn, Some(dr(a, 4)), "never a hole");
            // The imagery's bytes: meshes are not the imagery's.
            let now = (r.b.ledger().gpu[Class::Drape], r.b.ledger().decoded);
            match after_first {
                None => after_first = Some(now),
                Some(first) => assert_eq!(now, first, "{RED}: switch {n} left more behind"),
            }
        }
        let after = after_first.expect("ten switches");
        assert!(
            after.0 < before.gpu[Class::Drape] && after.1 < before.decoded,
            "{RED}: the warm drape outlived its imagery: {after:?} after, {before:?} before"
        );
        r.b.audit().expect("the ledger is its resources");
    }
}

mod drape_caps {
    use super::*;

    /// D5, review of point 14: the drape side caps how far a drape climbs:
    /// at 1024 texels, two levels above terrain.
    #[test]
    fn the_drape_side_caps_how_far_a_drape_climbs() {
        let mut c = Rig::interactive_config();
        c.max_drape_side = 1_024;
        let mut r = Rig::new(c);
        let a = t(2, 1, 1);
        let d = r.step(&drawn_draped(&[a], 9));
        assert!(d.start.iter().any(|s| s.resource == dr(a, 4)), "{RED}");
    }

    /// D5: the cap over terrain is a profile parameter.
    #[test]
    fn the_cap_over_terrain_is_a_profile_parameter() {
        let mut c = Rig::interactive_config();
        c.imagery_over_terrain_cap = 1;
        let mut r = Rig::new(c);
        let a = t(2, 1, 1);
        let d = r.step(&drawn_draped(&[a], 9));
        assert!(d.start.iter().any(|s| s.resource == dr(a, 3)), "{RED}");
    }

    /// The configuration reports the effective cap.
    #[test]
    fn the_effective_cap_is_the_smaller_of_the_two() {
        let mut c = BudgetConfig::interactive(Bytes::mib(64));
        assert_eq!(c.imagery_cap(), 3);
        c.max_drape_side = 1_024;
        assert_eq!(c.imagery_cap(), 2);
        c.max_drape_side = 256;
        assert_eq!(c.imagery_cap(), 0);
        c.imagery_over_terrain_cap = 0;
        c.max_drape_side = 4_096;
        assert_eq!(c.imagery_cap(), 0);
    }
}

mod staging {
    use super::*;

    /// C2, review of point 17: staging bytes count against the delivery
    /// credit.
    #[test]
    fn staging_bytes_count_against_the_delivery_credit() {
        let mut c = Rig::interactive_config();
        c.delivery_credit = Bytes(MESH.0 * 4);
        c.upload_bytes_per_frame = Bytes(1);
        let mut r = Rig::new(c);
        let tiles: Vec<_> = (0..8).map(|x| t(4, x, 0)).collect();
        let need = drawn(&tiles);
        let d = r.step(&need);
        for s in &d.start {
            r.b.on_loaded(s.resource, s.gen, Cost::new(MESH, Bytes(MESH.0 * 2)));
        }
        let d = r.step(&need);
        assert_eq!(d.deliver.len(), 2, "{RED}");
        assert_eq!(r.b.ledger().in_transit, Bytes(MESH.0 * 4));
    }
}

mod need_lifetime {
    use super::*;

    fn static_and_send<T: 'static + Send + Sync>() {}

    /// I7, review: the budget holds no reference to a step's need; it is
    /// `'static`, `Send` and `Sync`, so it cannot.
    #[test]
    fn the_budget_borrows_nothing_from_a_step() {
        static_and_send::<Budget>();
        let mut r = Rig::interactive();
        {
            let need = drawn(&[t(3, 1, 1)]);
            r.step(&need);
        }
        r.step(&NeedSet::new());
    }

    /// I7: a huge need leaves nothing behind once it is gone.
    #[test]
    fn a_huge_need_leaves_nothing_behind() {
        let mut c = Rig::interactive_config();
        c.request_heap = 64;
        let mut r = Rig::new(c);
        let tiles: Vec<_> = (0..128)
            .flat_map(|x| (0..128).map(move |y| t(7, x, y)))
            .collect();
        let d = r.step(&drawn_draped(&tiles, 9));
        assert!(!d.start.is_empty(), "{RED}");
        assert!(r.b.tracked() <= 64 + 16, "{}", r.b.tracked());
        // Nothing wants their slots: the loads end at their timeout, and
        // half as long again lets the step after it let them go.
        let timeout = Rig::interactive_config().load_timeout;
        r.idle_for(&NeedSet::new(), timeout.plus(Micros(timeout.0 / 2)));
        assert_eq!(r.b.tracked(), 0);
    }
}

mod stats_digest {
    use super::*;

    /// Audit: the per-step statistics have a digest, so device runs compare
    /// to the simulation.
    #[test]
    fn the_stats_digest_follows_every_field() {
        let mut r = Rig::interactive();
        let a = t(3, 2, 2);
        let d1 = r.step(&drawn(&[a]));
        let mut r2 = Rig::interactive();
        let d2 = r2.step(&drawn(&[a]));
        assert_eq!(d1.stats.digest(), d2.stats.digest());
        let mut other = d1.stats.clone();
        other.exact += 1;
        assert_ne!(other.digest(), d1.stats.digest(), "{RED}");
        other = d1.stats.clone();
        other.latency_ms[17] += 1;
        assert_ne!(other.digest(), d1.stats.digest());
    }
}

mod deadline {
    use super::*;
    use tuile_budget::{FrameDeadline, SwapGroup};

    /// I18 (D-A8): a frame deadline is its share of the display period, at
    /// the executor's throughput: a quarter of 13.9, 11.1 and 8.3 ms at 72,
    /// 90 and 120 Hz.
    #[test]
    fn a_frame_deadline_is_its_share_of_the_display_period() {
        for (hz, period_us) in [(72u32, 13_888u64), (90, 11_111), (120, 8_333)] {
            let d = FrameDeadline::from_refresh(hz, 250, 1_000_000);
            assert_eq!(d.time, Micros(period_us * 250 / 1_000), "{hz} Hz {RED}");
            assert_eq!(d.bytes, Bytes(d.time.0 * 1_000), "{hz} Hz: 1 MB per ms");
        }
        let at = |hz| FrameDeadline::from_refresh(hz, 250, 1_000_000).bytes;
        assert!(
            at(120) < at(90) && at(90) < at(72),
            "a faster display, less per frame"
        );
        let whole = FrameDeadline::from_refresh(60, 1_000, 1_000);
        assert_eq!(whole.time, Micros(16_666));
        assert_eq!(whole.bytes, Bytes(16_666));
    }

    /// I18, I9: the first item of a frame always goes, a swap group goes
    /// whole when it fits and waits whole when it does not.
    #[test]
    fn the_first_item_always_goes_and_a_swap_group_goes_whole() {
        let cap = |b| FrameDeadline {
            bytes: Bytes(b),
            time: Micros(1_000),
            encode_blocks: u64::MAX,
        };
        let (a, b, c, e) = (
            mesh(t(3, 0, 0)),
            mesh(t(3, 1, 0)),
            mesh(t(3, 2, 0)),
            mesh(t(3, 3, 0)),
        );
        let cost = |_| Bytes(100);
        let queue = [a, b, c, e];
        let groups = [SwapGroup {
            members: vec![b, c],
        }];
        let none: &[ResourceId] = &[];
        // a fits; the group b + c would make 300 > 250: it waits, whole.
        assert_eq!(
            cap(250).take(&queue, &groups, Bytes::ZERO, cost),
            &[a],
            "{RED}"
        );
        // Without the group, b goes alone.
        assert_eq!(cap(250).take(&queue, &[], Bytes::ZERO, cost), &[a, b]);
        // A group that fits goes whole.
        assert_eq!(
            cap(300).take(&queue, &groups, Bytes::ZERO, cost),
            &[a, b, c]
        );
        // First in a frame and larger than the deadline: its first item goes.
        assert_eq!(cap(50).take(&[b, c, e], &groups, Bytes::ZERO, cost), &[b]);
        assert_eq!(cap(50).take(&[e], &[], Bytes::ZERO, cost), &[e]);
        // Not first in the frame: nothing over the deadline goes.
        assert_eq!(cap(50).take(&[e], &[], Bytes(10), cost), none);
        assert_eq!(cap(250).take(&queue, &[], Bytes(100), cost), &[a]);
    }

    /// CB5: the encode lane. A share of 6,000 blocks a frame, tiles of
    /// 5,463: the first goes (the lane in credit), the second too — into
    /// debt — and the third waits, with everything behind it (no
    /// overtaking: the mesh after it waits too). Next frame the debt is
    /// carried (−4,926 + 6,000 = 1,074 lets one more go, then the mesh,
    /// which encodes nothing); the frame after, the last tile. A group goes or waits whole, its blocks summed.
    #[test]
    fn the_encode_lane_admits_while_out_of_debt_and_nothing_overtakes() {
        use tuile_budget::EncodeBucket;
        let d = FrameDeadline::UNBOUNDED.with_encode_blocks(6_000);
        let tiles: Vec<ResourceId> = (0..4).map(|x| dr(t(4, x, 0), 4)).collect();
        let m = mesh(t(4, 9, 0));
        let mut queue = tiles.clone();
        queue.insert(3, m);
        let cost = |r: ResourceId| match r {
            ResourceId::Drape { .. } => (Bytes(349_524), 5_463),
            _ => (Bytes(1_000), 0),
        };
        let mut bucket = EncodeBucket::default();
        bucket.refill(d.encode_blocks);
        let first = d.take_with(&queue, &[], Bytes::ZERO, &mut bucket, cost);
        assert_eq!(first, &queue[..2], "{RED}");
        assert_eq!(bucket.carry, 6_000 - 2 * 5_463);
        bucket.refill(d.encode_blocks);
        assert_eq!(bucket.carry, 6_000 - 2 * 5_463 + 6_000, "debt carried over");
        let second = d.take_with(&queue[2..], &[], Bytes::ZERO, &mut bucket, cost);
        assert_eq!(
            second,
            &queue[2..4],
            "one more, into debt again, and the mesh behind it, which encodes nothing"
        );
        bucket.refill(d.encode_blocks);
        let third = d.take_with(&queue[4..], &[], Bytes::ZERO, &mut bucket, cost);
        assert_eq!(third, &queue[4..], "back in credit: the last tile");
        // Capped at one share: an idle lane does not bank frames.
        let mut idle = EncodeBucket::default();
        for _ in 0..10 {
            idle.refill(6_000);
        }
        assert_eq!(idle.carry, 6_000);
        // A group's blocks are summed and it goes whole or not at all.
        let g = [dr(t(5, 0, 0), 5), mesh(t(5, 0, 0))];
        let mut members = g.to_vec();
        members.sort_unstable();
        let groups = [SwapGroup { members }];
        let mut debt = EncodeBucket { carry: -1 };
        assert!(d
            .take_with(&g, &groups, Bytes::ZERO, &mut debt, cost)
            .is_empty());
    }
}

/// O1.4: a step reads again only what may have changed (`downstream`). Each
/// test pins one propagation rule with a tile that nothing else would read
/// again: left out, the tile keeps last step's answer (red in a release
/// build; a debug build's full recomputation fails first).
mod dirty_sets {
    use super::*;

    /// The parent's rule: a tile standing on an ancestor is read again when
    /// a finer tile below it starts being drawn — the held set changes at
    /// the step's end — though nothing of its own changed; it is then held
    /// by that tile, no longer falling back.
    #[test]
    fn a_tile_is_held_by_a_finer_tile_drawn_since() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let p = children(root)[0];
        let k = children(p)[0];
        let ask = drawn(&[p, k]);
        let d = r.step(&ask);
        assert_eq!(d.stats.fallback, 2, "both stand on the root first");
        r.load_where(|x| x == mesh(k));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let d = r.step(&ask);
        assert!(r.b.residency().drawable(k));
        assert!(!r.b.residency().drawable(p));
        assert_eq!(
            d.draw.get(mesh(k)).map(|i| i.serves.to_vec()),
            Some(vec![p, k]),
            "{RED}: the finer tile drawn since holds its ancestor"
        );
        assert_eq!(d.stats.fallback, 0, "{RED}");
    }

    /// The descendants' rule: a tile falling back is read again when a
    /// nearer ancestor becomes drawable, and stands on it.
    #[test]
    fn a_tile_falling_back_moves_to_a_nearer_ancestor_drawn_since() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let p = children(root)[0];
        let k = children(p)[0];
        let mut ask = drawn(&[k]);
        ask.ancestors.push((p, need(p)));
        let d = r.step(&ask);
        assert_eq!(
            d.draw.get(mesh(root)).map(|i| i.serves.to_vec()),
            Some(vec![k])
        );
        r.load_where(|x| x == mesh(p));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let d = r.step(&ask);
        assert!(r.b.residency().drawable(p));
        assert!(!r.b.residency().drawable(k));
        assert_eq!(
            d.draw.get(mesh(p)).map(|i| (i.role, i.serves.to_vec())),
            Some((Role::Fallback, vec![k])),
            "{RED}: the tile stands on its nearest drawable ancestor"
        );
        assert!(!d.draw.draws(root), "{RED}");
    }

    /// The drapes' rule: a drawn mesh wearing an ancestor's drape is read
    /// again when a nearer ancestor's drape becomes drawable, and wears it.
    /// The nearer ancestor is a blocker: its drape is wanted, it is not
    /// drawn, so nothing else reads the mesh again.
    #[test]
    fn a_mesh_wears_a_nearer_ancestors_drape_drawn_since() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn_draped(&[root], 0), 10);
        let p = children(root)[0];
        let k = children(p)[0];
        let mut ask = drawn_draped(&[k], 2);
        ask.blockers.push((p, draped(p, 1)));
        r.step(&ask);
        r.load_where(|x| x == mesh(k));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let worn = |d: &tuile_budget::Decisions| {
            d.draw.get(mesh(k)).and_then(base_drape).map(|c| c.resource)
        };
        let d = r.step(&ask);
        assert_eq!(worn(&d), Some(dr(root, 0)), "the root's drape first");
        r.load_where(|x| x == dr(p, 1));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let d = r.step(&ask);
        assert!(r.b.residency().drawable(k));
        assert_eq!(
            worn(&d),
            Some(dr(p, 1)),
            "{RED}: the mesh wears the nearer drape"
        );
    }

    /// A choice says what the wearer asked for beside what it wears: the
    /// two agree on the tile's own drape at its need, and differ by the
    /// levels a stand-in is under it — what a diagnostic view colours.
    #[test]
    fn a_choice_says_the_level_the_wearer_asked_for() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn_draped(&[root], 0), 10);
        let own = r.step(&drawn_draped(&[root], 0));
        let c = own.draw.get(mesh(root)).and_then(base_drape);
        assert_eq!(c.map(|c| (c.level, c.need)), Some((0, 0)));
        let p = children(root)[0];
        let k = children(p)[0];
        let mut ask = drawn_draped(&[k], 2);
        ask.blockers.push((p, draped(p, 1)));
        r.step(&ask);
        r.load_where(|x| x == mesh(k));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let d = r.step(&ask);
        let c = d.draw.get(mesh(k)).and_then(base_drape);
        assert_eq!(
            c.map(|c| (c.resource, c.level, c.need)),
            Some((dr(root, 0), 0, 2)),
            "the root's drape worn, two levels under the one asked for"
        );
    }

    /// A choice counts the levels the terrain's level denies: a root tile
    /// whose screen asks level 5 wears level 3 — the cap over its level 0 —
    /// and is told the two it was refused; one whose screen asks level 2
    /// is told none.
    #[test]
    fn a_choice_counts_the_levels_the_terrain_denies() {
        let told = |level: u32| {
            let mut r = Rig::interactive();
            let root = t(0, 0, 0);
            r.settle(&drawn_draped(&[root], level), 10);
            let d = r.step(&drawn_draped(&[root], level));
            d.draw
                .get(mesh(root))
                .and_then(base_drape)
                .map(|c| (c.level, c.need, c.capped))
        };
        assert_eq!(told(5), Some((3, 3, 2)), "asked 5 over terrain 0, cap 3");
        assert_eq!(
            told(2),
            Some((2, 2, 0)),
            "asked 2 over terrain 0: under the cap"
        );
    }

    /// The place's rule: a mesh wearing an ancestor's drape is read again
    /// when that ancestor's place in the tree changes (here its footprint),
    /// and maps the drape into the new footprint. The ancestor is a
    /// blocker, not drawn: nothing else reads the mesh again.
    #[test]
    fn a_mesh_maps_an_ancestors_drape_into_its_new_footprint() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let p = children(root)[0];
        let k = children(p)[0];
        let mut ask = drawn_draped(&[k], 2);
        ask.blockers.push((p, draped(p, 1)));
        r.step(&ask);
        r.load_where(|x| x == mesh(k) || x == dr(p, 1));
        for _ in 0..4 {
            let d = r.step(&ask);
            r.upload(&d);
        }
        let uv = |d: &tuile_budget::Decisions| {
            d.draw
                .get(mesh(k))
                .and_then(base_drape)
                .map(|c| (c.resource, c.uv))
        };
        let d = r.step(&ask);
        let between = tuile_budget::UvTransform::between;
        assert_eq!(uv(&d), Some((dr(p, 1), between(rect(k), rect(p)).unwrap())));
        // The ancestor's footprint, told differently: its root's.
        ask.blockers[0].1 = draped(p, 1).with_rect(rect(root));
        r.step(&ask);
        let d = r.step(&ask);
        assert_eq!(
            uv(&d),
            Some((dr(p, 1), between(rect(k), rect(root)).unwrap())),
            "{RED}: the drape mapped into the footprint the need tells"
        );
    }

    /// The prune's whole walk: two tiles told as each other's parent close a
    /// cycle, which counts of what keeps each tile cannot see through (each
    /// would keep the other). The cycle sends the prune back to the whole
    /// walk, and once nothing references them the two tiles are let go.
    #[test]
    fn tiles_whose_parents_close_a_cycle_are_let_go_once_unreferenced() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        r.settle(&drawn(&[root]), 10);
        let [a, b, ..] = children(root);
        let mut ask = drawn(&[root]);
        ask.drawn.push((a, need(a).with_parent(b)));
        ask.drawn.push((b, need(b).with_parent(a)));
        r.step(&ask);
        r.step(&ask);
        let known = |r: &Rig| -> Vec<tuile_budget::TileId> {
            r.b.snapshot().tiles.iter().map(|x| x.0).collect()
        };
        assert!(known(&r).contains(&a) && known(&r).contains(&b));
        // Unreferenced: their loads cancelled past their timeout (4 s),
        // nothing needed waiting for their slots, their slots freed, then
        // the tiles.
        r.idle_for(&drawn(&[root]), Micros::from_secs(6));
        assert_eq!(r.b.tracked(), 1, "only the root's mesh is tracked");
        let left = known(&r);
        assert!(
            !left.contains(&a) && !left.contains(&b),
            "{RED}: the tiles of a cycle are kept: {left:?}"
        );
    }

    /// P6.4 where the ancestry is deep (O1.4, `held`): four tiles drawn at
    /// level 19 give way to their sixteen children, which land together.
    /// Each held tile that comes or goes is one change of the held set and
    /// a walk up its twenty ancestors — not a pair rewritten per ancestor in
    /// an ordered map — so every step's work stays within P6.4's bound on
    /// what changed: the need's tiles, the events applied and the decisions
    /// of the step before.
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "release only: the debug build's checks walk too (cargo test --release -p tuile-budget --test budget_core)"
    )]
    fn a_deep_region_refining_at_once_costs_what_changed() {
        let mut r = Rig::interactive();
        let coarse: Vec<tuile_budget::TileId> = (0..2)
            .flat_map(|x| (0..2).map(move |y| t(19, x, y)))
            .collect();
        let fine: Vec<tuile_budget::TileId> = coarse.iter().flat_map(|c| children(*c)).collect();
        // Every ancestor told, so that each walk climbs the whole tree.
        let with_ancestors = |drawn_tiles: &[tuile_budget::TileId]| {
            let mut n = drawn(drawn_tiles);
            let mut up = std::collections::BTreeSet::new();
            for d in drawn_tiles {
                let mut p = parent(*d);
                while let Some(x) = p {
                    up.insert(x);
                    p = parent(x);
                }
            }
            n.ancestors = up.into_iter().map(|x| (x, need(x))).collect();
            n
        };
        r.settle(&with_ancestors(&coarse), 50);
        let ask = with_ancestors(&fine);
        let (mut decided, mut fed) = (0u64, 0u64);
        let mut over = Vec::new();
        for step in 0..12 {
            let d = r.step(&ask);
            let named = if step == 0 {
                (coarse.len() + fine.len()) as u64
            } else {
                0
            };
            let e = decided + fed;
            let tracked = u64::from(d.stats.tracked);
            let log = u64::from(64 - (tracked + 2).leading_zeros());
            let bound = 16 * (named + e) * log + 256;
            if u64::from(d.stats.work) > bound {
                over.push((step, d.stats.work, bound, named, e));
            }
            decided = (d.start.len() + d.cancel.len() + d.deliver.len() + d.evict.len()) as u64;
            fed = (d.start.len() + d.upload_plan.items.len()) as u64;
            r.complete(&d);
        }
        assert!(
            fine.iter().all(|x| r.b.residency().drawable(*x)),
            "the region refined"
        );
        assert!(
            over.is_empty(),
            "{RED}: work over the bound (step, W, bound, #ΔN, #E): {over:?}"
        );
    }

    /// The worn rule: a tile reads the drapes an ancestor's mesh wore last
    /// step (a layer switch: an old layer stands in while the new one is
    /// drawable nowhere), so it is read again when that mesh's item
    /// changes. Here the ancestor starts wearing a layer the tile does not
    /// ask for; the tile, lost so far (its own layer is drawable nowhere),
    /// then stands on it. The ancestor's own need changed, not its place,
    /// and no resource changed: nothing else reads the tile again.
    #[test]
    fn a_tile_stands_on_an_ancestor_wearing_a_layer_since() {
        let mut r = Rig::interactive();
        let root = t(0, 0, 0);
        // The root's mesh and its layer-1 drape drawable; then the root
        // drawn wearing nothing, the drape kept resident.
        r.settle(&drawn_layered(&[root], 0, &[1]), 10);
        r.settle(&drawn(&[root]), 10);
        let k = children(root)[0];
        let mut ask = drawn(&[root]);
        ask.drawn.push((k, layered(k, 1, &[0])));
        let d = r.step(&ask);
        assert!(!r.b.residency().drawable(k));
        assert_eq!(
            d.draw.get(mesh(root)).map(|i| i.serves.to_vec()),
            Some(vec![root]),
            "the root wears nothing: the tile has nothing to stand on"
        );
        // The root asks for layer 1 again: its item wears it from now on.
        ask.drawn[0].1 = layered(root, 0, &[1]);
        let d = r.step(&ask);
        assert_eq!(
            d.draw
                .get(mesh(root))
                .and_then(|i| i.drape(LayerId(1)))
                .map(|c| c.resource),
            Some(dl(root, 1, 0))
        );
        let d = r.step(&ask);
        assert_eq!(
            d.draw.get(mesh(root)).map(|i| i.serves.to_vec()),
            Some(vec![root, k]),
            "{RED}: the tile stands on the ancestor wearing a layer since"
        );
    }
}

/// CB2: a cost per path. A drape the GPU encodes crosses as RGBA8, holds
/// blocks, peaks at both while it encodes and writes its chain's blocks;
/// the plan is capped on what crosses, the decoded tier charges what its
/// copy holds, and an encode that fell back is told from drift.
mod cost_per_path {
    use super::*;
    use tuile_budget::cost::{chain_blocks, drape_cost, Cost, TextureFormat};

    /// A 256² drape headed for BC7 or ASTC 4×4, encoded on the GPU.
    pub(crate) fn gpu_encoded() -> Cost {
        let blocks = drape_cost(256, 256, TextureFormat::Block16);
        let rgba8 = drape_cost(256, 256, TextureFormat::Rgba8);
        Cost {
            gpu: blocks.gpu,
            staging: rgba8.staging,
            transfer: rgba8.gpu,
            transient: rgba8.gpu,
            encode_blocks: chain_blocks(256, 256),
            ..Cost::default()
        }
    }

    /// The numbers of the plan, for a 256² tile with its chain.
    #[test]
    fn a_gpu_encoded_tile_moves_349_524_holds_87_408_peaks_and_encodes_5_463_blocks() {
        let c = gpu_encoded();
        assert_eq!(
            (c.gpu, c.transfer, c.transient, c.encode_blocks),
            (Bytes(87_408), Bytes(349_524), Bytes(349_524), 5_463)
        );
        assert!(!c.is_identity());
        for (w, h) in [(256, 256), (100, 37), (1, 1)] {
            for f in [TextureFormat::Rgba8, TextureFormat::Block16] {
                let d = drape_cost(w, h, f);
                assert!(d.is_identity(), "{w}×{h} {f:?}: {d:?}");
            }
        }
        assert!(Cost::flat(MESH).is_identity());
        assert!(tuile_budget::cost::mesh_cost(1_000, 32, 6_000, true).is_identity());
    }

    /// The upload plan's byte cap reads what crosses: two GPU-encoded
    /// drapes are two RGBA8 tiles on the way, and a cap of one lets one go.
    #[test]
    fn the_plan_caps_on_transfer() {
        let mut c = Rig::interactive_config();
        c.upload_bytes_per_frame = gpu_encoded().transfer;
        let mut r = Rig::new(c);
        let tiles = [t(4, 0, 0), t(4, 1, 0)];
        let need = drawn_draped(&tiles, 4);
        let mut d = r.step(&need);
        for _ in 0..8 {
            for s in &d.start {
                let cost = match s.resource {
                    ResourceId::Drape { .. } => gpu_encoded(),
                    _ => est(s.resource),
                };
                r.b.on_loaded(s.resource, s.gen, cost);
            }
            d = r.step(&need);
            for (m, g) in &d.deliver {
                if matches!(m, ResourceId::Mesh(_)) {
                    r.b.on_drawable(*m, *g, est(*m).gpu);
                }
            }
        }
        let drapes = |d: &Decisions| {
            d.upload_plan
                .items
                .iter()
                .filter(|i| matches!(i, ResourceId::Drape { .. }))
                .count()
        };
        // Every drape delivered and none acknowledged: both in transit.
        assert!(r.b.ledger().in_transit >= Bytes(2 * 360_192));
        let d = r.step(&need);
        assert_eq!(drapes(&d), 1, "two RGBA8 tiles fit a one-tile cap: {RED}");
        assert_eq!(d.upload_plan.bytes, gpu_encoded().transfer);
    }

    /// A decoded copy of a texture the GPU will encode holds RGBA8: the
    /// decoded tier charges that, not the blocks it will become.
    #[test]
    fn the_decoded_tier_charges_what_the_copy_holds() {
        let mut r = Rig::interactive();
        let need = drawn_draped(&[t(4, 0, 0)], 4);
        let d = r.step(&need);
        let s = d
            .start
            .iter()
            .find(|s| matches!(s.resource, ResourceId::Drape { .. }))
            .expect("a drape load");
        r.b.on_loaded(s.resource, s.gen, gpu_encoded());
        r.step(&need);
        assert!(r.b.ledger().decoded >= gpu_encoded().transfer, "{RED}");
        r.b.audit().expect("the ledger recounts the extras");
    }

    /// An acknowledgement in `(gpu, transfer]` is an encode that fell back
    /// to RGBA8: counted as a fallback, charged as held — not drift. Past
    /// `transfer` it is drift.
    #[test]
    fn a_fallback_ack_is_not_drift() {
        for (actual, fallbacks, drift) in [
            (Bytes(349_524), 1, 0),
            (Bytes(87_408), 0, 0),
            (Bytes(500_000), 0, 1),
        ] {
            let mut r = Rig::interactive();
            let need = drawn_draped(&[t(4, 0, 0)], 4);
            let mut d = r.step(&need);
            for s in &d.start {
                let cost = match s.resource {
                    ResourceId::Drape { .. } => gpu_encoded(),
                    _ => est(s.resource),
                };
                r.b.on_loaded(s.resource, s.gen, cost);
            }
            let mut seen = (0, 0);
            for _ in 0..4 {
                d = r.step(&need);
                for (m, g) in &d.deliver {
                    let bytes = match m {
                        ResourceId::Drape { .. } => actual,
                        _ => est(*m).gpu,
                    };
                    r.b.on_drawable(*m, *g, bytes);
                }
                seen.0 += d.stats.fallbacks[Class::Drape];
                seen.1 += d.stats.drift_exceeded[Class::Drape];
            }
            let d = r.step(&need);
            seen.0 += d.stats.fallbacks[Class::Drape];
            seen.1 += d.stats.drift_exceeded[Class::Drape];
            assert_eq!(seen, (fallbacks, drift), "ack {actual:?}: {RED}");
            r.b.audit().expect("consistent");
        }
    }
}

/// CB4: the transient peak and the reservations. A delivery the GPU will
/// encode holds its blocks and the RGBA8 the encoder reads until it is
/// acknowledged; what the executor holds outside any resource is off the
/// limits.
mod reservations {
    use super::cost_per_path::gpu_encoded;
    use super::*;

    /// Delivered, a GPU-encoded drape is charged its peak — 87,408 resident
    /// and 349,524 transient — until its acknowledgement, then what it holds.
    #[test]
    fn transit_holds_gpu_plus_transient() {
        let mut r = Rig::interactive();
        let need = drawn_draped(&[t(4, 0, 0)], 4);
        let mut d = r.step(&need);
        let mut delivered = None;
        for _ in 0..6 {
            for s in &d.start {
                let cost = match s.resource {
                    ResourceId::Drape { .. } => gpu_encoded(),
                    _ => est(s.resource),
                };
                r.b.on_loaded(s.resource, s.gen, cost);
            }
            d = r.step(&need);
            for (m, g) in &d.deliver {
                match m {
                    ResourceId::Drape { .. } => delivered = Some((*m, *g)),
                    _ => r.b.on_drawable(*m, *g, est(*m).gpu),
                }
            }
            if delivered.is_some() {
                break;
            }
        }
        let (drape, gen) = delivered.expect("the drape delivered");
        let peak = Bytes(87_408 + 349_524);
        assert_eq!(r.b.ledger().gpu[Class::Drape], peak, "{RED}");
        r.b.audit().expect("the recount agrees");
        r.b.on_drawable(drape, gen, Bytes(87_408));
        r.step(&need);
        assert_eq!(r.b.ledger().gpu[Class::Drape], Bytes(87_408));
        r.b.audit().expect("consistent");
    }

    /// A class's reservation is off its target, overflow and hard limit
    /// (and its pool's); another class keeps its own; a reservation past
    /// the hard limit is refused.
    #[test]
    fn the_limits_subtract_the_reservations() {
        let need = drawn(&[t(3, 0, 0)]);
        let plain = Rig::interactive().step(&need).stats;
        let mut c = Rig::interactive_config();
        let r = Bytes::mib(3);
        c.reserved[Class::Drape] = r;
        let mut rig = Rig::new(c.clone());
        let held = rig.step(&need).stats;
        assert_eq!(
            held.hard_limit[Class::Drape],
            plain.hard_limit[Class::Drape].minus(r),
            "{RED}"
        );
        assert!(held.target[Class::Drape] < plain.target[Class::Drape]);
        assert_eq!(
            held.hard_limit[Class::TerrainMesh],
            plain.hard_limit[Class::TerrainMesh],
            "another class keeps its own"
        );
        c.reserved[Class::Drape] = c.hard_limit[Class::Drape].plus(Bytes(1));
        assert!(c.validate().is_err(), "a reservation past the hard limit");
    }
}

/// CB5: the plan's encode lane. A step asks the GPU to encode no more than
/// `encode_blocks_per_step`, the first item whatever its size.
mod encode_lane {
    use super::cost_per_path::gpu_encoded;
    use super::*;

    #[test]
    fn the_plan_caps_its_encodes_per_step() {
        let mut c = Rig::interactive_config();
        c.encode_blocks_per_step = 5_463;
        let mut r = Rig::new(c);
        let tiles = [t(4, 0, 0), t(4, 1, 0), t(4, 2, 0)];
        let need = drawn_draped(&tiles, 4);
        let mut d = r.step(&need);
        for _ in 0..8 {
            for s in &d.start {
                let cost = match s.resource {
                    ResourceId::Drape { .. } => gpu_encoded(),
                    _ => est(s.resource),
                };
                r.b.on_loaded(s.resource, s.gen, cost);
            }
            d = r.step(&need);
            for (m, g) in &d.deliver {
                if matches!(m, ResourceId::Mesh(_)) {
                    r.b.on_drawable(*m, *g, est(*m).gpu);
                }
            }
        }
        let d = r.step(&need);
        let drapes = d
            .upload_plan
            .items
            .iter()
            .filter(|i| matches!(i, ResourceId::Drape { .. }))
            .count();
        assert_eq!(drapes, 1, "three encodes asked of one step: {RED}");
        assert_eq!(d.upload_plan.encode_blocks, 5_463);
        // An unbounded lane is a valid configuration.
        let mut c = Rig::interactive_config();
        c.encode_blocks_per_step = u64::MAX;
        assert!(c.validate().is_ok());
    }
}
