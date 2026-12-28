// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev

//! In a headless browser on wasm32; natively under Tokio.

mod common;

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_timer_then_an_activity_complete() {
    common::a_timer_then_an_activity_complete().await;
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_timer_then_an_activity_complete() {
    common::a_timer_then_an_activity_complete().await;
}
