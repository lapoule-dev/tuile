// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-bench serve`: the command stages a corridor, prints the addresses to
//! hand the viewer, serves on the loopback until stopped, and writes the
//! request log it was asked for.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::{build, standard};

/// The `tuile-bench` binary these tests drive.
///
/// The path cargo fixes at compile time is where the binary was built. Tests
/// run from a test archive are on another machine, where that path does not
/// exist; nextest then gives the binary's real place at run time. Without it
/// (plain `cargo test`), the compile-time path is the right one.
fn bench_binary() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_tuile-bench")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_tuile-bench")))
}

fn get(addr: &str, path: &str) -> (u16, Vec<u8>) {
    let mut stream = std::net::TcpStream::connect(addr).expect("connect");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: bench\r\nConnection: close\r\n\r\n"
    )
    .expect("send");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read");
    let at = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let status = String::from_utf8_lossy(&raw[..at])
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status");
    (status, raw[at + 4..].to_vec())
}

#[test]
fn the_command_serves_a_corridor_and_logs_its_requests() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let log = root.path().join("requests.jsonl");
    let mut child = Command::new(bench_binary())
        .arg("serve")
        .arg(&built.dir)
        .arg("--log")
        .arg(&log)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the command starts");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let network = lines.next().expect("a line").expect("read");
    assert!(network.starts_with("network unshaped "), "{network}");
    let args = lines.next().expect("a line").expect("read");
    let words: Vec<&str> = args.split(' ').collect();
    assert_eq!(words[0], "--terrain-url");
    let layer_json = words[1];
    assert_eq!(words[2], "--imagery-template");
    assert!(words[3].ends_with("/imagery/{z}/{x}/{y}.jpg"), "{args}");
    let addr = layer_json
        .strip_prefix("http://")
        .and_then(|s| s.strip_suffix("/terrain/layer.json"))
        .expect("an address")
        .to_owned();
    assert!(addr.starts_with("127.0.0.1:"), "loopback only: {addr}");

    let (status, body) = get(&addr, "/terrain/layer.json");
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&body).contains("quantized-mesh"));
    let (status, _) = get(&addr, "/imagery/1/0/0.jpg");
    assert_eq!(status, 200);

    // The log is written as records arrive.
    let mut written = String::new();
    for _ in 0..250 {
        written = std::fs::read_to_string(&log).unwrap_or_default();
        if written.lines().count() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().expect("stop");
    child.wait().expect("reaped");
    assert_eq!(written.lines().count(), 2, "{written}");
    assert!(
        written.contains("\"route\":\"layer.json\"") && written.contains("\"route\":\"imagery\"")
    );
}

#[test]
fn a_corridor_that_does_not_verify_is_not_served() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let path = built.dir.join("terrain-fine.pmtiles");
    let mut bytes = std::fs::read(&path).expect("archive");
    bytes[10] ^= 1;
    std::fs::write(&path, bytes).expect("write");
    let out = Command::new(bench_binary())
        .arg("serve")
        .arg(&built.dir)
        .output()
        .expect("runs");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("sha256"));
}
