// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sink and the writer, on records made by hand: no GPU, no session.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;
use tuile_core::budget::cost::Cost;
use tuile_core::budget::{
    BudgetEvent, Bytes, Decisions, DrapeChoice, DrawItem, Failure, Generation, LayerId, Micros,
    NeedSet, Pressure, ResourceId, Role, StepRecord, Thermal, TileId, UvTransform,
};

use super::*;

/// A writer over a tape in a directory of its own.
struct Rig {
    writer: Threaded,
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Rig {
    fn new(queue: usize, slow: Duration) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("log.mcap");
        let tape = tuile_tape::Tape::recording(&path).expect("records");
        let writer = Threaded::start(tape, queue, slow).expect("starts");
        Self { writer, dir, path }
    }

    /// Closes the log and reads it back.
    fn close(self) -> Vec<tuile_tape::Message> {
        let Self { writer, dir, path } = self;
        writer.finish().expect("closes");
        let messages = tuile_tape::messages(&path).expect("reads back");
        drop(dir);
        messages
    }
}

fn topic(messages: &[tuile_tape::Message], name: &str) -> Vec<Value> {
    messages
        .iter()
        .filter(|m| m.topic == name)
        .map(|m| serde_json::from_slice(&m.data).expect("JSON"))
        .collect()
}

fn tile(n: u64) -> TileId {
    TileId::from_terrain(3, n, n)
}

fn record<'a>(
    step: u64,
    need: &'a NeedSet,
    events: &'a [BudgetEvent],
    decisions: &'a Decisions,
) -> StepRecord<'a> {
    StepRecord {
        step,
        frame: step,
        now: Micros(1_000 + step * 16_000),
        views_changed: false,
        eyes: 1,
        need,
        events,
        presence: &[],
        decisions,
        ledger: Default::default(),
        pressure: Pressure::Normal,
        thermal: Thermal::Nominal,
        decide_wall: None,
    }
}

/// "When changed" compares the draw set's items: each mesh, its role and its
/// drapes (resource and level asked). Three steps, the second drawing what
/// the first drew, write two `/budget/draw`; every step writes the others.
#[test]
fn a_step_whose_draw_set_did_not_change_writes_no_draw() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let need = NeedSet::new();
    let mut d = Decisions::default();
    d.draw
        .items
        .push(DrawItem::new(ResourceId::Mesh(tile(1)), Role::Exact));
    sink.step(&record(0, &need, &[], &d));
    sink.step(&record(1, &need, &[], &d));
    d.draw
        .items
        .push(DrawItem::new(ResourceId::Mesh(tile(2)), Role::Held));
    sink.step(&record(2, &need, &[], &d));
    let messages = rig.close();
    let draws = topic(&messages, "/budget/draw");
    let steps: Vec<u64> = draws
        .iter()
        .map(|m| m["step"].as_u64().expect("step"))
        .collect();
    assert_eq!(steps, [0, 2], "the unchanged step wrote a draw set");
    for name in ["/budget/need", "/budget/events", "/budget/decisions"] {
        assert_eq!(topic(&messages, name).len(), 3, "{name} is every step's");
    }
}

/// A drape of another level, or the same level asked differently, is a
/// change.
#[test]
fn a_drape_asked_at_another_level_is_a_change() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let need = NeedSet::new();
    let mesh = ResourceId::Mesh(tile(1));
    let drape = |level, need| DrapeChoice {
        resource: ResourceId::drape(tile(1), LayerId(0), level),
        layer: LayerId(0),
        level,
        need,
        capped: 0,
        uv: UvTransform::IDENTITY,
        sea: false,
    };
    let mut d = Decisions::default();
    let mut item = DrawItem::new(mesh, Role::Exact);
    item.drapes.push(drape(2, 2));
    d.draw.items.push(item);
    sink.step(&record(0, &need, &[], &d));
    d.draw.items[0].drapes[0].need = 3;
    sink.step(&record(1, &need, &[], &d));
    let messages = rig.close();
    assert_eq!(topic(&messages, "/budget/draw").len(), 2);
}

/// A failed load, a store that missed and a discard are each recorded as
/// such, with the generation they carry; a failure says which kind.
#[test]
fn a_failed_or_refused_load_is_recorded_as_such() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let need = NeedSet::new();
    let d = Decisions::default();
    let events = [
        BudgetEvent::Loaded(
            ResourceId::Mesh(tile(1)),
            Generation(3),
            Cost::flat(Bytes(10)),
        ),
        BudgetEvent::Failed(ResourceId::Mesh(tile(2)), Generation(4), Failure::Permanent),
        BudgetEvent::StoreMiss(ResourceId::Mesh(tile(3)), Generation(5)),
        BudgetEvent::Drawable(ResourceId::Mesh(tile(1)), Generation(3), Bytes(10)),
        BudgetEvent::Discarded(ResourceId::Mesh(tile(4)), Generation(6)),
        BudgetEvent::Retarget(Bytes(5)),
    ];
    sink.step(&record(0, &need, &events, &d));
    let messages = rig.close();
    let rows = &topic(&messages, "/budget/events")[0]["events"];
    let kinds: Vec<(&str, u64)> = rows
        .as_array()
        .expect("events")
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().expect("kind"),
                e["generation"].as_u64().expect("generation"),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("loaded", 3),
            ("failed", 4),
            ("store_miss", 5),
            ("drawable", 3),
            ("discarded", 6)
        ],
        "an event that is not a load's is not listed"
    );
    assert_eq!(rows[1]["failure"], "permanent");
    assert!(rows[1].get("bytes").is_none(), "a failure has no bytes");
    assert_eq!(rows[0]["bytes"], 10);
}

/// A cancel carries the generation it cancelled and its own time; what the
/// code cannot say (a reason, bytes landed) is not written.
#[test]
fn a_cancel_carries_the_generation_it_cancelled() {
    let rig = Rig::new(64, Duration::ZERO);
    let watch = Watch(rig.writer.line());
    let resource = ResourceId::Mesh(tile(5));
    watch.cancelled(&LoadCancel {
        resource,
        generation: Generation(7),
        at: Micros(1234),
    });
    watch.done(&LoadDone {
        resource,
        generation: Generation(8),
        bytes: 99,
        at: Micros(2000),
    });
    let messages = rig.close();
    let cancel = &topic(&messages, "/fetch/cancels")[0]["cancels"][0];
    assert_eq!(cancel["generation"], 7);
    assert_eq!(cancel["now_us"], 1234);
    assert_eq!(cancel["resource"], name(resource));
    for absent in ["bytes_landed", "bytes_total", "reason"] {
        assert!(cancel.get(absent).is_none(), "{absent} is not measured");
    }
    let done = &topic(&messages, "/fetch/done")[0]["done"][0];
    assert_eq!(done["generation"], 8);
    assert_eq!(done["bytes"], 99);
    assert_eq!(done["now_us"], 2000);
    for absent in ["first_byte_us", "done_us"] {
        assert!(done.get(absent).is_none(), "{absent} is not measured");
    }
}

/// A decision's fields are those the record carries: a mesh's start has no
/// level (its id holds none), a drape's has; cancels have no reason, only
/// the step's counts by reason.
#[test]
fn the_decisions_hold_only_what_the_record_carries() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let need = NeedSet::new();
    let mut d = Decisions::default();
    let class = tuile_core::budget::Class::TerrainMesh;
    let source = tuile_core::budget::Source::Network;
    d.start.push(tuile_core::budget::Start {
        resource: ResourceId::Mesh(tile(1)),
        gen: Generation(1),
        class,
        source,
    });
    d.start.push(tuile_core::budget::Start {
        resource: ResourceId::drape(tile(1), LayerId(2), 4),
        gen: Generation(2),
        class: tuile_core::budget::Class::Drape,
        source,
    });
    d.cancel.push((ResourceId::Mesh(tile(9)), Generation(5)));
    sink.step(&record(0, &need, &[], &d));
    let messages = rig.close();
    let body = &topic(&messages, "/budget/decisions")[0];
    let start = body["start"].as_array().expect("start");
    assert!(start[0].get("level").is_none());
    assert!(start[0].get("urgency").is_none());
    assert_eq!(start[1]["level"], 4);
    assert_eq!(
        start[1]["resource"],
        format!("drape/{:016x}/2/4", tile(1).0)
    );
    let cancel = &body["cancel"][0];
    assert_eq!(cancel["generation"], 5);
    assert!(cancel.get("reason").is_none());
    assert!(body.get("waiting").is_none(), "waiting is not written");
    assert!(body["cancels_by_reason"].is_object());
}

/// A writer made slow loses messages and says how many; the sender's time
/// does not grow with it. A hundred messages offered to a writer that takes
/// fifty milliseconds over each: all of them handed over in less than one of
/// those writes, and what was written plus what was dropped is what was
/// offered.
#[test]
fn a_slow_writer_drops_and_counts_and_never_holds_the_sender() {
    let slow = Duration::from_millis(50);
    let rig = Rig::new(2, slow);
    let watch = Watch(rig.writer.line());
    let offered = 100u64;
    let began = Instant::now();
    for n in 0..offered {
        watch.done(&LoadDone {
            resource: ResourceId::Mesh(tile(n)),
            generation: Generation(n),
            bytes: n,
            at: Micros(n),
        });
    }
    let took = began.elapsed();
    assert!(
        took < slow,
        "offering {offered} messages took {took:?}: the sender waited on the writer"
    );
    let dropped = rig.writer.dropped(Topic::Done);
    assert!(dropped > 0, "nothing was dropped by a queue of two");
    let messages = rig.close();
    let written = topic(&messages, "/fetch/done").len() as u64;
    assert_eq!(
        written + dropped,
        offered,
        "a message is neither lost nor counted twice"
    );
    let says = &topic(&messages, "/budget/dropped")[0];
    assert_eq!(says["dropped"]["/fetch/done"], dropped);
    assert_eq!(says["queue"], 2);
}

/// A queue of no message is refused: it would drop everything.
#[test]
fn a_queue_of_nothing_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    let tape = tuile_tape::Tape::recording(dir.path().join("log.mcap")).expect("records");
    assert!(Threaded::start(tape, 0, Duration::ZERO).is_err());
}

/// The correspondence between the clocks is one message, and a frame's time
/// is put on the budget's clock by it: the run's wall time plus the budget
/// clock's reading at the run's origin.
#[test]
fn the_clock_message_puts_a_frame_on_the_budget_clock() {
    let rig = Rig::new(64, Duration::ZERO);
    let line = rig.writer.line();
    let watch = Watch(line.clone());
    // The session's clock reads 5 s when the run has existed for a moment.
    watch.started(Micros(5_000_000));
    let mut sink = Sink::new(line);
    let record = FrameRecord {
        frame: 9,
        generation: 4,
        deadline: tuile_core::budget::FrameDeadline {
            bytes: Bytes(0),
            time: Micros(0),
            encode_blocks: 0,
        },
        uploaded: &[(ResourceId::Mesh(tile(1)), Bytes(7))],
        deferred: 0,
        deferred_encode: 0,
        encoded_tiles: 0,
        encode_blocks: 0,
        encode_gpu: Micros(0),
        encode_share: 0,
        encode_carry: 0,
        upload_wall: Micros(0),
        eyes: &[],
    };
    sink.frame(&record);
    let messages = rig.close();
    let clock = &topic(&messages, "/budget/clock")[0];
    assert_eq!(clock["unit"], "us");
    let (budget, wall) = (
        clock["budget_us"].as_i64().expect("budget"),
        clock["wall_us"].as_i64().expect("wall"),
    );
    assert_eq!(budget, 5_000_000);
    assert_eq!(clock["budget_us_at_origin"], budget - wall);
    let frame = &topic(&messages, "/budget/frame")[0];
    let now = frame["now_us"].as_i64().expect("a frame has its time");
    assert!(
        now >= budget && now < budget + 10_000_000,
        "the frame's time {now} us is not on the budget's clock"
    );
    assert_eq!(frame["generation"], 4);
    assert_eq!(frame["uploaded"][0]["bytes"], 7);
}

/// Before the session has said what its clock reads, a frame has no time of
/// its own to write: the field is left out, not zero.
#[test]
fn a_frame_before_the_clock_is_known_has_no_time() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let record = FrameRecord {
        frame: 1,
        generation: 1,
        deadline: tuile_core::budget::FrameDeadline {
            bytes: Bytes(0),
            time: Micros(0),
            encode_blocks: 0,
        },
        uploaded: &[],
        deferred: 0,
        deferred_encode: 0,
        encoded_tiles: 0,
        encode_blocks: 0,
        encode_gpu: Micros(0),
        encode_share: 0,
        encode_carry: 0,
        upload_wall: Micros(0),
        eyes: &[],
    };
    sink.frame(&record);
    let messages = rig.close();
    assert!(topic(&messages, "/budget/frame")[0].get("now_us").is_none());
}
