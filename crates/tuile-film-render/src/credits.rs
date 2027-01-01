// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The credits a film's tileset asks for, burned into every picture.
//!
//! The viewer shows them in a bar beside the picture
//! (`tuile_ui::CreditBar`); a film has no window around its picture, so the
//! line is laid in a band along the bottom of the picture itself — the
//! ground darkened under it so that it reads over any ground — with the
//! viewer's font and the viewer's rule for what the line says
//! (`tuile_planetary::credit_line`). A frame whose line is empty is not
//! touched.
//!
//! Burned into what the sink takes, the display picture's bytes and its
//! BT.709 limited-range planes alike, so that whichever the encoder reads
//! carries it.

use tuile_text::{Font, Mask};

/// The line's em, as a share of the picture's height: 20 pixels in a
/// 1080-line picture.
pub const TEXT_OF_HEIGHT: f32 = 1.0 / 54.0;
/// The smallest em the line is shrunk to before it is cut, as a share of
/// its em.
pub const SMALLEST_OF_TEXT: f32 = 0.7;
/// The room above and below the line, and either side, as a share of its
/// em.
pub const PADDING_OF_TEXT: f32 = 0.4;
/// How much of the picture's light the band takes away under the line.
pub const BAND_DARKENING: f32 = 0.55;
/// The line's colour, display bytes: a light grey, as the viewer's.
pub const TEXT_GREY: u8 = 220;

/// The band, sized for one picture.
pub struct CreditBand {
    width: u32,
    height: u32,
    size: f32,
    padding: u32,
    /// The last line laid out, and its mask: a line changes when the
    /// tiles drawn change, not every frame.
    laid: Option<(String, Mask)>,
}

impl CreditBand {
    /// For a picture `width × height`.
    pub fn new(width: u32, height: u32) -> Self {
        let size = (height as f32 * TEXT_OF_HEIGHT).max(1.0);
        Self {
            width,
            height,
            size,
            padding: (size * PADDING_OF_TEXT).round() as u32,
            laid: None,
        }
    }

    /// `line` laid over `rgba` (display bytes, RGBA, row by row) and
    /// `i420` (its planes), either of which may be empty.
    pub fn burn(&mut self, line: &str, rgba: &mut [u8], i420: &mut [u8]) {
        if line.trim().is_empty() {
            return;
        }
        let mask = self.mask(line).clone();
        let top = self.top(&mask);
        let left = self.width.saturating_sub(mask.width) / 2;
        if !rgba.is_empty() {
            self.burn_rgba(rgba, top, (left, &mask));
        }
        if !i420.is_empty() {
            self.burn_i420(i420, top, (left, &mask));
        }
    }

    /// The line's mask, laid out again only when the line changed.
    fn mask(&mut self, line: &str) -> &Mask {
        let stale = self.laid.as_ref().is_none_or(|(laid, _)| laid != line);
        if stale {
            let font = Font::bundled();
            let room = self.width.saturating_sub(2 * self.padding) as f32;
            let fitted = font.fit(line, self.size, self.size * SMALLEST_OF_TEXT, room);
            let mask = font.rasterize(&fitted.text, fitted.size);
            self.laid = Some((line.to_owned(), mask));
        }
        &self.laid.as_ref().expect("laid out").1
    }

    /// The band's first row, for a line as tall as `mask`.
    fn top(&self, mask: &Mask) -> u32 {
        self.height.saturating_sub(mask.height + 2 * self.padding)
    }

    /// The line's coverage at picture pixel `(x, y)`, 0 to 1.
    fn coverage(&self, top: u32, (left, mask): (u32, &Mask), x: u32, y: u32) -> f32 {
        let (Some(mx), Some(my)) = (x.checked_sub(left), y.checked_sub(top + self.padding)) else {
            return 0.0;
        };
        if mx >= mask.width || my >= mask.height {
            return 0.0;
        }
        f32::from(mask.coverage[(my * mask.width + mx) as usize]) / 255.0
    }

    fn burn_rgba(&self, rgba: &mut [u8], top: u32, line: (u32, &Mask)) {
        for y in top..self.height {
            for x in 0..self.width {
                let at = ((y * self.width + x) * 4) as usize;
                let Some(pixel) = rgba.get_mut(at..at + 3) else {
                    return;
                };
                let cover = self.coverage(top, line, x, y);
                for c in pixel {
                    *c = over(darkened(f32::from(*c), 0.0), f32::from(TEXT_GREY), cover);
                }
            }
        }
    }

    fn burn_i420(&self, i420: &mut [u8], top: u32, line: (u32, &Mask)) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (luma, chroma) = i420.split_at_mut((w * h).min(i420.len()));
        let text_luma = 16.0 + 219.0 * f32::from(TEXT_GREY) / 255.0;
        for y in top..self.height {
            for x in 0..self.width {
                let at = y as usize * w + x as usize;
                let Some(value) = luma.get_mut(at) else {
                    return;
                };
                let cover = self.coverage(top, line, x, y);
                *value = over(darkened(f32::from(*value), 16.0), text_luma, cover);
            }
        }
        // Chroma at half the size: the band's rows, each plane's sample
        // the average of the four pixels' coverage it stands for.
        let (half_w, half_h) = (w / 2, h / 2);
        let (u, v) = chroma.split_at_mut((half_w * half_h).min(chroma.len()));
        for plane in [u, v] {
            for cy in (top / 2) as usize..half_h {
                for cx in 0..half_w {
                    let Some(value) = plane.get_mut(cy * half_w + cx) else {
                        return;
                    };
                    let cover = (0..4)
                        .map(|k| {
                            let (x, y) = (2 * cx as u32 + k % 2, 2 * cy as u32 + k / 2);
                            self.coverage(top, line, x, y)
                        })
                        .sum::<f32>()
                        / 4.0;
                    *value = over(darkened(f32::from(*value), 128.0), 128.0, cover);
                }
            }
        }
    }
}

/// `value` taken [`BAND_DARKENING`] of the way towards `black`.
fn darkened(value: f32, black: f32) -> f32 {
    black + (value - black) * (1.0 - BAND_DARKENING)
}

/// `text` over `under` by `cover`, as a byte.
fn over(under: f32, text: f32, cover: f32) -> u8 {
    (under + (text - under) * cover).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 320;
    const H: u32 = 180;

    fn grey(value: u8) -> (Vec<u8>, Vec<u8>) {
        let rgba = [value, value, value, 255].repeat((W * H) as usize);
        let i420 = vec![value; (W * H + W * H / 2) as usize];
        (rgba, i420)
    }

    /// The band darkens the bottom of the picture, the line is lighter than
    /// the band, and the rest of the picture is not touched.
    #[test]
    fn the_line_is_laid_in_a_band_along_the_bottom() {
        let (mut rgba, mut i420) = grey(150);
        let mut band = CreditBand::new(W, H);
        band.burn("Data: a survey; a host", &mut rgba, &mut i420);
        let at = |x: u32, y: u32| rgba[((y * W + x) * 4) as usize];
        assert_eq!(at(W / 2, 0), 150, "above the band");
        assert_eq!(at(W / 2, H / 2), 150, "above the band");
        assert!(at(0, H - 1) < 150, "the band darkens the ground");
        let row_max = |y: u32| (0..W).map(|x| at(x, y)).max().unwrap_or(0);
        let lightest = (0..H).map(row_max).max().unwrap_or(0);
        assert!(
            lightest > 150,
            "the line is lighter than the ground: {lightest}"
        );
        // The planes carry the same band.
        assert_eq!(i420[(W / 2) as usize], 150);
        assert!(i420[((H - 1) * W) as usize] < 150);
        assert_eq!(i420[(W * H) as usize], 150, "chroma above the band");
    }

    /// An empty line leaves the picture as it was.
    #[test]
    fn no_credits_no_band() {
        let (mut rgba, mut i420) = grey(150);
        let (before, before_planes) = (rgba.clone(), i420.clone());
        CreditBand::new(W, H).burn("  ", &mut rgba, &mut i420);
        assert_eq!(rgba, before);
        assert_eq!(i420, before_planes);
    }
}
