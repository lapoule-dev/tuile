// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's budget topics, read back from a headless run's log.
//!
//! A headless run over made-up ground (flat terrain from a heightfield, one
//! picture of imagery, both served in this process: nothing leaves it) is
//! asked for the budget's topics, and the log it wrote is read back. One
//! tile's whole life must be in it: wanted, started, loaded, uploaded,
//! drawable, drawn, in that order, with times that never go backwards, and
//! the load's own record between its start and its landing.
//!
//! A machine without a usable adapter skips, with a printed reason, unless
//! `TUILE_REQUIRE_GPU` is set.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;
use tuile_core::fetch::Fetched;
use tuile_core::raster::{ImageryCoord, ImageryProvider, RasterError, TilingScheme};
use tuile_terrain::{
    GeoRect, HeightfieldSource, Heights, LayerJson, TerrainSource, TerrainSourceError, TileCoord,
};
use tuile_viewer::control::{Headless, Pictures, Refused, Start, TopicsOptions};
use tuile_viewer::{Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

/// Level of the deepest tile the made-up terrain has.
const DEEPEST: u32 = 5;
/// The bound the run settles within, seconds.
const SETTLE_BOUND: f64 = 120.0;
/// The writer's queue: far more than a short run makes.
const QUEUE: usize = 1_000_000;

/// Flat ground over western Europe.
struct Flat;

impl Heights for Flat {
    fn height(&self, _lon: f64, _lat: f64) -> f64 {
        0.0
    }

    fn footprint(&self) -> GeoRect {
        GeoRect::from_degrees(-12.0, 35.0, 16.0, 60.0)
    }
}

struct Relief(HeightfieldSource<Flat>);

#[async_trait::async_trait]
impl TerrainSource for Relief {
    async fn fetch_tile(&self, coord: TileCoord) -> Result<Fetched<Vec<u8>>, TerrainSourceError> {
        self.0.tile(coord).map(Fetched::undated)
    }
}

/// A 4 x 4 PNG of one colour, for every imagery tile.
struct OnePicture;

const PICTURE: [u8; 73] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0,
    0, 0, 38, 147, 9, 41, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 168, 104, 202, 131, 35, 6,
    226, 56, 0, 73, 242, 22, 129, 231, 235, 56, 46, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[async_trait::async_trait]
impl ImageryProvider for OnePicture {
    fn tiling_scheme(&self) -> TilingScheme {
        TilingScheme::web_mercator()
    }

    async fn fetch_tile_bytes(
        &self,
        _coord: ImageryCoord,
    ) -> Result<Fetched<bytes::Bytes>, RasterError> {
        Ok(Fetched::undated(bytes::Bytes::from_static(&PICTURE)))
    }
}

struct Made;

#[async_trait::async_trait]
impl Sources for Made {
    async fn terrain(&self, _asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let source = HeightfieldSource::new(Flat, DEEPEST);
        let layer = source.layer();
        Ok((layer, Arc::new(Relief(source))))
    }

    async fn imagery(&self, _asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(OnePicture))
    }
}

struct Fixture;

#[async_trait::async_trait]
impl ViewerHost for Fixture {
    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn terrain(&self) -> TerrainChoice {
        TerrainChoice {
            asset: 1,
            cache: "made-up-terrain".into(),
        }
    }

    fn imagery(&self) -> Vec<ImageryChoice> {
        vec![ImageryChoice::new("made-up", "Made up", 2, "made up")]
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Ok(Arc::new(Made))
    }
}

/// One topic's messages, decoded, in the order they were written.
fn topic(messages: &[tuile_tape::Message], name: &str) -> Vec<Value> {
    messages
        .iter()
        .filter(|m| m.topic == name)
        .map(|m| serde_json::from_slice(&m.data).expect("a topic's message is JSON"))
        .collect()
}

/// A tile's life as the log tells it, each moment in the budget's
/// microseconds.
#[derive(Debug, Default)]
struct Life {
    wanted: Option<u64>,
    started: Option<u64>,
    generation: Option<u64>,
    fetched: Option<u64>,
    loaded: Option<u64>,
    uploaded: Option<u64>,
    drawable: Option<u64>,
    drawn: Option<u64>,
}

fn first(slot: &mut Option<u64>, at: u64) {
    if slot.is_none_or(|old| at < old) {
        *slot = Some(at);
    }
}

fn lives(messages: &[tuile_tape::Message]) -> BTreeMap<String, Life> {
    let mut lives: BTreeMap<String, Life> = BTreeMap::new();
    for m in topic(messages, "/budget/need") {
        let now = m["now_us"].as_u64().expect("now_us");
        for t in m["tiles"].as_array().expect("tiles") {
            if t["class"] == "terrain_mesh" {
                let key = format!("mesh/{}", t["tile"].as_str().expect("tile"));
                first(&mut lives.entry(key).or_default().wanted, now);
            }
        }
    }
    for m in topic(messages, "/budget/decisions") {
        let now = m["now_us"].as_u64().expect("now_us");
        for s in m["start"].as_array().expect("start") {
            let key = s["resource"].as_str().expect("resource").to_owned();
            let life = lives.entry(key).or_default();
            if life.started.is_none() {
                life.started = Some(now);
                life.generation = s["generation"].as_u64();
            }
        }
    }
    for m in topic(messages, "/fetch/done") {
        for d in m["done"].as_array().expect("done") {
            let key = d["resource"].as_str().expect("resource").to_owned();
            let life = lives.entry(key).or_default();
            if life.generation == d["generation"].as_u64() {
                first(&mut life.fetched, d["now_us"].as_u64().expect("now_us"));
            }
        }
    }
    for m in topic(messages, "/budget/events") {
        let now = m["now_us"].as_u64().expect("now_us");
        for e in m["events"].as_array().expect("events") {
            let key = e["resource"].as_str().expect("resource").to_owned();
            let life = lives.entry(key).or_default();
            if life.generation != e["generation"].as_u64() {
                continue;
            }
            match e["kind"].as_str() {
                Some("loaded") => first(&mut life.loaded, now),
                Some("drawable") => first(&mut life.drawable, now),
                _ => {}
            }
        }
    }
    for m in topic(messages, "/budget/frame") {
        let Some(now) = m["now_us"].as_u64() else {
            continue;
        };
        for u in m["uploaded"].as_array().expect("uploaded") {
            let key = u["resource"].as_str().expect("resource").to_owned();
            first(&mut lives.entry(key).or_default().uploaded, now);
        }
    }
    for m in topic(messages, "/budget/draw") {
        let now = m["now_us"].as_u64().expect("now_us");
        for i in m["items"].as_array().expect("items") {
            let key = i["mesh"].as_str().expect("mesh").to_owned();
            first(&mut lives.entry(key).or_default().drawn, now);
        }
    }
    lives
}

/// Everything the log says of one resource, in the order it was written: the
/// evidence a broken order is read from.
fn trace(messages: &[tuile_tape::Message], resource: &str) -> String {
    fn mentions(v: &Value, resource: &str) -> Vec<String> {
        match v {
            Value::Array(items) => items.iter().flat_map(|i| mentions(i, resource)).collect(),
            Value::Object(map) => {
                if map.values().any(|x| x == resource) {
                    vec![v.to_string()]
                } else {
                    map.values().flat_map(|x| mentions(x, resource)).collect()
                }
            }
            _ => Vec::new(),
        }
    }
    let mut out = String::new();
    for m in messages
        .iter()
        .filter(|m| m.topic.starts_with("/budget/") || m.topic.starts_with("/fetch/"))
    {
        let Ok(v) = serde_json::from_slice::<Value>(&m.data) else {
            continue;
        };
        for line in mentions(&v, resource) {
            out.push_str(&format!(
                "\n  {} step {} now_us {}: {line}",
                m.topic, v["step"], v["now_us"]
            ));
        }
    }
    out
}

/// The moments of a life in the order a tile goes through them, if it has
/// them all.
fn chain(l: &Life) -> Option<[(&'static str, u64); 7]> {
    Some([
        ("wanted", l.wanted?),
        ("started", l.started?),
        ("loaded", l.loaded?),
        ("uploaded", l.uploaded?),
        ("drawable", l.drawable?),
        ("drawn", l.drawn?),
        ("fetched", l.fetched?),
    ])
}

/// The headless run is built for a main thread: a test thread's default
/// stack is too small for its debug frames, so the run gets the main thread's.
const STACK: usize = 8 * 1024 * 1024;

#[test]
fn one_tiles_whole_life_reads_back_from_the_headless_log() -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(whole_life)
        .expect("a thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn whole_life() -> Result<(), String> {
    let dir = tempfile::tempdir().expect("a directory");
    let log = dir.path().join("session.mcap");
    let mut start = Start::new(Arc::new(Fixture), dir.path().join("store"));
    start.size = (320, 200);
    start.scale = 1.0;
    start.log = Some(log.clone());
    start.pictures = Pictures::Never;
    start.budget_topics = Some(TopicsOptions { queue: QUEUE });
    let mut run = match Headless::start(start) {
        Ok(run) => run,
        Err(Refused::NoGpu(why)) => {
            assert!(
                std::env::var("TUILE_REQUIRE_GPU").is_err(),
                "TUILE_REQUIRE_GPU is set and there is no usable adapter: {why}"
            );
            eprintln!("skipping GPU test: no usable adapter ({why})");
            return Ok(());
        }
        Err(other) => return Err(format!("the run did not start: {other}")),
    };
    let settled = run.settle(SETTLE_BOUND);
    assert!(settled.settled, "the made-up ground never settled");
    // A few quiet steps more, so the last uploads are acknowledged.
    run.steps(30);
    if let Some(h) = run.handover() {
        eprintln!(
            "hand-over, step observer: {} calls, {:?} each on average, worst {:?}",
            h.step.n,
            h.step.total / u32::try_from(h.step.n.max(1)).unwrap_or(u32::MAX),
            h.step.max,
        );
        for (name, s) in &h.topics {
            eprintln!(
                "  {name}: {} offered, {:?} each on average, worst {:?}",
                s.n,
                s.total / u32::try_from(s.n.max(1)).unwrap_or(u32::MAX),
                s.max,
            );
        }
    }
    let path = run.finish().expect("the log closes").expect("a log path");
    assert_eq!(path, log);

    let messages = tuile_tape::messages(&log).expect("the log reads back");
    for name in [
        "/budget/clock",
        "/budget/need",
        "/budget/events",
        "/budget/decisions",
        "/budget/draw",
        "/budget/frame",
        "/fetch/done",
        "/budget/dropped",
        "/budget/handover",
    ] {
        assert!(
            messages.iter().any(|m| m.topic == name),
            "the log has no {name}"
        );
    }
    let dropped = &topic(&messages, "/budget/dropped")[0];
    assert!(
        dropped["dropped"]
            .as_object()
            .expect("dropped")
            .values()
            .all(|n| n == 0),
        "the queue refused messages: {dropped}"
    );

    // The longest a frame lasted, as the log's own frame stamps tell it.
    let mut stamps: Vec<u64> = topic(&messages, "/budget/frame")
        .iter()
        .filter_map(|m| m["now_us"].as_u64())
        .collect();
    stamps.sort_unstable();
    let frame_gap = stamps.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);

    let lives = lives(&messages);
    let mut seen = 0;
    for (resource, life) in &lives {
        let Some(moments) = chain(life) else {
            continue;
        };
        seen += 1;
        // The order a tile goes through, by the stamps that are the budget's
        // own: wanted, started, loaded, then the budget is told it is
        // drawable, and it is drawn.
        let strict = [moments[0], moments[1], moments[2], moments[4], moments[5]];
        for pair in strict.windows(2) {
            assert!(
                pair[0].1 <= pair[1].1,
                "{resource}: {} at {} us comes after {} at {} us; the log says:{}",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1,
                trace(&messages, resource)
            );
        }
        // A frame record is stamped when the frame is over, and the step that
        // takes an upload in can run before that: the upload comes after the
        // load, and no later than a frame past the moment the budget calls
        // the tile drawable.
        let (loaded, uploaded, drawable) = (moments[2].1, moments[3].1, moments[4].1);
        assert!(
            loaded <= uploaded && uploaded <= drawable + frame_gap,
            "{resource}: uploaded at {uploaded} us, outside loaded {loaded} .. drawable {drawable} + a frame of {frame_gap} us; the log says:{}",
            trace(&messages, resource)
        );
        // The load's own record lands between its start and the step that
        // took it in.
        let fetched = moments[6].1;
        assert!(
            moments[1].1 <= fetched && fetched <= moments[2].1,
            "{resource}: fetched at {fetched} us, outside started {} .. loaded {}",
            moments[1].1,
            moments[2].1
        );
    }
    assert!(
        seen > 0,
        "no tile has its whole life in the log ({} resources seen: {:?})",
        lives.len(),
        lives.iter().take(3).collect::<Vec<_>>()
    );
    Ok(())
}
