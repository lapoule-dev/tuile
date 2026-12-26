// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Imagery in another tone: a map that comes in a known style, shown in greys
//! of the host's choosing.
//!
//! A tone is data, not a function, so that it can cross to a decode worker
//! that shares no memory with the host.

use std::sync::Arc;

/// The most marks a tone may give.
pub const MAX_MARKS: usize = 255;

/// The most tones a host may state.
pub const MAX_TONES: usize = 255;

/// Why a tone, or a host's tones, cannot be had: refused where they are
/// stated, so that every path — on the host's thread or across to a decode
/// worker — draws the same picture.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToneError {
    /// A curve must start at 0 and end at 255.
    #[error("a tone's curve must start at 0 and end at 255: {0:?}")]
    CurveEnds(Vec<(u8, u8)>),
    /// Each point of a curve must lie right of the one before: points out of
    /// order, or two at one place, leave a curve that says nothing there.
    #[error("a tone's curve must have its points in order, none at the place of another: {0:?}")]
    CurveOutOfOrder(Vec<(u8, u8)>),
    /// More marks than [`MAX_MARKS`].
    #[error("a tone gives {0} marks, more than the 255 it may")]
    TooManyMarks(usize),
    /// A colour given twice as a mark of one tone.
    #[error("a tone gives the colour {0:?} as a mark twice")]
    MarkTwice([u8; 3]),
    /// More tones than [`MAX_TONES`].
    #[error("{0} tones, more than the 255 a host may state")]
    TooManyTones(usize),
}

/// Another lightness for a map that comes in a known style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tone {
    /// Colours that tell this style, exactly, and the grey each is shown in. A
    /// colour another style has too is given for both, and then decides
    /// nothing between them. None is given twice; at most [`MAX_MARKS`].
    marks: Vec<([u8; 3], u8)>,
    /// Every other colour, by its red, to the grey it is shown in: of the
    /// three, the one that sets blue water apart from a grey as light.
    curve: [u8; 256],
}

impl Tone {
    /// The curve is straight lines between `points`, which start at 0, end at
    /// 255 and rise: each lies right of the one before. Points are whole
    /// numbers, so every one is finite; refused otherwise, as are marks
    /// [`Tone::from_parts`] refuses.
    pub fn through(
        marks: impl Into<Vec<([u8; 3], u8)>>,
        points: &[(u8, u8)],
    ) -> Result<Self, ToneError> {
        if points.first().is_none_or(|p| p.0 != 0) || points.last().is_none_or(|p| p.0 != 255) {
            return Err(ToneError::CurveEnds(points.to_vec()));
        }
        if !points.is_sorted_by(|a, b| a.0 < b.0) {
            return Err(ToneError::CurveOutOfOrder(points.to_vec()));
        }
        let mut curve = [0; 256];
        for (&(x0, y0), &(x1, y1)) in points.iter().zip(points.iter().skip(1)) {
            // x1 > x0, checked above: no division by zero.
            let slope = (f32::from(y1) - f32::from(y0)) / (f32::from(x1) - f32::from(x0));
            for x in x0..=x1 {
                let y = f32::from(y0) + slope * f32::from(x - x0);
                curve[usize::from(x)] = y.round() as u8;
            }
        }
        Self::from_parts(marks, curve)
    }

    /// A tone of these marks and this curve. Refused: more than
    /// [`MAX_MARKS`] marks, or a colour given twice.
    pub fn from_parts(
        marks: impl Into<Vec<([u8; 3], u8)>>,
        curve: [u8; 256],
    ) -> Result<Self, ToneError> {
        let marks = marks.into();
        if marks.len() > MAX_MARKS {
            return Err(ToneError::TooManyMarks(marks.len()));
        }
        let mut colours: Vec<[u8; 3]> = marks.iter().map(|m| m.0).collect();
        colours.sort_unstable();
        if let Some(w) = colours.windows(2).find(|w| w[0] == w[1]) {
            return Err(ToneError::MarkTwice(w[0]));
        }
        Ok(Self { marks, curve })
    }

    /// Its marks: colours and the grey each is shown in.
    pub fn marks(&self) -> &[([u8; 3], u8)] {
        &self.marks
    }

    /// Every other colour's grey, by its red.
    pub fn curve(&self) -> &[u8; 256] {
        &self.curve
    }
}

/// The tones a host states, at most [`MAX_TONES`]: shared, as every decode
/// reads them. Empty by default, and then nothing is toned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tones(Arc<[Tone]>);

impl Tones {
    /// These tones. Refused: more than [`MAX_TONES`].
    pub fn new(tones: impl Into<Vec<Tone>>) -> Result<Self, ToneError> {
        let tones = tones.into();
        if tones.len() > MAX_TONES {
            return Err(ToneError::TooManyTones(tones.len()));
        }
        Ok(Self(tones.into()))
    }
}

impl std::ops::Deref for Tones {
    type Target = [Tone];

    fn deref(&self) -> &[Tone] {
        &self.0
    }
}

/// The marks of a tone, by their red: few share one, so that a colour is looked
/// up in about one step however many marks there are.
struct Marks(Vec<Vec<([u8; 3], u8)>>);

impl Marks {
    fn of(tone: &Tone) -> Self {
        let mut by_red = vec![Vec::new(); 256];
        for mark in &tone.marks {
            by_red[usize::from(mark.0[0])].push(*mark);
        }
        Self(by_red)
    }

    /// The grey of this colour, if it is a mark.
    fn grey(&self, colour: [u8; 3]) -> Option<u8> {
        let as_red = &self.0[usize::from(colour[0])];
        as_red.iter().find(|m| m.0 == colour).map(|m| m.1)
    }
}

/// Whether two pixels are of one colour, whatever their alpha. A map is drawn in
/// few colours, mostly many pixels of one in a row: each such run is looked up
/// once.
fn alike(a: &[u8; 4], b: &[u8; 4]) -> bool {
    a[..3] == b[..3]
}

/// The tone a picture is shown in.
pub(crate) struct Chosen<'a> {
    tone: &'a Tone,
    marks: Marks,
}

impl Chosen<'_> {
    pub(crate) fn grey(&self, colour: [u8; 3]) -> u8 {
        let own = self.marks.grey(colour);
        own.unwrap_or(self.tone.curve[usize::from(colour[0])])
    }
}

/// Of the tones, the one whose marks the most pixels have, and the first of
/// equals. `colours` are the picture's, each with a number of pixels; one may
/// come more than once. No pixel has a mark: none.
pub(crate) fn choose(
    tones: &[Tone],
    colours: impl Iterator<Item = ([u8; 3], usize)>,
) -> Option<Chosen<'_>> {
    let mut all: Vec<_> = tones
        .iter()
        .map(|tone| (tone, Marks::of(tone), 0))
        .collect();
    for (colour, pixels) in colours {
        for (_, marks, count) in &mut all {
            if marks.grey(colour).is_some() {
                *count += pixels;
            }
        }
    }
    let mut best = None;
    let mut most = 0;
    for (tone, marks, count) in all {
        if count > most {
            most = count;
            best = Some(Chosen { tone, marks });
        }
    }
    best
}

/// Of the tones, applies the one whose marks the most pixels have. None have:
/// nothing.
pub fn apply(tones: &[Tone], rgba: &mut [u8]) {
    let pixels = rgba.as_chunks_mut::<4>().0;
    let runs = pixels.chunk_by(alike);
    let colours = runs.map(|run| ([run[0][0], run[0][1], run[0][2]], run.len()));
    let Some(chosen) = choose(tones, colours) else {
        return;
    };
    for run in pixels.chunk_by_mut(alike) {
        let [r, g, b, _] = run[0];
        let grey = chosen.grey([r, g, b]);
        for [r, g, b, _] in run {
            [*r, *g, *b] = [grey; 3];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [[u8; 3]; 2] = [[9, 9, 9], [38, 38, 38]];
    const B: [[u8; 3]; 4] = [[14, 14, 14], [44, 53, 60], [9, 9, 9], [65, 71, 88]];

    /// Of one grey, whatever the pixel.
    fn all(marks: &[[u8; 3]], grey: u8) -> Tone {
        let marks: Vec<_> = marks.iter().map(|&m| (m, grey)).collect();
        Tone::through(marks, &[(0, grey), (255, grey)]).expect("a tone")
    }

    /// One tone per style, told apart by the grey they give.
    fn tones() -> [Tone; 2] {
        [all(&A, 100), all(&B, 200)]
    }

    fn pixels(colours: &[[u8; 3]]) -> Vec<u8> {
        colours
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect()
    }

    #[test]
    fn a_curve_meets_its_points_and_is_straight_between() {
        let curve = Tone::through([], &[(0, 30), (10, 20), (20, 40), (255, 150)])
            .expect("a tone")
            .curve;
        assert_eq!(
            [curve[0], curve[10], curve[20], curve[255]],
            [30, 20, 40, 150]
        );
        assert_eq!([curve[5], curve[15]], [25, 30], "halfway, down and up");
        // 110 up over 235: 47 along is 22.
        assert_eq!(curve[67], 62);
        // To the nearest: 1 along is 0.47, 2 along is 0.94.
        assert_eq!([curve[21], curve[22]], [40, 41]);
    }

    #[test]
    fn the_red_of_a_pixel_picks_its_grey() {
        let tone = Tone::through([(B[1], 16)], &[(0, 90), (44, 16), (255, 255)]).expect("a tone");
        let mut rgba = pixels(&[B[1], [0, 200, 100]]);
        apply(&[tone], &mut rgba);
        assert_eq!(rgba, pixels(&[[16; 3], [90; 3]]));
    }

    /// Two colours as red, or nearly, may be far apart on the map.
    #[test]
    fn a_mark_has_a_grey_of_its_own() {
        let marks = [([57; 3], 33), ([58; 3], 60)];
        let tone = Tone::through(marks, &[(0, 0), (255, 255)]).expect("a tone");
        let mut rgba = pixels(&[[57; 3], [57; 3], [57, 58, 58], [58; 3], [57; 3]]);
        apply(&[tone], &mut rgba);
        assert_eq!(rgba, pixels(&[[33; 3], [33; 3], [57; 3], [60; 3], [33; 3]]));
    }

    /// The runs of one colour change nothing: against each pixel by itself, in
    /// colours that are marks, share a mark's red, or neither, alone and in runs.
    #[test]
    fn a_picture_is_its_pixels_one_by_one() {
        let curve = [(0, 7), (255, 250)];
        let first = Tone::through([(A[0], 1), (A[1], 2), (B[1], 3)], &curve).expect("a tone");
        let second =
            Tone::through([(A[0], 4), (B[1], 5), ([44, 1, 2], 6)], &curve).expect("a tone");
        let some = [
            A[0],
            A[1],
            B[1],
            [44, 1, 2],
            [44, 9, 9],
            [9, 9, 8],
            [200; 3],
        ];
        let mut state = 1u32;
        let mut next = move |below: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as usize % below
        };
        for favoured in [1, 3] {
            let mut before = Vec::new();
            for _ in 0..2_000 {
                let pick = if next(3) == 0 {
                    favoured
                } else {
                    next(some.len())
                };
                let [r, g, b] = some[pick];
                for _ in 0..=next(4) {
                    before.extend([r, g, b, next(256) as u8]);
                }
            }
            let pixels = before.as_chunks::<4>().0;
            let own = |tone: &Tone, p: &[u8; 4]| {
                let mark = tone.marks.iter().find(|(mark, _)| *mark == p[..3]);
                mark.map(|(_, own)| *own)
            };
            let marked = |tone| pixels.iter().filter(|p| own(tone, p).is_some()).count();
            let tone = if favoured == 1 { &first } else { &second };
            assert_eq!(marked(&first) > marked(&second), favoured == 1);
            let one = |p: &[u8; 4]| {
                let grey = own(tone, p).unwrap_or(tone.curve[usize::from(p[0])]);
                [grey, grey, grey, p[3]]
            };
            let want: Vec<u8> = pixels.iter().flat_map(one).collect();
            let mut got = before.clone();
            apply(&[first.clone(), second.clone()], &mut got);
            assert!(got == want, "favouring {favoured}");
        }
    }

    #[test]
    fn a_large_picture_is_one_picture() {
        let half = 2_055;
        let mut colours = vec![A[1]; half];
        colours.extend(vec![B[1]; half + 1]);
        let mut rgba = pixels(&colours);
        apply(&tones(), &mut rgba);
        assert_eq!(rgba, pixels(&vec![[200; 3]; 2 * half + 1]));
    }

    #[test]
    fn the_tone_with_the_most_marks_wins() {
        // Either mark counts, and the order of the tones does not.
        for (colours, grey) in [
            ([A[0], B[0], B[1]], 200),
            ([B[1], A[1], A[0]], 100),
            ([[1, 2, 3], [4, 5, 6], B[1]], 200),
        ] {
            let mut rgba = pixels(&colours);
            apply(&tones(), &mut rgba);
            assert_eq!(rgba, pixels(&[[grey; 3]; 3]), "{colours:?}");
        }
    }

    /// The third mark of the second style is the first of the first's.
    #[test]
    fn a_colour_of_both_styles_does_not_decide() {
        for (last, grey) in [(B[3], 200), (A[1], 100)] {
            let mut rgba = pixels(&[[9; 3], [9; 3], [9; 3], last]);
            apply(&tones(), &mut rgba);
            assert_eq!(rgba, pixels(&[[grey; 3]; 4]), "{last:?}");
        }
    }

    #[test]
    fn without_a_mark_every_byte_is_left_alone() {
        // The last three are a mark but for one channel.
        let before = pixels(&[[200, 190, 170], [45, 53, 60], [44, 52, 60], [44, 53, 61]]);
        let mut rgba = before.clone();
        apply(&tones(), &mut rgba);
        assert_eq!(rgba, before);
        apply(&[], &mut rgba);
        assert_eq!(rgba, before);
    }

    #[test]
    fn alpha_is_kept_and_does_not_hide_a_mark() {
        let mut rgba = vec![9, 9, 9, 0, 38, 38, 38, 127];
        apply(&tones(), &mut rgba);
        assert_eq!(rgba, [100, 100, 100, 0, 100, 100, 100, 127]);
    }

    /// A curve that would map some reds to nothing, or to a division by
    /// zero, is refused with its reason, in every build.
    #[test]
    fn a_curve_that_says_nothing_somewhere_is_refused() {
        for points in [
            &[][..],
            &[(0, 10)],
            &[(1, 10), (255, 20)],
            &[(0, 10), (254, 20)],
        ] {
            assert_eq!(
                Tone::through([], points),
                Err(ToneError::CurveEnds(points.to_vec()))
            );
        }
        for points in [
            &[(0, 10), (100, 20), (100, 30), (255, 40)][..],
            &[(0, 10), (200, 20), (100, 30), (255, 40)],
            &[(0, 10), (0, 20), (255, 30)],
        ] {
            assert_eq!(
                Tone::through([], points),
                Err(ToneError::CurveOutOfOrder(points.to_vec()))
            );
        }
        assert!(Tone::through([], &[(0, 10), (255, 20)]).is_ok());
    }

    /// A mark given twice, or more marks than a tone may give, is refused;
    /// so are more tones than a host may state. At the limit, all is taken.
    #[test]
    fn marks_and_tones_beyond_their_limit_are_refused() {
        let curve = [0; 256];
        let twice = [([1, 2, 3], 4), ([5; 3], 6), ([1, 2, 3], 7)];
        assert_eq!(
            Tone::from_parts(twice, curve),
            Err(ToneError::MarkTwice([1, 2, 3]))
        );
        let marks = |n: usize| -> Vec<([u8; 3], u8)> {
            (0..n)
                .map(|i| ([(i % 256) as u8, (i / 256) as u8, 0], 0))
                .collect()
        };
        assert_eq!(
            Tone::from_parts(marks(MAX_MARKS), curve).map(|t| t.marks().len()),
            Ok(MAX_MARKS)
        );
        assert_eq!(
            Tone::from_parts(marks(MAX_MARKS + 1), curve),
            Err(ToneError::TooManyMarks(MAX_MARKS + 1))
        );
        let tone = Tone::from_parts([], curve).expect("a tone");
        assert_eq!(
            Tones::new(vec![tone.clone(); MAX_TONES]).map(|t| t.len()),
            Ok(MAX_TONES)
        );
        assert_eq!(
            Tones::new(vec![tone; MAX_TONES + 1]),
            Err(ToneError::TooManyTones(MAX_TONES + 1))
        );
    }
}
