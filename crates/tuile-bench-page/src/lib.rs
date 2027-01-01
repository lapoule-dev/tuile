// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's comparison page, in the browser.
//!
//! It answers one question and is laid out around it: *did this change make it
//! slower, and where?*
//!
//! - **Did it**: the five figures of two engine versions, each as the median
//!   and the spread of that version's valid repetitions, with an arrow only
//!   where the two ranges do not overlap (`docs/23-flight-bench.md` §6).
//! - **Where**: a strip per detector over the tape axis the two runs share,
//!   each column the **worst** frame in it — never the mean, because a screen
//!   wrong for one frame in a thousand is the thing the bench exists to find.
//! - **And when it cannot be answered**: the statement the server sent, shown
//!   as the server wrote it. The page invents no banner and softens nothing.
//!
//! The rules it draws with are `tuile-bench-history`'s, imported and not
//! restated: the key, the refusals, the figures, the alignment and the shape
//! of every answer. A field renamed on the server does not compile here until
//! it is renamed here too, which is the whole reason this is Rust.
//!
//! The selection lives in the address bar, so a link is a comparison.

#![cfg(target_arch = "wasm32")]

mod app;
mod home;
mod picture;
mod strips;

use wasm_bindgen::prelude::wasm_bindgen;

/// Put the page on the document. Called by the bindings `wasm-bindgen` writes.
#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}
