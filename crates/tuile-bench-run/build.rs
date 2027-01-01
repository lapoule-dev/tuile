// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The session's `.proto` files, compiled into the `FileDescriptorSet` a
//! session embeds. In Rust, so that no machine needs `protoc`.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    let mut compiler = protox::Compiler::new(["proto"])?;
    compiler.include_imports(true);
    compiler.open_files([
        "tuile/bench.proto",
        "foxglove/CompressedVideo.proto",
        "foxglove/CompressedImage.proto",
    ])?;
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("session.fds");
    std::fs::write(out, compiler.encode_file_descriptor_set())?;
    Ok(())
}
