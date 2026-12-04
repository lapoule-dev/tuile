// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The procedural sea as a budgeted resource: the vocabulary it is built on.
//! Nothing here wants a sea yet; each test pins down a piece the later
//! decisions will read, and that it leaves every existing order as it was.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use tuile_budget::{LayerId, ResourceId, TileId};

/// A few resources of `t`, of every kind — mesh, drapes, seas — and at the
/// ends of their ranges.
fn resources_of(t: TileId) -> Vec<ResourceId> {
    let mut out = vec![ResourceId::Mesh(t)];
    for layer in [
        LayerId(0),
        LayerId(0).substitute(),
        LayerId(3),
        LayerId(0x7FFF),
        LayerId(0x7FFF).substitute(),
    ] {
        for level in [0, 7, u32::MAX] {
            let drape = ResourceId::drape(t, layer, level);
            out.push(drape);
            out.extend(ResourceId::sea_of(drape));
        }
    }
    out
}

/// **`last_of` is the greatest resource of its tile**: every resource of
/// `t` lies between its mesh and it, and a range over a map ordered by tile
/// first holds exactly `t`'s resources, none of its neighbours'.
#[test]
fn last_of_bounds_every_resource_of_its_tile() {
    let tiles = [TileId(0), TileId(41), TileId(42), TileId(u64::MAX)];
    for t in tiles {
        let last = ResourceId::last_of(t);
        assert_eq!(last.tile(), t);
        for r in resources_of(t) {
            assert!(
                ResourceId::Mesh(t) <= r && r <= last,
                "{r:?} out of {t:?}'s range"
            );
        }
    }
    let all: BTreeSet<(TileId, ResourceId)> = tiles
        .iter()
        .flat_map(|&t| resources_of(t).into_iter().map(move |r| (t, r)))
        .collect();
    for t in tiles {
        let lo = (t, ResourceId::Mesh(t));
        let hi = (t, ResourceId::last_of(t));
        let got: BTreeSet<ResourceId> = all.range(lo..=hi).map(|(_, r)| *r).collect();
        let want: BTreeSet<ResourceId> = resources_of(t).into_iter().collect();
        assert_eq!(got, want, "{t:?}'s range");
    }
}

/// The last resource of the last tile is the greatest resource of all: the
/// end of a range over every resource.
#[test]
fn last_of_the_last_tile_is_the_greatest_resource() {
    let top = ResourceId::last_of(TileId(u64::MAX));
    for t in [TileId(0), TileId(42), TileId(u64::MAX)] {
        for r in resources_of(t) {
            assert!(r <= top, "{r:?} above {top:?}");
        }
    }
}

mod class {
    use tuile_budget::{Budget, BudgetConfig, Bytes, Class, PerClass, SeaShare};

    /// **The sea is a class of its own, last**: index 4, after the four of
    /// before, whose indices (hashed by the digest) are unchanged. It is
    /// not ground, and it is the one optional class.
    #[test]
    fn the_sea_is_the_fifth_class_optional_and_not_ground() {
        assert_eq!(Class::ALL.len(), 5);
        for (i, c) in Class::ALL.iter().enumerate() {
            assert_eq!(c.index(), i, "{c:?} out of its slot");
        }
        assert_eq!(
            Class::ALL.map(Class::index),
            [0, 1, 2, 3, 4],
            "the four classes of before keep their indices"
        );
        assert_eq!(Class::Sea.index(), 4);
        assert!(!Class::Sea.is_ground());
        let optional: Vec<Class> = Class::ALL.into_iter().filter(|c| c.is_optional()).collect();
        assert_eq!(optional, [Class::Sea]);
        let mut p = PerClass::splat(0u32);
        p[Class::Sea] = 7;
        assert_eq!(p.0[4], 7);
        assert_eq!(p.iter().last(), Some((Class::Sea, 7)));
    }

    /// **A viewer's sea shares the scene's pool, from nothing to a fifth of
    /// the ground**: no floor, a ceiling of [`SeaShare::DEFAULT`]'s percent of the
    /// ground's figure, target and overflow by the same 70 % / 15 % as the
    /// other classes, four loads in flight. The other classes' numbers are
    /// those of before.
    #[test]
    fn an_interactive_sea_is_a_pool_member_with_no_floor() {
        for total in [Bytes::mib(512), Bytes::gib(2), Bytes::gib(8)] {
            let c = BudgetConfig::interactive(total);
            let ground = total.scaled(82, 100);
            let hard = ground.scaled(20, 100);
            assert_eq!(SeaShare::DEFAULT.ceiling_percent, 20);
            assert!(c.pool.holds(Class::Sea));
            assert_eq!(c.pool.floor_percent[Class::Sea], 0);
            assert_eq!(c.hard_limit[Class::Sea], hard);
            assert_eq!(c.target[Class::Sea], hard.scaled(70, 100));
            assert_eq!(c.overflow[Class::Sea], hard.scaled(15, 100));
            assert_eq!(c.max_in_flight[Class::Sea], 4);
            assert_eq!(c.reserved[Class::Sea], Bytes::ZERO);
            assert_eq!(c.hard_limit[Class::TerrainMesh], ground.scaled(60, 100));
            assert_eq!(c.hard_limit[Class::Drape], ground.scaled(75, 100));
            assert_eq!(c.max_in_flight.0[..4], [16, 16, 128, 4]);
            assert!(Budget::new(c).is_ok());
        }
    }

    /// **The sea's ceiling is the host's to set**: another share sizes the
    /// sea alone, every other class as by default.
    #[test]
    fn another_sea_share_sizes_the_sea_alone() {
        let total = Bytes::gib(2);
        let by_default = BudgetConfig::interactive(total);
        assert_eq!(
            BudgetConfig::interactive_with_sea(total, SeaShare::DEFAULT),
            by_default
        );
        let c = BudgetConfig::interactive_with_sea(total, SeaShare { ceiling_percent: 5 });
        let hard = total.scaled(82, 100).scaled(5, 100);
        assert_eq!(c.hard_limit[Class::Sea], hard);
        assert_eq!(c.target[Class::Sea], hard.scaled(70, 100));
        assert_eq!(c.overflow[Class::Sea], hard.scaled(15, 100));
        for k in Class::ALL.into_iter().filter(|k| *k != Class::Sea) {
            assert_eq!(c.hard_limit[k], by_default.hard_limit[k], "{k:?}");
            assert_eq!(c.target[k], by_default.target[k], "{k:?}");
        }
        assert_eq!(c.pool, by_default.pool);
        assert!(Budget::new(c).is_ok());
    }

    /// A batch's sea is unbounded like every class of a batch, eight loads
    /// in flight.
    #[test]
    fn a_batch_sea_is_unbounded() {
        let c = BudgetConfig::batch();
        assert_eq!(c.target[Class::Sea], Bytes::MAX);
        assert_eq!(c.hard_limit[Class::Sea], Bytes::MAX);
        assert_eq!(c.max_in_flight[Class::Sea], 8);
        assert!(!c.pool.holds(Class::Sea));
        assert!(Budget::new(c).is_ok());
    }
}

mod derived {
    use tuile_budget::spec::DERIVED_RESTORE;
    use tuile_budget::{Band, Class, Micros, Source, SpecKind, Specification, Tier};

    /// **A derivation is a tier of its own, between a decoded copy and a
    /// store**: no read, no decode, no upload, a GPU pass. The tiers of
    /// before keep their order.
    #[test]
    fn the_derived_tier_lies_between_decoded_and_stored() {
        assert!(Tier::Gpu < Tier::Decoded);
        assert!(Tier::Decoded < Tier::Derived);
        assert!(Tier::Derived < Tier::Stored);
        assert!(Tier::Stored < Tier::Remote);
    }

    /// The derived source is the third, after the two of before, whose
    /// indices (hashed by the digest) are unchanged.
    #[test]
    fn the_derived_source_is_appended() {
        assert_eq!(
            Source::ALL,
            [Source::Local, Source::Network, Source::Derived]
        );
        assert_eq!(
            Source::ALL.map(Source::index),
            [0, 1, 2],
            "local and network keep their indices"
        );
        assert_eq!(Source::Derived.label(), "derived");
    }

    /// **Every specification restores a derivation at about a
    /// millisecond**, a query states it and reads it back, and an override
    /// of it is read.
    #[test]
    fn every_specification_prices_a_derivation() {
        assert_eq!(DERIVED_RESTORE, Micros::from_millis(1));
        for kind in SpecKind::ALL {
            let s = Specification::of_kind(kind);
            let r = s.params.restore;
            assert_eq!(r.derived, DERIVED_RESTORE, "{kind:?}");
            assert_eq!(r.of(Tier::Derived), r.derived);
            assert!(r.of(Tier::Decoded) > Micros::ZERO);
            let q = s.to_query();
            assert!(q.contains("&restore_derived_ms=1&"), "{q}");
            assert_eq!(Specification::from_query(&q).unwrap(), s, "{kind:?}");
        }
        let s = Specification::from_query("spec=interactive&restore_derived_ms=7").unwrap();
        assert_eq!(s.params.restore.derived, Micros::from_millis(7));
        assert_eq!(s.params.restore.of(Tier::Derived), Micros::from_millis(7));
    }

    /// An optional class's band is its own, below the fine, at any level.
    #[test]
    fn a_sea_is_in_the_optional_band() {
        let s = Specification::interactive();
        for level in [0, 1, 2, 5, 9, 20] {
            assert_eq!(s.band(Class::Sea, level, Some(2)), Band::Optional);
        }
        assert_eq!(s.band(Class::Drape, 1, Some(2)), Band::Floor);
        assert!(
            Band::Floor < Band::Coarse && Band::Coarse < Band::Fine && Band::Fine < Band::Optional
        );
    }
}

mod sea {
    use tuile_budget::cost::{sea_cost, SEA_SIDE, SEA_SIDE_COARSE, SEA_SIDE_OPEN};
    use tuile_budget::{Bytes, Decisions, LayerId, ResourceId, TileId};

    /// **A drape's sea is named by its drape**: the one goes to the other
    /// and back; nothing else has a sea, or is derived from a drape.
    #[test]
    fn a_sea_and_its_drape_name_each_other() {
        let t = TileId(42);
        let drape = ResourceId::drape(t, LayerId(1).substitute(), 13);
        let sea = ResourceId::sea_of(drape).unwrap();
        assert_eq!(
            sea,
            ResourceId::Sea {
                tile: t,
                layer: LayerId(1).substitute(),
                level: 13
            }
        );
        assert_eq!(sea.sea_drape(), Some(drape));
        assert_eq!(sea.tile(), t);
        assert_eq!(sea.layer(), None, "a sea is no layer's imagery");
        assert_eq!(ResourceId::sea_of(ResourceId::Mesh(t)), None);
        assert_eq!(ResourceId::sea_of(sea), None);
        assert_eq!(drape.sea_drape(), None);
        assert_eq!(ResourceId::Mesh(t).sea_drape(), None);
    }

    /// **The sea is the last kind of resource**: after every mesh and every
    /// drape of every tile, so the order of those of before, the final
    /// tie-break of every decision, is unchanged.
    #[test]
    fn a_sea_sorts_after_every_mesh_and_drape() {
        let least = ResourceId::Sea {
            tile: TileId(0),
            layer: LayerId(0),
            level: 0,
        };
        let top_drape = ResourceId::drape(TileId(u64::MAX), LayerId(u16::MAX), u32::MAX);
        assert!(ResourceId::Mesh(TileId(u64::MAX)) < least);
        assert!(top_drape < least);
        assert_eq!(
            ResourceId::last_of(TileId(5)),
            ResourceId::Sea {
                tile: TileId(5),
                layer: LayerId(u16::MAX),
                level: u32::MAX
            }
        );
    }

    /// The digest tells a sea from its drape: a decision about the one is
    /// not one about the other.
    #[test]
    fn the_digest_tells_a_sea_from_its_drape() {
        let drape = ResourceId::drape(TileId(9), LayerId(0), 4);
        let of = |r: ResourceId| {
            let mut d = Decisions::default();
            d.evict.push(r);
            d.digest()
        };
        assert_ne!(of(drape), of(ResourceId::sea_of(drape).unwrap()));
        assert_eq!(of(drape), of(drape));
    }

    /// **A sea costs its texture and as much again while it is derived**:
    /// RGBA8, a level and the quarter under it that holds the gain,
    /// nothing staged or crossing, the blocks of its side for the encode
    /// lane.
    #[test]
    fn a_sea_costs_its_side_squared_and_a_quarter() {
        assert_eq!((SEA_SIDE, SEA_SIDE_COARSE, SEA_SIDE_OPEN), (512, 256, 64));
        for (side, level, blocks) in [
            (SEA_SIDE, 1_048_576, 16_384),
            (SEA_SIDE_COARSE, 262_144, 4_096),
            (SEA_SIDE_OPEN, 16_384, 256),
        ] {
            let c = sea_cost(side);
            let bytes = level + level / 4;
            assert_eq!(c.gpu, Bytes(bytes), "{side}");
            assert_eq!(
                c.transient,
                Bytes(level),
                "{side}: the baked scratch, one level"
            );
            assert_eq!(c.staging, Bytes::ZERO);
            assert_eq!(c.transfer, Bytes::ZERO);
            assert_eq!(c.encode_blocks, blocks);
            assert_eq!(c.compresses_to(), None);
            assert!(!c.is_identity());
            assert!(!c.is_fallback(Bytes(bytes)), "{side}: exactly the estimate");
        }
    }
}

/// The seas a session wants: a drawn tile with water wants the sea of each
/// drape of its base layer it wears, once that drape is drawable; nothing
/// else, and nothing while the device struggles.
mod wants {
    use tuile_budget::cost::{sea_cost, SEA_SIDE};
    use tuile_budget::{
        Class, Decisions, NeedSet, Pressure, ResourceId, Source, Thermal, TileId, Urgency, Water,
    };
    use tuile_budget_fixtures::*;

    /// `tiles` drawn, wearing the base layer and the overlay 1 at imagery
    /// level 3, each with `water`.
    fn watery(tiles: &[TileId], water: Option<Water>) -> NeedSet {
        let mut need = drawn_layered(tiles, 3, &[0, 1]);
        for (_, n) in &mut need.drawn {
            n.water = water;
        }
        need
    }

    /// A change of the tiles with water changes the kept set of the tiles
    /// that read the shedding, and what keeping it in order costs is filed
    /// under its map: the step's work counts it.
    #[test]
    fn the_tiles_read_on_a_change_of_shedding_file_their_upkeep() {
        let tiles: Vec<TileId> = (0..8u64)
            .flat_map(|x| (0..8u64).map(move |y| t(4, x, y)))
            .collect();
        let mut r = Rig::interactive();
        run(&mut r, &watery(&tiles, Some(Water::Open)), 3);
        let kept: Vec<TileId> = tiles.iter().copied().step_by(2).collect();
        let d = r.step(&watery(&kept, Some(Water::Open)));
        let upkeep = d.stats.upkeep_by_map[tuile_budget::KeptMap::WantReaders as usize];
        assert!(upkeep > 0, "no upkeep filed for the readers");
    }

    /// The seas `ds` start.
    fn seas_started(ds: &[Decisions]) -> Vec<ResourceId> {
        ds.iter()
            .flat_map(|d| d.start.iter())
            .filter(|s| matches!(s.resource, ResourceId::Sea { .. }))
            .map(|s| s.resource)
            .collect()
    }

    /// Steps and completes everything asked, `n` steps; returns them.
    fn run(r: &mut Rig, need: &NeedSet, n: usize) -> Vec<Decisions> {
        let mut out = Vec::new();
        for _ in 0..n {
            let d = r.step(need);
            r.complete(&d);
            out.push(d);
        }
        out
    }

    /// **A drawn tile with water wants its base drape's sea, once that
    /// drape is drawable**: derived (no store, no network), of the sea's
    /// class, never an overlay's sea, and held at exactly its estimate.
    #[test]
    fn a_drawn_watery_tile_wants_its_base_drapes_sea() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile], Some(Water::Shore));
        let mut r = Rig::interactive();
        let first = r.step(&need);
        assert!(
            seas_started(std::slice::from_ref(&first)).is_empty(),
            "no sea before its drape is drawable"
        );
        r.complete(&first);
        let ds = run(&mut r, &need, 20);
        let sea = ResourceId::sea_of(dl(tile, 0, 3)).unwrap();
        assert_eq!(seas_started(&ds), [sea], "the base drape's sea, once");
        let start = ds
            .iter()
            .flat_map(|d| d.start.iter())
            .find(|s| s.resource == sea)
            .unwrap();
        assert_eq!((start.class, start.source), (Class::Sea, Source::Derived));
        let v = r.b.resource(sea).unwrap();
        assert_eq!(v.gpu, sea_cost(SEA_SIDE).gpu, "held at its estimate");
        assert_eq!(r.b.want_urgency(sea), Some(Urgency::Sea));
        assert_eq!(r.b.ledger().gpu[Class::Sea], sea_cost(SEA_SIDE).gpu);
        assert!(r
            .b
            .resource(ResourceId::sea_of(dl(tile, 1, 3)).unwrap())
            .is_none());
    }

    /// **No water, no sea**: the same view without water wants none, and
    /// decides as a view of before, digest for digest.
    #[test]
    fn a_need_without_water_wants_no_sea() {
        let tiles = [t(3, 1, 1), t(3, 2, 1)];
        let dry = watery(&tiles, None);
        let mut a = Rig::interactive();
        let mut b = Rig::interactive();
        let plain = drawn_layered(&tiles, 3, &[0, 1]);
        for _ in 0..20 {
            let (da, db) = (a.step(&dry), b.step(&plain));
            assert_eq!(da.digest(), db.digest());
            assert!(seas_started(std::slice::from_ref(&da)).is_empty());
            a.complete(&da);
            b.complete(&db);
        }
    }

    /// **The device's strain sheds the seas**: a memory warning, a hot
    /// device, a relaxed level of detail each make the budget want none;
    /// when it eases they are wanted again.
    #[test]
    fn a_strained_device_wants_no_sea_and_wants_them_again_when_it_eases() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile], Some(Water::Open));
        let sea = ResourceId::sea_of(dl(tile, 0, 3)).unwrap();
        let wanted = |r: &Rig| r.b.want_urgency(sea).is_some();
        let mut r = Rig::interactive();
        run(&mut r, &need, 20);
        assert!(wanted(&r) && !r.b.sheds_optional());
        r.b.set_thermal(Thermal::Serious);
        assert!(r.b.sheds_optional());
        run(&mut r, &need, 2);
        assert!(!wanted(&r), "a hot device wants no sea");
        r.b.set_thermal(Thermal::Nominal);
        run(&mut r, &need, 2);
        assert!(wanted(&r), "a cool one wants it again");
        r.b.set_pressure(Pressure::Warning);
        run(&mut r, &need, 2);
        assert!(!wanted(&r), "a memory warning sheds it");
        r.b.set_pressure(Pressure::Normal);
        run(&mut r, &need, 2);
        assert!(wanted(&r));
    }

    /// A sea evicted while it is shed is derived again when the device
    /// eases: the want comes back, and so does the load.
    #[test]
    fn a_shed_sea_is_derived_again() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile], Some(Water::Open));
        let sea = ResourceId::sea_of(dl(tile, 0, 3)).unwrap();
        let mut r = Rig::interactive();
        run(&mut r, &need, 2);
        r.b.set_thermal(Thermal::Critical);
        let shed = run(&mut r, &need, 20);
        assert!(seas_started(&shed).is_empty(), "nothing derived while shed");
        r.b.set_thermal(Thermal::Nominal);
        let back = run(&mut r, &need, 20);
        assert_eq!(seas_started(&back), [sea]);
    }

    /// A watery view whose camera is headed to a watery tile, a pose
    /// ahead, the candidates' seas as `preload` says: the tile shown, the
    /// tile ahead, the rig after 30 steps.
    fn headed_to_sea(preload: tuile_budget::SeaPreload) -> (TileId, TileId, Rig) {
        let shown = t(3, 1, 1);
        let ahead = t(3, 2, 1);
        let mut need = watery(&[shown], None);
        let mut cand = layered(ahead, 3, &[0, 1]);
        cand.water = Some(Water::Open);
        need.candidates.push((ahead, posed(cand)));
        let mut c = Rig::interactive_config();
        c.sea_preload = preload;
        let mut r = Rig::new(c);
        run(&mut r, &need, 30);
        (shown, ahead, r)
    }

    /// **A candidate's sea is not preloaded by default**: its drape is, and
    /// its sea waits for the tile to be drawn.
    #[test]
    fn a_candidates_sea_is_not_preloaded_by_default() {
        let (_, ahead, r) = headed_to_sea(tuile_budget::SeaPreload::DEFAULT);
        assert!(r.b.residency().drawable(ahead), "the candidate preloaded");
        for level in 0..23 {
            let sea = ResourceId::sea_of(dl(ahead, 0, level)).unwrap();
            assert_eq!(r.b.want_urgency(sea), None, "level {level}");
            assert!(r.b.resource(sea).is_none(), "level {level}");
        }
    }

    /// **A candidate's sea is a preload when asked**: a tile a pose ahead
    /// lists, with water, wants the sea of its base drape once that drape
    /// and its mesh are drawable, at the candidate's urgency, not the
    /// present need's.
    #[test]
    fn a_candidates_sea_is_wanted_at_its_urgency() {
        let (shown, ahead, r) = headed_to_sea(tuile_budget::SeaPreload {
            candidates: true,
            ..tuile_budget::SeaPreload::DEFAULT
        });
        assert!(r.b.residency().drawable(ahead), "the candidate preloaded");
        // The level its drape is preloaded at: the one it needs once drawn.
        let level = (0..23)
            .find(|l| r.b.want_urgency(dl(ahead, 0, *l)).is_some())
            .unwrap();
        let sea = ResourceId::sea_of(dl(ahead, 0, level)).unwrap();
        assert_eq!(r.b.want_urgency(sea), Some(Urgency::Candidate));
        assert!(r.b.resource(sea).is_some(), "its sea derived ahead");
        assert!(r
            .b
            .resource(ResourceId::sea_of(dl(shown, 0, 3)).unwrap())
            .is_none());
    }

    /// A dry tile drawn and settled, then its parent, with water, listed as
    /// its ancestor, the ancestors' seas as `preload` says: the parent, the
    /// rig 30 steps later.
    fn under_a_watery_ancestor(preload: tuile_budget::SeaPreload) -> (TileId, Rig) {
        let (parent, child) = (t(3, 1, 1), t(4, 2, 2));
        let mut need = watery(&[child], None);
        let mut c = Rig::interactive_config();
        c.sea_preload = preload;
        let mut r = Rig::new(c);
        // Settled first: the parent never stands in for the child.
        run(&mut r, &need, 20);
        let mut above = layered(parent, 3, &[0, 1]);
        above.water = Some(Water::Open);
        need.ancestors.push((parent, above));
        run(&mut r, &need, 30);
        (parent, r)
    }

    /// The seas of `tile`'s base drapes the session wants or holds, each
    /// with its urgency.
    fn seas_ahead(r: &Rig, tile: TileId) -> Vec<Option<Urgency>> {
        (0..23)
            .filter_map(|level| ResourceId::sea_of(dl(tile, 0, level)))
            .filter(|sea| r.b.want_urgency(*sea).is_some() || r.b.resource(*sea).is_some())
            .map(|sea| r.b.want_urgency(sea))
            .collect()
    }

    /// **An ancestor's sea is not derived ahead by default**: its drape is
    /// preloaded, and its sea waits for the tile to be drawn; asked for, it
    /// is derived at the ancestor's urgency.
    #[test]
    fn an_ancestors_sea_is_not_derived_ahead_by_default() {
        let asked = tuile_budget::SeaPreload {
            ancestors: true,
            ..tuile_budget::SeaPreload::DEFAULT
        };
        let (parent, r) = under_a_watery_ancestor(asked);
        assert_eq!(seas_ahead(&r, parent), [Some(Urgency::Ancestor)]);
        let (parent, r) = under_a_watery_ancestor(tuile_budget::SeaPreload::DEFAULT);
        assert!(r.b.residency().drawable(parent), "the ancestor preloaded");
        assert_eq!(seas_ahead(&r, parent), [], "its sea derived ahead");
    }

    /// **A new epoch of a drape's layer refreshes its sea**: new imagery is
    /// a new sea, derived again once the drape is, and an epoch of another
    /// layer leaves it alone.
    #[test]
    fn a_layer_epoch_refreshes_its_seas() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile], Some(Water::Shore));
        let sea = ResourceId::sea_of(dl(tile, 0, 3)).unwrap();
        let mut r = Rig::interactive();
        run(&mut r, &need, 20);
        r.b.new_epoch(Class::Drape, Some(tuile_budget::LayerId(1)));
        assert!(
            seas_started(&run(&mut r, &need, 20)).is_empty(),
            "another layer's epoch"
        );
        r.b.new_epoch(Class::Drape, Some(tuile_budget::LayerId(0)));
        assert_eq!(
            seas_started(&run(&mut r, &need, 30)),
            [sea],
            "derived again"
        );
    }

    /// **Seas never raise the level of detail's scale**: with the sea's
    /// class held to the room of one sea (and its derivation's scratch),
    /// two watery tiles fill it and the second waits; the scale stays at
    /// 1.0 and the class never crosses its limit.
    #[test]
    fn seas_at_their_limit_never_raise_the_scale() {
        let one = sea_cost(SEA_SIDE).gpu;
        let mut c = Rig::interactive_config();
        // One sea and its derivation's scratch: no room for a second's.
        let limit = one.scaled(5, 2);
        c.hard_limit[Class::Sea] = limit;
        c.target[Class::Sea] = c.hard_limit[Class::Sea];
        c.overflow[Class::Sea] = tuile_budget::Bytes::ZERO;
        let mut r = Rig::new(c);
        let need = watery(&[t(3, 1, 1), t(3, 2, 1)], Some(Water::Open));
        for d in run(&mut r, &need, 40) {
            assert_eq!(d.sse_scale_milli, 1_000, "a sea moved the scale");
            assert!(d.stats.gpu[Class::Sea] <= limit);
        }
        assert!(r.b.ledger().gpu[Class::Sea] >= one, "one sea held");
    }
}

/// What the draw set says of the seas: a drape whose sea is drawable wears
/// it, and a sea worn is drawn, so protected; shed, it is neither.
mod worn {
    use tuile_budget::{
        Decisions, LayerId, NeedSet, Protection, ResourceId, Thermal, TileId, Water,
    };
    use tuile_budget_fixtures::*;

    fn watery(tiles: &[TileId]) -> NeedSet {
        let mut need = drawn_layered(tiles, 3, &[0, 1]);
        for (_, n) in &mut need.drawn {
            n.water = Some(Water::Shore);
        }
        need
    }

    fn run(r: &mut Rig, need: &NeedSet, n: usize) -> Decisions {
        let mut last = r.step(need);
        for _ in 0..n {
            r.complete(&last);
            last = r.step(need);
        }
        last
    }

    /// **A drape wears its sea once the sea is drawable**: the base layer's
    /// choice says so, the overlay's never does, and the sea worn is drawn —
    /// protected from the sweep like the drape it is worn with.
    #[test]
    fn a_drawable_sea_is_worn_with_its_drape_and_drawn() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile]);
        let mut r = Rig::interactive();
        let d = run(&mut r, &need, 20);
        let item = d.draw.get(ResourceId::Mesh(tile)).unwrap();
        let base = item.drape(LayerId(0)).unwrap();
        let sea = ResourceId::sea_of(base.resource).unwrap();
        assert!(base.sea && base.worn_sea() == Some(sea));
        assert!(
            !item.drape(LayerId(1)).unwrap().sea,
            "no overlay wears a sea"
        );
        assert_eq!(
            r.b.resource(sea).unwrap().protected,
            Some(Protection::Drawn)
        );
    }

    /// **Shed, a sea is neither worn nor protected**: the drape stops
    /// wearing it the step the strain begins, and wears it again when it
    /// ends.
    #[test]
    fn a_shed_sea_is_not_worn_nor_protected() {
        let tile = t(3, 1, 1);
        let need = watery(&[tile]);
        let mut r = Rig::interactive();
        run(&mut r, &need, 20);
        r.b.set_thermal(Thermal::Serious);
        let d = run(&mut r, &need, 1);
        let base = *d
            .draw
            .get(ResourceId::Mesh(tile))
            .unwrap()
            .drape(LayerId(0))
            .unwrap();
        assert!(!base.sea, "shed, the sea is not worn");
        let sea = ResourceId::sea_of(base.resource).unwrap();
        if let Some(v) = r.b.resource(sea) {
            assert_eq!(v.protected, None);
        }
        r.b.set_thermal(Thermal::Nominal);
        let d = run(&mut r, &need, 20);
        let base = *d
            .draw
            .get(ResourceId::Mesh(tile))
            .unwrap()
            .drape(LayerId(0))
            .unwrap();
        assert!(base.sea, "eased, it is worn again");
    }

    /// The digest hashes a sea worn: a draw set that wears one is not the
    /// one that does not.
    #[test]
    fn the_digest_tells_a_sea_worn() {
        let tile = t(3, 1, 1);
        let mut r = Rig::interactive();
        let mut d = run(&mut r, &watery(&[tile]), 20);
        let worn = d.digest();
        for i in &mut d.draw.items {
            for c in &mut i.drapes {
                c.sea = false;
            }
        }
        assert_ne!(worn, d.digest());
    }
}

/// A sea goes with its drape, and a host can let every sea go at once.
mod dependent {
    use tuile_budget::config::Pool;
    use tuile_budget::cost::{sea_cost, SEA_SIDE};
    use tuile_budget::score::{Reason, Side};
    use tuile_budget::{
        check, Bytes, Class, Micros, NeedSet, Pressure, ResourceId, ResourceState, SeaYield,
        StepRecord, TileId, Violations, Water,
    };
    use tuile_budget_fixtures::*;

    fn watery(tiles: &[TileId]) -> NeedSet {
        let mut need = drawn_draped(tiles, 3);
        for (_, n) in &mut need.drawn {
            n.water = Some(Water::Shore);
        }
        need
    }

    /// Whether `r` is on the GPU.
    fn drawable(r: &Rig, x: ResourceId) -> bool {
        r.b.resource(x)
            .is_some_and(|v| v.state == ResourceState::Drawable)
    }

    /// A rig whose drapes have room for three, seas plenty, outside any
    /// pool: a pan evicts drapes to make room for the next.
    fn tight() -> Rig {
        let mut c = Rig::interactive_config();
        c.pool = Pool::NONE;
        let three = drape().scaled(7, 2);
        c.target[Class::Drape] = three;
        c.overflow[Class::Drape] = Bytes::ZERO;
        c.hard_limit[Class::Drape] = three.scaled(3, 2);
        c.hard_limit[Class::Sea] = Bytes::mib(64);
        c.target[Class::Sea] = Bytes::mib(32);
        Rig::new(c)
    }

    /// **A drape evicted takes its sea in the same step** (I-S1): across a
    /// pan that evicts drapes for room, no sea is ever held without its
    /// drape, and the evictions name both.
    #[test]
    fn a_drape_evicted_takes_its_sea_in_the_same_step() {
        let mut r = tight();
        let mut together = 0;
        let mut seen = std::collections::BTreeSet::new();
        for x in 0..12u64 {
            let need = watery(&[t(4, x, 3), t(4, x + 1, 3)]);
            for _ in 0..6 {
                let d = r.step(&need);
                for e in &d.evict {
                    if let Some(sea) = ResourceId::sea_of(*e) {
                        if d.evict.contains(&sea) {
                            together += 1;
                        }
                    }
                }
                r.complete(&d);
                for y in 0..14u64 {
                    let sea = ResourceId::sea_of(dr(t(4, y, 3), 3)).unwrap();
                    if drawable(&r, sea) {
                        seen.insert(sea);
                        assert!(drawable(&r, dr(t(4, y, 3), 3)), "{sea:?} held alone");
                    }
                }
            }
        }
        assert!(seen.len() > 2, "seas were derived along the pan");
        assert!(together > 0, "a drape and its sea evicted together");
    }

    /// **A memory warning sheds the seas before any drape**: the sweep
    /// takes every sea, worn no more, before the drapes it must trim.
    #[test]
    fn a_memory_warning_sheds_seas_before_any_drape() {
        let tiles: Vec<TileId> = (0..4).map(|x| t(4, x, 3)).collect();
        let need = watery(&tiles);
        let mut r = Rig::interactive();
        r.settle(&need, 30);
        let seas = r.b.ledger().gpu[Class::Sea];
        assert!(
            seas >= sea_cost(SEA_SIDE).gpu.scaled(4, 1),
            "the four seas held"
        );
        // A device of 16 MiB under a critical warning: the pool's target
        // holds the drapes and not the seas.
        r.b.retarget(Bytes::mib(16));
        r.b.set_pressure(Pressure::Critical);
        let d = r.step(&need);
        let first_drape = d
            .evict
            .iter()
            .position(|e| matches!(e, ResourceId::Drape { .. }));
        let last_sea = d
            .evict
            .iter()
            .rposition(|e| matches!(e, ResourceId::Sea { .. }));
        if let (Some(fd), Some(ls)) = (first_drape, last_sea) {
            assert!(ls < fd, "a drape went before a sea");
        }
        let mut shed = d
            .scores
            .iter()
            .any(|e| e.reason == tuile_budget::score::Reason::Shed);
        r.complete(&d);
        for _ in 0..10 {
            let d = r.step(&need);
            shed |= d
                .scores
                .iter()
                .any(|e| e.reason == tuile_budget::score::Reason::Shed && e.class == Class::Sea);
            r.complete(&d);
        }
        assert!(shed, "the seas evicted as shed");
        assert!(
            r.b.ledger().gpu[Class::Sea] < seas,
            "the critical warning let seas go"
        );
        for x in &tiles {
            assert!(drawable(&r, dr(*x, 3)), "the drapes stay");
        }
    }

    /// **A sea's derivation in flight holds its class's slot, and the audit
    /// counts it**: the ledger's loads in flight against the slots' recount
    /// agree while a sea is ordered and not yet answered.
    #[test]
    fn the_audit_counts_a_sea_in_flight() {
        let need = watery(&[t(4, 0, 3)]);
        let mut r = Rig::interactive();
        for _ in 0..30 {
            let d = r.step(&need);
            if d.start
                .iter()
                .any(|s| matches!(s.resource, ResourceId::Sea { .. }))
            {
                assert_eq!(r.b.audit(), Ok(()));
                return;
            }
            r.complete(&d);
        }
        panic!("no sea ordered");
    }

    /// **A host that stops drawing seas lets every one go at once**, worn
    /// or not; the drapes stay.
    #[test]
    fn release_class_lets_every_sea_go() {
        let tiles = [t(4, 0, 3), t(4, 1, 3)];
        let need = watery(&tiles);
        let mut r = Rig::interactive();
        r.settle(&need, 30);
        let drapes = r.b.ledger().gpu[Class::Drape];
        assert!(r.b.ledger().gpu[Class::Sea] > Bytes::ZERO);
        let out = r.b.release_class(Class::Sea);
        assert_eq!(out.gpu.len(), 2);
        assert!(out.gpu.iter().all(|x| matches!(x, ResourceId::Sea { .. })));
        assert_eq!(r.b.ledger().gpu[Class::Sea], Bytes::ZERO);
        assert_eq!(r.b.ledger().gpu[Class::Drape], drapes);
        assert!(r.b.audit().is_ok());
    }

    /// Letting the drapes go takes their seas: no sea is left alone.
    #[test]
    fn release_class_of_the_drapes_takes_their_seas() {
        let need = watery(&[t(4, 0, 3)]);
        let mut r = Rig::interactive();
        r.settle(&need, 30);
        let out = r.b.release_class(Class::Drape);
        assert!(out.gpu.iter().any(|x| matches!(x, ResourceId::Sea { .. })));
        assert_eq!(r.b.ledger().gpu[Class::Sea], Bytes::ZERO);
    }

    /// **The sea's invariants hold on a watery session**, and the record
    /// check sees a sea worn under a memory signal.
    #[test]
    fn the_sea_invariants_hold_and_are_checked() {
        let tiles = [t(4, 0, 3), t(4, 1, 3)];
        let need = watery(&tiles);
        let mut r = Rig::interactive();
        let mut v = Violations::default();
        let cfg = Rig::interactive_config();
        let mut last = None;
        for i in 0..40u64 {
            let d = r.step(&need);
            let rec = StepRecord {
                step: i,
                frame: i,
                now: r.now,
                views_changed: false,
                eyes: 1,
                need: &need,
                events: &[],
                presence: &[],
                decisions: &d,
                ledger: r.b.ledger(),
                pressure: Pressure::Normal,
                thermal: tuile_budget::Thermal::Nominal,
                decide_wall: None,
            };
            check(&rec, &cfg, &mut v);
            r.complete(&d);
            last = Some(d);
        }
        for i in tuile_budget::observe::IS1..tuile_budget::observe::IS1 + 4 {
            assert_eq!(v.of(i), 0, "I-S{}", i + 1 - tuile_budget::observe::IS1);
        }
        // The same record, told it ran under a memory warning: a sea worn.
        let d = last.unwrap();
        assert!(d.draw.items.iter().any(|i| i.drapes.iter().any(|c| c.sea)));
        let rec = StepRecord {
            step: 40,
            frame: 40,
            now: r.now,
            views_changed: false,
            eyes: 1,
            need: &need,
            events: &[],
            presence: &[],
            decisions: &d,
            ledger: r.b.ledger(),
            pressure: Pressure::Warning,
            thermal: tuile_budget::Thermal::Nominal,
            decide_wall: None,
        };
        let mut w = Violations::default();
        check(&rec, &cfg, &mut w);
        assert_eq!(w.of(tuile_budget::observe::IS1 + 1), 1);
    }

    /// A pan over a sea class with room for two seas, the yield backoff as
    /// `sea_yield` says, until a sea is evicted for the next one's room;
    /// then the view goes back to that sea's tile alone, where it has all
    /// the room. The wait its eviction set, and how long after it the sea
    /// is delivered again.
    fn yielded_and_back(sea_yield: SeaYield) -> (Micros, Micros) {
        let mut c = Rig::interactive_config();
        c.pool = Pool::NONE;
        let two = sea_cost(SEA_SIDE).gpu.scaled(2, 1);
        c.hard_limit[Class::Sea] = two;
        c.target[Class::Sea] = two;
        c.overflow[Class::Sea] = Bytes::ZERO;
        c.sea_yield = sea_yield;
        let mut r = Rig::new(c);
        let mut taken = None;
        for i in 0..120u64 {
            let x = i / 10;
            let need = watery(&[t(4, x, 3), t(4, x + 1, 3), t(4, x + 2, 3)]);
            let now = r.now;
            let d = r.step(&need);
            r.complete(&d);
            taken = d
                .scores
                .iter()
                .find(|e| {
                    e.class == Class::Sea && e.side == Side::Evict && e.reason == Reason::Admission
                })
                .map(|e| (e.resource, now));
            if taken.is_some() {
                break;
            }
        }
        let (sea, at) = taken.expect("a sea evicted for another's room");
        let wait =
            r.b.snapshot()
                .resources
                .iter()
                .find(|x| x.id == sea)
                .map(|x| Micros(x.deliver_after.0 - at.0))
                .unwrap();
        let ResourceId::Sea { tile, .. } = sea else {
            unreachable!()
        };
        let need = watery(&[tile]);
        for _ in 0..240 {
            let now = r.now;
            let d = r.step(&need);
            r.complete(&d);
            if d.deliver.iter().any(|(x, _)| *x == sea) {
                return (wait, Micros(now.0 - at.0));
            }
        }
        panic!("{sea:?} never delivered again");
    }

    /// **A sea's yield backoff is the config's**: a sea evicted for another
    /// sea's room waits [`SeaYield::first`] before it is delivered again —
    /// a second by default — and a shorter first wait brings it back
    /// sooner, its room free.
    #[test]
    fn a_shorter_yield_brings_the_sea_back_sooner() {
        let short = SeaYield {
            first: Micros::from_millis(50),
            max: Micros::from_millis(200),
            max_doublings: 2,
        };
        let (wait, back) = yielded_and_back(SeaYield::DEFAULT);
        let (short_wait, short_back) = yielded_and_back(short);
        assert_eq!(wait, SeaYield::DEFAULT.first);
        assert_eq!(short_wait, short.first);
        assert!(back >= SeaYield::DEFAULT.first, "{back:?}");
        assert!(short_back >= short.first, "{short_back:?}");
        assert!(short_back < SeaYield::DEFAULT.first, "{short_back:?}");
    }

    /// **The pool's hard limit holds with seas in it, and no sea takes the
    /// room of anything else**: on a small device a watery view fills the
    /// pool; its members never cross its hard limit, and every eviction
    /// made for a sea's room is a sea's.
    #[test]
    fn the_pool_holds_and_seas_take_no_other_room() {
        let mut c = tuile_budget::BudgetConfig::interactive(Bytes::mib(24));
        c.pinned_level = None;
        let pool = c.pool;
        let mut r = Rig::new(c);
        let tiles: Vec<TileId> = (0..8).map(|x| t(4, x, 3)).collect();
        let need = watery(&tiles);
        let mut held = Bytes::ZERO;
        for _ in 0..60 {
            let d = r.step(&need);
            held = held.max(d.stats.gpu[Class::Sea]);
            let pooled = Class::ALL
                .iter()
                .filter(|c| pool.holds(**c))
                .fold(Bytes::ZERO, |a, c| a.plus(d.stats.gpu[*c]));
            assert!(pooled <= pool.hard_limit, "{pooled:?}");
            let seas_only = !d.deliver.is_empty()
                && d.deliver
                    .iter()
                    .all(|(x, _)| matches!(x, ResourceId::Sea { .. }));
            if seas_only {
                assert!(!d.scores.iter().any(|e| {
                    e.reason == tuile_budget::score::Reason::Admission && e.class != Class::Sea
                }));
            }
            r.complete(&d);
        }
        assert!(held > Bytes::ZERO, "seas were held in the pool");
    }
}
