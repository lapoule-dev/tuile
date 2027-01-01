// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Expressions, as far as the sky, the atmosphere, the look and the camera
//! need them.
//!
//! The one encoding of section 4 of the design: a literal is itself, and
//! everything else is an object with **one key, the operator**, whose value
//! is its arguments. Every part reads four — `keys`, and the algebra that
//! builds a curve from others:
//!
//! ```yaml
//! heading_deg: { add: [90, { keys: [[0, -5], [10, 5]] }] }   # a base and a motion
//! pitch_deg: { mul: { of: { keys: … }, by: 3 } }             # a value times a number
//! field_deg: { lerp: { from: 50, to: 42, by: 0.5 } }         # a share of the way
//! ```
//!
//! `add` sums its two arguments or more, number by number — an angle as it
//! is written, since the short way round is for moving between two angles
//! and not for adding them. `mul` multiplies a value by a **number**,
//! whatever the value is: an angle times an angle has no meaning, an angle
//! times a number has. `lerp` takes a share of the way from one value to
//! another, "between" being the value's own — an angle the short way, a
//! triple channel by channel — and the share is held to nought and one by
//! the reader rather than clamped in silence.
//!
//! Each is bounded where the language bounds a value: [`Expr::range`] says
//! the least and greatest each number can take over the whole clock, and
//! it is sound for every operator here. Where a place is read the algebra
//! is a later version's: summing two places or scaling one has no meaning
//! on an ellipsoid, and a share of the way between two is what `keys`
//! already gives.
//!
//! `keys` itself:
//!
//! ```yaml
//! contrast: 1.05                                          # a constant
//! contrast: { keys: [[0, 1.0], [30, 1.1]] }               # a function of time
//! distance_m: { keys: [[0, 1342, pass], [2.5, 1206, pass], [5, 1350]] }
//! ```
//!
//! `keys` holds `[time, value]` pairs, or `[time, value, ease]`, whose times
//! strictly increase. The ease of a key says how the value leaves it for the
//! next one ([`Ease`]): `linear` when none is written, as in every earlier
//! document; `smooth`, which comes to rest at both keys; `pass`, which goes
//! through the keys without stopping; `step`, which holds the value and
//! cuts at the next key. An angle moves the short way round, a triple
//! channel by channel; before the first key or after the last the value
//! holds that key's. Which clock the times are read on is the part's:
//! scene seconds after `time.at` in the sky and the atmosphere, shown
//! seconds after the first picture in the look and the camera (section 7).
//!
//! The camera reads five operators more, each where its value is read
//! (`crate::camera`): `turn` and `course` where a heading is, `timed` and
//! `ref` where a place is, `offset` where a gaze is. Elsewhere they are
//! refused as not read here
//! ([`crate::ErrorKind::OperatorNotHere`]). Every other operator of the
//! design is known by name and refused as not in this version
//! ([`crate::ErrorKind::OperatorNotInThisVersion`]), so that a document
//! written for a later version is never misread as a typo. The enum is
//! `non_exhaustive`: the rest of the algebra lands in it, operator by
//! operator.

use std::fmt;
use std::marker::PhantomData;

use schemars::JsonSchema;
use serde::de::{self, DeserializeOwned, SeqAccess, VariantAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::decode::{self, refuse, Result, Shape, Shaped};
use crate::error::ErrorKind;
use crate::path::Path;

/// The operators of the language's design (sections 4, 4b, 5 and 5b) that
/// this version does not evaluate.
///
/// Two of them were held back for wanting a reading order that
/// [`Expr::at`] — pure, and read at any instant in any order — was thought
/// not to have. One of them does not:
///
/// - **`retime`** is function composition and nothing more: `of.at(by.at(t))`,
///   an argument read on a clock the scene remaps. It is pure, it is read at
///   any instant in any order, and its range is its argument's — the image of
///   part of a domain is inside the image of all of it. It wants no new
///   machinery, only a decision about how it meets the shown clock's own
///   remapping (`time.settle_s`), which is the author's to make before it
///   lands.
///
/// - **`pursue`** does carry state. A value that chases another with a lag
///   is an ordinary differential equation, so with a stated start it IS a
///   function of time and deterministic in the mathematical sense; what it
///   is not is *readable at an instant*. Its value at one second depends on
///   every second before it, so reading it costs the whole history, and two
///   hosts that integrate it differently draw different pictures. That
///   matters here in particular: a film is rendered in parts, in parallel,
///   and joined — a part beginning at the ten-thousandth picture would have
///   to integrate the ten thousand before it, or draw something the whole
///   film does not.
///
///   It can be made deterministic, and only one way: the step is stated on
///   the **scene's** clock rather than taken from the picture's rate, so the
///   sequence integrated is a function of the scene alone and every host,
///   every part and every rate walk the same steps. What that costs — the
///   history every part must walk before its first picture — is the price,
///   and it is the author's call whether to pay it.
pub const LATER_OPERATORS: &[&str] = &[
    "of",
    "previous",
    "param",
    "use",
    "series",
    "smooth",
    "envelope",
    "leash",
    "pursue",
    "shift",
    "velocity",
    "retime",
    "then",
    "blend",
    "clear",
    "clamp",
    "min",
    "max",
    "select",
    "get",
    "scale",
    "format",
    "match",
    "place",
    "bearing",
    "centre",
    "diagonal",
    "on_ground",
    "light",
    "integrate",
    "differentiate",
    "filter",
    "solve",
];

/// The operators this version reads at one kind of place only, and where.
pub(crate) const PLACED_OPERATORS: &[(&str, &str)] = &[
    ("turn", "where a heading is read: `heading_deg` of a pose or of `follow`"),
    (
        "timed",
        "where a place is read: a pose's `eye`, the subject of `follow`, the point an `offset` starts from",
    ),
    ("offset", "where a gaze is read: `look_at` of `follow`"),
    (
        "ref",
        "where a place or a line is read: a pose's `eye`, the subject of `follow`, the line of `timed`, a layer's `from`",
    ),
    ("course", "where a heading is read: `heading_deg` of a pose or of `follow`"),
    // The algebra: read where a number, an angle or a triple is. Summing
    // two places or scaling one has no meaning on an ellipsoid, and a
    // share of the way between two is what `keys` already gives.
    ("add", "where a number, an angle or a triple is read, not where a place is"),
    ("mul", "where a number, an angle or a triple is read, not where a place is"),
    ("lerp", "where a number, an angle or a triple is read, not where a place is"),
];

/// A value an expression may take: a number, an angle in degrees, a triple
/// (red, green, blue) or a place.
pub trait ExprValue:
    Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned + JsonSchema
{
    /// The name the reader knows the expression of this value by: a value
    /// written as a map (a place) is told from an operator by its own keys.
    const EXPR_FORM: &'static str = "Expr";

    /// The value a share `s` (in `[0, 1)`) of the way from `a` to `b`.
    fn lerp(a: &Self, b: &Self, s: f64) -> Self;
    /// The numbers it holds, each with its index when it is a list.
    fn components(&self) -> Vec<(Option<usize>, f64)>;
    /// The same value, each number passed through `f`.
    fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self;
    /// How far `b` is from `a`, number by number: an angle and a longitude
    /// the short way round, so that a curve through keys never turns the
    /// long way.
    fn delta(a: &Self, b: &Self) -> Vec<f64>;
    /// `a` moved by `by`, number by number.
    fn shifted(a: &Self, by: &[f64]) -> Self;
}

/// The short way from `a` to `b`, in degrees: within half a turn.
pub(crate) fn short_way(a: f64, b: f64) -> f64 {
    (b - a + 180.0).rem_euclid(360.0) - 180.0
}

impl ExprValue for f64 {
    fn lerp(a: &Self, b: &Self, s: f64) -> Self {
        a + (b - a) * s
    }

    fn components(&self) -> Vec<(Option<usize>, f64)> {
        vec![(None, *self)]
    }

    fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self {
        f(*self)
    }

    fn delta(a: &Self, b: &Self) -> Vec<f64> {
        vec![b - a]
    }

    fn shifted(a: &Self, by: &[f64]) -> Self {
        a + by.first().copied().unwrap_or(0.0)
    }
}

/// An angle in degrees: any finite number, read modulo a turn, interpolated
/// the short way round.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(transparent)]
pub struct Degrees(pub f64);

impl ExprValue for Degrees {
    fn lerp(a: &Self, b: &Self, s: f64) -> Self {
        let turn = short_way(a.0, b.0);
        Degrees(a.0 + turn * s)
    }

    fn components(&self) -> Vec<(Option<usize>, f64)> {
        vec![(None, self.0)]
    }

    fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self {
        Degrees(f(self.0))
    }

    fn delta(a: &Self, b: &Self) -> Vec<f64> {
        vec![short_way(a.0, b.0)]
    }

    fn shifted(a: &Self, by: &[f64]) -> Self {
        Degrees(a.0 + by.first().copied().unwrap_or(0.0))
    }
}

impl ExprValue for [f64; 3] {
    fn lerp(a: &Self, b: &Self, s: f64) -> Self {
        [0, 1, 2].map(|c| a[c] + (b[c] - a[c]) * s)
    }

    fn components(&self) -> Vec<(Option<usize>, f64)> {
        self.iter()
            .enumerate()
            .map(|(i, x)| (Some(i), *x))
            .collect()
    }

    fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self {
        self.map(f)
    }

    fn delta(a: &Self, b: &Self) -> Vec<f64> {
        (0..3).map(|c| b[c] - a[c]).collect()
    }

    fn shifted(a: &Self, by: &[f64]) -> Self {
        [0, 1, 2].map(|c| a[c] + by.get(c).copied().unwrap_or(0.0))
    }
}

/// How a key's value leaves it for the next key's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum Ease {
    /// At a constant rate: the speed changes at once at each key. The ease
    /// of a key that writes none.
    #[default]
    Linear,
    /// Starts at rest and comes to rest at the next key (a cubic with no
    /// slope at either end).
    Smooth,
    /// Through the key without stopping: a monotone cubic (Fritsch and
    /// Carlson, 1980), whose speed carries across a key between two `pass`
    /// stretches and whose value never leaves the interval between two
    /// neighbouring keys. A key that is not between two `pass` stretches,
    /// and the first and the last key, are passed at rest.
    Pass,
    /// Holds the key's value and cuts to the next one at its time.
    Step,
}

/// The words of [`Ease`], as the reader refuses another.
pub(crate) const EASES: &[&str] = &["linear", "smooth", "pass", "step"];

/// One key: `[time, value]`, or `[time, value, ease]`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged)]
pub enum Key<V> {
    /// `[time, value]`: seconds on the part's clock, then the value, left
    /// linearly for the next key.
    Pair(f64, V),
    /// `[time, value, ease]`: the value, left for the next key as the ease
    /// says.
    Eased(f64, V, Ease),
}

impl<V> Key<V> {
    /// A key with an ease; `linear` is written out, as a document may.
    pub fn new(time: f64, value: V, ease: Option<Ease>) -> Self {
        match ease {
            Some(ease) => Key::Eased(time, value, ease),
            None => Key::Pair(time, value),
        }
    }

    pub fn time(&self) -> f64 {
        match self {
            Key::Pair(t, _) | Key::Eased(t, _, _) => *t,
        }
    }

    pub fn value(&self) -> &V {
        match self {
            Key::Pair(_, v) | Key::Eased(_, v, _) => v,
        }
    }

    /// The ease written, or `linear`.
    pub fn ease(&self) -> Ease {
        match self {
            Key::Pair(..) => Ease::Linear,
            Key::Eased(_, _, ease) => *ease,
        }
    }

    fn written_ease(&self) -> Option<Ease> {
        match self {
            Key::Pair(..) => None,
            Key::Eased(_, _, ease) => Some(*ease),
        }
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Key<V> {
    /// A list of two or three items, which the form check of the operator
    /// holding it has found to be a number, a value and maybe an ease.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct KeyVisitor<V>(PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for KeyVisitor<V> {
            type Value = Key<V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("[time, value] or [time, value, ease]")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Key<V>, A::Error> {
                let time: f64 = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let value: V = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                let ease: Option<Ease> = seq.next_element()?;
                Ok(Key::new(time, value, ease))
            }
        }

        deserializer.deserialize_seq(KeyVisitor(PhantomData))
    }
}

/// A property's value: a constant, or a function of the part's clock.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(untagged, bound = "V: ExprValue")]
#[non_exhaustive]
pub enum Expr<V> {
    /// A literal.
    Constant(V),
    /// `{ keys: [[time, value], …] }`.
    Keys(Keys<V>),
    /// `{ add: [a, b, …] }`: its arguments summed, number by number.
    Add(Add<V>),
    /// `{ mul: { of: a, by: n } }`: a value times a number.
    Mul(Mul<V>),
    /// `{ lerp: { from: a, to: b, by: s } }`: a share of the way from one
    /// value to another.
    Lerp(Lerp<V>),
}

/// The `add` operator: two arguments or more, summed number by number at
/// every instant. An angle sums as it is written — the short way round is
/// for moving between two angles, not for adding them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields, bound = "V: ExprValue")]
pub struct Add<V> {
    #[schemars(length(min = 2))]
    add: Vec<Expr<V>>,
}

/// The `mul` operator: a value and the number it is multiplied by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields, bound = "V: ExprValue")]
pub struct Mul<V> {
    mul: MulArgs<V>,
}

/// `mul`'s arguments. The factor is a number whatever the value is: an
/// angle times an angle has no meaning, an angle times a number has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields, bound = "V: ExprValue")]
pub struct MulArgs<V> {
    /// The value multiplied.
    of: Box<Expr<V>>,
    /// What it is multiplied by, on the same clock.
    by: Box<Expr<f64>>,
}

/// The `lerp` operator: two values and the share of the way between them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields, bound = "V: ExprValue")]
pub struct Lerp<V> {
    lerp: LerpArgs<V>,
}

/// `lerp`'s arguments. "Between" is the value's own: an angle goes the
/// short way round, a triple channel by channel, a number straight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields, bound = "V: ExprValue")]
pub struct LerpArgs<V> {
    /// The value at a share of nought.
    from: Box<Expr<V>>,
    /// The value at a share of one.
    to: Box<Expr<V>>,
    /// The share of the way, nought to one, on the same clock.
    by: Box<Expr<f64>>,
}

/// The `keys` operator: keys whose times strictly increase, at least one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "types", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Keys<V> {
    /// `[time, value]` or `[time, value, ease]`: seconds on the part's
    /// clock, the value, and how it leaves for the next key (`linear` when
    /// none is written).
    #[schemars(length(min = 1))]
    keys: Vec<Key<V>>,
}

impl<V> Keys<V> {
    /// The keys, in order of time.
    pub fn keys(&self) -> &[Key<V>] {
        &self.keys
    }

    /// Keys from `pairs`, each left linearly; refused as [`Keys::eased`]
    /// refuses.
    pub fn new(pairs: Vec<(f64, V)>) -> std::result::Result<Self, ErrorKind> {
        Self::eased(pairs.into_iter().map(|(t, v)| Key::Pair(t, v)).collect())
    }

    /// Keys, refused when empty, when a time is not finite or when the times
    /// do not strictly increase.
    pub fn eased(keys: Vec<Key<V>>) -> std::result::Result<Self, ErrorKind> {
        if keys.is_empty() {
            return Err(ErrorKind::EmptyKeys);
        }
        if let Some(key) = keys.iter().find(|k| !k.time().is_finite()) {
            return Err(ErrorKind::NotFinite {
                text: key.time().to_string(),
            });
        }
        for pair in keys.windows(2) {
            if let [previous, next] = pair {
                if next.time() <= previous.time() {
                    return Err(ErrorKind::KeysOutOfOrder {
                        previous: previous.time(),
                        time: next.time(),
                    });
                }
            }
        }
        Ok(Self { keys })
    }

    /// The pairs `[time, value]`, in order of time, eases left out.
    pub fn pairs(&self) -> Vec<(f64, V)>
    where
        V: Clone,
    {
        self.keys
            .iter()
            .map(|k| (k.time(), k.value().clone()))
            .collect()
    }

    /// The keys, each value passed through `f`, eases kept.
    pub(crate) fn map<W>(&self, f: impl Fn(&V) -> W) -> Keys<W> {
        Keys {
            keys: self
                .keys
                .iter()
                .map(|k| Key::new(k.time(), f(k.value()), k.written_ease()))
                .collect(),
        }
    }
}

impl<V: ExprValue> Keys<V> {
    fn at(&self, t: f64) -> V {
        let Some(first) = self.keys.first() else {
            unreachable!("Keys::eased refuses an empty list")
        };
        if t <= first.time() || self.keys.len() == 1 {
            return first.value().clone();
        }
        // The last key at or before `t`: past the first, so there is one.
        let i = self.keys.iter().rposition(|k| k.time() <= t).unwrap_or(0);
        let (Some(a), Some(b)) = (self.keys.get(i), self.keys.get(i + 1)) else {
            return self.keys[self.keys.len() - 1].value().clone();
        };
        let s = (t - a.time()) / (b.time() - a.time());
        match a.ease() {
            Ease::Linear => V::lerp(a.value(), b.value(), s),
            Ease::Smooth => V::lerp(a.value(), b.value(), s * s * (3.0 - 2.0 * s)),
            Ease::Step => a.value().clone(),
            Ease::Pass => self.passing(i, s),
        }
    }

    /// The secants of the stretch from key `i` to the next, number by
    /// number, per second.
    fn secant(&self, i: usize) -> Vec<f64> {
        let (a, b) = (&self.keys[i], &self.keys[i + 1]);
        let dt = b.time() - a.time();
        V::delta(a.value(), b.value())
            .into_iter()
            .map(|d| d / dt)
            .collect()
    }

    /// The slopes at key `k`, number by number, per second, before the
    /// limit of [`Keys::limit`]: Fritsch and Carlson's mean of the two
    /// secants where both stretches pass through the key and the secants
    /// agree in sign, and rest everywhere else — at a key where the value
    /// turns back, at a key a stretch of another ease touches, and at the
    /// first and the last key, beyond which the value holds.
    fn initial_slopes(&self, k: usize) -> Vec<f64> {
        let channels = V::delta(self.keys[0].value(), self.keys[0].value()).len();
        let through = k > 0
            && k + 1 < self.keys.len()
            && self.keys[k - 1].ease() == Ease::Pass
            && self.keys[k].ease() == Ease::Pass;
        if !through {
            return vec![0.0; channels];
        }
        let (before, after) = (self.secant(k - 1), self.secant(k));
        before
            .iter()
            .zip(&after)
            .map(|(b, a)| if b * a > 0.0 { (b + a) / 2.0 } else { 0.0 })
            .collect()
    }

    /// Fritsch and Carlson's limit for the stretch from key `i`, number by
    /// number: the factor (at most 1) that brings the slopes at its two ends,
    /// as multiples of its secant, inside the circle of radius 3, where the
    /// cubic is monotone.
    fn limit(&self, i: usize) -> Vec<f64> {
        let secant = self.secant(i);
        let (m0, m1) = (self.initial_slopes(i), self.initial_slopes(i + 1));
        secant
            .iter()
            .enumerate()
            .map(|(c, d)| {
                if *d == 0.0 {
                    return 0.0;
                }
                let (alpha, beta) = (m0[c] / d, m1[c] / d);
                let r2 = alpha * alpha + beta * beta;
                if r2 > 9.0 {
                    3.0 / r2.sqrt()
                } else {
                    1.0
                }
            })
            .collect()
    }

    /// The slopes at key `k` as the curve takes them: the initial slopes,
    /// each brought down by the smaller limit of the two stretches beside
    /// the key. One slope for both sides, so the speed carries across the
    /// key; never more than either stretch allows, so both stay monotone
    /// (the region of monotonicity holds every pair of smaller slopes).
    fn slopes(&self, k: usize) -> Vec<f64> {
        let mut slopes = self.initial_slopes(k);
        let before = (k > 0).then(|| self.limit(k - 1));
        let after = (k + 1 < self.keys.len()).then(|| self.limit(k));
        for (c, m) in slopes.iter_mut().enumerate() {
            let factor = [before.as_ref(), after.as_ref()]
                .into_iter()
                .flatten()
                .map(|l| l[c])
                .fold(1.0_f64, f64::min);
            *m *= factor;
        }
        slopes
    }

    /// The value a share `s` of the way through the `pass` stretch from key
    /// `i`: the cubic Hermite curve on the key's numbers, the angles and
    /// longitudes taken the short way from the key.
    fn passing(&self, i: usize, s: f64) -> V {
        let (a, b) = (&self.keys[i], &self.keys[i + 1]);
        let dt = b.time() - a.time();
        let delta = V::delta(a.value(), b.value());
        let (m0, m1) = (self.slopes(i), self.slopes(i + 1));
        let (s2, s3) = (s * s, s * s * s);
        let h10 = s3 - 2.0 * s2 + s;
        let h01 = -2.0 * s3 + 3.0 * s2;
        let h11 = s3 - s2;
        let by: Vec<f64> = delta
            .iter()
            .enumerate()
            .map(|(c, d)| h10 * dt * m0[c] + h01 * d + h11 * dt * m1[c])
            .collect();
        V::shifted(a.value(), &by)
    }
}

impl<V> Lerp<V> {
    /// The value at a share of nought.
    pub fn from(&self) -> &Expr<V> {
        &self.lerp.from
    }

    /// The value at a share of one.
    pub fn to(&self) -> &Expr<V> {
        &self.lerp.to
    }

    /// The share of the way, nought to one.
    pub fn by(&self) -> &Expr<f64> {
        &self.lerp.by
    }
}

impl<V> Mul<V> {
    /// The value multiplied.
    pub fn of(&self) -> &Expr<V> {
        &self.mul.of
    }

    /// What it is multiplied by.
    pub fn by(&self) -> &Expr<f64> {
        &self.mul.by
    }
}

impl<V> Add<V> {
    /// The arguments summed, in order.
    pub fn arguments(&self) -> &[Expr<V>] {
        &self.add
    }
}

impl<V: ExprValue> Expr<V> {
    /// A constant.
    pub fn constant(value: V) -> Self {
        Expr::Constant(value)
    }

    /// Keys over the part's clock, each left linearly; refused as
    /// [`Keys::new`] refuses.
    pub fn keys(pairs: Vec<(f64, V)>) -> std::result::Result<Self, ErrorKind> {
        Keys::new(pairs).map(Expr::Keys)
    }

    /// Keys over the part's clock, each with its ease; refused as
    /// [`Keys::eased`] refuses.
    pub fn eased_keys(keys: Vec<Key<V>>) -> std::result::Result<Self, ErrorKind> {
        Keys::eased(keys).map(Expr::Keys)
    }

    /// `add`: the arguments summed, number by number. Two or more, since
    /// one is no sum.
    pub fn add(arguments: Vec<Expr<V>>) -> std::result::Result<Self, ErrorKind> {
        if arguments.len() < 2 {
            return Err(ErrorKind::WrongType {
                expected: "a list of two expressions or more",
                found: crate::error::Found::List,
            });
        }
        Ok(Expr::Add(Add { add: arguments }))
    }

    /// `mul`: a value times a number. Named for what it does rather than
    /// for the operator, which `std::ops::Mul` has the other name of.
    pub fn scaled(of: Expr<V>, by: Expr<f64>) -> Self {
        Expr::Mul(Mul {
            mul: MulArgs {
                of: Box::new(of),
                by: Box::new(by),
            },
        })
    }

    /// `lerp`: a share of the way from one value to another. The share is
    /// held to nought and one by the reader; built here it is taken as it
    /// is given.
    pub fn lerp(from: Expr<V>, to: Expr<V>, by: Expr<f64>) -> Self {
        Expr::Lerp(Lerp {
            lerp: LerpArgs {
                from: Box::new(from),
                to: Box::new(to),
                by: Box::new(by),
            },
        })
    }

    /// The value at `t` seconds on the part's clock.
    pub fn at(&self, t: f64) -> V {
        match self {
            Expr::Constant(value) => value.clone(),
            Expr::Keys(keys) => keys.at(t),
            Expr::Add(Add { add }) => {
                let mut sum = add[0].at(t);
                for argument in &add[1..] {
                    sum = V::shifted(&sum, &numbers(&argument.at(t)));
                }
                sum
            }
            Expr::Mul(Mul { mul }) => {
                let by = mul.by.at(t);
                mul.of.at(t).map_numbers(&|x| x * by)
            }
            Expr::Lerp(Lerp { lerp }) => V::lerp(&lerp.from.at(t), &lerp.to.at(t), lerp.by.at(t)),
        }
    }

    /// Whether the value moves with the clock: the expression's domain is
    /// the part's time rather than a constant (section 4). An operator
    /// moves when any argument of it does.
    pub fn depends_on_time(&self) -> bool {
        match self {
            Expr::Constant(_) => false,
            Expr::Keys(_) => true,
            Expr::Add(Add { add }) => add.iter().any(Expr::depends_on_time),
            Expr::Mul(Mul { mul }) => mul.of.depends_on_time() || mul.by.depends_on_time(),
            Expr::Lerp(Lerp { lerp }) => {
                lerp.from.depends_on_time()
                    || lerp.to.depends_on_time()
                    || lerp.by.depends_on_time()
            }
        }
    }

    /// The times of its keys, its arguments' included; none for a
    /// constant.
    pub fn times(&self) -> Vec<f64> {
        match self {
            Expr::Constant(_) => Vec::new(),
            Expr::Keys(keys) => keys.keys.iter().map(Key::time).collect(),
            Expr::Add(Add { add }) => add.iter().flat_map(Expr::times).collect(),
            Expr::Mul(Mul { mul }) => {
                let mut times = mul.of.times();
                times.extend(mul.by.times());
                times
            }
            Expr::Lerp(Lerp { lerp }) => {
                let mut times = lerp.from.times();
                times.extend(lerp.to.times());
                times.extend(lerp.by.times());
                times
            }
        }
    }

    /// The same expression, each value's numbers passed through `f`. Exact
    /// for an affine `f` on a constant, on keys and on `lerp`: every ease
    /// commutes with an affine map (a linear stretch, a smooth one, a step,
    /// and the monotone cubic, whose slopes and limits scale with the
    /// secants), and so does a share of the way between two values.
    ///
    /// On `add` and `mul` it is exact for a **linear** `f` alone: it maps
    /// every argument of a sum, and of a product the value and not the
    /// factor, so `f(a + b) = f(a) + f(b)` and `f(a × n) = f(a) × n` are
    /// what it rests on. An affine `f` with an offset would add that offset
    /// once per argument.
    pub(crate) fn map_numbers(&self, f: &dyn Fn(f64) -> f64) -> Self {
        match self {
            Expr::Constant(value) => Expr::Constant(value.map_numbers(f)),
            Expr::Keys(keys) => Expr::Keys(keys.map(|v| v.map_numbers(f))),
            Expr::Add(Add { add }) => Expr::Add(Add {
                add: add.iter().map(|a| a.map_numbers(f)).collect(),
            }),
            Expr::Mul(Mul { mul }) => Expr::Mul(Mul {
                mul: MulArgs {
                    of: Box::new(mul.of.map_numbers(f)),
                    by: mul.by.clone(),
                },
            }),
            Expr::Lerp(Lerp { lerp }) => Expr::Lerp(Lerp {
                lerp: LerpArgs {
                    from: Box::new(lerp.from.map_numbers(f)),
                    to: Box::new(lerp.to.map_numbers(f)),
                    by: lerp.by.clone(),
                },
            }),
        }
    }

    /// Each number the expression can take — its constant, or the value of
    /// each key — within `[min, max]`, the refusal naming the number. Every
    /// ease keeps the value between its two keys, so this bounds the whole
    /// curve.
    pub(crate) fn within(
        &self,
        path: &Path,
        min: f64,
        max: f64,
        bound: &'static str,
    ) -> Result<()> {
        let each = |value: &V, at: &Path| -> Result<()> {
            for (index, x) in value.components() {
                let at = match index {
                    Some(i) => at.index(i),
                    None => at.clone(),
                };
                decode::within(x, &at, min, max, bound)?;
            }
            Ok(())
        };
        match self {
            Expr::Constant(value) => each(value, path),
            Expr::Keys(keys) => {
                let at = path.key("keys");
                for (i, key) in keys.keys.iter().enumerate() {
                    each(key.value(), &at.index(i).index(1))?;
                }
                Ok(())
            }
            // A share of the way between two values never leaves them, so
            // holding each end to the bound holds the whole of it — and
            // says which end is out.
            Expr::Lerp(Lerp { lerp }) => {
                let at = path.key("lerp");
                lerp.by.within(&at.key("by"), 0.0, 1.0, SHARE)?;
                lerp.from.within(&at.key("from"), min, max, bound)?;
                lerp.to.within(&at.key("to"), min, max, bound)
            }
            // A sum and a product are bounded by what their arguments can
            // take ([`Expr::range`]), which is the whole of what they can
            // take: nothing here is let through unchecked.
            operator => {
                let at = path.key(match operator {
                    Expr::Add(_) => "add",
                    _ => "mul",
                });
                for (index, (least, most)) in self.range().into_iter().enumerate() {
                    let at = match index {
                        0 if self.range().len() == 1 => at.clone(),
                        i => at.index(i),
                    };
                    decode::within(least, &at, min, max, bound)?;
                    decode::within(most, &at, min, max, bound)?;
                }
                Ok(())
            }
        }
    }

    /// The least and the greatest each number of the value can take over
    /// the whole clock, component by component.
    ///
    /// Sound for every operator this version reads, and that is what lets
    /// the algebra stand where a value is bounded. A constant is a point;
    /// keys lie between their keys, since every ease stays between the two
    /// it joins; a sum's range is its arguments' summed; a product's is the
    /// least and greatest of the four corner products, which covers a
    /// negative factor; and a share of the way between two values never
    /// leaves the pair, whatever the share.
    ///
    /// Wider than the curve in places — a sum of two keys that are never
    /// both at their greatest at once never reaches the sum of the two —
    /// and that is the safe side: it refuses a little more than it must,
    /// and lets nothing out of bounds through.
    pub fn range(&self) -> Vec<(f64, f64)> {
        match self {
            Expr::Constant(value) => numbers(value).into_iter().map(|x| (x, x)).collect(),
            Expr::Keys(keys) => {
                let mut range: Vec<(f64, f64)> = Vec::new();
                for key in &keys.keys {
                    for (i, x) in numbers(key.value()).into_iter().enumerate() {
                        match range.get_mut(i) {
                            Some(span) => *span = (span.0.min(x), span.1.max(x)),
                            None => range.push((x, x)),
                        }
                    }
                }
                range
            }
            Expr::Add(Add { add }) => {
                let mut range = add[0].range();
                for argument in &add[1..] {
                    for (i, (least, most)) in argument.range().into_iter().enumerate() {
                        if let Some(span) = range.get_mut(i) {
                            *span = (span.0 + least, span.1 + most);
                        }
                    }
                }
                range
            }
            Expr::Mul(Mul { mul }) => {
                let by = mul.by.range().first().copied().unwrap_or((1.0, 1.0));
                mul.of
                    .range()
                    .into_iter()
                    .map(|(least, most)| corners(least, most, by))
                    .collect()
            }
            Expr::Lerp(Lerp { lerp }) => {
                let (from, to) = (lerp.from.range(), lerp.to.range());
                from.into_iter()
                    .zip(to)
                    .map(|(a, b)| (a.0.min(b.0), a.1.max(b.1)))
                    .collect()
            }
        }
    }
}

/// The least and greatest product of a value in `[least, most]` and a
/// factor in `by`: the four corners, since either may be negative.
fn corners(least: f64, most: f64, by: (f64, f64)) -> (f64, f64) {
    let products = [least * by.0, least * by.1, most * by.0, most * by.1];
    products
        .iter()
        .fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)))
}

/// The numbers a value holds, in order: what `add` shifts by.
fn numbers<V: ExprValue>(value: &V) -> Vec<f64> {
    value.components().into_iter().map(|(_, x)| x).collect()
}

impl<'de, V: ExprValue> Shaped<'de> for Expr<V> {
    const NAME: &'static str = V::EXPR_FORM;

    /// The shape says which operator the reader found, by its place in the
    /// list the form registry holds for this value — [`OPERATORS`] where a
    /// number, an angle or a triple is, `["keys"]` where a place is, so
    /// only the first arm is ever reached for a place.
    fn read<A: VariantAccess<'de>>(shape: Shape, node: A) -> std::result::Result<Self, A::Error> {
        match shape {
            Shape::MapWithKey => node.newtype_variant().map(Expr::Keys),
            Shape::MapWithOther => node.newtype_variant().map(Expr::Add),
            Shape::MapWithThird => node.newtype_variant().map(Expr::Mul),
            Shape::MapWithFourth => node.newtype_variant().map(Expr::Lerp),
            _ => node.newtype_variant().map(Expr::Constant),
        }
    }
}

impl<'de, V: ExprValue> Deserialize<'de> for Expr<V> {
    /// A literal is read as the value; an object is an operator, which
    /// the reader has found, by its form check, to be `keys`, well formed.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        decode::shaped(deserializer)
    }
}

/// The operators read where a number, an angle or a triple is, in the
/// order the reader tells them apart by (the reader knows at most
/// four). `ExprPlace` reads `keys` alone: summing two places or scaling
/// one has no meaning on an ellipsoid, and a share of the way between two
/// is what `keys` already gives.
pub const OPERATORS: &[&str] = &["keys", "add", "mul", "lerp"];

/// An expression's form, before its values are read: a literal, or an
/// object with exactly one key, its operator — one of [`OPERATORS`], whose
/// arguments are well formed.
pub(crate) fn check_form(value: &Value, path: &Path) -> Result<()> {
    let Value::Object(entries) = value else {
        return Ok(());
    };
    let (operator, arguments) = only_key(entries, path)?;
    let at = path.key(operator);
    match operator.as_str() {
        "keys" => check_keys(arguments, &at),
        "add" => check_add(arguments, &at),
        "mul" => check_named(arguments, &at, &["of", "by"]),
        "lerp" => check_named(arguments, &at, &["from", "to", "by"]),
        name => refuse_operator(name, &at),
    }
}

/// An expression's form where a place is read: `keys` alone, the rest of
/// the algebra a later version's.
pub(crate) fn check_place_form(value: &Value, path: &Path) -> Result<()> {
    let Value::Object(entries) = value else {
        return Ok(());
    };
    let (operator, arguments) = only_key(entries, path)?;
    let at = path.key(operator);
    match operator.as_str() {
        "keys" => check_keys(arguments, &at),
        name => refuse_operator(name, &at),
    }
}

/// `add`'s arguments: a list of two expressions or more. One is not a sum.
fn check_add(value: &Value, path: &Path) -> Result<()> {
    let Value::Array(items) = value else {
        return decode::wrong(path, "a list of two expressions or more", value);
    };
    if items.len() < 2 {
        return decode::wrong(path, "a list of two expressions or more", value);
    }
    for (i, item) in items.iter().enumerate() {
        check_form(item, &path.index(i))?;
    }
    Ok(())
}

/// An operator whose arguments are named: every name read, each argument
/// an expression of its own. `by` is a share or a factor, a number.
fn check_named(value: &Value, path: &Path, names: &'static [&'static str]) -> Result<()> {
    let Value::Object(entries) = value else {
        return decode::wrong(path, "the operator's arguments, a map", value);
    };
    for name in names {
        let Some(argument) = entries.get(*name) else {
            return refuse(path, ErrorKind::Missing { field: name });
        };
        check_form(argument, &path.key(name))?;
    }
    if let Some(name) = entries.keys().find(|key| !names.contains(&key.as_str())) {
        return refuse(
            &path.key(name),
            ErrorKind::UnknownField {
                field: name.clone(),
                expected: names,
            },
        );
    }
    Ok(())
}

/// What a `lerp`'s share is held to: a share of the way, and clamping one
/// outside it in silence would be a lie.
pub(crate) const SHARE: &str = "a share of the way, 0 to 1";

/// The one key of an operator object.
pub(crate) fn only_key<'v>(
    entries: &'v serde_json::Map<String, Value>,
    path: &Path,
) -> Result<(&'v String, &'v Value)> {
    let mut only = entries.iter();
    match (only.next(), only.next()) {
        (Some(entry), None) => Ok(entry),
        _ => refuse(
            path,
            ErrorKind::NotAnExpression {
                count: entries.len(),
            },
        ),
    }
}

/// The refusal of an operator not read at this place: read elsewhere, in a
/// later version, or not one at all.
pub(crate) fn refuse_operator(name: &str, at: &Path) -> Result<()> {
    if let Some((_, place)) = PLACED_OPERATORS.iter().find(|(n, _)| *n == name) {
        return refuse(
            at,
            ErrorKind::OperatorNotHere {
                name: name.to_owned(),
                place,
            },
        );
    }
    let kind = if LATER_OPERATORS.contains(&name) {
        ErrorKind::OperatorNotInThisVersion {
            name: name.to_owned(),
        }
    } else {
        ErrorKind::UnknownOperator {
            name: name.to_owned(),
        }
    };
    refuse(at, kind)
}

/// `keys`' arguments: a non-empty list of `[time, value]` or `[time, value,
/// ease]`, times strictly increasing, the ease one of [`EASES`].
pub(crate) fn check_keys(value: &Value, path: &Path) -> Result<()> {
    let Value::Array(items) = value else {
        return decode::wrong(path, "a list of [time, value] pairs", value);
    };
    if items.is_empty() {
        return refuse(path, ErrorKind::EmptyKeys);
    }
    let mut previous: Option<f64> = None;
    for (i, item) in items.iter().enumerate() {
        let at = path.index(i);
        let (time, ease) = match item.as_array().map(Vec::as_slice) {
            Some([time, _]) => (time, None),
            Some([time, _, ease]) => (time, Some(ease)),
            _ => return refuse(&at, ErrorKind::NotAPair),
        };
        let time = decode::number(time, &at.index(0))?;
        if let Some(previous) = previous.filter(|previous| time <= *previous) {
            return refuse(&at.index(0), ErrorKind::KeysOutOfOrder { previous, time });
        }
        if let Some(ease) = ease {
            let Value::String(word) = ease else {
                return decode::wrong(&at.index(2), "an ease: linear, smooth, pass or step", ease);
            };
            if !EASES.contains(&word.as_str()) {
                return refuse(
                    &at.index(2),
                    ErrorKind::UnknownWord {
                        found: word.clone(),
                        expected: EASES,
                    },
                );
            }
        }
        previous = Some(time);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_hold_before_and_after_and_move_linearly_between() {
        let e = Expr::keys(vec![(10.0, 0.0), (20.0, 1.0), (40.0, 0.0)]).unwrap();
        assert_eq!(e.at(-5.0), 0.0);
        assert_eq!(e.at(10.0), 0.0);
        assert_eq!(e.at(15.0), 0.5);
        assert_eq!(e.at(20.0), 1.0);
        assert_eq!(e.at(30.0), 0.5);
        assert_eq!(e.at(40.0), 0.0);
        assert_eq!(e.at(1e9), 0.0);
    }

    #[test]
    fn an_angle_turns_the_short_way() {
        let e = Expr::keys(vec![(0.0, Degrees(350.0)), (10.0, Degrees(10.0))]).unwrap();
        assert!((e.at(5.0).0 - 360.0).abs() < 1e-12, "{:?}", e.at(5.0));
        let e = Expr::keys(vec![(0.0, Degrees(10.0)), (10.0, Degrees(350.0))]).unwrap();
        assert!((e.at(5.0).0 - 0.0).abs() < 1e-12, "{:?}", e.at(5.0));
    }

    #[test]
    fn keys_are_refused_empty_or_out_of_order() {
        assert_eq!(Expr::<f64>::keys(vec![]), Err(ErrorKind::EmptyKeys));
        assert_eq!(
            Expr::keys(vec![(1.0, 0.0), (1.0, 2.0)]),
            Err(ErrorKind::KeysOutOfOrder {
                previous: 1.0,
                time: 1.0
            })
        );
    }

    fn passing(pairs: &[(f64, f64)]) -> Expr<f64> {
        Expr::eased_keys(
            pairs
                .iter()
                .map(|(t, v)| Key::new(*t, *v, Some(Ease::Pass)))
                .collect(),
        )
        .unwrap()
    }

    /// The speed on either side of `t`, by differences over `h`.
    fn speeds(e: &Expr<f64>, t: f64, h: f64) -> (f64, f64) {
        ((e.at(t) - e.at(t - h)) / h, (e.at(t + h) - e.at(t)) / h)
    }

    #[test]
    fn pass_carries_the_speed_through_a_key() {
        // A camera drawing away past keys 2.5 s apart, faster then slower.
        let e = passing(&[(0.0, 1000.0), (2.5, 1100.0), (5.0, 1300.0), (7.5, 1350.0)]);
        // Through the keys exactly.
        for (t, v) in [(0.0, 1000.0), (2.5, 1100.0), (5.0, 1300.0), (7.5, 1350.0)] {
            assert_eq!(e.at(t), v, "at {t}");
        }
        // The speed is the same on both sides of an inner key, within what
        // a difference over 1 ms can tell (the curve's second derivative
        // times the step: under 0.1 unit/s here).
        for t in [2.5, 5.0] {
            let (before, after) = speeds(&e, t, 1e-3);
            assert!((before - after).abs() < 0.1, "at {t}: {before} vs {after}");
            assert!(before > 1.0, "at {t} it moves: {before}");
        }
        // Linear keys change speed at once at the same key.
        let linear = Expr::keys(vec![(0.0, 1000.0), (2.5, 1100.0), (5.0, 1300.0)]).unwrap();
        let (before, after) = speeds(&linear, 2.5, 1e-3);
        assert!((after - before).abs() > 30.0, "{before} vs {after}");
        // At the ends, at rest: the value holds beyond them.
        let (_, after) = speeds(&e, 0.0, 1e-3);
        assert!(after.abs() < 0.1, "{after}");
    }

    #[test]
    fn pass_never_leaves_the_interval_between_neighbours() {
        // Steep then flat then a turn back: an interpolant that is not
        // monotone overshoots at 5 s and at 7.5 s.
        let keys = [
            (0.0, 0.0),
            (1.0, 1000.0),
            (5.0, 1010.0),
            (7.5, 400.0),
            (9.0, 390.0),
        ];
        let e = passing(&keys);
        for pair in keys.windows(2) {
            let [(t0, v0), (t1, v1)] = [pair[0], pair[1]];
            let (lo, hi) = (v0.min(v1), v0.max(v1));
            let mut previous = v0;
            for n in 0..=1000 {
                let t = t0 + (t1 - t0) * f64::from(n) / 1000.0;
                let v = e.at(t);
                assert!((lo..=hi).contains(&v), "{v} at {t} leaves [{lo}, {hi}]");
                // Monotone in the direction of the stretch.
                assert!((v - previous) * (v1 - v0) >= -1e-9, "turns back at {t}");
                previous = v;
            }
        }
        // At the peak of the data, at rest: it turns there and nowhere else.
        let (before, after) = speeds(&e, 5.0, 1e-4);
        assert!(before.abs() < 1.0 && after.abs() < 1.0, "{before}, {after}");
        // Past 7.5 s it keeps going down, with one speed on both sides.
        let (before, after) = speeds(&e, 7.5, 1e-4);
        assert!(
            before < -1.0 && (before - after).abs() < 0.1,
            "{before}, {after}"
        );
    }

    #[test]
    fn an_angle_passes_the_short_way() {
        // 350 → 10 → 30: unwrapped, a steady turn through north.
        let e = Expr::eased_keys(vec![
            Key::new(0.0, Degrees(350.0), Some(Ease::Pass)),
            Key::new(10.0, Degrees(10.0), Some(Ease::Pass)),
            Key::new(20.0, Degrees(30.0), Some(Ease::Pass)),
        ])
        .unwrap();
        let mid = e.at(5.0).0;
        assert!((355.0..=365.0).contains(&mid), "{mid}");
        // The speed at the key carries: 2°/s on both sides.
        let l = short_way(e.at(9.999).0, e.at(10.0).0) / 1e-3;
        let r = short_way(e.at(10.0).0, e.at(10.001).0) / 1e-3;
        assert!((l - 2.0).abs() < 0.01 && (r - 2.0).abs() < 0.01, "{l} {r}");
    }

    #[test]
    fn smooth_comes_to_rest_and_step_holds() {
        let smooth = Expr::eased_keys(vec![
            Key::new(0.0, 0.0, Some(Ease::Smooth)),
            Key::new(10.0, 10.0, None),
        ])
        .unwrap();
        assert_eq!(smooth.at(5.0), 5.0);
        let (_, after) = speeds(&smooth, 0.0, 1e-4);
        assert!(after.abs() < 1e-2, "{after}");
        let step = Expr::eased_keys(vec![
            Key::new(0.0, 0.0, Some(Ease::Step)),
            Key::new(10.0, 10.0, None),
        ])
        .unwrap();
        assert_eq!(step.at(9.999), 0.0);
        assert_eq!(step.at(10.0), 10.0);
    }

    /// An expression of numbers read from a document: the only way in, and
    /// the way an author writes one.
    fn number(written: &str) -> Expr<f64> {
        let text = format!(r#"{{"scene":0,"look":{{"exposure_ev":{written}}}}}"#);
        match crate::from_json(&text)
            .expect("a document")
            .look
            .expect("a look")
            .exposure_ev
            .expect("an exposure")
        {
            crate::look::Exposure::Stops(e) => e,
            other => panic!("stops, not {other:?}"),
        }
    }

    /// An expression of angles, read the same way.
    fn angle(written: &str) -> Expr<Degrees> {
        let text = format!(
            r#"{{"scene":0,"camera":{{"pose":{{"eye":{{"lon":0,"lat":0,"height_m":9}},
               "heading_deg":{written},"pitch_deg":0}}}}}}"#
        );
        let camera = crate::from_json(&text)
            .expect("a document")
            .camera
            .expect("a camera");
        match camera.pose.expect("a pose").heading_deg {
            crate::camera::Heading::Expr(e) => e,
            other => panic!("a plain heading, not {other:?}"),
        }
    }

    /// `add`: its arguments summed, number by number, at every instant.
    #[test]
    fn add_sums_its_arguments() {
        let e = number(r#"{"add":[2,{"keys":[[0,0],[10,6]]},0.5]}"#);
        assert_eq!(e.at(0.0), 2.5);
        assert_eq!(e.at(5.0), 5.5);
        assert_eq!(e.at(10.0), 8.5);
        assert!(e.depends_on_time());

        // A sum of constants is constant, and says so.
        let flat = number(r#"{"add":[2,0.5]}"#);
        assert_eq!(flat.at(3.0), 2.5);
        assert!(!flat.depends_on_time());

        // Angles add as they are written: no short way round, which is for
        // moving between two angles, not for summing them.
        let turned = angle(r#"{"add":[340,20]}"#);
        assert_eq!(turned.at(0.0), Degrees(360.0));

        // A triple adds channel by channel. (Built here: a triple is
        // written where a radiance is, and a body is more than one value.)
        let rgb = Expr::add(vec![
            Expr::constant([1.0, 2.0, 3.0]),
            Expr::constant([0.5, 0.0, 1.0]),
        ])
        .expect("a sum of two");
        assert_eq!(rgb.at(0.0), [1.5, 2.0, 4.0]);
    }

    /// `mul`: a value times a number, which may itself move.
    #[test]
    fn mul_scales_its_value_by_a_number() {
        let e = number(r#"{"mul":{"of":{"keys":[[0,0],[10,3]]},"by":3}}"#);
        assert_eq!(e.at(5.0), 4.5);
        assert!(e.depends_on_time());

        // The factor moves on the same clock.
        let fading = number(r#"{"mul":{"of":4,"by":{"keys":[[0,1],[10,0]]}}}"#);
        assert_eq!(fading.at(0.0), 4.0);
        assert_eq!(fading.at(10.0), 0.0);

        // An angle and a triple scale, number by number.
        assert_eq!(angle(r#"{"mul":{"of":30,"by":2}}"#).at(0.0), Degrees(60.0));
        let rgb = Expr::scaled(Expr::constant([1.0, 2.0, 3.0]), Expr::constant(0.5));
        assert_eq!(rgb.at(0.0), [0.5, 1.0, 1.5]);
    }

    /// `lerp`: from one value to another by a share, which the value's own
    /// reading of "between" gives — an angle the short way round.
    #[test]
    fn lerp_goes_from_one_value_to_another() {
        let e = number(r#"{"lerp":{"from":2,"to":8,"by":{"keys":[[0,0],[10,1]]}}}"#);
        assert_eq!(e.at(0.0), 2.0);
        assert_eq!(e.at(5.0), 5.0);
        assert_eq!(e.at(10.0), 8.0);

        // An angle takes the short way, as it does between two keys.
        let short = angle(r#"{"lerp":{"from":350,"to":10,"by":0.5}}"#);
        assert_eq!(short.at(0.0), Degrees(360.0));

        // Nothing moves when nothing in it does.
        assert!(!number(r#"{"lerp":{"from":1,"to":2,"by":0.25}}"#).depends_on_time());
    }

    /// The operators nest: an argument is an expression, whatever it is.
    #[test]
    fn the_operators_nest() {
        let e = number(
            r#"{"add":[{"mul":{"of":{"keys":[[0,1],[4,3]]},"by":2}},
                       {"lerp":{"from":0,"to":4,"by":0.5}}]}"#,
        );
        // At 2 s the keys are 2, doubled 4, plus 2 of the lerp.
        assert_eq!(e.at(2.0), 6.0);
        // Its times are its arguments', in order.
        assert_eq!(e.times(), vec![0.0, 4.0]);
    }

    /// Mapping the numbers is exact for a linear map: it maps every
    /// argument of a sum, the value of a product and the ends of a lerp.
    #[test]
    fn the_operators_commute_with_a_linear_map() {
        let f = |x: f64| -2.7 * x;
        for text in [
            r#"{"add":[2,{"keys":[[0,0],[10,6]]},0.5]}"#,
            r#"{"mul":{"of":{"keys":[[0,1],[4,3]]},"by":2}}"#,
            r#"{"lerp":{"from":2,"to":8,"by":{"keys":[[0,0],[10,1]]}}}"#,
        ] {
            let e = number(text);
            let image = e.map_numbers(&f);
            for n in 0..=100 {
                let t = f64::from(n) / 10.0;
                assert!(
                    (image.at(t) - f(e.at(t))).abs() < 1e-12,
                    "{text} at {t}: {} against {}",
                    image.at(t),
                    f(e.at(t))
                );
            }
        }
    }

    /// The monotone cubic is a function of its keys' numbers: an affine
    /// image of the keys gives the affine image of the curve.
    #[test]
    fn every_ease_commutes_with_an_affine_map() {
        let e = passing(&[(0.0, 0.2), (3.0, 0.9), (7.0, 0.4), (9.0, 0.45)]);
        let f = |x: f64| 4.0 - 2.7 * x;
        let image = e.map_numbers(&f);
        for n in 0..=90 {
            let t = f64::from(n) / 10.0;
            assert!((image.at(t) - f(e.at(t))).abs() < 1e-12, "at {t}");
        }
    }
}
