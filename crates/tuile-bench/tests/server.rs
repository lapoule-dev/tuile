// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The corridor's loopback server, through a real socket.
//!
//! **What these tests prove, and what they do not.** They run on a real
//! clock over loopback, on a machine that may be loaded, so every timing
//! assertion through the socket is one-sided and its upper bound is a factor,
//! never a percentage: a response is never faster than its drawn latency plus
//! its bytes at the link's rate. The *distribution* of latencies is proved on
//! the pure draws, and the *scheduling* of the shared link on the scheduler
//! under a paused clock (`crate::network` tests), neither through a socket.
//! So nothing here proves that a loaded machine delivers the profile's
//! median, or that responses interleave on the wire: those hold by the
//! components' tests and by construction of the server, which has no other
//! path to the wire. Likewise "the log never delays a response" is not a
//! comparison of two wall times: it holds because [`RequestSink::record`] is
//! a plain call that can neither await nor block on a queue (the two sinks
//! push and return), and the sink test shows an undrained channel growing.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use common::{build, get, get_and_leave, get_then_close, records, standard, Built, Plan};
use tuile_bench::corridor::{Corridor, Role, StageOptions};
use tuile_bench::network::{DrawKey, Profile};
use tuile_bench::server::{
    self, ChannelSink, Collector, Config, Handle, RequestSink, ServerRequest,
};
use tuile_terrain::{HeightfieldSource, HttpTerrainSource, TerrainSource, TileCoord};

async fn start(
    built: &Built,
    profile: Profile,
    sink: Arc<dyn RequestSink>,
    config: Config,
) -> Handle {
    let corridor = Corridor::open(&built.dir, StageOptions::default())
        .await
        .expect("opens");
    server::spawn(Arc::new(corridor), profile, sink, config)
        .await
        .expect("spawns")
}

fn profile(text: &str) -> Profile {
    Profile::parse(&format!("[network]\n{text}")).expect("a profile")
}

const UNSHAPED: &str = "profile = \"unshaped\"\nseed = 1\nconcurrency = 64";

/// A level-7 terrain tile and an imagery one, both in the standard corridor.
fn some_terrain() -> TileCoord {
    HeightfieldSource::new(common::Slope, common::TERRAIN_MAX)
        .tiles()
        .find(|c| c.level == common::TERRAIN_MAX)
        .expect("a tile")
}

fn some_imagery(z: u32) -> (u64, u64) {
    let n = f64::from(1u32 << z);
    let x = ((1.0f64 + 180.0) / 360.0 * n).floor();
    let phi = 44.0f64.to_radians();
    let y = ((1.0 - (phi.tan() + 1.0 / phi.cos()).ln() / std::f64::consts::PI) / 2.0 * n).floor();
    (x as u64, y as u64)
}

fn terrain_path(c: TileCoord) -> String {
    format!("/terrain/{}/{}/{}.terrain", c.level, c.x, c.y)
}

#[tokio::test]
async fn it_listens_on_the_loopback_and_says_how_to_point_the_viewer_at_it() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let handle = start(&built, profile(UNSHAPED), collector, Config::new()).await;
    assert!(handle.addr().ip().is_loopback());
    let args = handle.viewer_arguments();
    let base = format!("http://{}", handle.addr());
    assert_eq!(
        args,
        [
            "--terrain-url".to_owned(),
            format!("{base}/terrain/layer.json"),
            "--imagery-template".to_owned(),
            format!("{base}/imagery/{{z}}/{{x}}/{{y}}.jpg"),
            "--imagery-scheme".to_owned(),
            "webmercator".to_owned(),
            "--imagery-max-level".to_owned(),
            "8".to_owned(),
        ]
    );
}

/// Tiles come back as the archives hold them, logged with the layer that
/// answered; the terrain source kind of the viewer reads them.
#[tokio::test]
async fn tiles_are_served_as_archived_and_logged() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let handle = start(&built, profile(UNSHAPED), collector.clone(), Config::new()).await;
    let addr = handle.addr();

    let t = some_terrain();
    let r = get(addr, &terrain_path(t)).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.body,
        built.tiles[&("terrain-fine".to_owned(), t.level, t.x, t.y)]
    );
    assert!(r.head.contains("quantized-mesh"), "{}", r.head);
    tuile_terrain::decode(&r.body).expect("the tile decodes");

    let (x, y) = some_imagery(8);
    let r = get(addr, &format!("/imagery/8/{x}/{y}.jpg")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, built.tiles[&("imagery-fine".to_owned(), 8, x, y)]);
    assert!(r.head.contains("image/jpeg"));

    let log = records(&collector, 2).await;
    let imagery = log.iter().find(|r| r.route == "imagery").expect("imagery");
    assert_eq!(imagery.layer.as_deref(), Some("imagery-fine"));
    assert_eq!(
        (imagery.level, imagery.x, imagery.y),
        (Some(8), Some(x), Some(y))
    );
    assert_eq!(imagery.status, 200);
    assert_eq!(imagery.bytes, r.body.len() as u64);
    assert_eq!(imagery.bytes_sent, imagery.bytes);
    assert!(!imagery.outside && !imagery.incomplete && !imagery.unknown_route);
    assert!(imagery.first_byte_us.expect("first") >= imagery.arrived_us);
    assert!(imagery.last_byte_us.expect("last") >= imagery.first_byte_us.expect("first"));
    let terrain = log.iter().find(|r| r.route == "terrain").expect("terrain");
    assert_eq!(terrain.layer.as_deref(), Some("terrain-fine"));
}

/// The viewer's own terrain source kind, against the server: `layer.json`
/// opens, a tile of the corridor is fetched, and a tile outside is an
/// absence (the 404 the viewer remembers), where a lost request is a failure
/// (503, never remembered).
#[tokio::test]
async fn the_viewers_terrain_source_reads_it_and_an_outside_tile_is_an_absence() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let handle = start(&built, profile(UNSHAPED), collector, Config::new()).await;
    let url =
        url::Url::parse(&format!("http://{}/terrain/layer.json", handle.addr())).expect("url");
    let source = HttpTerrainSource::open(Arc::new(tuile_core::fetch::HttpFetcher::default()), url)
        .await
        .expect("layer.json opens");
    let t = some_terrain();
    let tile = source.fetch_tile(t).await.expect("a tile of the corridor");
    assert_eq!(
        tile.value,
        built.tiles[&("terrain-fine".to_owned(), t.level, t.x, t.y)]
    );
    let outside = source
        .fetch_tile(TileCoord::new(1, 0, 0))
        .await
        .expect_err("outside the corridor");
    assert!(outside.is_absence(), "{outside}");
}

#[tokio::test]
async fn a_lost_request_is_a_503_and_a_failure_not_an_absence() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let lossy = profile(&format!("{UNSHAPED}\nloss = 1.0"));
    let handle = start(&built, lossy, collector.clone(), Config::new()).await;
    let r = get(handle.addr(), &terrain_path(some_terrain())).await;
    assert_eq!(r.status, 503);
    assert!(r.body.is_empty());
    let log = records(&collector, 1).await;
    assert_eq!(
        (log[0].status, log[0].bytes, log[0].bytes_sent),
        (503, 0, 0)
    );
    let url =
        url::Url::parse(&format!("http://{}/terrain/layer.json", handle.addr())).expect("url");
    // layer.json is lost too: opening fails, and that is not an absence.
    assert!(
        HttpTerrainSource::open(Arc::new(tuile_core::fetch::HttpFetcher::default()), url)
            .await
            .is_err()
    );
}

/// The three kinds of miss are answered 404 and counted apart, each with its
/// first keys; only the record says which.
#[tokio::test]
async fn the_three_kinds_of_miss_are_counted_apart() {
    let root = tempfile::tempdir().expect("dir");
    let (hx, hy) = some_imagery(7);
    let mut hole = Plan::imagery("imagery-fine", 6, 8, None);
    hole.omit.push((7, hx, hy));
    let plans = vec![Plan::terrain("terrain-all", 0, common::TERRAIN_MAX), hole];
    let built = build(root.path(), "defective", &plans);
    let collector = Arc::new(Collector::new());
    let mut config = Config::new();
    config.first_keys = 2;
    let handle = start(&built, profile(UNSHAPED), collector.clone(), config).await;
    let addr = handle.addr();

    // 1: declared, not held.
    assert_eq!(
        get(addr, &format!("/imagery/7/{hx}/{hy}.jpg")).await.status,
        404
    );
    // 2: declared by nobody (three of them, the counter keeps two keys).
    for path in [
        "/imagery/7/0/0.jpg",
        "/imagery/9/1/1.jpg",
        "/terrain/1/0/0.terrain",
    ] {
        assert_eq!(get(addr, path).await.status, 404);
    }
    // 3: not a route; and not a GET.
    assert_eq!(get(addr, "/nowhere").await.status, 404);
    assert_eq!(
        common::request(addr, "POST", "/terrain/layer.json")
            .await
            .status,
        404
    );

    let m = handle.misses();
    assert_eq!(m.incomplete.count, 1);
    assert_eq!(m.incomplete.first, [format!("imagery/7/{hx}/{hy}")]);
    assert_eq!(m.outside.count, 3);
    assert_eq!(
        m.outside.first,
        ["imagery/7/0/0".to_owned(), "imagery/9/1/1".to_owned()],
        "the first two keys only"
    );
    assert_eq!(m.unknown_route.count, 2);
    assert_eq!(
        m.unknown_route.first,
        ["GET /nowhere", "POST /terrain/layer.json"]
    );

    let log = records(&collector, 6).await;
    let flags = |f: fn(&ServerRequest) -> bool| log.iter().filter(|r| f(r)).count();
    assert_eq!(flags(|r| r.incomplete), 1);
    assert_eq!(flags(|r| r.outside), 3);
    assert_eq!(flags(|r| r.unknown_route), 2);
    assert!(log
        .iter()
        .all(|r| r.status == 404 && r.bytes == 0 && r.layer.is_none()));
}

// ---- shaping through the socket: one-sided ----

/// What a response through the shaped server must satisfy, said once so the
/// unshaped server can be put to the same test and made to fail it.
fn shaped_as(
    profile: &Profile,
    key: &DrawKey<'_>,
    record: &ServerRequest,
    elapsed_us: u64,
) -> Result<(), String> {
    let drawn = profile.latency_us(key, 0);
    if record.latency_us != drawn {
        return Err(format!(
            "logged latency {} is not the draw {drawn}",
            record.latency_us
        ));
    }
    let link_us = profile
        .bandwidth_mbps
        .map_or(0.0, |mbps| record.bytes as f64 * 8.0 / mbps);
    let floor_us = drawn + link_us.ceil() as u64;
    if elapsed_us < floor_us {
        return Err(format!(
            "answered in {elapsed_us} us, under the floor {floor_us} us"
        ));
    }
    if record.first_byte_us.expect("first byte") < record.arrived_us + drawn {
        return Err("a first byte before the drawn latency had passed".to_owned());
    }
    // Generous: a factor, so that a loaded machine cannot fail it.
    let ceiling_us = 10 * floor_us + 1_000_000;
    if elapsed_us > ceiling_us {
        return Err(format!("answered in {elapsed_us} us, over {ceiling_us} us"));
    }
    Ok(())
}

const SHAPED: &str = "profile = \"slow\"\nseed = 7\nlatency_ms = { median = 120, p95 = 240 }\n\
                      bandwidth_mbps = 2\nconcurrency = 8";

/// Distinct tiles of the corridor, one request each.
fn shaping_requests() -> Vec<(Role, u32, u64, u64, String)> {
    let mut out = Vec::new();
    let t = some_terrain();
    out.push((Role::Terrain, t.level, t.x, t.y, terrain_path(t)));
    for z in 6..=8 {
        let (x, y) = some_imagery(z);
        out.push((Role::Imagery, z, x, y, format!("/imagery/{z}/{x}/{y}.jpg")));
    }
    out
}

async fn fly(built: &Built, served: Profile, judged_as: &Profile) -> Vec<Result<(), String>> {
    let collector = Arc::new(Collector::new());
    let handle = start(built, served, collector.clone(), Config::new()).await;
    let requests = shaping_requests();
    let mut elapsed = Vec::new();
    for (_, _, _, _, path) in &requests {
        let started = Instant::now();
        assert_eq!(get(handle.addr(), path).await.status, 200);
        elapsed.push(started.elapsed().as_micros() as u64);
    }
    let log = records(&collector, requests.len()).await;
    let by_path: HashMap<(String, u32, u64, u64), &ServerRequest> = log
        .iter()
        .map(|r| {
            (
                (
                    r.route.clone(),
                    r.level.expect("l"),
                    r.x.expect("x"),
                    r.y.expect("y"),
                ),
                r,
            )
        })
        .collect();
    requests
        .iter()
        .zip(elapsed)
        .map(|((role, level, x, y, _), us)| {
            let record = by_path[&(role.route().to_owned(), *level, *x, *y)];
            let key = DrawKey {
                route: role.route(),
                level: *level,
                x: *x,
                y: *y,
            };
            // Printed so that a run shows what was measured against what
            // was drawn (`--nocapture`).
            eprintln!(
                "{} {level}/{x}/{y}: {} bytes, drawn {} us, answered in {us} us",
                role.route(),
                record.bytes,
                record.latency_us
            );
            shaped_as(judged_as, &key, record, us)
        })
        .collect()
}

/// Every response of the shaped server meets the profile's floor, and its
/// logged latency is the draw exactly.
#[tokio::test]
async fn the_shaped_server_meets_the_profile_one_sidedly() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let p = profile(SHAPED);
    for (i, verdict) in fly(&built, p.clone(), &p).await.into_iter().enumerate() {
        verdict.unwrap_or_else(|e| panic!("request {i}: {e}"));
    }
}

/// The same predicate, put to a server that shapes nothing, fails on every
/// request: it cannot pass by accident.
#[tokio::test]
async fn the_same_check_fails_on_an_unshaped_server() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let verdicts = fly(&built, profile(UNSHAPED), &profile(SHAPED)).await;
    assert!(!verdicts.is_empty());
    for (i, v) in verdicts.iter().enumerate() {
        assert!(
            v.is_err(),
            "request {i} passed against a server that shapes nothing"
        );
    }
}

/// One seed, one set of waits: two runs log the same latency for the same
/// request, and another seed does not.
#[tokio::test]
async fn one_seed_gives_the_same_logged_latencies_in_two_runs() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let quick = |seed: u64| {
        profile(&format!(
            "profile = \"quick\"\nseed = {seed}\nlatency_ms = {{ median = 3, p95 = 9 }}\n\
             concurrency = 8"
        ))
    };
    let mut paths = Vec::new();
    for z in 6..=8u32 {
        let n = 1u64 << z;
        for x in 0..n {
            paths.push(format!("/imagery/{z}/{x}/{}.jpg", some_imagery(z).1));
        }
    }
    paths.truncate(40);
    let run = |seed: u64| {
        let (built, paths) = (&built, &paths);
        async move {
            let collector = Arc::new(Collector::new());
            let handle = start(built, quick(seed), collector.clone(), Config::new()).await;
            for p in paths {
                // Outside tiles answer 404 and are shaped like any other.
                get(handle.addr(), p).await;
            }
            let log = records(&collector, paths.len()).await;
            let mut latencies: Vec<((u32, u64), u64)> = log
                .iter()
                .map(|r| ((r.level.expect("l"), r.x.expect("x")), r.latency_us))
                .collect();
            latencies.sort();
            latencies
        }
    };
    let (a, b, c) = (run(1).await, run(1).await, run(2).await);
    assert_eq!(a, b, "the same seed logs the same latencies");
    assert_ne!(a, c, "another seed does not");
    assert!(a.iter().any(|(_, us)| *us > 0));
}

/// At most `concurrency` requests are in flight: with one permit, the second
/// request of two together waits for the first's whole latency.
#[tokio::test]
async fn a_request_over_the_concurrency_bound_waits_for_a_permit() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let one = profile(
        "profile = \"narrow\"\nseed = 1\nlatency_ms = { median = 250, p95 = 250 }\nconcurrency = 1",
    );
    let handle = start(&built, one, collector.clone(), Config::new()).await;
    let addr = handle.addr();
    let (x, y) = some_imagery(8);
    let path = format!("/imagery/8/{x}/{y}.jpg");
    let (a, b) = tokio::join!(get(addr, &path), get(addr, &path));
    assert_eq!((a.status, b.status), (200, 200));
    let mut log = records(&collector, 2).await;
    log.sort_by_key(|r| r.arrived_us);
    let (first, second) = (&log[0], &log[1]);
    // The first holds the permit from its arrival to at least its latency
    // later; the second cannot have it before that.
    let released = first.arrived_us + first.latency_us;
    assert!(
        second.arrived_us + second.queue_wait_us >= released,
        "the second got its permit at {} us, before the first's latency ended at {released} us",
        second.arrived_us + second.queue_wait_us
    );
    assert_eq!(first.latency_us, 250_000);
}

/// A client that closes before the body is over: logged with what was sent.
#[tokio::test]
async fn a_request_the_client_closed_is_logged_with_what_was_sent() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    // 0.05 Mbit/s and 1 KiB chunks: a chunk every 160 ms, so the body of a
    // terrain tile takes seconds and the client leaves in the first.
    let slow = profile("profile = \"slow\"\nseed = 1\nbandwidth_mbps = 0.05\nconcurrency = 8");
    let mut config = Config::new();
    config.chunk_bytes = 1024;
    let handle = start(&built, slow, collector.clone(), config).await;
    let t = some_terrain();
    get_then_close(handle.addr(), &terrain_path(t), 512).await;
    let log = records(&collector, 1).await;
    let r = &log[0];
    let size = built.tiles[&("terrain-fine".to_owned(), t.level, t.x, t.y)].len() as u64;
    assert_eq!(r.status, 200);
    assert_eq!(r.bytes, size);
    assert!(r.bytes > 4 * 1024, "the tile is several chunks: {size}");
    assert!(
        r.bytes_sent > 0 && r.bytes_sent < r.bytes,
        "closed after {} of {} bytes",
        r.bytes_sent,
        r.bytes
    );
    assert!(r.first_byte_us.is_some() && r.last_byte_us.is_some());
}

/// A client that goes away while its request still waits for the latency:
/// nothing was sent, and the record says so.
#[tokio::test]
async fn a_request_closed_during_its_latency_is_logged_with_nothing_sent() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let collector = Arc::new(Collector::new());
    let late = profile(
        "profile = \"late\"\nseed = 1\nlatency_ms = { median = 4000, p95 = 4000 }\nconcurrency = 8",
    );
    let handle = start(&built, late, collector.clone(), Config::new()).await;
    let t = some_terrain();
    get_and_leave(
        handle.addr(),
        &terrain_path(t),
        std::time::Duration::from_millis(200),
    )
    .await;
    let log = records(&collector, 1).await;
    let r = &log[0];
    assert_eq!(r.status, 200);
    assert!(r.bytes > 0);
    assert_eq!(
        (r.bytes_sent, r.first_byte_us, r.last_byte_us),
        (0, None, None)
    );
    assert_eq!(r.latency_us, 4_000_000);
}

/// Handing a record over cannot wait: with a channel nobody drains, a
/// hundred requests are all answered and every record is queued.
#[tokio::test]
async fn an_undrained_sink_grows_and_never_holds_a_response() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let (sink, mut receiver) = ChannelSink::new();
    let handle = start(&built, profile(UNSHAPED), Arc::new(sink), Config::new()).await;
    let t = some_terrain();
    for _ in 0..100 {
        assert_eq!(get(handle.addr(), &terrain_path(t)).await.status, 200);
    }
    let mut queued = 0;
    // The last record is handed over as its body is dropped, a moment after
    // the client has the last byte.
    for _ in 0..500 {
        while receiver.try_recv().is_ok() {
            queued += 1;
        }
        if queued == 100 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(queued, 100);
}
