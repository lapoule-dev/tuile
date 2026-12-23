// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Imagery in another tone: a map that comes in a known style, shown in greys
//! of the host's choosing.
//!
//! A tone is data, not a function, so that it can cross to a decode worker
//! that shares no memory with the host.

/// Another lightness for a map that comes in a known style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tone {
    /// Colours that tell this style, exactly; one given twice counts once. A
    /// colour another style has too is given for both, and then decides
    /// nothing between them.
    pub marks: [[u8; 3]; 4],
    /// From the red of a pixel to the grey it is shown in: of the three, the
    /// one that sets blue water apart from a grey as light.
    pub curve: [u8; 256],
}

impl Tone {
    /// Straight lines between these, which start at 0, end at 255 and rise.
    pub fn through(marks: [[u8; 3]; 4], points: &[(u8, u8)]) -> Self {
        debug_assert!(
            points.first().is_some_and(|p| p.0 == 0)
                && points.last().is_some_and(|p| p.0 == 255)
                && points.is_sorted_by(|a, b| a.0 < b.0),
            "a curve from 0 to 255 that rises: {points:?}"
        );
        let mut curve = [0; 256];
        for (&(x0, y0), &(x1, y1)) in points.iter().zip(points.iter().skip(1)) {
            let slope = (f32::from(y1) - f32::from(y0)) / (f32::from(x1) - f32::from(x0));
            for x in x0..=x1 {
                let y = f32::from(y0) + slope * f32::from(x - x0);
                curve[usize::from(x)] = y.round() as u8;
            }
        }
        Self { marks, curve }
    }
}

/// Of the tones, applies the one whose marks the most pixels have. None have:
/// nothing.
pub fn apply(tones: &[Tone], rgba: &mut [u8]) {
    let pixels = rgba.as_chunks_mut::<4>().0;
    let mut best: Option<(&Tone, usize)> = None;
    for tone in tones {
        let count = marked(&tone.marks, pixels);
        if count > best.map_or(0, |(_, most)| most) {
            best = Some((tone, count));
        }
    }
    let Some((tone, _)) = best else {
        return;
    };
    for [r, g, b, _] in pixels {
        let grey = tone.curve[usize::from(*r)];
        [*r, *g, *b] = [grey; 3];
    }
}

/// How many of `pixels` have one of `marks`, whatever their alpha.
fn marked(marks: &[[u8; 3]; 4], pixels: &[[u8; 4]]) -> usize {
    // As one number each: compared many at a time.
    let colour = |[r, g, b]: [u8; 3]| u32::from_le_bytes([r, g, b, 0]);
    let [m, n, o, p] = marks.map(colour);
    pixels
        .iter()
        .filter(|[r, g, b, _]| {
            let c = colour([*r, *g, *b]);
            (c == m) | (c == n) | (c == o) | (c == p)
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [[u8; 3]; 4] = [[9, 9, 9], [38, 38, 38], [9, 9, 9], [9, 9, 9]];
    const B: [[u8; 3]; 4] = [[14, 14, 14], [44, 53, 60], [9, 9, 9], [65, 71, 88]];

    /// One tone per style, told apart by the grey they give.
    fn tones() -> [Tone; 2] {
        [
            Tone::through(A, &[(0, 100), (255, 100)]),
            Tone::through(B, &[(0, 200), (255, 200)]),
        ]
    }

    fn pixels(colours: &[[u8; 3]]) -> Vec<u8> {
        colours
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect()
    }

    #[test]
    fn a_curve_meets_its_points_and_is_straight_between() {
        let curve = Tone::through(A, &[(0, 30), (10, 20), (20, 40), (255, 150)]).curve;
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
        let tone = Tone::through(B, &[(0, 90), (44, 16), (255, 255)]);
        let mut rgba = pixels(&[[44, 53, 60], [0, 200, 100]]);
        apply(&[tone], &mut rgba);
        assert_eq!(rgba, pixels(&[[16; 3], [90; 3]]));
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
}
