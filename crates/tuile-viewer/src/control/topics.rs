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
//! | `/budget/handover` | once, as the log closes | per topic, the messages offered and what handing them over cost the thread that produced them |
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
//! # Off the stepping thread
//!
//! The step observer is called by the **geometry server's own thread** (it
//! is [`GeometryServer::with_observer`](tuile_core::runtime::GeometryServer)'s
//! observer, run at the end of each step); the frame observer by the render
//! thread; the load watcher by the load tasks. Each copies what it needs
//! into a plain owned record (ids as integers, enums as they are: no string,
//! no JSON value) and offers it to a **writer thread** over a queue whose
//! capacity is a parameter ([`TopicsOptions::queue`]), then goes on: every
//! label lookup, every `format!`, every JSON value and the file's writes
//! happen on the writer. A full queue never blocks a sender: the message is
//! dropped and counted per topic, and `/budget/dropped` says how many when
//! the log closes, so that a log with holes can be refused.
//! `/budget/handover` says what each topic's hand-over cost.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tuile_core::budget::observe::labels;
use tuile_core::budget::score::{Reason, Side};
use tuile_core::budget::{
    BudgetEvent, BudgetObserver, CancelReason, Class, EvictReason, FrameRecord, Membership, Micros,
    ResourceId, Role, Source, StepRecord,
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

/// A count, a total and a worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stat {
    pub n: u64,
    pub total: Duration,
    pub max: Duration,
}

/// What handing the topics over cost the threads that produce them, as the
/// run measured it: `step` is the whole call of the step observer (on the
/// geometry server's thread), and each topic's own is the time to copy its
/// record and offer it, whatever thread that was.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Handover {
    pub step: Stat,
    /// Per topic: the messages offered (dropped ones included) and their
    /// hand-over cost.
    pub topics: Vec<(&'static str, Stat)>,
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
const HANDOVER_TOPIC: &str = "/budget/handover";
const HANDOVER_SCHEMA: &str = "tuile.BudgetHandover";
const HANDOVER_JSON_SCHEMA: &str = r#"{"type":"object","description":"what handing each topic over cost the thread that produced it","properties":{"version":{"type":"integer"},"step":{"type":"object"},"topics":{"type":"object"}},"required":["version","step","topics"]}"#;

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
    /// The step observer's whole call.
    step: Counter,
    /// Each topic's hand-over, in [`Topic::ALL`]'s order.
    handover: [Counter; 7],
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

    fn read(&self) -> Stat {
        Stat {
            n: self.n.load(Ordering::Relaxed),
            total: Duration::from_nanos(self.total.load(Ordering::Relaxed)),
            max: Duration::from_nanos(self.max.load(Ordering::Relaxed)),
        }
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
            step: Counter::default(),
            handover: Default::default(),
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

    pub(super) fn handover(&self) -> Handover {
        Handover {
            step: self.step.read(),
            topics: Topic::ALL
                .iter()
                .map(|t| (t.name(), self.handover[t.index()].read()))
                .collect(),
        }
    }

    fn handover_json(&self) -> Value {
        let us = |d: Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
        let h = self.handover();
        json!({
            "version": 1,
            "step": {"calls": h.step.n, "total_us": us(h.step.total), "worst_us": us(h.step.max)},
            "topics": h.topics.iter().map(|(name, s)| {
                ((*name).to_owned(), json!({
                    "offered": s.n,
                    "total_us": us(s.total),
                    "worst_us": us(s.max),
                }))
            }).collect::<serde_json::Map<_, _>>(),
        })
    }

    /// Hands a topic's record over: `build` copies it, `line` offers it, and
    /// the topic's counter keeps what both cost.
    fn hand(&self, line: &Line, topic: Topic, build: impl FnOnce() -> Cmd) {
        let began = Instant::now();
        let cmd = build();
        line.offer(topic, cmd);
        self.handover[topic.index()].note(began.elapsed());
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

/// What every step topic's message carries besides its body.
#[derive(Clone, Copy)]
struct Head {
    frame: u64,
    step: u64,
    now_us: u64,
}

/// One tile of the need, owned: ids as integers, enums as they are.
struct NeedRow {
    tile: u64,
    class: Class,
    level: u32,
    member: Membership,
    distance: f32,
    sse_excess: f32,
    parent: Option<u64>,
    /// The imagery layers' (layer, `max_level`), when the tile wants imagery.
    layers: Option<Vec<(u16, u32)>>,
}

struct EventRow {
    kind: &'static str,
    resource: ResourceId,
    generation: u64,
    bytes: Option<u64>,
    failure: Option<&'static str>,
}

struct StartRow {
    resource: ResourceId,
    generation: u64,
    class: Class,
    source: Source,
}

/// A step's decisions, owned.
struct DecisionsRec {
    start: Vec<StartRow>,
    cancel: Vec<(ResourceId, u64)>,
    deliver: Vec<(ResourceId, u64)>,
    compress: Vec<(ResourceId, u64)>,
    evict: Vec<ResourceId>,
    /// The evictions' reasons, as the step's score records carry them, in
    /// their order.
    evict_reasons: Vec<(ResourceId, Reason)>,
    release: Vec<ResourceId>,
    /// Counts in [`CancelReason::ALL`]'s order.
    cancels: Vec<u32>,
    /// Counts in [`EvictReason::ALL`]'s order, summed over the classes.
    evictions: Vec<u32>,
}

struct DrapeRec {
    layer: u16,
    resource: ResourceId,
    level: u32,
    need: u32,
}

struct DrawItemRec {
    mesh: ResourceId,
    role: Role,
    drapes: Vec<DrapeRec>,
}

struct DrawRec {
    items: Vec<DrawItemRec>,
    fade_us: u64,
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
    Context(tuile_tape::session::FrameContext),
    Uploads(tuile_tape::session::UploadFrame),
    Carried(Vec<tuile_tape::Carried>),
    /// The budget clock's reading and the run's, at one instant.
    Clock {
        budget_us: u64,
        wall_us: u64,
    },
    /// The topics, each counted against the queue.
    Need(Head, Vec<NeedRow>),
    Events(Head, Vec<EventRow>),
    Decisions(Head, Box<DecisionsRec>),
    Draw(Head, DrawRec),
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

    pub(super) fn context(&self, context: tuile_tape::session::FrameContext) {
        self.line.send(Cmd::Context(context));
    }

    pub(super) fn uploads(&self, uploads: tuile_tape::session::UploadFrame) {
        self.line.send(Cmd::Uploads(uploads));
    }

    pub(super) fn carried(&self, carried: &[tuile_tape::Carried]) {
        self.line.send(Cmd::Carried(carried.to_vec()));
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
            Cmd::Context(context) => tape.push_context(&context),
            Cmd::Uploads(uploads) => tape.push_uploads(&uploads),
            Cmd::Carried(carried) => tape.push_carried(&carried),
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
            Cmd::Need(head, rows) => {
                let body = head_json(head, json!({"tiles": need_rows(&rows)}));
                write_topic(&mut tape, shared, slow, Topic::Need, &body);
            }
            Cmd::Events(head, rows) => {
                let body = head_json(head, json!({"events": event_rows(&rows)}));
                write_topic(&mut tape, shared, slow, Topic::Events, &body);
            }
            Cmd::Decisions(head, rec) => {
                let body = head_json(head, decisions_body(&rec));
                write_topic(&mut tape, shared, slow, Topic::Decisions, &body);
            }
            Cmd::Draw(head, rec) => {
                let body = head_json(head, draw_body(&rec));
                write_topic(&mut tape, shared, slow, Topic::Draw, &body);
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
    tape.push_json(
        HANDOVER_TOPIC,
        HANDOVER_SCHEMA,
        HANDOVER_JSON_SCHEMA,
        &shared.handover_json().to_string(),
    );
    tape.finish().map(|_| ()).map_err(|e| e.to_string())
}

/// A step topic's message, written.
fn write_topic(
    tape: &mut tuile_tape::Tape,
    shared: &Shared,
    slow: Duration,
    topic: Topic,
    body: &Value,
) {
    counted(shared, slow);
    tape.push_json(
        topic.name(),
        topic.schema(),
        topic.json_schema(),
        &body.to_string(),
    );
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

/// The observer: the step side on the geometry server's thread, the frame
/// side on the render thread. One of each is made, over the same writer.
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

    fn head(&self, r: &StepRecord<'_>) -> Head {
        Head {
            frame: self.line.shared.frame.load(Ordering::Relaxed),
            step: r.step,
            now_us: r.now.0,
        }
    }
}

impl BudgetObserver for Sink {
    fn step(&mut self, r: &StepRecord<'_>) {
        let began = Instant::now();
        let shared = &self.line.shared;
        let head = self.head(r);
        shared.hand(&self.line, Topic::Need, || Cmd::Need(head, copy_need(r)));
        shared.hand(&self.line, Topic::Events, || {
            Cmd::Events(head, r.events.iter().filter_map(copy_event).collect())
        });
        shared.hand(&self.line, Topic::Decisions, || {
            Cmd::Decisions(head, Box::new(copy_decisions(r)))
        });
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
            shared.hand(&self.line, Topic::Draw, || Cmd::Draw(head, copy_draw(r)));
        }
        shared.step.note(began.elapsed());
    }

    fn frame(&mut self, f: &FrameRecord<'_>) {
        let shared = &self.line.shared;
        shared.hand(&self.line, Topic::Frame, || {
            Cmd::Frame(FrameMsg {
                frame: shared.frame.load(Ordering::Relaxed),
                render_frame: f.frame,
                generation: f.generation,
                now_us: shared.budget_us(),
                uploaded: f.uploaded.iter().map(|(r, b)| (*r, b.0)).collect(),
                deferred: f.deferred,
                deferred_encode: f.deferred_encode,
                upload_wall_us: f.upload_wall.0,
                eyes: f.eyes.iter().map(|e| (e.lost, e.bare)).collect(),
            })
        });
    }
}

/// A step topic's message: the body, then the head every one carries.
fn head_json(head: Head, mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.insert("version".to_owned(), Value::from(1));
        o.insert("frame".to_owned(), Value::from(head.frame));
        o.insert("step".to_owned(), Value::from(head.step));
        o.insert("now_us".to_owned(), Value::from(head.now_us));
    }
    body
}

// What the stepping thread copies: plain data, nothing formatted.

fn copy_need(r: &StepRecord<'_>) -> Vec<NeedRow> {
    r.need
        .entries()
        .map(|(m, t, n)| NeedRow {
            tile: t.0,
            class: n.class,
            level: n.level,
            member: m,
            distance: n.distance,
            sse_excess: n.sse_excess,
            parent: n.parent.map(|p| p.0),
            layers: n
                .imagery
                .as_ref()
                .map(|i| i.layers.iter().map(|l| (l.layer.0, l.max_level)).collect()),
        })
        .collect()
}

fn copy_event(e: &BudgetEvent) -> Option<EventRow> {
    let (kind, resource, generation, bytes, failure) = match e {
        BudgetEvent::Loaded(r, g, cost) => ("loaded", *r, *g, Some(cost.gpu.0), None),
        BudgetEvent::Failed(r, g, f) => ("failed", *r, *g, None, Some(f.label())),
        BudgetEvent::StoreMiss(r, g) => ("store_miss", *r, *g, None, None),
        BudgetEvent::Drawable(r, g, b) => ("drawable", *r, *g, Some(b.0), None),
        BudgetEvent::Discarded(r, g) => ("discarded", *r, *g, None, None),
        BudgetEvent::Compressed(r, g, b) => ("compressed", *r, *g, Some(b.0), None),
        _ => return None,
    };
    Some(EventRow {
        kind,
        resource,
        generation: generation.0,
        bytes,
        failure,
    })
}

fn copy_decisions(r: &StepRecord<'_>) -> DecisionsRec {
    let d = r.decisions;
    let st = &d.stats;
    let pairs = |v: &[(ResourceId, tuile_core::budget::Generation)]| -> Vec<(ResourceId, u64)> {
        v.iter().map(|(res, gen)| (*res, gen.0)).collect()
    };
    DecisionsRec {
        start: d
            .start
            .iter()
            .map(|s| StartRow {
                resource: s.resource,
                generation: s.gen.0,
                class: s.class,
                source: s.source,
            })
            .collect(),
        cancel: pairs(&d.cancel),
        deliver: pairs(&d.deliver),
        compress: pairs(&d.compress),
        evict: d.evict.clone(),
        evict_reasons: d
            .scores
            .iter()
            .filter(|s| s.side == Side::Evict)
            .map(|s| (s.resource, s.reason))
            .collect(),
        release: d.release.clone(),
        cancels: CancelReason::ALL
            .iter()
            .map(|c| st.cancels[c.index()])
            .collect(),
        evictions: EvictReason::ALL
            .iter()
            .map(|e| {
                tuile_core::budget::Class::ALL
                    .iter()
                    .map(|c| st.evictions[*c][e.index()])
                    .sum()
            })
            .collect(),
    }
}

fn copy_draw(r: &StepRecord<'_>) -> DrawRec {
    let draw = &r.decisions.draw;
    DrawRec {
        items: draw
            .items
            .iter()
            .map(|i| DrawItemRec {
                mesh: i.mesh,
                role: i.role,
                drapes: i
                    .drapes
                    .iter()
                    .map(|d| DrapeRec {
                        layer: d.layer.0,
                        resource: d.resource,
                        level: d.level,
                        need: d.need,
                    })
                    .collect(),
            })
            .collect(),
        fade_us: draw.fade.0,
    }
}

// What the writer encodes: the labels, the names, the JSON.

fn need_rows(rows: &[NeedRow]) -> Vec<Value> {
    rows.iter()
        .map(|n| {
            let mut row = json!({
                "tile": format!("{:016x}", n.tile),
                "class": labels::class(n.class),
                "level": n.level,
                "list": membership(n.member),
                "present": matches!(n.member, Membership::Drawn | Membership::Blocker),
                "distance_m": num(n.distance),
                "sse_excess": num(n.sse_excess),
            });
            if let Some(p) = n.parent {
                row["parent"] = json!(format!("{p:016x}"));
            }
            if let Some(layers) = &n.layers {
                row["drapes"] = json!(layers
                    .iter()
                    .map(|(layer, max_level)| json!({"layer": layer, "max_level": max_level}))
                    .collect::<Vec<_>>());
            }
            row
        })
        .collect()
}

fn event_rows(rows: &[EventRow]) -> Vec<Value> {
    rows.iter()
        .map(|e| {
            let mut row = json!({
                "kind": e.kind,
                "resource": name(e.resource),
                "generation": e.generation,
            });
            if let Some(b) = e.bytes {
                row["bytes"] = json!(b);
            }
            if let Some(f) = e.failure {
                row["failure"] = json!(f);
            }
            row
        })
        .collect()
}

fn decisions_body(d: &DecisionsRec) -> Value {
    let pair = |(res, gen): &(ResourceId, u64)| json!({"resource": name(*res), "generation": gen});
    let start: Vec<Value> = d
        .start
        .iter()
        .map(|s| {
            let mut row = json!({
                "resource": name(s.resource),
                "generation": s.generation,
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
    // The reason, where the step's score records carry one: the first.
    let mut reasons: HashMap<ResourceId, Reason> = HashMap::with_capacity(d.evict_reasons.len());
    for (resource, reason) in &d.evict_reasons {
        reasons.entry(*resource).or_insert(*reason);
    }
    let evict: Vec<Value> = d
        .evict
        .iter()
        .map(|e| {
            let mut row = json!({"resource": name(*e)});
            if let Some(reason) = reasons.get(e) {
                row["reason"] = json!(Reason::label(*reason));
            }
            row
        })
        .collect();
    let cancels_by_reason: serde_json::Map<String, Value> = CancelReason::ALL
        .iter()
        .zip(&d.cancels)
        .map(|(c, n)| (c.label().to_owned(), Value::from(*n)))
        .collect();
    let evictions_by_reason: serde_json::Map<String, Value> = EvictReason::ALL
        .iter()
        .zip(&d.evictions)
        .map(|(e, n)| (e.label().to_owned(), Value::from(*n)))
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

fn draw_body(draw: &DrawRec) -> Value {
    json!({
        "items": draw.items.iter().enumerate().map(|(index, i)| json!({
            "index": index,
            "mesh": name(i.mesh),
            "role": i.role.label(),
            "drapes": i.drapes.iter().map(|d| json!({
                "layer": d.layer,
                "resource": name(d.resource),
                "level": d.level,
                "need": d.need,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "fade_us": draw.fade_us,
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
        let shared = &self.0.shared;
        let frame = shared.frame.load(Ordering::Relaxed);
        shared.hand(&self.0, Topic::Done, || Cmd::Done { done: *done, frame });
    }

    fn cancelled(&self, cancel: &LoadCancel) {
        let shared = &self.0.shared;
        let frame = shared.frame.load(Ordering::Relaxed);
        shared.hand(&self.0, Topic::Cancels, || Cmd::Cancel {
            cancel: *cancel,
            frame,
        });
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
