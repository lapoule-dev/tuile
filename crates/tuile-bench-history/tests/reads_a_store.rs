// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The reading half, end to end, over real files.
//!
//! Six `session.mcap` files are written with the `mcap` crate's own writer —
//! zstd chunks, `/anomalies` rows, the summary and manifest metadata records —
//! and served over an HTTP server that answers the three requests the store is
//! asked for and nothing else: a prefix listing, an object's size, a byte
//! range. Then the history walks them as it would walk the bucket.
//!
//! This is the test that says the reading half *works* rather than compiles.
//! What it proves in particular:
//!
//! - the listing finds runs at the key the job writes (§3.2);
//! - a run is read **by ranges**: the test counts the bytes served and fails
//!   if a whole session went over the wire;
//! - the figures come out as §6 says, with an arrow only where the spreads do
//!   not overlap;
//! - an unfinished session is passed over in silence, never shown as an empty
//!   row.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tuile_bench_history::compare::{self, Direction, Side};
use tuile_bench_history::key::{Half, Relief, RunKey};
use tuile_bench_history::runs;
use tuile_bench_history::store::{Config, Store};

const SCENARIO: &str = "pyrenees-low-ground";
const DIGEST: &str = "4b956cc2a761cc12";
const BEFORE: &str = "v0.22.0-aaaaaaaaaaaa";
const NEXT: &str = "v0.23.0-bbbbbbbbbbbb";

/// One drawn frame's rows, one per detector, as §3.7 writes them.
fn anomaly_rows(frame: u64, holes: f64) -> Vec<serde_json::Value> {
    [
        ("holes", holes),
        ("download_delay", 0.0),
        ("flicker", 0.0),
        ("texture_change", 0.0),
        ("vertex_change", 0.0),
    ]
    .into_iter()
    .map(|(detector, fraction)| {
        serde_json::json!({
            "version": 1,
            "frame": frame,
            "step": frame,
            "tape_s": frame as f64 / 60.0,
            "wall_s": frame as f64 / 60.0,
            "frame_s": 1.0 / 60.0,
            "detector": detector,
            "pixels": (fraction * 1000.0) as u64,
            "fraction": fraction,
            "magnitude": if fraction > 0.0 { serde_json::json!(42.0) } else { serde_json::json!(null) },
            "events": u64::from(fraction > 0.0),
            "segment": 0,
        })
    })
    .collect()
}

/// A finished session: 300 drawn frames, one hole at frame 150, its flight,
/// its summary and its manifest. Written by the `mcap` crate's own writer, so
/// the file under test is a real one.
fn session(run: &str, gpu: &str, read_digest: &str, holes: f64, valid: bool) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut writer = mcap::Writer::new(&mut out).expect("a writer");
    let schema = writer
        .add_schema("tuile.Anomaly", "jsonschema", b"{}")
        .expect("a schema");
    let anomalies = writer
        .add_channel(schema, "/anomalies", "json", &BTreeMap::new())
        .expect("a channel");
    let flight_schema = writer
        .add_schema("tuile.FlightSegments", "jsonschema", b"{}")
        .expect("a schema");
    let flight = writer
        .add_channel(flight_schema, "/flight/segments", "json", &BTreeMap::new())
        .expect("a channel");
    let segments = serde_json::json!({
        "version": 1, "period": "1/60", "frames": 300,
        "segments": [
            { "index": 0, "kind": "hold", "first_frame": 0, "frames": 60, "start_s": 0.0, "end_s": 1.0 },
            { "index": 1, "kind": "path", "first_frame": 60, "frames": 240, "start_s": 1.0, "end_s": 5.0 },
        ]
    });
    writer
        .write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id: flight,
                sequence: 0,
                log_time: 0,
                publish_time: 0,
            },
            segments.to_string().as_bytes(),
        )
        .expect("the flight");
    for frame in 0..300u64 {
        let flagged = if frame == 150 { 0.4 } else { 0.0 };
        for row in anomaly_rows(frame, flagged) {
            writer
                .write_to_known_channel(
                    &mcap::records::MessageHeader {
                        channel_id: anomalies,
                        sequence: frame as u32,
                        log_time: frame * 16_666_666,
                        publish_time: frame * 16_666_666,
                    },
                    row.to_string().as_bytes(),
                )
                .expect("a row");
        }
    }
    let summary = serde_json::json!({
        "schema": 1,
        "run": run,
        "valid": valid,
        "detector_order": ["holes", "download_delay", "flicker", "texture_change", "vertex_change"],
        "holes": { "screen_seconds": holes, "missing": holes, "coarse": 0.0, "texture_late": 0.0, "share": 0.002 },
        "download_delay": { "p95_s": 1.25, "p50_s": 0.4, "max_s": 2.0, "never_drawn": 0 },
        "flicker": { "per_minute": 1.0, "id_events": 1, "luma_events": 0 },
        "texture_change": { "per_minute": 2.0 },
        "vertex_change": { "per_minute": 3.0 },
    });
    let manifest = serde_json::json!({
        "schema": 1,
        "scenario": { "name": SCENARIO, "digest": DIGEST },
        "engine": { "version": BEFORE },
        "run": { "id": run, "repetition": 1 },
        "host": { "gpu": gpu, "driver": "a driver 550", "backend": "vulkan" },
        "render": { "viewport": [1920, 1080], "refresh_hz": 60.0, "pace": "wall" },
        "read": { "tiles": 412, "digest": read_digest, "without_identity": 0 },
        "counts": { "frames_drawn": 300, "frames_captured": 300 },
        "checker": { "evaluated": ["hole_missing", "holes", "download_delay"], "unevaluated": [] },
        "validity": {
            "valid": valid,
            "reasons": if valid { vec![] } else { vec!["readback_full"] },
            "unevaluated": Vec::<String>::new(),
        },
    });
    for (name, json) in [
        ("tuile.bench.summary", &summary),
        ("tuile.bench.manifest", &manifest),
    ] {
        writer
            .write_metadata(&mcap::records::Metadata {
                name: name.to_owned(),
                metadata: BTreeMap::from([
                    ("schema".to_owned(), "1".to_owned()),
                    ("json".to_owned(), json.to_string()),
                ]),
            })
            .expect("a record");
    }
    writer.finish().expect("finish");
    drop(writer);
    out.into_inner()
}

/// The objects of the bucket, at the keys §3.2 puts them at.
fn bucket() -> BTreeMap<String, Vec<u8>> {
    let mut objects = BTreeMap::new();
    let at = |version: &str, run: &str| {
        format!("runs/viewer/ground/{SCENARIO}/{DIGEST}/{version}/{run}/session.mcap")
    };
    for (i, holes) in [1.0_f64, 1.1, 1.2].into_iter().enumerate() {
        let run = format!("20270101T12000{i}Z-r{}-aaaaaa", i + 1);
        objects.insert(
            at(BEFORE, &run),
            session(&run, "an L4", "aa11bb22", holes, true),
        );
    }
    for (i, holes) in [3.0_f64, 3.1, 3.2].into_iter().enumerate() {
        let run = format!("20270101T13000{i}Z-r{}-bbbbbb", i + 1);
        objects.insert(
            at(NEXT, &run),
            session(&run, "an L4", "aa11bb22", holes, true),
        );
    }
    // One run still being written: no footer, no magic at its end. Every
    // reader ignores it (§3.2).
    let mut cut = session("20270101T140000Z-r1-cccccc", "an L4", "aa11bb22", 9.9, true);
    cut.truncate(cut.len() - 64);
    objects.insert(at(NEXT, "20270101T140000Z-r1-cccccc"), cut);
    objects
}

/// What the fake store holds and what it has been asked for.
struct Held {
    objects: BTreeMap<String, Vec<u8>>,
    prefix: String,
    /// Bytes handed over, so a test can say a session was not downloaded.
    served: AtomicU64,
    /// Reads that asked for no range at all: a download. The history makes
    /// none, and the test says so rather than leaving it to a byte count.
    unranged: AtomicU64,
    /// Ranged reads made, whatever they asked for. What turned a strip from
    /// two minutes into two seconds was this number, not the bytes.
    ranged: AtomicU64,
}

/// A store that answers the three requests the history makes of it, and
/// nothing else.
struct Fake {
    address: SocketAddr,
    held: Arc<Held>,
}

async fn fake_store(objects: BTreeMap<String, Vec<u8>>, bucket_name: &str) -> Fake {
    let held = Arc::new(Held {
        objects,
        prefix: format!("/{bucket_name}/"),
        served: AtomicU64::new(0),
        unranged: AtomicU64::new(0),
        ranged: AtomicU64::new(0),
    });
    let app = axum::Router::new()
        .fallback(axum::routing::any(answer))
        .with_state(Arc::clone(&held));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Fake { address, held }
}

async fn answer(
    axum::extract::State(held): axum::extract::State<Arc<Held>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::http::{header, Method, StatusCode};
    use axum::response::IntoResponse;

    let (objects, prefix) = (&held.objects, &held.prefix);
    let uri = request.uri().clone();
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or("").to_owned();

    // A prefix listing with `/` as the delimiter: the only listing the history
    // makes (§3.2, there being no index file).
    if path == *prefix && query.contains("list-type=2") {
        let wanted = query
            .split('&')
            .find_map(|p| p.strip_prefix("prefix="))
            .unwrap_or("")
            .replace("%2F", "/");
        let mut prefixes = std::collections::BTreeSet::new();
        let mut contents = String::new();
        for (key, bytes) in objects.iter() {
            let Some(rest) = key.strip_prefix(wanted.as_str()) else {
                continue;
            };
            match rest.split_once('/') {
                Some((child, _)) => {
                    prefixes.insert(format!("{wanted}{child}/"));
                }
                None => contents.push_str(&format!(
                    "<Contents><Key>{key}</Key><Size>{}</Size></Contents>",
                    bytes.len()
                )),
            }
        }
        let common: String = prefixes
            .iter()
            .map(|p| format!("<CommonPrefixes><Prefix>{p}</Prefix></CommonPrefixes>"))
            .collect();
        let body = format!(
            "<?xml version=\"1.0\"?><ListBucketResult>\
             <IsTruncated>false</IsTruncated>{contents}{common}</ListBucketResult>"
        );
        return ([(header::CONTENT_TYPE, "application/xml")], body).into_response();
    }

    let Some(key) = path.strip_prefix(prefix.as_str()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(bytes) = objects.get(key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.method() == Method::HEAD {
        return ([(header::CONTENT_LENGTH, bytes.len().to_string())], ()).into_response();
    }
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
    // Every read the history makes is a ranged one; a read with no range is a
    // download, counted here and asserted to be zero by the test.
    let (from, to) = match range {
        None => {
            held.unranged.fetch_add(1, Ordering::Relaxed);
            (0, bytes.len().saturating_sub(1))
        }
        Some(range) => range,
    };
    let to = to.min(bytes.len().saturating_sub(1));
    let slice = bytes.get(from..=to).unwrap_or_default().to_vec();
    held.ranged.fetch_add(1, Ordering::Relaxed);
    held.served.fetch_add(slice.len() as u64, Ordering::Relaxed);
    (StatusCode::PARTIAL_CONTENT, slice).into_response()
}

fn store_of(fake: &Fake) -> Store {
    Store::new(Config::new(
        &format!("http://{}", fake.address),
        "bench",
        "auto",
        "an-id",
        "a-secret",
    ))
}

/// The whole of the reading half, over real files at real keys.
#[tokio::test]
async fn the_history_reads_the_runs_the_job_stored() {
    let objects = bucket();
    let total: u64 = objects.values().map(|b| b.len() as u64).sum();
    let fake = fake_store(objects, "bench").await;
    let store = store_of(&fake);

    // One flight, found by walking the key's levels and nothing else.
    let flights = runs::flights(&store).await.expect("the flights");
    assert_eq!(flights.len(), 1, "{flights:?}");
    let flight = flights.first().expect("a flight").clone();
    assert_eq!(flight.half, Half::Viewer);
    assert_eq!(flight.relief, Relief::Ground);
    assert_eq!(flight.scenario, SCENARIO);
    assert_eq!(flight.digest, DIGEST);

    // Six finished runs of two versions. The seventh is still being written
    // and is passed over in silence, never shown as an empty row (§3.2).
    let corner = runs::corner_of(&store, &flight).await.expect("the corner");
    assert_eq!(corner.runs(), 6, "{:?}", corner.versions);
    let versions: Vec<&str> = corner.versions.iter().map(|(v, _)| v.as_str()).collect();
    assert_eq!(versions, [BEFORE, NEXT]);
    for (_, runs) in &corner.versions {
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(runs::Listed::valid));
        assert!(runs.iter().all(runs::Listed::checked));
        assert!(runs.iter().all(|r| r.summary().is_some()));
    }

    // §6: two versions differ on a figure only when their ranges do not
    // overlap. Holes went from 1.0–1.2 to 3.0–3.2, which is worse.
    let side = |at: usize| {
        let (version, runs) = corner.versions.get(at).expect("a version");
        Side {
            version: version.clone(),
            runs: runs.iter().map(runs::Listed::figures).collect(),
        }
    };
    let report = compare::report(side(0), side(1));
    assert!(report.differenced, "{:?}", report.caveats);
    let holes = report.figures.first().expect("the first figure");
    assert_eq!(holes.id, "holes");
    assert_eq!(holes.moved, Some(Direction::Higher));
    assert_eq!(holes.before.expect("a spread").median, 1.1);
    assert_eq!(holes.next.expect("a spread").median, 3.1);
    // The figures that did not move say nothing, rather than an arrow.
    assert!(report.figures.iter().skip(1).all(|f| f.moved.is_none()));

    // The strips of one run: 300 drawn frames, and the one bad frame at 150.
    let run = RunKey::new(
        "viewer",
        "ground",
        SCENARIO,
        DIGEST,
        NEXT,
        &corner
            .versions
            .get(1)
            .and_then(|(_, runs)| runs.first())
            .expect("a run")
            .key
            .run,
    )
    .expect("a key");
    let size = store
        .size(&run.session())
        .await
        .expect("a size")
        .expect("the object");
    let strips = tuile_bench_history::session::strips(&store, &run, size)
        .await
        .expect("the strips");
    assert_eq!(strips.frames(), 300);
    assert_eq!(strips.segments.len(), 2, "the flight's segments are read");
    let holes = strips.detector("holes").expect("the holes rows");
    assert_eq!(holes.fraction.len(), 300);
    let worst = holes
        .fraction
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .expect("a worst frame");
    assert_eq!(worst.0, 150);
    assert_eq!(*worst.1, 0.4);
    assert_eq!(holes.magnitude.get(150).copied().flatten(), Some(42.0));

    // And the whole point: nothing downloaded a session. Not one read asked
    // for a whole object, and the bytes served are a fraction of what the
    // bucket holds, even having read one run's rows.
    assert_eq!(
        fake.held.unranged.load(Ordering::Relaxed),
        0,
        "a read asked for a whole session instead of a range"
    );
    let served = fake.held.served.load(Ordering::Relaxed);
    assert!(
        served * 3 < total,
        "{served} bytes of {total} went over the wire: a session was downloaded"
    );
}

/// A session with no manifest record has not finished, and is not a run yet
/// (§3.2, §4): neither valid nor invalid, and no reader shows it.
#[tokio::test]
async fn a_session_without_its_manifest_is_not_a_run_yet() {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut writer = mcap::Writer::new(&mut out).expect("a writer");
    writer
        .write_metadata(&mcap::records::Metadata {
            name: "tuile.pace".to_owned(),
            metadata: BTreeMap::from([("period".to_owned(), "1/60".to_owned())]),
        })
        .expect("a record");
    writer.finish().expect("finish");
    drop(writer);
    let key = format!("runs/viewer/ground/{SCENARIO}/{DIGEST}/{BEFORE}/r1/session.mcap");
    let objects = BTreeMap::from([(key.clone(), out.into_inner())]);
    let fake = fake_store(objects, "bench").await;
    let store = store_of(&fake);
    assert!(store.records(&key).await.expect("a read").is_none());
    let flights = runs::flights(&store).await.expect("the flights");
    let corner = runs::corner_of(&store, flights.first().expect("a flight"))
        .await
        .expect("the corner");
    assert_eq!(corner.runs(), 0);
    assert!(corner.versions.is_empty(), "no empty row is shown");
}

/// A session's summary section is read in windows, not one request per record.
///
/// This is the one measurement that decided whether any of this is usable.
/// The sans-io summary reader asks for what it needs record by record — the
/// footer, a channel, a schema, one chunk index, the next — and served a
/// request apiece against a store a fifth of a second away, a real 161-frame
/// run took **110 seconds** to answer one strip, and a second run took over
/// six minutes. The bytes were never the cost: a few hundred kilobytes. The
/// waiting was.
///
/// So the test is on the count of requests, not on a duration: a duration here
/// would measure this machine's network and tell nobody anything. A session
/// whose summary is read in a handful of reads is fast everywhere; one read
/// per record is slow everywhere.
#[tokio::test]
async fn the_summary_section_is_read_in_windows_not_record_by_record() {
    let key = format!("runs/viewer/ground/{SCENARIO}/{DIGEST}/{BEFORE}/r1/session.mcap");
    let session = session("r1", "an L4", "aa11bb22", 1.0, true);
    let bytes = session.len() as u64;
    let objects = BTreeMap::from([(key.clone(), session)]);
    let fake = fake_store(objects, "bench").await;
    let store = store_of(&fake);

    let summary = tuile_bench_history::session::summary(&store, &key, bytes)
        .await
        .expect("the summary");
    assert!(
        summary.stats.is_some(),
        "the whole summary section was read, not a piece of it"
    );

    // Four: the reader seeks to the tail for the footer, then to the section
    // itself, and a window swallows the rest. The number is generous on
    // purpose — what it rules out is one request per record, which for this
    // session is over a hundred and for a real one is hundreds.
    let reads = fake.held.ranged.load(Ordering::Relaxed);
    assert!(
        reads <= 4,
        "the summary section took {reads} ranged reads: it is being read record by record"
    );
    assert_eq!(fake.held.unranged.load(Ordering::Relaxed), 0);
}
