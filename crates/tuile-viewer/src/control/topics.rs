// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The budget's decisions and the loads' lifecycle, written into the session
//! log, topic by topic: what a download-delay figure is made of.
//!
//! A run that asks ([`Start::budget_topics`](super::Start::budget_topics))
//! has these topics beside `/camera` and `/state`; a run that does not has no
//! observer, no queue and no thread of this module's.
//!
//! | Topic | Written | Holds |
//! |---|---|---|
//! | `/budget/clock` | once, as the session starts | the budget clock's reading and the run's, at one instant |
//! | `/budget/need` | every step | the tiles the view wants |
//! | `/budget/events` | every step | what the loads and the uploads told the budget |
//! | `/budget/decisions` | every step | what the budget decided |
//! | `/budget/draw` | every step whose draw set changed | what is drawn, and how |
//! | `/budget/frame` | every render frame | what the frame uploaded |
//! | `/fetch/done` | every load that landed | when, and how many bytes |
//! | `/fetch/cancels` | every load the budget cancelled | when |
//! | `/budget/dropped` | once, as the log closes | the messages the queue refused, per topic |
//!
//! # Times
//!
//! Every message carries its own time in its payload, `now_us`: microseconds
//! on **the budget's clock**, the one the session hands every step
//! (`StepRecord::now`). A step's is its own; a load's is the load task's
//! reading of the same clock (`tuile_core::runtime::LoadWatch`); a frame's
//! is the run's wall time at the frame, put on the budget's clock by the
//! correspondence `/budget/clock` records. The log's own record time is the
//! tape's frame stamp and measures nothing.
//!
//! The server's clock is the session's default one, started when the server
//! is: it is not touched. `/budget/clock` gives, at one instant, the budget
//! clock's reading (`budget_us`) and the run's wall time since the log was
//! asked for (`wall_us`), so that `budget_us_at_origin` is the reading at the
//! run's origin, and a frame's `now_us` is `wall_us + budget_us_at_origin`.
//!
//! # What is left out
//!
//! A field the code cannot source is not written, never written as null or
//! zero: see the pull request that added this module for the list.
//!
//! # Off the render thread
//!
//! The step observer runs on the session's thread and builds JSON values
//! there; the frame observer runs on the render thread and builds a small
//! owned record; the load watcher runs on the load tasks. Each hands its
//! message to a **writer thread** over a queue whose capacity is a
//! parameter ([`TopicsOptions::queue`]) and goes on: encoding and file writes
//! happen on the writer. A full queue never blocks a sender: the message is
//! dropped and counted per topic, and `/budget/dropped` says how many when
//! the log closes, so that a log with holes can be refused.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tuile_core::budget::observe::labels;
use tuile_core::budget::score::{Reason, Side};
use tuile_core::budget::{
    BudgetEvent, BudgetObserver, CancelReason, EvictReason, FrameRecord, Membership, Micros,
    ResourceId, Role, StepRecord,
};
use tuile_core::runtime::{LoadCancel, LoadDone, LoadWatch};

use crate::native::launch::Instruments;

/// What a run that asks for the budget's topics states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopicsOptions {
    /// How many messages the writer may be behind by before the next is
    /// dropped (and counted). Messages, not bytes: a step makes four.
    pub queue: usize,
}

/// What handing the topics over cost the threads that produce them, as the
/// run measured it: the render thread's part is `step` (the log's write of a
/// step, pictures included) and `frame` (the frame observer's call).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Handover {
    /// Steps written, their total and their worst, on the render thread.
    pub steps: u64,
    pub step_total: Duration,
    pub step_max: Duration,
    /// Frame records handed over, their total and their worst.
    pub frames: u64,
    pub frame_total: Duration,
    pub frame_max: Duration,
}

/// The topics that may be dropped, by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Topic {
    Need,
    Events,
    Decisions,
    Draw,
    Frame,
    Done,
    Cancels,
}

impl Topic {
    const ALL: [Topic; 7] = [
        Topic::Need,
        Topic::Events,
        Topic::Decisions,
        Topic::Draw,
        Topic::Frame,
        Topic::Done,
        Topic::Cancels,
    ];

    fn index(self) -> usize {
        self as usize
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Topic::Need => "/budget/need",
            Topic::Events => "/budget/events",
            Topic::Decisions => "/budget/decisions",
            Topic::Draw => "/budget/draw",
            Topic::Frame => "/budget/frame",
            Topic::Done => "/fetch/done",
            Topic::Cancels => "/fetch/cancels",
        }
    }

    fn schema(self) -> &'static str {
        match self {
            Topic::Need => "tuile.BudgetNeed",
            Topic::Events => "tuile.BudgetEvents",
            Topic::Decisions => "tuile.BudgetDecisions",
            Topic::Draw => "tuile.BudgetDraw",
            Topic::Frame => "tuile.BudgetFrame",
            Topic::Done => "tuile.FetchDone",
            Topic::Cancels => "tuile.FetchCancels",
        }
    }

    fn json_schema(self) -> &'static str {
        match self {
            Topic::Need => {
                r#"{"type":"object","description":"the tiles the view wants, one step","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"step":{"type":"integer"},"now_us":{"type":"integer"},"tiles":{"type":"array"}},"required":["version","frame","step","now_us","tiles"]}"#
            }
            Topic::Events => {
                r#"{"type":"object","description":"what the loads and uploads told the budget, one step","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"step":{"type":"integer"},"now_us":{"type":"integer"},"events":{"type":"array"}},"required":["version","frame","step","now_us","events"]}"#
            }
            Topic::Decisions => {
                r#"{"type":"object","description":"what the budget decided, one step","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"step":{"type":"integer"},"now_us":{"type":"integer"},"start":{"type":"array"},"cancel":{"type":"array"},"deliver":{"type":"array"},"compress":{"type":"array"},"evict":{"type":"array"},"release":{"type":"array"},"cancels_by_reason":{"type":"object"},"evictions_by_reason":{"type":"object"}},"required":["version","frame","step","now_us"]}"#
            }
            Topic::Draw => {
                r#"{"type":"object","description":"the draw set, when it changed","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"step":{"type":"integer"},"now_us":{"type":"integer"},"items":{"type":"array"},"fade_us":{"type":"integer"}},"required":["version","frame","step","now_us","items","fade_us"]}"#
            }
            Topic::Frame => {
                r#"{"type":"object","description":"one render frame's uploads","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"generation":{"type":"integer"},"uploaded":{"type":"array"},"deferred":{"type":"integer"},"deferred_encode":{"type":"integer"},"upload_wall_us":{"type":"integer"},"eyes":{"type":"array"}},"required":["version","frame","generation","uploaded"]}"#
            }
            Topic::Done => {
                r#"{"type":"object","description":"a load that landed","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"done":{"type":"array"}},"required":["version","frame","done"]}"#
            }
            Topic::Cancels => {
                r#"{"type":"object","description":"a load the budget cancelled","properties":{"version":{"type":"integer"},"frame":{"type":"integer"},"cancels":{"type":"array"}},"required":["version","frame","cancels"]}"#
            }
        }
    }
}

const CLOCK_TOPIC: &str = "/budget/clock";
const CLOCK_SCHEMA: &str = "tuile.BudgetClock";
const CLOCK_JSON_SCHEMA: &str = r#"{"type":"object","description":"the budget clock and the run's, read at one instant","properties":{"version":{"type":"integer"},"unit":{"type":"string"},"budget_us":{"type":"integer"},"wall_us":{"type":"integer"},"budget_us_at_origin":{"type":"integer"}},"required":["version","unit","budget_us","wall_us","budget_us_at_origin"]}"#;
const DROPPED_TOPIC: &str = "/budget/dropped";
const DROPPED_SCHEMA: &str = "tuile.BudgetDropped";
const DROPPED_JSON_SCHEMA: &str = r#"{"type":"object","description":"the messages the writer's queue refused, per topic","properties":{"version":{"type":"integer"},"queue":{"type":"integer"},"dropped":{"type":"object"}},"required":["version","queue","dropped"]}"#;

/// What the senders and the writer share.
pub(super) struct Shared {
    /// The run's origin: the wall instant the log was asked for.
    origin: Instant,
    capacity: usize,
    /// Messages of a droppable topic in the queue, sent and not yet written.
    queued: AtomicUsize,
    dropped: [AtomicU64; 7],
    /// The tape frame a message sent now sits beside.
    frame: AtomicU64,
    /// The budget clock's reading at the run's origin, once known.
    at_origin: AtomicI64,
    known: AtomicBool,
    steps: Counter,
    frames: Counter,
}

/// A count, a total and a worst, in nanoseconds.
#[derive(Default)]
struct Counter {
    n: AtomicU64,
    total: AtomicU64,
    max: AtomicU64,
}

impl Counter {
    fn note(&self, took: Duration) {
        let ns = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        self.n.fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(ns, Ordering::Relaxed);
        self.max.fetch_max(ns, Ordering::Relaxed);
    }

    fn read(&self) -> (u64, Duration, Duration) {
        (
            self.n.load(Ordering::Relaxed),
            Duration::from_nanos(self.total.load(Ordering::Relaxed)),
            Duration::from_nanos(self.max.load(Ordering::Relaxed)),
        )
    }
}

impl Shared {
    fn new(capacity: usize) -> Self {
        Self {
            origin: Instant::now(),
            capacity,
            queued: AtomicUsize::new(0),
            dropped: Default::default(),
            frame: AtomicU64::new(0),
            at_origin: AtomicI64::new(0),
            known: AtomicBool::new(false),
            steps: Counter::default(),
            frames: Counter::default(),
        }
    }

    fn wall_us(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// The budget clock's reading now, from the run's wall time, once the
    /// session has said what its clock read.
    fn budget_us(&self) -> Option<u64> {
        if !self.known.load(Ordering::Acquire) {
            return None;
        }
        let at = self.at_origin.load(Ordering::Relaxed);
        u64::try_from(i128::from(self.wall_us()) + i128::from(at)).ok()
    }

    pub(super) fn note_step(&self, took: Duration) {
        self.steps.note(took);
    }

    pub(super) fn handover(&self) -> Handover {
        let (steps, step_total, step_max) = self.steps.read();
        let (frames, frame_total, frame_max) = self.frames.read();
        Handover {
            steps,
            step_total,
            step_max,
            frames,
            frame_total,
            frame_max,
        }
    }

    fn dropped_counts(&self) -> Value {
        Topic::ALL
            .iter()
            .map(|t| {
                (
                    t.name().to_owned(),
                    Value::from(self.dropped[t.index()].load(Ordering::Relaxed)),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

/// A render frame, owned, to be encoded by the writer.
struct FrameMsg {
    frame: u64,
    render_frame: u64,
    generation: u64,
    now_us: Option<u64>,
    uploaded: Vec<(ResourceId, u64)>,
    deferred: u32,
    deferred_encode: u32,
    upload_wall_us: u64,
    eyes: Vec<(u32, u32)>,
}

/// What a sender hands the writer.
enum Cmd {
    /// The log's own, as `SessionLog` has always written them.
    Camera(tuile_tape::Frame),
    Json {
        topic: String,
        schema: &'static str,
        json_schema: &'static str,
        json: String,
    },
    Image {
        topic: Option<String>,
        rgba: Vec<u8>,
        size: (u32, u32),
    },
    /// The budget clock's reading and the run's, at one instant.
    Clock {
        budget_us: u64,
        wall_us: u64,
    },
    /// The topics, each counted against the queue.
    Value(Topic, Value),
    Frame(FrameMsg),
    Done {
        done: LoadDone,
        frame: u64,
    },
    Cancel {
        cancel: LoadCancel,
        frame: u64,
    },
    Finish,
}

/// The way to the writer thread.
#[derive(Clone)]
pub(super) struct Line {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
}

impl Line {
    /// Hands a topic's message over, or drops it and counts it when the
    /// writer is `capacity` messages behind. Never waits.
    fn offer(&self, topic: Topic, cmd: Cmd) {
        let s = &self.shared;
        if s.queued.fetch_add(1, Ordering::AcqRel) >= s.capacity {
            s.queued.fetch_sub(1, Ordering::AcqRel);
            s.dropped[topic.index()].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.tx.send(cmd).is_err() {
            s.queued.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Hands over what the log has always written: never dropped.
    fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
}

/// The log's writer, as the render thread holds it.
pub(super) struct Threaded {
    line: Line,
    join: Option<JoinHandle<Result<(), String>>>,
    pushed: u64,
}

impl Threaded {
    /// Starts the writer over `tape`. `slow` is a pause before each topic
    /// message is written: nothing in a run, a slow disk in a test.
    pub(super) fn start(
        tape: tuile_tape::Tape,
        capacity: usize,
        slow: Duration,
    ) -> Result<Self, String> {
        if capacity == 0 {
            return Err("a writer queue of no message holds nothing".to_owned());
        }
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::new(capacity));
        let writer_shared = Arc::clone(&shared);
        let join = std::thread::Builder::new()
            .name("session-log".into())
            .spawn(move || write_all(&rx, tape, &writer_shared, slow))
            .map_err(|e| format!("the log's writer could not start: {e}"))?;
        Ok(Self {
            line: Line { tx, shared },
            join: Some(join),
            pushed: 0,
        })
    }

    pub(super) fn line(&self) -> Line {
        self.line.clone()
    }

    pub(super) fn shared(&self) -> &Arc<Shared> {
        &self.line.shared
    }

    pub(super) fn camera(&mut self, frame: tuile_tape::Frame) {
        self.line.shared.frame.store(self.pushed, Ordering::Relaxed);
        self.pushed += 1;
        self.line.send(Cmd::Camera(frame));
    }

    pub(super) fn json(
        &self,
        topic: &str,
        schema: &'static str,
        json_schema: &'static str,
        json: String,
    ) {
        self.line.send(Cmd::Json {
            topic: topic.to_owned(),
            schema,
            json_schema,
            json,
        });
    }

    pub(super) fn image(&self, topic: Option<&str>, rgba: &[u8], size: (u32, u32)) {
        self.line.send(Cmd::Image {
            topic: topic.map(str::to_owned),
            rgba: rgba.to_vec(),
            size,
        });
    }

    pub(super) fn finish(mut self) -> Result<(), String> {
        self.line.send(Cmd::Finish);
        match self.join.take() {
            Some(join) => join
                .join()
                .map_err(|_| "the log's writer panicked".to_owned())?,
            None => Ok(()),
        }
    }

    /// What the topics' queue refused so far, per topic name.
    #[cfg(test)]
    pub(super) fn dropped(&self, topic: Topic) -> u64 {
        self.line.shared.dropped[topic.index()].load(Ordering::Relaxed)
    }
}

/// The writer's loop: everything the senders hand over, in the order it
/// came, then what the queue refused, then the file's footer.
fn write_all(
    rx: &Receiver<Cmd>,
    mut tape: tuile_tape::Tape,
    shared: &Shared,
    slow: Duration,
) -> Result<(), String> {
    for cmd in rx {
        match cmd {
            Cmd::Camera(frame) => tape.push(frame),
            Cmd::Json {
                topic,
                schema,
                json_schema,
                json,
            } => tape.push_json(&topic, schema, json_schema, &json),
            Cmd::Image { topic, rgba, size } => match topic {
                Some(topic) => tape.push_image_on(&topic, &rgba, size.0, size.1),
                None => tape.push_image(&rgba, size.0, size.1),
            },
            Cmd::Clock { budget_us, wall_us } => {
                let at_origin = i128::from(budget_us) - i128::from(wall_us);
                let body = json!({
                    "version": 1,
                    "unit": "us",
                    "budget_us": budget_us,
                    "wall_us": wall_us,
                    "budget_us_at_origin": i64::try_from(at_origin).unwrap_or(i64::MIN),
                });
                tape.push_json(
                    CLOCK_TOPIC,
                    CLOCK_SCHEMA,
                    CLOCK_JSON_SCHEMA,
                    &body.to_string(),
                );
            }
            Cmd::Value(topic, body) => {
                counted(shared, slow);
                tape.push_json(
                    topic.name(),
                    topic.schema(),
                    topic.json_schema(),
                    &body.to_string(),
                );
            }
            Cmd::Frame(m) => {
                counted(shared, slow);
                let body = frame_body(&m);
                let topic = Topic::Frame;
                tape.push_json(
                    topic.name(),
                    topic.schema(),
                    topic.json_schema(),
                    &body.to_string(),
                );
            }
            Cmd::Done { done, frame } => {
                counted(shared, slow);
                let body = json!({
                    "version": 1,
                    "frame": frame,
                    "done": [{
                        "resource": name(done.resource),
                        "generation": done.generation.0,
                        "bytes": done.bytes,
                        "now_us": done.at.0,
                    }],
                });
                let topic = Topic::Done;
                tape.push_json(
                    topic.name(),
                    topic.schema(),
                    topic.json_schema(),
                    &body.to_string(),
                );
            }
            Cmd::Cancel { cancel, frame } => {
                counted(shared, slow);
                let body = json!({
                    "version": 1,
                    "frame": frame,
                    "cancels": [{
                        "resource": name(cancel.resource),
                        "generation": cancel.generation.0,
                        "now_us": cancel.at.0,
                    }],
                });
                let topic = Topic::Cancels;
                tape.push_json(
                    topic.name(),
                    topic.schema(),
                    topic.json_schema(),
                    &body.to_string(),
                );
            }
            Cmd::Finish => break,
        }
    }
    let body = json!({
        "version": 1,
        "queue": shared.capacity,
        "dropped": shared.dropped_counts(),
    });
    tape.push_json(
        DROPPED_TOPIC,
        DROPPED_SCHEMA,
        DROPPED_JSON_SCHEMA,
        &body.to_string(),
    );
    tape.finish().map(|_| ()).map_err(|e| e.to_string())
}

/// A topic message taken off the queue: its place is free, and a slow
/// writer, in a test, takes its time.
fn counted(shared: &Shared, slow: Duration) {
    shared.queued.fetch_sub(1, Ordering::AcqRel);
    if !slow.is_zero() {
        std::thread::sleep(slow);
    }
}

fn frame_body(m: &FrameMsg) -> Value {
    let mut body = json!({
        "version": 1,
        "frame": m.frame,
        "render_frame": m.render_frame,
        "generation": m.generation,
        "uploaded": m.uploaded.iter().map(|(r, bytes)| json!({
            "resource": name(*r),
            "bytes": bytes,
        })).collect::<Vec<_>>(),
        "deferred": m.deferred,
        "deferred_encode": m.deferred_encode,
        "upload_wall_us": m.upload_wall_us,
        "eyes": m.eyes.iter().map(|(lost, bare)| json!({"lost": lost, "bare": bare})).collect::<Vec<_>>(),
    });
    if let (Some(now), Some(o)) = (m.now_us, body.as_object_mut()) {
        o.insert("now_us".to_owned(), Value::from(now));
    }
    body
}

/// A resource as the log names it: `mesh/<tile>`, `drape/<tile>/<layer>/<level>`
/// or `sea/<tile>/<layer>/<level>`, the tile as 16 hex digits and the layer
/// in decimal.
pub(super) fn name(r: ResourceId) -> String {
    match r {
        ResourceId::Mesh(t) => format!("mesh/{:016x}", t.0),
        ResourceId::Drape { tile, layer, level } => {
            format!("drape/{:016x}/{}/{level}", tile.0, layer.0)
        }
        ResourceId::Sea { tile, layer, level } => {
            format!("sea/{:016x}/{}/{level}", tile.0, layer.0)
        }
        // A kind of resource the log does not know yet is named, not lost.
        #[allow(unreachable_patterns)]
        other => format!("{other:?}"),
    }
}

/// An `f32` in its own shortest round-trip form, as a JSON number.
fn num(x: f32) -> Value {
    format!("{x}")
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map_or(Value::Null, Value::Number)
}

fn membership(m: Membership) -> &'static str {
    match m {
        Membership::Drawn => "drawn",
        Membership::Blocker => "blocker",
        Membership::Ancestor => "ancestor",
        Membership::Candidate => "candidate",
    }
}

/// One drawn mesh and the drapes it wears, as "changed" compares them: the
/// mesh, its role, and each drape's resource and the level asked for it.
type DrawKey = (ResourceId, Role, Vec<(ResourceId, u32)>);

/// The observer: the step side on the session's thread, the frame side on
/// the render thread. One of each is made, over the same writer.
pub(super) struct Sink {
    line: Line,
    /// The draw set last written, to say whether this step's changed. It
    /// compares every item's mesh, role and drapes (resource and level
    /// asked); the fade's duration and the underlays are not compared.
    last_draw: Option<Vec<DrawKey>>,
}

impl Sink {
    pub(super) fn new(line: Line) -> Self {
        Self {
            line,
            last_draw: None,
        }
    }

    fn head(&self, r: &StepRecord<'_>, mut body: Value) -> Value {
        if let Some(o) = body.as_object_mut() {
            o.insert("version".to_owned(), Value::from(1));
            o.insert(
                "frame".to_owned(),
                Value::from(self.line.shared.frame.load(Ordering::Relaxed)),
            );
            o.insert("step".to_owned(), Value::from(r.step));
            o.insert("now_us".to_owned(), Value::from(r.now.0));
        }
        body
    }

    fn offer(&self, topic: Topic, body: Value) {
        self.line.offer(topic, Cmd::Value(topic, body));
    }
}

impl BudgetObserver for Sink {
    fn step(&mut self, r: &StepRecord<'_>) {
        self.offer(Topic::Need, self.head(r, json!({"tiles": need_rows(r)})));
        let events: Vec<Value> = r.events.iter().filter_map(event_row).collect();
        self.offer(Topic::Events, self.head(r, json!({"events": events})));
        self.offer(Topic::Decisions, self.head(r, decisions_body(r)));
        let key: Vec<DrawKey> = r
            .decisions
            .draw
            .items
            .iter()
            .map(|i| {
                (
                    i.mesh,
                    i.role,
                    i.drapes.iter().map(|d| (d.resource, d.need)).collect(),
                )
            })
            .collect();
        if self.last_draw.as_ref() != Some(&key) {
            self.last_draw = Some(key);
            self.offer(Topic::Draw, self.head(r, draw_body(r)));
        }
    }

    fn frame(&mut self, f: &FrameRecord<'_>) {
        let began = Instant::now();
        let shared = &self.line.shared;
        let msg = FrameMsg {
            frame: shared.frame.load(Ordering::Relaxed),
            render_frame: f.frame,
            generation: f.generation,
            now_us: shared.budget_us(),
            uploaded: f.uploaded.iter().map(|(r, b)| (*r, b.0)).collect(),
            deferred: f.deferred,
            deferred_encode: f.deferred_encode,
            upload_wall_us: f.upload_wall.0,
            eyes: f.eyes.iter().map(|e| (e.lost, e.bare)).collect(),
        };
        self.line.offer(Topic::Frame, Cmd::Frame(msg));
        shared.frames.note(began.elapsed());
    }
}

fn need_rows(r: &StepRecord<'_>) -> Vec<Value> {
    r.need
        .entries()
        .map(|(m, t, n)| {
            let mut row = json!({
                "tile": format!("{:016x}", t.0),
                "class": labels::class(n.class),
                "level": n.level,
                "list": membership(m),
                "present": matches!(m, Membership::Drawn | Membership::Blocker),
                "distance_m": num(n.distance),
                "sse_excess": num(n.sse_excess),
            });
            if let Some(p) = n.parent {
                row["parent"] = json!(format!("{:016x}", p.0));
            }
            if let Some(i) = &n.imagery {
                row["drapes"] = json!(i
                    .layers
                    .iter()
                    .map(|l| json!({"layer": l.layer.0, "max_level": l.max_level}))
                    .collect::<Vec<_>>());
            }
            row
        })
        .collect()
}

fn event_row(e: &BudgetEvent) -> Option<Value> {
    let (kind, resource, generation, bytes, failure) = match e {
        BudgetEvent::Loaded(r, g, cost) => ("loaded", *r, *g, Some(cost.gpu.0), None),
        BudgetEvent::Failed(r, g, f) => ("failed", *r, *g, None, Some(f.label())),
        BudgetEvent::StoreMiss(r, g) => ("store_miss", *r, *g, None, None),
        BudgetEvent::Drawable(r, g, b) => ("drawable", *r, *g, Some(b.0), None),
        BudgetEvent::Discarded(r, g) => ("discarded", *r, *g, None, None),
        BudgetEvent::Compressed(r, g, b) => ("compressed", *r, *g, Some(b.0), None),
        _ => return None,
    };
    let mut row = json!({
        "kind": kind,
        "resource": name(resource),
        "generation": generation.0,
    });
    if let Some(b) = bytes {
        row["bytes"] = json!(b);
    }
    if let Some(f) = failure {
        row["failure"] = json!(f);
    }
    Some(row)
}

fn decisions_body(r: &StepRecord<'_>) -> Value {
    let d = r.decisions;
    let st = &d.stats;
    let pair = |(res, gen): &(ResourceId, tuile_core::budget::Generation)| json!({"resource": name(*res), "generation": gen.0});
    let start: Vec<Value> = d
        .start
        .iter()
        .map(|s| {
            let mut row = json!({
                "resource": name(s.resource),
                "generation": s.gen.0,
                "class": labels::class(s.class),
                "source": s.source.label(),
            });
            // A level is the resource's own only where its id holds one.
            if let ResourceId::Drape { level, .. } | ResourceId::Sea { level, .. } = s.resource {
                row["level"] = json!(level);
            }
            row
        })
        .collect();
    let evict: Vec<Value> = d
        .evict
        .iter()
        .map(|e| {
            let mut row = json!({"resource": name(*e)});
            // The reason, where the step's score records carry one.
            if let Some(ev) = d
                .scores
                .iter()
                .find(|s| s.side == Side::Evict && s.resource == *e)
            {
                row["reason"] = json!(Reason::label(ev.reason));
            }
            row
        })
        .collect();
    let cancels_by_reason: serde_json::Map<String, Value> = CancelReason::ALL
        .iter()
        .map(|c| (c.label().to_owned(), Value::from(st.cancels[c.index()])))
        .collect();
    let evictions_by_reason: serde_json::Map<String, Value> = EvictReason::ALL
        .iter()
        .map(|e| {
            let n: u32 = tuile_core::budget::Class::ALL
                .iter()
                .map(|c| st.evictions[*c][e.index()])
                .sum();
            (e.label().to_owned(), Value::from(n))
        })
        .collect();
    json!({
        "start": start,
        "cancel": d.cancel.iter().map(pair).collect::<Vec<_>>(),
        "deliver": d.deliver.iter().map(pair).collect::<Vec<_>>(),
        "compress": d.compress.iter().map(pair).collect::<Vec<_>>(),
        "evict": evict,
        "release": d.release.iter().map(|x| name(*x)).collect::<Vec<_>>(),
        "cancels_by_reason": cancels_by_reason,
        "evictions_by_reason": evictions_by_reason,
    })
}

fn draw_body(r: &StepRecord<'_>) -> Value {
    let draw = &r.decisions.draw;
    json!({
        "items": draw.items.iter().enumerate().map(|(index, i)| json!({
            "index": index,
            "mesh": name(i.mesh),
            "role": i.role.label(),
            "drapes": i.drapes.iter().map(|d| json!({
                "layer": d.layer.0,
                "resource": name(d.resource),
                "level": d.level,
                "need": d.need,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "fade_us": draw.fade.0,
    })
}

/// The load watcher: the session's clock against the run's, and the loads.
pub(super) struct Watch(pub(super) Line);

impl LoadWatch for Watch {
    fn started(&self, now: Micros) {
        let wall_us = self.0.shared.wall_us();
        let at_origin = i128::from(now.0) - i128::from(wall_us);
        if let Ok(at) = i64::try_from(at_origin) {
            self.0.shared.at_origin.store(at, Ordering::Relaxed);
            self.0.shared.known.store(true, Ordering::Release);
        }
        self.0.send(Cmd::Clock {
            budget_us: now.0,
            wall_us,
        });
    }

    fn done(&self, done: &LoadDone) {
        let frame = self.0.shared.frame.load(Ordering::Relaxed);
        self.0.offer(Topic::Done, Cmd::Done { done: *done, frame });
    }

    fn cancelled(&self, cancel: &LoadCancel) {
        let frame = self.0.shared.frame.load(Ordering::Relaxed);
        self.0.offer(
            Topic::Cancels,
            Cmd::Cancel {
                cancel: *cancel,
                frame,
            },
        );
    }
}

/// The three things the session is given to watch it with, over `line`.
pub(super) fn instruments(line: &Line) -> Instruments {
    Instruments {
        step: Box::new(Sink::new(line.clone())),
        frame: Box::new(Sink::new(line.clone())),
        watch: Arc::new(Watch(line.clone())),
    }
}

#[cfg(test)]
mod tests;
