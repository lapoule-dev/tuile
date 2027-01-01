// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Fields here are written, not read: what is proved is the order and the
//! rule that says when it has gone stale.

use glam::vec3;

use super::*;
use crate::splats::{DecodedSplats, SplatColourSpace};

/// A field of `means`, every splat `scale` metres across.
fn field(means: Vec<[f32; 3]>, scale: f32) -> DecodedSplats {
    let n = means.len();
    let scales = vec![[scale; 3]; n];
    let sh0 = vec![[0.0; 3]; n];
    let opacities = vec![1.0; n];
    let (centre, radius, extent) = DecodedSplats::bounds_of(&means, &scales);
    let fallback = DecodedSplats::point_cloud(
        &means,
        &sh0,
        &opacities,
        SplatColourSpace::SrgbRec709Display,
        1.0,
    );
    DecodedSplats {
        means,
        rotations: vec![[0.0, 0.0, 0.0, 1.0]; n],
        scales,
        opacities,
        sh0,
        sh_rest: None,
        colour_space: SplatColourSpace::SrgbRec709Display,
        fallback,
        centre,
        radius,
        extent,
    }
}

/// A field whose means are spread about the origin without a pattern a
/// bucketed sort could be flattered by.
fn scattered(n: usize) -> DecodedSplats {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 11) as f32 / (1u64 << 53) as f32) * 200.0 - 100.0
    };
    let means = (0..n).map(|_| [next(), next(), next()]).collect();
    field(means, 0.1)
}

/// The extension sorts by the distance from the camera to the mean, back to
/// front: the furthest splat is drawn first, so that every splat in front of
/// it blends over it.
#[test]
fn splats_are_ordered_furthest_first() {
    // Four splats on a line at x = 1, 2, 3, 4, given in a scrambled order.
    let f = field(
        vec![
            [3.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
        ],
        0.1,
    );
    let mut order = Vec::new();
    CountingSort::new().order(&f, &SplatView::new(Vec3::ZERO), &mut order);
    // Furthest first: x = 4 (index 2), 3 (index 0), 2 (index 3), 1 (index 1).
    assert_eq!(order, vec![2, 0, 3, 1]);
}

/// The eye on the other side reverses the order, because the order is the
/// camera's and nothing else's.
#[test]
fn moving_the_eye_across_the_field_reverses_the_order() {
    let f = field(vec![[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 0.0, 0.0]], 0.1);
    let mut near = Vec::new();
    let mut far = Vec::new();
    let mut sort = CountingSort::new();
    sort.order(&f, &SplatView::new(vec3(-100.0, 0.0, 0.0)), &mut near);
    sort.order(&f, &SplatView::new(vec3(100.0, 0.0, 0.0)), &mut far);
    assert_eq!(near, vec![2, 1, 0]);
    assert_eq!(far, vec![0, 1, 2]);
}

/// Splats at the same distance keep their index order. The sort is therefore
/// deterministic: a film re-rendered next year composites the same pixels,
/// and a test can assert on an order rather than on a set.
#[test]
fn splats_at_one_distance_keep_their_index_order() {
    // Eight splats exactly five metres from the eye — the (3, 4) triangle in
    // both orders and all four signs, so the distances are equal in f32 and
    // not merely close.
    let means = vec![
        [3.0, 4.0, 0.0],
        [-3.0, 4.0, 0.0],
        [3.0, -4.0, 0.0],
        [-3.0, -4.0, 0.0],
        [4.0, 3.0, 0.0],
        [-4.0, 3.0, 0.0],
        [4.0, -3.0, 0.0],
        [-4.0, -3.0, 0.0],
    ];
    let f = field(means, 0.1);
    let mut order = Vec::new();
    CountingSort::new().order(&f, &SplatView::new(Vec3::ZERO), &mut order);
    assert_eq!(order, (0..8).collect::<Vec<u32>>());
}

/// Every splat is ordered exactly once: the order is a permutation. A splat
/// that fell out of it would be a hole, and one that appeared twice would
/// blend over itself.
#[test]
fn every_splat_is_ordered_exactly_once() {
    let f = scattered(5_000);
    let mut order = Vec::new();
    CountingSort::new().order(&f, &SplatView::new(vec3(0.0, 0.0, 500.0)), &mut order);
    assert_eq!(order.len(), f.len());
    let mut seen = vec![false; f.len()];
    for i in &order {
        let at = *i as usize;
        assert!(!seen[at], "splat {at} ordered twice");
        seen[at] = true;
    }
    assert!(seen.into_iter().all(|s| s), "every splat ordered");
}

/// The order the sort produces is back to front to within one splat's own
/// size, which is exactly what a 16-bit depth key promises: two splats inside
/// one 65 536th of the field's depth range may come out either way round, and
/// there they are a hundredth of their own width apart.
#[test]
fn a_fresh_order_is_back_to_front_to_within_one_splat() {
    let f = scattered(5_000);
    let view = SplatView::new(vec3(300.0, -200.0, 50.0));
    let mut order = Vec::new();
    CountingSort::new().order(&f, &view, &mut order);
    assert_eq!(
        descents(&f, &order, &view, f.extent),
        0,
        "no splat is drawn out of order by more than its own size"
    );
    // The instrument is not vacuous: a reversed order descends at every
    // adjacent pair. It is measured at a tolerance of zero, because at a
    // tolerance of one splat it would *also* report nothing — five thousand
    // splats spread over some three hundred and fifty metres of depth sit
    // about seven centimetres apart in the order, which is less than the
    // tenth of a metre each one spans. That is not a flaw in the sort: it is
    // the reason the tolerance belongs in the measurement at all, and the
    // reason a field this dense is blended almost identically either way
    // round.
    let reversed: Vec<u32> = order.iter().rev().copied().collect();
    assert!(
        descents(&f, &reversed, &view, 0.0) > f.len() / 2,
        "a reversed order descends nearly everywhere"
    );
    // And the sort's own order is *not* claimed to descend nowhere at a
    // tolerance of zero: two splats that fall in one of the 65 536 buckets
    // come out in index order, so a few hundred of five thousand are a
    // fraction of a millimetre the wrong way round. That is the whole content
    // of "to within one splat", and asserting it away would be asserting the
    // sort is something it is not.
}

/// An empty field orders to nothing, and says so rather than reaching into a
/// buffer that is not there.
#[test]
fn an_empty_field_orders_to_nothing() {
    let f = field(Vec::new(), 0.1);
    let mut order = vec![7, 8, 9];
    CountingSort::new().order(&f, &SplatView::new(Vec3::ZERO), &mut order);
    assert!(order.is_empty(), "the caller's buffer is cleared");
}

/// The eye inside a field reorders it on any move at all: a splat behind the
/// eye and one in front of it swap under the smallest step, and the
/// first-order argument the bound rests on does not hold there.
#[test]
fn a_field_the_eye_sits_inside_is_reordered_on_any_move() {
    let f = field(
        vec![[-10.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
        1.0,
    );
    let was = SplatView::new(vec3(0.0, 0.0, 0.0));
    let now = SplatView::new(vec3(0.001, 0.0, 0.0));
    assert!(!order_still_holds(&f, &was, &now));
}

/// A field far away holds its order through a turn that moves its splats'
/// depths by less than one splat's own size, and loses it through a larger
/// one. The bound is `radius · turn ≤ extent`, so the same field reorders at
/// a different angle when it is a different size — which is the whole reason
/// it is not a threshold in metres.
#[test]
fn a_distant_field_holds_its_order_until_the_turn_moves_a_splat_past_itself() {
    // Radius about 10 m, each splat 0.1 m across: the order holds while the
    // direction to the field turns by less than 0.1 / 10 = 0.01 radians.
    let f = field(
        vec![
            [-10.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
        ],
        0.1,
    );
    assert!((f.radius - 11.18).abs() < 0.1, "radius {}", f.radius);
    assert!((f.extent - 0.1).abs() < 1e-6, "extent {}", f.extent);
    let d = 1_000.0f32;
    let at = |angle: f32| {
        let c = Vec3::from_array(f.centre);
        SplatView::new(c + vec3(d * angle.cos(), 0.0, d * angle.sin()))
    };
    let was = at(0.0);
    assert!(
        order_still_holds(&f, &was, &at(0.001)),
        "a thousandth of a radian moves a splat by about a centimetre"
    );
    assert!(
        !order_still_holds(&f, &was, &at(0.05)),
        "a twentieth of a radian moves a splat by half a metre, five times its size"
    );
}

/// Walking straight towards a distant field does not reorder it: the
/// direction to it has not turned, and distance alone preserves a sort by
/// distance.
#[test]
fn walking_towards_a_distant_field_does_not_reorder_it() {
    let f = field(
        vec![[-10.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
        0.1,
    );
    let c = Vec3::from_array(f.centre);
    let was = SplatView::new(c + vec3(0.0, 0.0, 5_000.0));
    let now = SplatView::new(c + vec3(0.0, 0.0, 1_000.0));
    assert!(order_still_holds(&f, &was, &now));
}

/// The scratch a sorter holds is memory like any other, so it can be asked
/// what it holds — and it does not grow once it has sorted a field.
#[test]
fn a_sorter_states_what_its_scratch_holds() {
    let f = scattered(1_000);
    let mut sort = CountingSort::new();
    assert_eq!(sort.byte_size(), 0, "nothing before the first sort");
    let mut order = Vec::new();
    sort.order(&f, &SplatView::new(Vec3::ZERO), &mut order);
    let after_one = sort.byte_size();
    // The histogram dominates: 65 536 buckets of four bytes.
    assert!(after_one >= BUCKETS * 4, "{after_one}");
    sort.order(&f, &SplatView::new(vec3(1.0, 2.0, 3.0)), &mut order);
    assert_eq!(sort.byte_size(), after_one, "and it does not grow");
}
