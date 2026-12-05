// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **The render binary has no way to draw the ground unstitched.**
//!
//! Stitching is mandatory. A command line that asks for none is refused
//! with that reason before anything is read or drawn: never rendered
//! unstitched, never silently stitched either.

/// The `tuile-film-render` binary this test runs.
///
/// The path cargo fixes at compile time is where the binary was built. A test
/// run from a test archive is on another machine, where that path does not
/// exist; nextest then gives the binary's real place at run time. Without it
/// (plain `cargo test`), the compile-time path is the right one.
fn render_binary() -> std::path::PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_tuile-film-render")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_BIN_EXE_tuile-film-render")))
}

#[test]
fn the_render_binary_refuses_to_draw_unstitched() {
    let out = std::process::Command::new(render_binary())
        .arg("--no-stitch")
        .output()
        .expect("the render binary runs");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && said.contains("stitching is mandatory"),
        "--no-stitch was not refused for that reason: {:?}, {said}",
        out.status
    );
}
