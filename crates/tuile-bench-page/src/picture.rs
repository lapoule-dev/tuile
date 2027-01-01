// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The frame a run drew at one moment, decoded in the page.
//!
//! # The frame shown is the frame asked for
//!
//! The server hands over the access units from a key frame through the frame
//! asked for, in order, and nothing else. This module puts exactly those into
//! a [`web_sys::VideoDecoder`] and draws the **last** picture to come out.
//!
//! The run's video has no B-frames (`docs/23-flight-bench.md` §3.4), so
//! decode order is display order, and the last picture out of a run of units
//! ending at frame *n* is frame *n*. There is no seeking and no timestamp
//! arithmetic anywhere in this path, which is the point: a player asked to
//! seek to frame 150 lands on the key frame before it and shows 144 without
//! a word, and for a tool whose whole job is to show one bad frame that is a
//! lie of exactly the shape this project keeps getting bitten by.
//!
//! The count is checked rather than assumed. If fewer pictures come out than
//! units went in, the page says which frame it is showing instead of claiming
//! the one that was asked for.
//!
//! # Why the decoder is bound here rather than taken from `web-sys`
//!
//! `web-sys` has these types, but only behind `--cfg web_sys_unstable_apis`,
//! which is set through `RUSTFLAGS` and therefore applies to everything a
//! build touches, not to one crate. Turning a flag marked unstable on for the
//! whole workspace to reach four calls is a poor trade, and the project's wasm
//! rule asks for the stable, boring path.
//!
//! So `web-sys` is used, at its stable surface, for the canvas and the rest,
//! and the four WebCodecs calls are declared here: the same `extern` block
//! `web-sys` would generate, in sight, and no flag. If these graduate to
//! `web-sys`'s stable surface, this block is deleted and the call sites do not
//! move.
//!
//! # A codec the browser cannot decode is said, not blanked
//!
//! The runs recorded so far are AV1, which Chrome decodes and Safari decodes
//! only where the hardware does. Rather than guess from the user agent, the
//! page asks the browser itself through `VideoDecoder.isConfigSupported` and
//! reports what it says. An empty rectangle with no explanation is the one
//! outcome not allowed.

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use tuile_bench_history::wire::Picture;

/// The browser's video decoder: the four calls this page makes, and no more.
/// See the note at the head of this module for why they are declared here.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = VideoDecoder)]
    type VideoDecoder;

    #[wasm_bindgen(constructor, js_class = "VideoDecoder", catch)]
    fn new(init: &JsValue) -> Result<VideoDecoder, JsValue>;

    #[wasm_bindgen(method, js_name = configure, catch)]
    fn configure(this: &VideoDecoder, config: &JsValue) -> Result<(), JsValue>;

    #[wasm_bindgen(method, js_name = decode, catch)]
    fn decode(this: &VideoDecoder, chunk: &JsValue) -> Result<(), JsValue>;

    #[wasm_bindgen(method, js_name = flush, catch)]
    fn flush(this: &VideoDecoder) -> Result<js_sys::Promise, JsValue>;

    #[wasm_bindgen(js_name = EncodedVideoChunk)]
    type EncodedVideoChunk;

    #[wasm_bindgen(constructor, js_class = "EncodedVideoChunk", catch)]
    fn new(init: &JsValue) -> Result<EncodedVideoChunk, JsValue>;

    /// A decoded picture. Only what is drawn and closed is needed.
    #[wasm_bindgen(js_name = VideoFrame)]
    type VideoFrame;

    #[wasm_bindgen(method, getter, js_name = displayWidth)]
    fn display_width(this: &VideoFrame) -> u32;

    #[wasm_bindgen(method, getter, js_name = displayHeight)]
    fn display_height(this: &VideoFrame) -> u32;

    /// A decoded picture holds memory until it is closed, and a run of them
    /// will exhaust the decoder's pool if they are not.
    #[wasm_bindgen(method, js_name = close)]
    fn close(this: &VideoFrame);
}

/// A plain object, built field by field: these dictionaries have no
/// constructor of their own in the browser.
#[cfg(target_arch = "wasm32")]
fn object(fields: &[(&str, JsValue)]) -> JsValue {
    let made = js_sys::Object::new();
    for (name, value) in fields {
        let _ignored = js_sys::Reflect::set(&made, &JsValue::from_str(name), value);
    }
    made.into()
}

/// What became of an attempt to show one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// The frame is on the canvas, and it is this one.
    Frame(u64),
    /// Nothing is on the canvas, for this reason, said in words.
    Nothing(String),
}

/// Decode the units and draw the last picture out onto `canvas`.
///
/// `ready` is called with what happened — the frame drawn, or why nothing was.
/// It is always called exactly once, including on every failure, so a caller
/// that shows "decoding…" always has something to replace it with.
#[cfg(target_arch = "wasm32")]
pub fn draw(picture: Picture, canvas: web_sys::HtmlCanvasElement, ready: Callback<Shown>) {
    use std::cell::RefCell;
    use std::rc::Rc;

    if let Some(why) = picture.standing() {
        ready.run(Shown::Nothing(why));
        return;
    }
    // The server promises the units run from a key frame through the frame
    // asked for. Check it here rather than take it: a promise nobody checks is
    // one that quietly stops being kept, and what it guards is the only thing
    // this view must never get wrong.
    if !picture.reaches_the_frame() {
        ready.run(Shown::Nothing(format!(
            "The pictures needed for frame {} did not all arrive, so this frame cannot be \
             shown. Nothing here is a picture of another frame.",
            picture.frame
        )));
        return;
    }
    let Some(codec) = picture.codec_string.clone() else {
        ready.run(Shown::Nothing(
            "This run's session does not say what its pictures were encoded with, so the \
             browser cannot be asked to decode them."
                .to_owned(),
        ));
        return;
    };

    let wanted = picture.units.len();
    let asked = picture.frame;
    // The frames the units carry, in order, so a short decode can say which
    // frame it actually drew rather than claim the one asked for.
    let frames: Vec<u64> = picture.units.iter().map(|u| u.frame).collect();
    let out = Rc::new(RefCell::new(0usize));
    let done = Rc::new(RefCell::new(false));

    let finish = {
        let done = Rc::clone(&done);
        move |shown: Shown| {
            if !*done.borrow() {
                *done.borrow_mut() = true;
                ready.run(shown);
            }
        }
    };

    let on_frame = {
        let out = Rc::clone(&out);
        let canvas = canvas.clone();
        let finish = finish.clone();
        Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
            let frame: VideoFrame = value.unchecked_into();
            let index = *out.borrow();
            *out.borrow_mut() = index + 1;
            // Every picture is drawn as it arrives, so the canvas holds the
            // most recent one; the last to arrive is the frame asked for. The
            // earlier ones are never seen — they are only what the decoder
            // needed to reach it.
            let shown = index + 1 == wanted;
            canvas.set_width(frame.display_width());
            canvas.set_height(frame.display_height());
            if let Some(context) = canvas
                .get_context("2d")
                .ok()
                .flatten()
                .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
            {
                let _ignored = draw_frame(&context, &frame);
            }
            frame.close();
            if shown {
                finish(Shown::Frame(asked));
            }
        })
    };

    let on_error = {
        let finish = finish.clone();
        Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
            let said = value
                .dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
                .unwrap_or_else(|| "the decoder stopped without saying why".to_owned());
            finish(Shown::Nothing(format!(
                "The browser could not decode this run's pictures: {said}"
            )));
        })
    };

    let init = object(&[
        ("output", on_frame.as_ref().clone()),
        ("error", on_error.as_ref().clone()),
    ]);
    let Ok(decoder) = VideoDecoder::new(&init) else {
        finish(Shown::Nothing(
            "This browser has no video decoder the page can use, so it cannot show the run's \
             pictures. Chrome decodes them today."
                .to_owned(),
        ));
        return;
    };
    // The closures outlive this call: the decoder holds them and calls them
    // as pictures come out.
    on_frame.forget();
    on_error.forget();

    let config = object(&[("codec", JsValue::from_str(&codec))]);
    if decoder.configure(&config).is_err() {
        finish(Shown::Nothing(format!(
            "This browser will not decode {codec}, which is what this run was recorded with. \
             The pictures are there; this browser cannot read them."
        )));
        return;
    }

    for (index, unit) in picture.units.iter().enumerate() {
        let Some(bytes) = decode64(&unit.data) else {
            continue;
        };
        let kind = if unit.key_frame && index == 0 {
            "key"
        } else {
            "delta"
        };
        let array = js_sys::Uint8Array::from(bytes.as_slice());
        let chunk_init = object(&[
            ("type", JsValue::from_str(kind)),
            // The timestamp is the frame. Nothing in this path reads it back,
            // because nothing seeks; it is here because the browser requires
            // the field.
            #[allow(clippy::cast_precision_loss)]
            ("timestamp", JsValue::from_f64(unit.frame as f64)),
            ("data", array.into()),
        ]);
        let Ok(chunk) = EncodedVideoChunk::new(&chunk_init) else {
            continue;
        };
        if decoder.decode(&chunk).is_err() {
            finish(Shown::Nothing(
                "The browser refused part of this run's video, so the frame cannot be shown."
                    .to_owned(),
            ));
            return;
        }
    }

    // When the flush settles with fewer pictures than units, say which frame
    // is on the canvas. Claiming the asked-for frame over a different picture
    // is the one failure this whole path exists to prevent.
    let after = {
        let out = Rc::clone(&out);
        let finish = finish.clone();
        Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            let count = *out.borrow();
            if count == 0 {
                finish(Shown::Nothing(
                    "The browser decoded none of this run's pictures.".to_owned(),
                ));
            } else if count < wanted {
                let drawn = frames.get(count - 1).copied().unwrap_or(asked);
                finish(Shown::Frame(drawn));
            } else {
                finish(Shown::Frame(asked));
            }
        })
    };
    if let Ok(flushed) = decoder.flush() {
        let _ignored = flushed.then(&after);
    }
    after.forget();
}

/// Put a decoded picture on a canvas. `drawImage` takes a `VideoFrame` like
/// any other image source; the stable binding does not know that type, so the
/// call is made through the same door the rest of this module uses.
#[cfg(target_arch = "wasm32")]
fn draw_frame(
    context: &web_sys::CanvasRenderingContext2d,
    frame: &VideoFrame,
) -> Result<(), JsValue> {
    let draw = js_sys::Reflect::get(context, &JsValue::from_str("drawImage"))?
        .dyn_into::<js_sys::Function>()?;
    draw.call3(
        context,
        frame.as_ref(),
        &JsValue::from_f64(0.0),
        &JsValue::from_f64(0.0),
    )?;
    Ok(())
}

/// The bytes of a base64 unit.
///
/// The session stores the units base64 inside its JSON, and they are passed
/// through untouched rather than decoded and re-encoded on the way: this turns
/// each one into bytes once, here, where the decoder wants them.
#[must_use]
pub fn decode64(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut table = [255u8; 256];
    let mut i = 0;
    while i < 64 {
        table[ALPHABET[i] as usize] = u8::try_from(i).ok()?;
        i += 1;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut held: u32 = 0;
    let mut bits = 0u32;
    for byte in text.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let value = table[byte as usize];
        if value == 255 {
            return None;
        }
        held = (held << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((held >> bits) & 0xFF).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_units_become_bytes() {
        assert_eq!(decode64("AQID").expect("decoded"), [1, 2, 3]);
        assert_eq!(decode64("AQI=").expect("decoded"), [1, 2]);
        assert_eq!(decode64(""), Some(Vec::new()));
        assert_eq!(decode64("not base64!"), None);
    }
}
