// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The poses beyond the present one, as the budget reads them
//! (`docs/explorations/budget-preload-by-expected-value.md` §7bis, D4–D8):
//! the geometry that turns a pose into its wants, each tile with the
//! probability that the pose draws it and when.
//!
//! - [`Source`]: where a pose comes from — the present view (protected, its
//!   own pass, never delayed by anything here), a predicted pose (an
//!   instant, a spread, a weight) or an exact path's (an instant, certain).
//! - [`p_in_view`]: the probability that a predicted pose's field holds a
//!   tile, its spread taken as independent errors per channel (the product
//!   of the marginal integrals over the tile's angular interval, Zou et al.,
//!   arXiv 1906.08575), in f64, quantised once by the caller.
//! - [`reachable_floor`]: the reachable floor's synthetic pose (D8): the
//!   ground the fastest gesture the envelope allows can uncover before a
//!   load started now lands, listed at most `G` levels under its need.
//!
//! Everything here is geometry and floats, outside the decider: the budget
//! reads only what [`tuile_budget::PoseWants`] carries, quantised.

use glam::DVec3;

use crate::budget::{Micros, CERTAIN};
use crate::math::BoundingVolume;
use crate::source::{TileId, TileTree};
use crate::traversal::{ViewState, SSE_NEAR_DEPTH};

/// One standard deviation per channel of a predicted pose, in the frame of
/// the present pose: ground east and north (m), the log of the height, the
/// heading and the pitch (rad) — the camera's motion model's five channels
/// (`docs/explorations/camera-forecast-trait.md` §1.2). All zero: exact.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spread {
    pub east_m: f32,
    pub north_m: f32,
    pub log_height: f32,
    pub heading_rad: f32,
    pub pitch_rad: f32,
}

impl Spread {
    /// Whether it says nothing is uncertain.
    pub fn is_exact(&self) -> bool {
        [
            self.east_m,
            self.north_m,
            self.log_height,
            self.heading_rad,
            self.pitch_rad,
        ]
        .iter()
        .all(|v| !v.is_finite() || *v <= 0.0)
    }

    /// The angular spread, radians, a height `h` above the ground: heading
    /// and pitch with the ground's spread brought to an angle at the
    /// nearest distance there is, the height (an upper bound).
    pub fn angular(&self, h: f64) -> f64 {
        let ground = f64::from(self.east_m).hypot(f64::from(self.north_m)) / h.max(1.0);
        let (y, p) = (f64::from(self.heading_rad), f64::from(self.pitch_rad));
        (y * y + p * p + ground * ground).sqrt()
    }
}

/// The gesture a predicted pose stands for, from the present camera: the
/// motion the forecast carries on (its mean), or one of the moves a hand
/// can make — a zoom in or out, a turn, a tilt, a pan — at an amplitude
/// (`tuile_camera::predict`'s fan). Each move's pose sees other levels
/// than the drawn one: a zoom out the coarser ground, a zoom in the
/// finer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Motion {
    /// The forecast's mean: the motion under way carried on.
    #[default]
    Mean,
    ZoomIn,
    ZoomOut,
    TurnLeft,
    TurnRight,
    TiltUp,
    TiltDown,
    PanForward,
    PanBack,
    PanLeft,
    PanRight,
    /// The camera held where it is: the present pose at a later instant.
    Hold,
    /// Several moves at once (the forecast's `a+b`).
    Combo,
}

impl Motion {
    /// Every motion, in order.
    pub const ALL: [Motion; 13] = [
        Motion::Mean,
        Motion::ZoomIn,
        Motion::ZoomOut,
        Motion::TurnLeft,
        Motion::TurnRight,
        Motion::TiltUp,
        Motion::TiltDown,
        Motion::PanForward,
        Motion::PanBack,
        Motion::PanLeft,
        Motion::PanRight,
        Motion::Hold,
        Motion::Combo,
    ];

    /// Its label in a report.
    pub fn label(self) -> &'static str {
        match self {
            Motion::Mean => "mean",
            Motion::ZoomIn => "zoom_in",
            Motion::ZoomOut => "zoom_out",
            Motion::TurnLeft => "turn_left",
            Motion::TurnRight => "turn_right",
            Motion::TiltUp => "tilt_up",
            Motion::TiltDown => "tilt_down",
            Motion::PanForward => "pan_forward",
            Motion::PanBack => "pan_back",
            Motion::PanLeft => "pan_left",
            Motion::PanRight => "pan_right",
            Motion::Hold => "hold",
            Motion::Combo => "combo",
        }
    }

    /// Its code on a wire.
    pub fn code(self) -> u8 {
        match self {
            Motion::Mean => 0,
            Motion::ZoomIn => 1,
            Motion::ZoomOut => 2,
            Motion::TurnLeft => 3,
            Motion::TurnRight => 4,
            Motion::TiltUp => 5,
            Motion::TiltDown => 6,
            Motion::PanForward => 7,
            Motion::PanBack => 8,
            Motion::PanLeft => 9,
            Motion::PanRight => 10,
            Motion::Hold => 11,
            Motion::Combo => 12,
        }
    }

    /// The motion of a forecast's label: one of [`Motion::label`]'s, a
    /// combination (`a+b`) as [`Motion::Combo`], anything else the mean.
    pub fn of_label(label: &str) -> Motion {
        if label.contains('+') {
            return Motion::Combo;
        }
        Motion::ALL
            .into_iter()
            .find(|m| m.label() == label)
            .unwrap_or_default()
    }

    /// The motion of a wire code; an unknown code is the mean.
    pub fn of_code(c: u8) -> Motion {
        Motion::ALL
            .into_iter()
            .find(|m| m.code() == c)
            .unwrap_or_default()
    }
}

/// Where a pose comes from (D4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// The view displayed now: protected — its pass is separate and first,
    /// its wants are never delayed, evicted or coarsened by a candidate.
    Present,
    /// A pose the camera's forecast predicts, due `at` from now: the
    /// gesture it stands for and that gesture's amplitude (log-height for
    /// a zoom, radians for a turn or a tilt), its spread, and its weight,
    /// thousandths: how likely that gesture is from the present camera,
    /// given how it moves.
    Predicted {
        at: Micros,
        motion: Motion,
        amplitude: f32,
        spread: Spread,
        weight_permille: u16,
    },
    /// A pose of an exact path (a film's frame, a glide, a replay), due
    /// `at` from now: certain, no spread, nothing speculated.
    Exact { at: Micros },
}

/// How many standard deviations a predicted pose's frustum is widened by:
/// `Φ⁻¹(1 − p_min)` for the specification's value floor `p_min` = 1 %
/// (a tile under it would be let go as soon as it landed, law 7).
pub const SPREAD_Z: f64 = 2.326;

/// A predicted pose as the present view's one pass carries it
/// ([`crate::traversal::traverse_ahead`]): its mean `view`, its field
/// widened by [`SPREAD_Z`] deviations of its angular spread, `height`
/// above the ground.
pub fn envelope(view: &ViewState, spread: &Spread, height: f64) -> crate::traversal::Envelope {
    let widen = SPREAD_Z * spread.angular(height.max(1.0));
    crate::traversal::Envelope {
        view: *view,
        widen_rad: if widen.is_finite() {
            widen.max(0.0)
        } else {
            0.0
        },
    }
}

/// The standard normal's distribution function.
fn phi(x: f64) -> f64 {
    0.5 * libm::erfc(-x / std::f64::consts::SQRT_2)
}

/// The probability that an error of standard deviation `s` around `delta`
/// lands within `[−a, a]`.
fn within(a: f64, delta: f64, s: f64) -> f64 {
    if s <= 0.0 || !s.is_finite() {
        return if delta.abs() <= a { 1.0 } else { 0.0 };
    }
    (phi((a - delta) / s) - phi((-a - delta) / s)).clamp(0.0, 1.0)
}

/// The probability that `view`, its pose uncertain by `spread`, holds
/// `volume` in its field (§2.3 of the design): the product of the marginal
/// probabilities in heading and in pitch that the tile's angular interval
/// meets the screen's, each a difference of the normal's distribution.
/// `height` is the eye's height above the ground (the ground spread's
/// lever). Linearised to first order; a volume the eye is inside is
/// always in view.
pub fn p_in_view(view: &ViewState, spread: &Spread, volume: &BoundingVolume, height: f64) -> f64 {
    let (centre, radius) = volume.bounding_sphere();
    Field::of(view, spread, height).p(centre, radius)
}

/// A pose's field as [`p_in_view`] reads it, what does not depend on the
/// tile computed once: its frame, its half angles, its spreads.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    eye: DVec3,
    f: DVec3,
    r: DVec3,
    u: DVec3,
    /// The frame is degenerate: every tile is in view.
    flat: bool,
    hh: f64,
    vh: f64,
    ground: f64,
    heading: f64,
    pitch: f64,
    sigma_h: f64,
}

impl Field {
    /// `view`'s field, uncertain by `spread`, `height` above the ground.
    pub fn of(view: &ViewState, spread: &Spread, height: f64) -> Field {
        let f = view.direction();
        let r = f.cross(view.up()).normalize_or_zero();
        let u = r.cross(f).normalize_or_zero();
        let (hh, vh) = view.half_angles();
        Field {
            eye: view.position(),
            f,
            r,
            u,
            flat: r == DVec3::ZERO || u == DVec3::ZERO,
            hh,
            vh,
            ground: f64::from(spread.east_m).hypot(f64::from(spread.north_m)),
            heading: f64::from(spread.heading_rad),
            pitch: f64::from(spread.pitch_rad),
            sigma_h: height.max(1.0) * f64::from(spread.log_height),
        }
    }

    /// The probability it holds the sphere of `centre` and `radius`.
    pub fn p(&self, centre: DVec3, radius: f64) -> f64 {
        let to = centre - self.eye;
        let d = to.length();
        if d <= radius || d <= 1e-9 || self.flat {
            return 1.0;
        }
        let (x, y, z) = (to.dot(self.r), to.dot(self.u), to.dot(self.f));
        let yaw = libm::atan2(x, z);
        let pitch = libm::atan2(y, x.hypot(z));
        let alpha = libm::asin((radius / d).min(1.0));
        let s_yaw = (self.heading.powi(2) + (self.ground / d).powi(2)).sqrt();
        let s_pitch = (self.pitch.powi(2) + (self.sigma_h * libm::cos(pitch) / d).powi(2)).sqrt();
        within(self.hh + alpha, yaw, s_yaw) * within(self.vh + alpha, pitch, s_pitch)
    }
}

/// A probability as the budget reads it: [`CERTAIN`] units, rounded.
pub fn quantised(p: f64) -> u16 {
    let p = if p.is_finite() {
        p.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // In range by the clamp.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let q = (p * f64::from(CERTAIN)).round() as u16;
    q
}

/// A predicted pose as its wants are read: its mean view, its spread, its
/// weight, when it is due.
#[derive(Clone, Copy, Debug)]
pub struct PredictedPose {
    pub view: ViewState,
    pub spread: Spread,
    pub weight_permille: u16,
    pub due: Micros,
}

/// The predicted poses' wants, from what the present pass listed for their
/// envelopes ([`crate::traversal::AheadNeeds`]; bit `k`, `poses[k]`): each
/// tile pose `k` lists, due when it is, with its weight times the chance
/// its field holds the tile ([`p_in_view`], on the volume the pass priced
/// it on), quantised; a tile of no chance is not listed.
///
/// In one sweep of the tiles, each pose's field prepared once; the tiles
/// listed on one volume (a chosen tile's children, on their parent's) are
/// priced once a pose.
pub fn predicted_wants(
    needs: &crate::traversal::AheadNeeds,
    poses: &[PredictedPose],
) -> Vec<Vec<(TileId, u16, Micros)>> {
    let poses = &poses[..poses.len().min(crate::traversal::MAX_AHEAD_VIEWS)];
    let fields: Vec<(Field, f64)> = poses
        .iter()
        .map(|p| {
            let height = crate::geo::ecef_to_geodetic(p.view.position()).height;
            (
                Field::of(&p.view, &p.spread, height),
                f64::from(p.weight_permille.min(1_000)) / 1_000.0,
            )
        })
        .collect();
    let all = if poses.len() >= 64 {
        u64::MAX
    } else {
        (1u64 << poses.len()) - 1
    };
    let mut wants: Vec<Vec<(TileId, u16, Micros)>> = vec![Vec::new(); poses.len()];
    // The last volume priced, and each pose's quantised chance on it.
    let mut last: Option<TileId> = None;
    let mut priced = vec![None::<u16>; poses.len()];
    for t in &needs.tiles {
        let mut bits = t.envelopes & all;
        if bits == 0 {
            continue;
        }
        if last != Some(t.on) {
            last = Some(t.on);
            priced.fill(None);
        }
        let mut sphere = None;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let q = *priced[k].get_or_insert_with(|| {
                let (centre, radius) = *sphere.get_or_insert_with(|| t.volume.bounding_sphere());
                let (field, weight) = &fields[k];
                quantised(weight * field.p(centre, radius))
            });
            if q > 0 {
                wants[k].push((t.tile, q, poses[k].due));
            }
        }
    }
    wants
}

/// What the reachable floor is listed for
/// (`docs/explorations/budget-preload-by-expected-value.md` §2.2 b).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reachable {
    /// `G`: how many levels under its need the uncovered ground may be.
    pub gap_levels: u32,
    /// `v_pan · T_exp`, metres: how far the fastest pan carries the eye
    /// before a load started at its start lands.
    pub reach_m: f64,
    /// `n`: the finest level the present view draws the ground at; no
    /// level finer is listed (a zoom in is the forecast's).
    pub need_level: u32,
    /// The pinned floor's last level: what is always there, not listed.
    pub floor_level: Option<u32>,
    /// The walk's bound, tiles visited; past it the walk is dropped whole.
    pub max_visits: u32,
}

/// The reachable floor's tiles (§2.2 b, D8): every ground tile of a level
/// between the pinned floor and the present need `n` that some pose
/// within the envelope — the eye carried `reach_m` over the ground, any
/// heading, any pitch — wants at least `G` levels coarser than its need.
/// It is the traversal's own refinement rule, isotropic (rotations are
/// free), the distance shortened by the reach and the threshold raised
/// `2^G` times: a tile's children are listed when its error at
/// `max(d − reach, near)` exceeds `τ · 2^G`. Whatever pose the gesture
/// reaches then finds the ground under it at most `G` levels under its
/// need. A tile whose children wait on its own content is a leaf until it
/// lands. Returns the tiles in walk order (coarse first), and whether the
/// bound cut the walk (then nothing is to be used of it).
pub fn reachable_floor(
    tree: &dyn TileTree,
    view: &ViewState,
    tau: f64,
    r: &Reachable,
) -> (Vec<TileId>, bool) {
    let mut out = Vec::new();
    let mut frontier: Vec<TileId> = tree
        .roots()
        .into_iter()
        .filter(|t| tree.mesh_class(*t).is_ground())
        .collect();
    let coarser = f64::from(1u32 << r.gap_levels.min(16));
    let eye = view.position();
    let mut visits = 0u32;
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for t in frontier {
            visits = visits.saturating_add(1);
            if visits > r.max_visits {
                return (Vec::new(), true);
            }
            let level = tree.level(t);
            let props = tree.properties(t);
            if props.has_content && r.floor_level.is_none_or(|p| level > p) {
                out.push(t);
            }
            if level >= r.need_level || (props.has_content && !tree.can_refine(t)) {
                continue;
            }
            let d = (props.bounding_volume.distance_to_point(eye) - r.reach_m).max(SSE_NEAR_DEPTH);
            let sse = view.screen_space_error(props.geometric_error, d);
            if sse > tau * tree.sse_factor(t) * coarser {
                next.extend(
                    tree.children(t)
                        .into_iter()
                        .filter(|c| tree.mesh_class(*c).is_ground()),
                );
            }
        }
        frontier = next;
    }
    (out, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec2;

    fn view() -> ViewState {
        ViewState::perspective(
            DVec3::ZERO,
            DVec3::NEG_Z,
            DVec3::Y,
            DVec2::new(1920.0, 1080.0),
            60f64.to_radians(),
        )
    }

    fn ball(at: DVec3, radius: f64) -> BoundingVolume {
        BoundingVolume::Sphere(crate::math::Sphere { center: at, radius })
    }

    /// A flat quadtree of side 2²⁰ m in the plane `z = 0`, level `l`'s
    /// tiles `2²⁰⁻ˡ` m wide, their geometric error a 64th of their side.
    struct Plane;

    const SIDE: f64 = 1_048_576.0;

    fn id(l: u32, x: u64, y: u64) -> TileId {
        TileId(u64::from(l) << 48 | x << 24 | y)
    }

    fn coord(t: TileId) -> (u32, u64, u64) {
        ((t.0 >> 48) as u32, (t.0 >> 24) & 0xff_ffff, t.0 & 0xff_ffff)
    }

    impl TileTree for Plane {
        fn roots(&self) -> Vec<TileId> {
            vec![id(0, 0, 0)]
        }
        fn children(&self, t: TileId) -> Vec<TileId> {
            let (l, x, y) = coord(t);
            if l >= 20 {
                return Vec::new();
            }
            (0..4)
                .map(|k| id(l + 1, 2 * x + (k & 1), 2 * y + (k >> 1)))
                .collect()
        }
        fn parent(&self, t: TileId) -> Option<TileId> {
            let (l, x, y) = coord(t);
            (l > 0).then(|| id(l - 1, x / 2, y / 2))
        }
        fn level(&self, t: TileId) -> u32 {
            coord(t).0
        }
        fn properties(&self, t: TileId) -> crate::source::TileProperties {
            let (l, x, y) = coord(t);
            let w = SIDE / f64::from(1u32 << l);
            let c = DVec3::new((x as f64 + 0.5) * w, (y as f64 + 0.5) * w, 0.0);
            crate::source::TileProperties {
                bounding_volume: ball(c, w * std::f64::consts::FRAC_1_SQRT_2),
                geometric_error: w / 64.0,
                refine: crate::source::Refine::Replace,
                has_content: true,
            }
        }
    }

    fn above(h: f64) -> ViewState {
        ViewState::perspective(
            DVec3::new(SIDE / 2.0 + 1.0, SIDE / 2.0 + 1.0, h),
            DVec3::NEG_Z,
            DVec3::Y,
            DVec2::new(1920.0, 1080.0),
            60f64.to_radians(),
        )
    }

    fn walk(reach_m: f64, gap: u32, max_visits: u32) -> (Vec<TileId>, bool) {
        let r = Reachable {
            gap_levels: gap,
            reach_m,
            need_level: 14,
            floor_level: Some(2),
            max_visits,
        };
        reachable_floor(&Plane, &above(2_000.0), 2.0, &r)
    }

    /// The reachable floor (D8): above the pinned floor and never finer
    /// than the present need; a farther reach uncovers more ground (every
    /// tile the shorter one lists, and more); a larger gap lists it
    /// coarser (fewer tiles); cut at its bound, nothing is used of it.
    #[test]
    fn the_reachable_floor_follows_the_envelope_and_its_bound() {
        let (near, cut) = walk(0.0, 1, 100_000);
        assert!(!cut && !near.is_empty());
        for t in &near {
            let l = coord(*t).0;
            assert!(l > 2 && l <= 14, "level {l} listed");
        }
        let (far, _) = walk(6_000.0, 1, 100_000);
        let far_set: std::collections::BTreeSet<TileId> = far.iter().copied().collect();
        assert!(
            near.iter().all(|t| far_set.contains(t)),
            "a farther reach dropped a tile"
        );
        assert!(far.len() > near.len(), "{} vs {}", far.len(), near.len());
        let (coarse, _) = walk(6_000.0, 3, 100_000);
        assert!(
            coarse.len() < far.len(),
            "{} vs {}",
            coarse.len(),
            far.len()
        );
        // A larger gap stops refining sooner: every tile it lists, the
        // smaller one lists too (under the eye both reach the need's level).
        assert!(
            coarse.iter().all(|t| far_set.contains(t)),
            "a larger gap listed a tile the smaller did not"
        );
        assert_eq!(walk(6_000.0, 1, 10), (Vec::new(), true));
    }

    /// A pose's wants are the tiles its own bit marks, each at its weight
    /// times the chance its field holds it: a tile out of an exact pose's
    /// field is not listed, one of another pose's bit neither; tiles listed
    /// on one volume are priced alike, a tile on its own volume apart.
    #[test]
    fn a_pose_wants_the_tiles_of_its_own_bit_at_their_chance() {
        use crate::traversal::{AheadNeeds, AheadTile};
        let tile = |id: u64, on: u64, envelopes: u64, at: DVec3| AheadTile {
            tile: TileId(id),
            on: TileId(on),
            frames: 0,
            envelopes,
            volume: ball(at, 10.0),
        };
        let ahead = DVec3::new(0.0, 0.0, -1_000.0);
        let aside = DVec3::new(300.0, 0.0, -1_000.0);
        let behind = DVec3::new(0.0, 0.0, 1_000.0);
        let needs = AheadNeeds {
            tiles: vec![
                tile(1, 9, 0b01, ahead),
                tile(2, 2, 0b10, ahead),
                tile(3, 9, 0b11, ahead),
                tile(4, 4, 0b01, behind),
                tile(5, 5, 0b10, aside),
            ],
            ..AheadNeeds::default()
        };
        let due = Micros(500_000);
        let pose = |w: u16, spread: Spread| PredictedPose {
            view: view(),
            spread,
            weight_permille: w,
            due,
        };
        let spread = Spread {
            heading_rad: 0.2,
            ..Spread::default()
        };
        let wants = predicted_wants(&needs, &[pose(500, Spread::default()), pose(1000, spread)]);
        let half = quantised(0.5);
        assert_eq!(
            wants[0],
            vec![(TileId(1), half, due), (TileId(3), half, due)]
        );
        let on = |at: DVec3| quantised(p_in_view(&view(), &spread, &ball(at, 10.0), 0.0));
        assert!(on(aside) < on(ahead));
        assert_eq!(
            wants[1],
            vec![
                (TileId(2), on(ahead), due),
                (TileId(3), on(ahead), due),
                (TileId(5), on(aside), due)
            ]
        );
    }

    /// Exact, the probability is the field's indicator; a spread makes the
    /// edge soft, a tile dead ahead likelier than one at the edge, one
    /// behind all but impossible.
    #[test]
    fn the_field_s_probability_follows_the_spread() {
        let v = view();
        let ahead = ball(DVec3::new(0.0, 0.0, -1_000.0), 10.0);
        let edge = ball(DVec3::new(1_100.0, 0.0, -1_000.0), 10.0);
        let behind = ball(DVec3::new(0.0, 0.0, 1_000.0), 10.0);
        let exact = Spread::default();
        assert_eq!(p_in_view(&v, &exact, &ahead, 100.0), 1.0);
        assert_eq!(p_in_view(&v, &exact, &behind, 100.0), 0.0);
        let s = Spread {
            heading_rad: 0.3,
            pitch_rad: 0.1,
            ..Spread::default()
        };
        let (a, e, b) = (
            p_in_view(&v, &s, &ahead, 100.0),
            p_in_view(&v, &s, &edge, 100.0),
            p_in_view(&v, &s, &behind, 100.0),
        );
        assert!(a > e && e > b, "{a} {e} {b}");
        assert!(e > 0.05 && e < 0.95, "{e}: soft at the edge");
        assert!(b < 1e-6, "{b}");
    }
}
