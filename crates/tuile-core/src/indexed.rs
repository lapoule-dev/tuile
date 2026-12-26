// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A map image that comes with a colour table, given a tone through that table:
//! at most 256 colours are looked up, however many pixels there are.

use crate::content::DecodedTexture;
use crate::tone::{choose, Tone};

/// The longest side taken. It bounds what a file can make this allocate by its
/// header alone.
const LONGEST: u32 = 4096;

/// The picture in one of `tones`, the same as decoding it and then
/// [`crate::tone::apply`], and whether the picture as the file gives it, before
/// any tone, is entirely black ([`crate::empty_imagery::is_black_rgba8`]).
/// `None` is an image this does not take, a damaged one among them: the caller
/// decodes it that way, and has its error.
pub(crate) fn decode(bytes: &[u8], tones: &[Tone]) -> Option<(DecodedTexture, bool)> {
    if tones.is_empty() {
        return None;
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::IDENTITY);
    let info = decoder.read_header_info().ok()?;
    let (width, height) = (info.width, info.height);
    let bits = info.bit_depth as usize;
    if info.color_type != png::ColorType::Indexed || info.interlaced || width.max(height) > LONGEST
    {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    if reader.info().trns.is_some() {
        return None;
    }
    // A number the file gives no colour is black.
    let mut table = [[0, 0, 0, 255]; 256];
    let colours = reader.info().palette.as_ref()?.as_chunks::<3>().0;
    for (entry, [r, g, b]) in table.iter_mut().zip(colours) {
        *entry = [*r, *g, *b, 255];
    }
    let mut packed = vec![0; reader.output_buffer_size()?];
    reader.next_frame(&mut packed).ok()?;
    let numbers = unpacked(packed, bits, width as usize);

    let counts = count(&numbers);
    // Judged on the file's own colours: a tone may make a picture that is not
    // black dark enough to look it.
    let level = crate::empty_imagery::BLACK_LEVEL;
    let is_black = !numbers.is_empty()
        && (table.iter().zip(counts))
            .all(|(colour, pixels)| pixels == 0 || colour[..3].iter().all(|c| *c <= level));
    let colours = table.iter().zip(counts);
    let colours = colours.map(|([r, g, b, _], pixels)| ([*r, *g, *b], pixels));
    if let Some(chosen) = choose(tones, colours) {
        for [r, g, b, _] in &mut table {
            [*r, *g, *b] = [chosen.grey([*r, *g, *b]); 3];
        }
    }
    let mut rgba = vec![0; numbers.len() * 4];
    for (pixel, number) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&numbers) {
        *pixel = table[usize::from(*number)];
    }
    Some((DecodedTexture::from_rgba8(width, height, rgba), is_black))
}

/// One number per byte. In a file the first is in the high bits, and each row
/// starts a byte of its own.
fn unpacked(packed: Vec<u8>, bits: usize, width: usize) -> Vec<u8> {
    if bits == 8 {
        return packed;
    }
    let mask = (1 << bits) - 1;
    let rows = packed.chunks_exact((width * bits).div_ceil(8));
    let mut numbers = Vec::with_capacity(rows.len() * width);
    for row in rows {
        // By index: as an iterator over the numbers of each byte this took longer than
        // all the rest of the decoding.
        numbers.extend((0..width).map(|x| {
            let bit = x * bits;
            (row[bit / 8] >> (8 - bits - bit % 8)) & mask
        }));
    }
    numbers
}

/// How often each number comes. Eight counters each, as a map has long
/// stretches of one colour: with one counter, every pixel of a stretch waits
/// for the one before to be written.
fn count(numbers: &[u8]) -> [usize; 256] {
    let mut counts = [[0usize; 256]; 8];
    let (eights, rest) = numbers.as_chunks::<8>();
    for eight in eights {
        for (counts, number) in counts.iter_mut().zip(eight) {
            counts[usize::from(*number)] += 1;
        }
    }
    for number in rest {
        counts[0][usize::from(*number)] += 1;
    }
    std::array::from_fn(|number| counts.iter().map(|counts| counts[number]).sum())
}

#[cfg(test)]
mod tests {
    use super::decode;
    use crate::content::DecodedTexture;
    use crate::raster::{decode_image, decode_imagery, ImageryCoord, TilingScheme};
    use crate::texels::StoredPlan;
    use crate::tone::{apply, Tone};

    /// A mark of the first tone twice, one of both, two of the second, and
    /// colours of neither, one of them as red as a mark.
    const TABLE: [[u8; 3]; 9] = [
        [38, 38, 38],
        [14, 14, 14],
        [38, 38, 38],
        [9, 9, 9],
        [44, 53, 60],
        [44, 1, 2],
        [200, 190, 170],
        [0, 0, 0],
        [255, 254, 253],
    ];

    fn tones() -> [Tone; 2] {
        [
            Tone::through([([9; 3], 1), ([38; 3], 2)], &[(0, 7), (255, 250)]).expect("a tone"),
            Tone::through(
                [([9; 3], 4), ([14; 3], 5), ([44, 53, 60], 6)],
                &[(0, 90), (255, 11)],
            )
            .expect("a tone"),
        ]
    }

    /// A PNG of these numbers, row by row.
    fn file(
        bits: usize,
        width: usize,
        height: usize,
        table: &[[u8; 3]],
        at: impl Fn(usize) -> u8,
        clear: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width as u32, height as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::from_u8(bits as u8).expect("a depth"));
        encoder.set_palette(table.concat());
        if let Some(clear) = clear {
            encoder.set_trns(clear.to_vec());
        }
        let line = (width * bits).div_ceil(8);
        let mut packed = vec![0; line * height];
        for y in 0..height {
            for x in 0..width {
                let shift = 8 - bits - x * bits % 8;
                packed[y * line + x * bits / 8] |= at(y * width + x) << shift;
            }
        }
        let mut writer = encoder.write_header().expect("a header");
        writer.write_image_data(&packed).expect("the pixels");
        writer.finish().expect("an end");
        out
    }

    /// Numbers below `below`, two in three of them `favoured`.
    fn numbers(favoured: u8, below: usize, count: usize) -> Vec<u8> {
        let mut state = 1u32;
        let mut next = move |below: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as usize % below
        };
        (0..count)
            .map(|_| match next(3) {
                0 => next(below) as u8,
                _ => favoured,
            })
            .collect()
    }

    fn before(bytes: &[u8]) -> DecodedTexture {
        let mut picture = decode_image(bytes).expect("decodes");
        if let crate::texels::Texels::Rgba8 { pixels, .. } = &mut picture.texels {
            apply(&tones(), pixels);
        }
        picture
    }

    fn same(got: &DecodedTexture, want: &DecodedTexture, what: &str) {
        assert_eq!((got.width, got.height), (want.width, want.height), "{what}");
        assert!(got.texels == want.texels, "{what}");
    }

    #[test]
    fn a_table_gives_the_pixels_of_the_present_way() {
        const HEIGHT: usize = 5;
        for bits in [1, 2, 4, 8] {
            let table = &TABLE[..TABLE.len().min(1 << bits)];
            for width in [1, 7, 8, 13, 64] {
                let [first, second] = [0, 1].map(|favoured| {
                    let numbers = numbers(favoured, table.len(), width * HEIGHT);
                    let png = file(bits, width, HEIGHT, table, |i| numbers[i], None);
                    let what = format!("{bits} bits, {width} wide, favouring {favoured}");
                    let got = decode(&png, &tones()).expect(&what).0;
                    same(&got, &before(&png), &what);
                    got
                });
                assert!(first.texels != second.texels, "{bits} bits, {width} wide");
            }
        }
    }

    /// Few pixels decide between the tones, wherever in the picture they are.
    #[test]
    fn every_pixel_counts() {
        for width in 1..20 {
            // One more of the second's marks than of the first's, at the end.
            let count = 2 * width + 1;
            let png = file(8, count, 1, &TABLE, |i| u8::from(i >= width), None);
            let got = decode(&png, &tones()).expect("a table").0;
            same(&got, &before(&png), &format!("{count} wide"));
            assert_eq!(
                got.rgba8().expect("RGBA8").last_chunk(),
                Some(&[5, 5, 5, 255])
            );
        }
    }

    #[test]
    fn without_a_mark_the_table_keeps_its_colours() {
        let table = [[200, 190, 170], [45, 53, 60], [44, 53, 61]];
        let png = file(2, 13, 3, &table, |i| (i % 3) as u8, None);
        let got = decode(&png, &tones()).expect("a table").0;
        same(&got, &decode_image(&png).expect("decodes"), "no mark");
    }

    #[test]
    fn a_number_without_a_colour_is_as_before() {
        for table in [&TABLE[..3], &TABLE[5..8]] {
            let png = file(8, 64, 8, table, |i| (i % 256) as u8, None);
            let got = decode(&png, &tones()).expect("a table").0;
            same(&got, &before(&png), "beyond the table");
        }
    }

    /// The same file, but for the byte of its header that says how it is laced.
    fn laced(mut png: Vec<u8>) -> Vec<u8> {
        png[28] = 1;
        let mut crc = !0u32;
        for byte in &png[12..29] {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 * (crc & 1));
            }
        }
        png[29..33].copy_from_slice(&(!crc).to_be_bytes());
        png
    }

    #[test]
    fn what_it_does_not_take_goes_the_present_way() {
        let numbers = numbers(0, TABLE.len(), 64 * 64);
        let of = |clear| file(8, 64, 64, &TABLE, |i| numbers[i], clear);
        let whole = of(None);
        assert!(decode(&whole, &tones()).is_some());
        assert!(decode(&whole, &[]).is_none(), "no tones");

        let mut rgb = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 8, image::Rgb([38; 3]))
            .write_to(&mut rgb, image::ImageFormat::Png)
            .expect("encode png");
        let cut = &whole[..whole.len() / 2];
        for (what, bytes) in [
            ("no table", rgb.into_inner()),
            ("transparent", of(Some(&[0, 128]))),
            ("laced", laced(whole.clone())),
            ("cut short", cut.to_vec()),
            ("too wide", file(8, 4097, 1, &TABLE, |_| 0, None)),
            ("junk", b"junk".to_vec()),
        ] {
            assert!(decode(&bytes, &tones()).is_none(), "{what}");
        }

        let place = ImageryCoord {
            level: 3,
            x: 4,
            y: 1,
        };
        let scheme = TilingScheme::web_mercator();
        let got = decode_imagery(cut, &scheme, place, StoredPlan::OFF, &tones());
        let want = decode_image(cut).expect_err("damaged").to_string();
        assert_eq!(got.expect_err("damaged").to_string(), want);
    }
}
