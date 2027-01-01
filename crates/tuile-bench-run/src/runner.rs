// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's runner (`docs/23-flight-bench.md` §2, lot L9): one run
//! of a scenario over a corridor, left in a store as one `session.mcap`.
//!
//! 1. The scenario (`scenarios/<name>/<digest>/`: its file and its tape) and
//!    the corridor (`corridors/<name>/<digest>/`) are read and checked
//!    against each other and against their directories' names.
//! 2. The corridor is staged in memory and served on the loopback, shaped by
//!    the run's network profile; every request is recorded.
//! 3. The headless viewer flies the tape on the wall clock against that
//!    server, from an empty tile store, every drawn frame captured, the
//!    budget's topics and the flight written into its session log.
//! 4. The session is written into the store at
//!    `runs/<scenario>/<digest>/<engine-version>/<run-id>/session.mcap` with
//!    `/server/requests`, `/video` and the manifest added, the manifest last
//!    (§3.3), then checked ([`crate::check`]): `/anomalies`, the summary and
//!    the manifest completed, the manifest still last. It is written beside
//!    its key first and renamed into place once checked, so a store never
//!    holds half a session, nor an unchecked one, under the run's name;
//!    nothing is overwritten.
//!
//! What the runner cannot judge it leaves to the checker: `topics_dropped`
//! is listed in `validity.unevaluated` until the checker reads
//! `/budget/dropped`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tuile_bench::corridor::{Corridor, StageOptions};
use tuile_bench::network::Profile;
use tuile_bench::scenario::Scenario;
use tuile_bench::server::{self, Collector, Config, RequestSink, ServerRequest};
use tuile_core::raster::{template_tiling, ImageryProvider, TemplateProvider};
use tuile_mp4::film::Period;
use tuile_native_fetchers::NativeHttp;
use tuile_terrain::{HttpTerrainSource, LayerJson, TerrainSource};
use tuile_viewer::control::{CaptureVerdict, Headless, Pace, Pictures, Start, TopicsOptions};
use tuile_viewer::embed::{Identity, ImageryChoice, Sources, TerrainChoice, ViewerHost};

use crate::capture::{EncodeSettings, Encoder};
use crate::session::{self, Additions, Record, Topic};

/// The manifest's metadata record (§3.3).
pub const MANIFEST: &str = "tuile.bench.manifest";
/// The manifest's schema, as the record's `schema` key states it.
pub const MANIFEST_SCHEMA: u32 = 1;
/// The corridor server's requests (§3.4).
pub const REQUESTS_TOPIC: &str = "/server/requests";
const REQUESTS_SCHEMA: &str = "tuile.ServerRequest";
const REQUESTS_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "description": "one request the corridor server answered: see tuile_bench::server::ServerRequest; times in microseconds after the run's wall origin",
  "properties": {
    "route": {"type": "string"}, "layer": {"type": ["string", "null"]},
    "level": {"type": ["integer", "null"]}, "x": {"type": ["integer", "null"]}, "y": {"type": ["integer", "null"]},
    "status": {"type": "integer"}, "outside": {"type": "boolean"}, "incomplete": {"type": "boolean"},
    "unknown_route": {"type": "boolean"}, "arrived_us": {"type": "integer"},
    "first_byte_us": {"type": ["integer", "null"]}, "last_byte_us": {"type": ["integer", "null"]},
    "bytes": {"type": "integer"}, "bytes_sent": {"type": "integer"}, "latency_us": {"type": "integer"},
    "queue_wait_us": {"type": "integer"}, "link_wait_us": {"type": "integer"},
    "identity": {"type": ["string", "null"], "description": "what the source says this tile is: a service's version, or the digest of the bytes answered; null for a tile of an archive and for a miss"}
  },
  "required": ["route", "status", "arrived_us", "bytes", "latency_us"]
}"#;

/// The viewport drawn when the scenario states none.
pub const DEFAULT_VIEWPORT: [u32; 2] = [1280, 720];

/// The engine that runs: its version, its commit, the image it ran in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    /// `v<workspace version>-<first 12 hex digits of the commit>` (§3.2).
    pub version: String,
    /// The commit's full hash: 40 hex digits.
    pub commit: String,
    /// The content digest of the image that ran, when it ran in one.
    pub image: Option<String>,
}

impl Engine {
    /// Refuses a version or a commit that is not as §3.2 writes them, or
    /// that do not name each other.
    pub fn check(&self) -> Result<(), String> {
        let hex = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        if self.commit.len() != 40 || !hex(&self.commit) {
            return Err(format!(
                "the commit is 40 lower-case hex digits, not {:?}",
                self.commit
            ));
        }
        let Some((release, short)) = self
            .version
            .strip_prefix('v')
            .and_then(|rest| rest.rsplit_once('-'))
        else {
            return Err(format!(
                "the engine version is v<version>-<12 hex digits of the commit>, not {:?}",
                self.version
            ));
        };
        if release.is_empty()
            || !release.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            || short.len() != 12
            || !self.commit.starts_with(short)
        {
            return Err(format!(
                "the engine version {:?} does not name the commit {}",
                self.version, self.commit
            ));
        }
        Ok(())
    }
}

/// One run, as it is asked for.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// `…/scenarios/<name>/<digest>`: `scenario.toml` and `tape.mcap`.
    pub scenario_dir: PathBuf,
    /// `…/corridors/<name>/<digest>`.
    pub corridor_dir: PathBuf,
    /// The store's root: the run is written under its `runs/`.
    pub store: PathBuf,
    /// A directory of the runner's own for the run's working files (the
    /// recorded session, the tile store the viewer starts empty from).
    pub work: PathBuf,
    pub engine: Engine,
    /// Which repetition of the scenario this is: 1 and up.
    pub repetition: u32,
    /// The network profile's TOML. `None`: the scenario file's own.
    pub network: Option<String>,
    /// The shaping's seed, in place of the profile's.
    pub seed: Option<u64>,
    pub encoder: Encoder,
    /// The readback buffer's bound, bytes: from the machine the run is on
    /// (§4). No default.
    pub readback_bytes_max: u64,
    /// Refuse a corridor larger than this, before staging it.
    pub max_staged_bytes: Option<u64>,
    /// The memory the task was given, bytes, when the platform says.
    pub memory_bytes: Option<u64>,
    /// The most steps the run may take before it is ended with the tape
    /// unfinished. `None`: until the tape ends.
    pub max_steps: Option<u64>,
}

/// A run, stored.
#[derive(Debug, Clone)]
pub struct Stored {
    /// `runs/<scenario>/<digest>/<engine-version>/<run-id>`.
    pub key: String,
    /// The stored `session.mcap`.
    pub path: PathBuf,
    pub manifest: Value,
}

/// What the flight gave back.
struct Flown {
    verdict: CaptureVerdict,
    report: Option<tuile_film_native::live::LiveReport>,
    finished_tape: bool,
    recorded: PathBuf,
}

/// The scenario's or the corridor's name and digest, from its directory.
pub fn dir_key(dir: &Path) -> Result<(String, String), String> {
    let digest = dir.file_name().and_then(|n| n.to_str());
    let name = dir
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str());
    match (name, digest) {
        (Some(name), Some(digest)) => Ok((name.to_owned(), digest.to_owned())),
        _ => Err(format!("{} is not …/<name>/<digest>", dir.display())),
    }
}

/// `<start, UTC>-r<repetition>-<6 hex digits>` (§3.2): it sorts by start.
pub fn run_id(started: chrono::DateTime<chrono::Utc>, repetition: u32, salt: u32) -> String {
    format!(
        "{}-r{repetition}-{:06x}",
        started.format("%Y%m%dT%H%M%SZ"),
        salt & 0x00ff_ffff
    )
}

/// The reasons a run is invalid that the runner itself sees (§4), beside
/// the capture's own: a request for a tile the corridor declares and does
/// not hold, a request for a route that is not the corridor's, a tape the
/// run did not finish.
pub fn runner_reasons(misses: &server::Misses, finished_tape: bool) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if misses.incomplete.count > 0 {
        reasons.push("corridor_incomplete");
    }
    if misses.unknown_route.count > 0 {
        reasons.push("source_outside_corridor");
    }
    if !finished_tape {
        reasons.push("tape_unfinished");
    }
    reasons
}

/// One run of `options`, stored. See the module.
pub fn run(options: &RunOptions) -> Result<Stored, String> {
    options.engine.check()?;
    if options.repetition == 0 {
        return Err("repetitions count from 1".to_owned());
    }
    let scenario_file = options.scenario_dir.join("scenario.toml");
    let text = std::fs::read_to_string(&scenario_file)
        .map_err(|e| format!("{}: {e}", scenario_file.display()))?;
    let scenario = Scenario::parse(&text)?;
    let (scenario_name, scenario_digest) = dir_key(&options.scenario_dir)?;
    if scenario.name != scenario_name {
        return Err(format!(
            "the scenario is named {:?} and kept under {scenario_name:?}",
            scenario.name
        ));
    }
    let digest = tuile_bench::digest::digest(&text)?;
    if digest != scenario_digest {
        return Err(format!(
            "the scenario's digest is {digest}, and it is kept under {scenario_digest}"
        ));
    }
    let tape_path = options.scenario_dir.join("tape.mcap");
    let mut profile = Profile::parse(options.network.as_deref().unwrap_or(&text))?;
    if let Some(seed) = options.seed {
        profile.seed = seed;
    }
    let viewport = scenario.viewport.unwrap_or(DEFAULT_VIEWPORT);
    let period = Period::new(1, scenario.refresh_hz).ok_or("scenario.refresh_hz is above zero")?;
    let lit_at = match &scenario.scene_instant_utc {
        Some(instant) => Some(
            chrono::DateTime::parse_from_rfc3339(instant)
                .map_err(|e| format!("scenario.scene_instant_utc {instant:?}: {e}"))?
                .timestamp_millis() as f64
                / 1000.0,
        ),
        None => None,
    };

    let started = chrono::Utc::now();
    let id = run_id(started, options.repetition, rand::random::<u32>());
    let key = format!(
        "runs/{scenario_name}/{scenario_digest}/{}/{id}",
        options.engine.version
    );
    let destination = options.store.join(&key).join(session::FILE);
    if destination.exists() {
        return Err(format!(
            "{} exists: nothing is overwritten",
            destination.display()
        ));
    }
    let work = options.work.join(&id);
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let corridor = runtime.block_on(Corridor::open(
        &options.corridor_dir,
        StageOptions {
            max_staged_bytes: options.max_staged_bytes,
        },
    ))?;
    corridor.check_scenario(&scenario)?;
    let corridor_facts = json!({
        "name": corridor.spec.name,
        "digest": corridor.digest,
    });
    let sources: Vec<Value> = corridor
        .spec
        .layers
        .iter()
        .map(|layer| {
            json!({
                "role": layer.role.route(),
                "source": layer.source,
                "licence": layer.licence,
                "attribution": layer.attribution,
                // What the layer is read from: an archive the corridor holds,
                // by its digest, or a service, by the address it answers on.
                // A service's tiles are kept nowhere, so what a run read is
                // proved tile by tile instead, below (§3.1).
                "archive": layer.tiles.archive(),
                "sha256": layer.tiles.sha256(),
                "read_through": layer.tiles.archive().is_none(),
            })
        })
        .collect();
    let imagery_max_level = corridor.spec.imagery_max_level();
    let staged_bytes = corridor.staged_bytes();

    let collector = Arc::new(Collector::new());
    let origin = Instant::now();
    let mut config = Config::new();
    config.origin = origin.into();
    let handle = runtime.block_on(server::spawn(
        Arc::new(corridor),
        profile.clone(),
        Arc::clone(&collector) as Arc<dyn RequestSink>,
        config,
    ))?;
    let base = format!("http://{}", handle.addr());
    let host = CorridorHost {
        terrain: format!("{base}/terrain/layer.json"),
        imagery: format!("{base}/imagery/{{z}}/{{x}}/{{y}}.jpg"),
        imagery_max_level,
        key: format!("{}-{}", scenario_name, scenario_digest),
    };

    let mut encode = EncodeSettings::new(
        work.join("frames.mp4"),
        (viewport[0], viewport[1]),
        period,
        options.readback_bytes_max,
    );
    encode.encoder = options.encoder.clone();
    let recorded = work.join("recorded.mcap");
    let store_dir = work.join("tiles");
    let refresh_hz = f64::from(scenario.refresh_hz);
    let max_steps = options.max_steps.unwrap_or(u64::MAX);
    let flown = {
        let encode = encode.clone();
        let recorded = recorded.clone();
        let tape_path = tape_path.clone();
        // The application is drawn from a thread with a main thread's stack.
        std::thread::Builder::new()
            .name("tuile-bench-run".to_owned())
            .stack_size(64 << 20)
            .spawn(move || -> Result<Flown, String> {
                let (made, reports) = encode.capture();
                let mut start = Start::new(Arc::new(host), store_dir);
                start.size = (viewport[0], viewport[1]);
                start.scale = 1.0;
                start.refresh_hz = refresh_hz;
                if let Some(lit_at) = lit_at {
                    start.lit_at = lit_at;
                }
                start.log = Some(recorded.clone());
                start.pictures = Pictures::Never;
                start.budget_topics = Some(TopicsOptions { queue: 1 << 14 });
                start.capture = Some(made);
                let mut run = Headless::start(start).map_err(|e| e.to_string())?;
                let tape = tuile_tape::Tape::replaying(&tape_path)
                    .map_err(|e| format!("{}: {e}", tape_path.display()))?;
                run.fly(tape, Pace::Wall(None))?;
                let mut steps = 0u64;
                while run.flying() && steps < max_steps {
                    run.step();
                    steps += 1;
                }
                let finished_tape = !run.flying();
                let verdict = run
                    .capture_verdict()
                    .ok_or("the run captured nothing: no verdict")?;
                let report = reports.run();
                let written = run.finish()?.unwrap_or(recorded);
                Ok(Flown {
                    verdict,
                    report,
                    finished_tape,
                    recorded: written,
                })
            })
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|_| "the run's thread panicked".to_owned())??
    };
    let ended = chrono::Utc::now();
    let misses = handle.misses();
    handle.stop();
    let requests = collector.records();

    let adapter = runtime
        .block_on(tuile_wgpu::GpuContext::headless())
        .ok()
        .and_then(|gpu| {
            gpu.adapter_info().map(|info| {
                (
                    info.name.clone(),
                    format!("{} {}", info.driver, info.driver_info),
                    format!("{:?}", info.backend),
                )
            })
        });

    let mut reasons: Vec<&'static str> = flown.verdict.reasons.clone();
    for reason in runner_reasons(&misses, flown.finished_tape) {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    let mut unevaluated: Vec<&'static str> = flown.verdict.unevaluated.clone();
    // Read by the checker from `/budget/dropped` (L8).
    if !unevaluated.contains(&"topics_dropped") {
        unevaluated.push("topics_dropped");
    }
    let recorded_bytes =
        std::fs::read(&flown.recorded).map_err(|e| format!("{}: {e}", flown.recorded.display()))?;
    // The pictures: the finished film's samples, one `/video` message each.
    // No film (an encoder that failed to open, nothing drawn) is no `/video`,
    // and the capture's verdict already says the frames were not captured.
    let film = flown
        .report
        .as_ref()
        .filter(|r| r.samples > 0 && r.errors.is_empty())
        .and_then(|r| r.path.clone());
    let video = film.as_deref().map(crate::video::topic).transpose()?;
    let manifest = manifest(&ManifestFacts {
        scenario_key: json!({"name": scenario_name, "digest": scenario_digest}),
        corridor: corridor_facts,
        engine: &options.engine,
        id: &id,
        repetition: options.repetition,
        started,
        ended,
        adapter,
        memory_bytes: options.memory_bytes,
        viewport,
        refresh_hz,
        scenario: &scenario,
        report: flown.report.as_ref(),
        verdict: &flown.verdict,
        profile: &profile,
        sources,
        requests: &requests,
        staged_bytes,
        reasons,
        unevaluated,
        recorded_sha256: sha256_hex(&recorded_bytes),
        video: video
            .as_ref()
            .map(|(topic, stream)| (stream, topic.messages.len())),
    });
    let mut topics = vec![requests_topic(&requests)?];
    topics.extend(video.map(|(topic, _)| topic));
    let additions = Additions {
        topics,
        records: vec![manifest_record(&manifest)?],
        replaced: Vec::new(),
    };
    let dir = options.store.join(&key);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let partial = dir.join(format!(".{}.partial", session::FILE));
    {
        let file =
            std::fs::File::create(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
        session::copy_with(&recorded_bytes, std::io::BufWriter::new(file), &additions)?;
    }
    drop(recorded_bytes);
    // Checked before it is stored (§3.4): `/anomalies`, the summary, and the
    // manifest completed by the checker, last.
    let checked = crate::check::check_file(&partial)?;
    std::fs::rename(&partial, &destination)
        .map_err(|e| format!("{}: {e}", destination.display()))?;
    Ok(Stored {
        key,
        path: destination,
        manifest: checked.manifest,
    })
}

/// What a run read, from its own request log: how many tiles the sources
/// answered, and one digest over every tile's identity — the version the
/// service stated, or the digest of its bytes (§3.1).
///
/// Two runs whose `digest` agrees read the same bytes, whatever the service
/// did between them. Where it differs, a comparison of their figures is a
/// comparison of two worlds and says so (§6); `tiles` and `without_identity`
/// say how much of the run that covers, and a run served wholly from archives
/// has no identity to record (they are checked when they are staged).
pub fn what_was_read(requests: &[ServerRequest]) -> Value {
    let mut read: Vec<String> = requests
        .iter()
        .filter(|r| r.status == 200)
        .filter_map(|r| {
            let identity = r.identity.as_deref()?;
            Some(format!(
                "{} {} {} {} {identity}",
                r.route,
                r.level.unwrap_or_default(),
                r.x.unwrap_or_default(),
                r.y.unwrap_or_default()
            ))
        })
        .collect();
    read.sort();
    read.dedup();
    let without_identity = requests
        .iter()
        .filter(|r| r.status == 200 && r.identity.is_none() && r.route != "layer.json")
        .count();
    let mut hash = Sha256::new();
    for line in &read {
        hash.update(line.as_bytes());
        hash.update([b'\n']);
    }
    let digest: String = hash
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        .chars()
        .take(16)
        .collect();
    json!({
        "tiles": read.len(),
        "digest": digest,
        "without_identity": without_identity,
    })
}

/// `/server/requests`: one message a request, stamped with when it arrived
/// on the run's wall clock.
pub fn requests_topic(requests: &[ServerRequest]) -> Result<Topic, String> {
    let messages = requests
        .iter()
        .map(|r| {
            serde_json::to_vec(r)
                .map(|data| (r.arrived_us.saturating_mul(1000), data))
                .map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Topic {
        topic: REQUESTS_TOPIC.to_owned(),
        schema: REQUESTS_SCHEMA.to_owned(),
        json_schema: REQUESTS_JSON_SCHEMA.to_owned(),
        messages,
    })
}

/// The manifest as its metadata record: `schema` and `json` (§3.3).
pub fn manifest_record(manifest: &Value) -> Result<Record, String> {
    Ok(Record {
        name: MANIFEST.to_owned(),
        map: std::collections::BTreeMap::from([
            ("schema".to_owned(), MANIFEST_SCHEMA.to_string()),
            (
                "json".to_owned(),
                serde_json::to_string(manifest).map_err(|e| e.to_string())?,
            ),
        ]),
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Everything the manifest is made of.
pub struct ManifestFacts<'a> {
    pub scenario_key: Value,
    pub corridor: Value,
    pub engine: &'a Engine,
    pub id: &'a str,
    pub repetition: u32,
    pub started: chrono::DateTime<chrono::Utc>,
    pub ended: chrono::DateTime<chrono::Utc>,
    /// The adapter's name, driver and backend.
    pub adapter: Option<(String, String, String)>,
    pub memory_bytes: Option<u64>,
    pub viewport: [u32; 2],
    pub refresh_hz: f64,
    pub scenario: &'a Scenario,
    pub report: Option<&'a tuile_film_native::live::LiveReport>,
    pub verdict: &'a CaptureVerdict,
    pub profile: &'a Profile,
    pub sources: Vec<Value>,
    pub requests: &'a [ServerRequest],
    pub staged_bytes: u64,
    pub reasons: Vec<&'static str>,
    pub unevaluated: Vec<&'static str>,
    pub recorded_sha256: String,
    /// `/video`'s stream and its message count, when there is a film.
    pub video: Option<(&'a crate::video::Stream, usize)>,
}

/// The manifest's fields the runner knows (§3.3). What only the checker
/// knows (`checker.*`, `counts.aux_frames`) is left out; the checker writes
/// the manifest again with them.
pub fn manifest(f: &ManifestFacts<'_>) -> Value {
    let rfc3339 =
        |t: chrono::DateTime<chrono::Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (gpu, driver, backend) = f
        .adapter
        .clone()
        .map_or((Value::Null, Value::Null, Value::Null), |(g, d, b)| {
            (Value::from(g), Value::from(d), Value::from(b))
        });
    let v = f.verdict;
    json!({
        "schema": MANIFEST_SCHEMA,
        "scenario": f.scenario_key,
        "corridor": f.corridor,
        "engine": {
            "version": f.engine.version,
            "commit": f.engine.commit,
            "image": f.engine.image,
        },
        "run": {
            "id": f.id,
            "repetition": f.repetition,
            "started_utc": rfc3339(f.started),
            "ended_utc": rfc3339(f.ended),
        },
        "host": {
            "gpu": gpu,
            "driver": driver,
            "backend": backend,
            "cpus": std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            "memory_bytes": f.memory_bytes,
        },
        "render": {
            "viewport": f.viewport,
            "refresh_hz": f.refresh_hz,
            "pace": "wall",
            "wall_period_s": 1.0 / f.refresh_hz,
            "scene_instant_utc": f.scenario.scene_instant_utc,
        },
        "capture": {
            "codec": f.report.map(|r| r.codec),
            "codec_string": f.video.map(|(stream, _)| stream.codec_string()),
            "backend": f.report.map(|r| r.backend),
            "placeholders": f.report.map(|r| r.placeholders.clone()),
            "qp": f.report.map(|r| r.quantiser),
            "gop": f.report.map(|r| r.gop),
            "b_frames": 0,
            "readback_slots": v.readback_slots,
        },
        "network": {
            "profile": f.profile.name,
            "digest": f.profile.digest(),
            "seed": f.profile.seed,
        },
        "sources": f.sources,
        // What this run actually read, tile by tile: the floor of
        // comparability now that the bench keeps no copy (§3.1, §6).
        "read": what_was_read(f.requests),
        "counts": {
            "frames_drawn": v.frames_drawn,
            "frames_captured": v.frames_captured,
            "video_messages": f.video.map_or(0, |(_, n)| n),
            "frames_refused": v.frames_refused,
            "frames_lost": v.frames_lost,
            "readback_slots_start": v.readback_slots_start,
            "readback_slots": v.readback_slots,
            "readback_high_water": v.readback_high_water,
            "readback_bytes": v.readback_bytes,
            "readback_bytes_max": v.readback_bytes_max,
            "requests": f.requests.len(),
            "requests_outside_coverage": f.requests.iter().filter(|r| r.outside).count(),
            "capture_render_us_max": v.capture_us_max,
            "staged_bytes": f.staged_bytes,
        },
        "validity": {
            "valid": f.reasons.is_empty() && f.unevaluated.is_empty(),
            "reasons": f.reasons,
            "unevaluated": f.unevaluated,
        },
        "session": {
            "sha256": f.recorded_sha256,
        },
    })
}

/// The viewer's host for a run: the corridor's terrain and imagery, on the
/// loopback server, fetched with no credential.
struct CorridorHost {
    terrain: String,
    imagery: String,
    imagery_max_level: u32,
    /// The scenario's key: the tile store's namespaces are its own.
    key: String,
}

const TERRAIN_ASSET: i64 = 1;
const IMAGERY_ASSET: i64 = 2;

#[async_trait::async_trait]
impl ViewerHost for CorridorHost {
    fn identity(&self) -> Identity {
        Identity::default()
    }

    fn terrain(&self) -> TerrainChoice {
        TerrainChoice {
            asset: TERRAIN_ASSET,
            cache: format!("bench-terrain-{}", self.key),
        }
    }

    fn imagery(&self) -> Vec<ImageryChoice> {
        vec![ImageryChoice::new(
            &format!("bench-{}", self.key),
            "Corridor",
            IMAGERY_ASSET,
            "the corridor's sources",
        )]
    }

    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        let http = Arc::new(NativeHttp::shared().await.map_err(|e| e.to_string())?);
        Ok(Arc::new(CorridorSources {
            http,
            terrain: url::Url::parse(&self.terrain).map_err(|e| e.to_string())?,
            imagery: self.imagery.clone(),
            imagery_max_level: self.imagery_max_level,
        }))
    }
}

struct CorridorSources {
    http: Arc<NativeHttp>,
    terrain: url::Url,
    imagery: String,
    imagery_max_level: u32,
}

#[async_trait::async_trait]
impl Sources for CorridorSources {
    async fn terrain(&self, _: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        let source = HttpTerrainSource::open(Arc::clone(&self.http), self.terrain.clone())
            .await
            .map_err(|e| format!("the terrain at {}: {e}", self.terrain))?;
        Ok((source.layer().clone(), Arc::new(source)))
    }

    async fn imagery(&self, _: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        Ok(Arc::new(TemplateProvider::new(
            self.imagery.clone(),
            Arc::clone(&self.http),
            template_tiling(false, Some(self.imagery_max_level)),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> Engine {
        Engine {
            version: "v0.19.0-3615d44c0a1b".to_owned(),
            commit: "3615d44c0a1b0000000000000000000000000000".to_owned(),
            image: None,
        }
    }

    #[test]
    fn an_engine_version_names_its_commit() {
        assert_eq!(engine().check(), Ok(()));
        for (version, commit) in [
            (
                "0.19.0-3615d44c0a1b",
                "3615d44c0a1b0000000000000000000000000000",
            ),
            (
                "v0.19.0-3615d44c0a1c",
                "3615d44c0a1b0000000000000000000000000000",
            ),
            (
                "v0.19.0-3615d44c0a",
                "3615d44c0a1b0000000000000000000000000000",
            ),
            ("v-3615d44c0a1b", "3615d44c0a1b0000000000000000000000000000"),
            ("v0.19.0-3615d44c0a1b", "3615d44c0a1b"),
            (
                "v0.19.0-3615D44C0A1B",
                "3615D44C0A1B0000000000000000000000000000",
            ),
        ] {
            let e = Engine {
                version: version.to_owned(),
                commit: commit.to_owned(),
                image: None,
            };
            assert!(e.check().is_err(), "{version} {commit}");
        }
    }

    #[test]
    fn a_run_id_sorts_by_its_start() {
        use chrono::TimeZone;
        let at = chrono::Utc
            .with_ymd_and_hms(2026, 12, 20, 9, 5, 7)
            .single()
            .expect("time");
        assert_eq!(run_id(at, 2, 0x12ab_cdef), "20261220T090507Z-r2-abcdef");
        let later = chrono::Utc
            .with_ymd_and_hms(2026, 12, 20, 10, 0, 0)
            .single()
            .expect("time");
        assert!(run_id(at, 3, 0xffffff) < run_id(later, 1, 0));
    }

    #[test]
    fn a_directory_names_its_key() {
        assert_eq!(
            dir_key(Path::new("/s/scenarios/pyrenees/0123456789abcdef")),
            Ok(("pyrenees".to_owned(), "0123456789abcdef".to_owned()))
        );
    }

    #[test]
    fn the_runner_sees_an_incomplete_corridor_a_foreign_route_and_an_unfinished_tape() {
        let mut misses = server::Misses::default();
        assert!(runner_reasons(&misses, true).is_empty());
        misses.incomplete.count = 1;
        misses.unknown_route.count = 2;
        assert_eq!(
            runner_reasons(&misses, false),
            vec![
                "corridor_incomplete",
                "source_outside_corridor",
                "tape_unfinished"
            ]
        );
    }

    #[test]
    fn the_manifest_is_a_record_of_its_schema_and_its_json() {
        let manifest = json!({"schema": 1, "run": {"id": "r"}});
        let record = manifest_record(&manifest).expect("record");
        assert_eq!(record.name, MANIFEST);
        assert_eq!(record.map["schema"], "1");
        let back: Value = serde_json::from_str(&record.map["json"]).expect("json");
        assert_eq!(back, manifest);
    }

    #[test]
    fn each_request_is_a_message_at_its_arrival() {
        let request = ServerRequest {
            route: "terrain".to_owned(),
            layer: Some("dem".to_owned()),
            level: Some(3),
            x: Some(1),
            y: Some(2),
            status: 200,
            outside: false,
            incomplete: false,
            unknown_route: false,
            arrived_us: 1500,
            first_byte_us: Some(1700),
            last_byte_us: Some(1800),
            bytes: 10,
            bytes_sent: 10,
            latency_us: 200,
            queue_wait_us: 0,
            link_wait_us: 0,
            identity: Some("a-version-the-service-stated".to_owned()),
        };
        let topic = requests_topic(&[request]).expect("topic");
        assert_eq!(topic.topic, REQUESTS_TOPIC);
        assert_eq!(topic.messages.len(), 1);
        assert_eq!(topic.messages[0].0, 1_500_000);
        let back: Value = serde_json::from_slice(&topic.messages[0].1).expect("json");
        assert_eq!(back["route"], "terrain");
        assert_eq!(back["arrived_us"], 1500);
        assert_eq!(back["identity"], "a-version-the-service-stated");
    }

    /// A tile answered from a service is named in what the run read; one from
    /// an archive is counted apart, and nothing else is in the digest.
    #[test]
    fn a_run_proves_which_bytes_it_read() {
        let tile = |x: u64, identity: Option<&str>, status: u16| ServerRequest {
            route: "terrain".to_owned(),
            layer: Some("world".to_owned()),
            level: Some(3),
            x: Some(x),
            y: Some(2),
            status,
            outside: false,
            incomplete: false,
            unknown_route: false,
            arrived_us: 0,
            first_byte_us: None,
            last_byte_us: None,
            bytes: 0,
            bytes_sent: 0,
            latency_us: 0,
            queue_wait_us: 0,
            link_wait_us: 0,
            identity: identity.map(str::to_owned),
        };
        let read = what_was_read(&[
            tile(1, Some("v1"), 200),
            // Asked twice, answered the same: one tile was read.
            tile(1, Some("v1"), 200),
            tile(2, Some("v2"), 200),
            // From an archive: counted, not in the digest.
            tile(3, None, 200),
            // A miss is not something the run read.
            tile(4, Some("v9"), 404),
        ]);
        assert_eq!(read["tiles"], 2);
        assert_eq!(read["without_identity"], 1);
        let digest = read["digest"].as_str().expect("a digest").to_owned();
        assert_eq!(digest.len(), 16);
        // The same tiles, in another order, are the same world.
        let again = what_was_read(&[tile(2, Some("v2"), 200), tile(1, Some("v1"), 200)]);
        assert_eq!(again["digest"], digest);
        // A tile the service re-cut between two runs is another world.
        let moved = what_was_read(&[tile(1, Some("v1"), 200), tile(2, Some("v3"), 200)]);
        assert_ne!(moved["digest"], digest);
    }
}
