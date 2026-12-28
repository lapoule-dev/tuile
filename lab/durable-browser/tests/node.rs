// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev

//! The same orchestration in Node.js on wasm32: the browser's event loop and
//! timers without the page.

#![cfg(target_arch = "wasm32")]

mod common;

#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_timer_then_an_activity_complete() {
    common::a_timer_then_an_activity_complete().await;
}
