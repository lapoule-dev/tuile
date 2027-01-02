// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The geometry loop's own instruments, read back after a real session.
//!
//! Its own test binary, and one test in it, on purpose: the metrics are one
//! instance per process, and every other session in the unit tests would add
//! to them while this one is counting. Here nothing else runs, so the counts
//! can be compared for equality rather than bounded.
//!
//! What it pins down is the loop **as it is**: every arrival is waited on
//! once, and arrivals that are ready together share one pass — a tile and its
//! siblings answered from disk land on the same turn, so `arrivals_per_pass`
//! exceeds one. Before arrivals were coalesced each one bought its own pass
//! (1/1); this test is where that change announced itself.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;

use glam::{dvec2, dvec3, Mat4};
use tuile_core::budget::{BudgetConfig, Bytes};
use tuile_core::content::{
    Codecs, ContentCodec, ContentError, DecodeContext, DecodedMesh, DecodedTileContent, Decoding,
    MaterialDesc,
};
use tuile_core::fetch::FsFetcher;
use tuile_core::metrics::metrics;
use tuile_core::{
    in_process, ClientMessage, Config, GeometryStream, ResourceContent, ServerMessage, Tileset,
    ViewState,
};
use url::Url;

/// The magic of the payload [`TriangleCodec`] reads.
const MAGIC: &[u8; 4] = b"tfix";

/// One triangle, whatever the payload holds: the core reads no format, and
/// what this test counts is arrivals, not geometry.
#[derive(Debug)]
struct TriangleCodec;

impl ContentCodec for TriangleCodec {
    fn name(&self) -> &'static str {
        "tfix"
    }

    fn recognises(&self, head: &[u8]) -> bool {
        head.starts_with(MAGIC)
    }

    fn decode(&self, _bytes: &[u8], cx: &DecodeContext<'_>) -> Result<Decoding, ContentError> {
        Ok(Decoding::done(DecodedTileContent {
            meshes: vec![DecodedMesh {
                positions: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]],
                normals: None,
                uvs: None,
                indices: vec![0, 1, 2],
                material: MaterialDesc::default(),
                bound: None,
            }],
            points: Vec::new(),
            textures: Vec::new(),
            imagery: Vec::new(),
            shed: Vec::new(),
            apart: None,
            water: None,
            withheld_drape: None,
            copyright: None,
            local_origin_ecef: cx.hints.origin_ecef,
            transform_local: Mat4::IDENTITY,
        }))
    }
}

/// Root → two mids → four leaves, all REPLACE: seven loads to converge.
fn tileset(dir: &std::path::Path) -> Tileset {
    for name in ["root", "m0", "m1", "l0", "l1", "l2", "l3"] {
        std::fs::write(dir.join(format!("{name}.tfix")), MAGIC).expect("write payload");
    }
    let leaf = |x: f64, uri: &str| {
        format!(
            r#"{{ "boundingVolume": {{ "sphere": [{x}, 0, 0, 25] }},
                 "geometricError": 0, "content": {{ "uri": "{uri}" }} }}"#
        )
    };
    let mid = |x: f64, uri: &str, a: String, b: String| {
        format!(
            r#"{{ "boundingVolume": {{ "sphere": [{x}, 0, 0, 50] }},
                 "geometricError": 50, "refine": "REPLACE",
                 "content": {{ "uri": "{uri}" }}, "children": [{a}, {b}] }}"#
        )
    };
    let json = format!(
        r#"{{ "asset": {{ "version": "1.1" }}, "geometricError": 400,
             "root": {{ "boundingVolume": {{ "sphere": [0, 0, 0, 100] }},
                        "geometricError": 100, "refine": "REPLACE",
                        "content": {{ "uri": "root.tfix" }},
                        "children": [{}, {}] }} }}"#,
        mid(
            -50.0,
            "m0.tfix",
            leaf(-75.0, "l0.tfix"),
            leaf(-25.0, "l1.tfix")
        ),
        mid(
            50.0,
            "m1.tfix",
            leaf(25.0, "l2.tfix"),
            leaf(75.0, "l3.tfix")
        ),
    );
    let path = dir.join("tileset.json");
    std::fs::write(&path, &json).expect("write tileset");
    let url = Url::from_file_path(&path).expect("url");
    Tileset::from_json_bytes(json.as_bytes(), &url).expect("tileset")
}

fn near_view() -> ViewState {
    ViewState::perspective(
        dvec3(0.0, 0.0, 120.0),
        dvec3(0.0, 0.0, -1.0),
        dvec3(0.0, 1.0, 0.0),
        dvec2(1024.0, 768.0),
        std::f64::consts::FRAC_PI_3,
    )
}

#[test]
fn every_arrival_is_waited_on_once_and_siblings_share_a_pass() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut budget = BudgetConfig::interactive(Bytes::mib(256));
    budget.pinned_level = None;
    let (mut stream, server) = in_process(
        tileset(dir.path()),
        Arc::new(FsFetcher),
        Codecs::new().with(Arc::new(TriangleCodec)),
        Config::default(),
        budget,
    )
    .expect("a valid budget");
    let mut server = Box::pin(server.run());
    stream
        .send(ClientMessage::ViewerState {
            views: vec![near_view()],
            generation: 0,
        })
        .expect("send");

    // Stepped by hand until quiet: `FsFetcher` answers inline, so every poll
    // makes progress and a step count bounds the run.
    let waker = futures_util::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    let (mut contents, mut quiet) = (0usize, 0usize);
    for _ in 0..2_000 {
        let _ = server.as_mut().poll(&mut cx);
        let mut got = false;
        while let Poll::Ready(Some(msg)) = stream.poll_message(&mut cx) {
            got = true;
            // The consumer: everything delivered is uploaded at once.
            if let ServerMessage::Content {
                resource,
                gen,
                content,
                ..
            } = msg
            {
                contents += 1;
                let bytes = match &content {
                    ResourceContent::Mesh(m) => m.cost().gpu.0,
                    ResourceContent::Drape(d) => d.cost().gpu.0,
                    ResourceContent::Sea(o) => o.cost().gpu.0,
                };
                stream
                    .send(ClientMessage::Ack {
                        resource,
                        gen,
                        bytes,
                    })
                    .expect("ack");
            }
        }
        quiet = if got { 0 } else { quiet + 1 };
        if quiet > 8 {
            break;
        }
    }
    assert!(quiet > 8, "the session never settled");

    let m = metrics();
    let arrived = m.loads_completed.get() + m.loads_failed.get();
    assert_eq!(m.loads_failed.get(), 0, "every tile of the fixture exists");
    assert!(contents >= 7, "the session stopped short: {contents} tiles");
    assert_eq!(m.loads_completed.get(), contents as u64);

    // Every arrival handled was waited on exactly once.
    assert_eq!(
        m.arrival_wait_seconds.count(),
        arrived,
        "arrival_wait must count each handled completion once"
    );
    // ... and counted in exactly one pass, which siblings ready together share.
    let per_pass = &m.arrivals_per_pass;
    assert_eq!(per_pass.sum(), arrived, "every arrival is in one pass");
    assert!(
        per_pass.count() < arrived,
        "{} passes for {arrived} arrivals: siblings were not coalesced",
        per_pass.count()
    );
    assert!(
        per_pass.peak() > 1,
        "no pass answered more than one arrival"
    );

    // The passes are those, plus the ones the camera and the acknowledgements
    // asked for.
    assert!(m.traversals.get() > per_pass.count());
    assert_eq!(m.traversal_seconds.count(), m.traversals.get());
    // Every pass ends with a Select, and each is timed.
    assert_eq!(m.select_seconds.count(), m.traversals.get());
}
