// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The sink and the writer, on records made by hand: no GPU, no session.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;
use tuile_core::budget::cost::Cost;
use tuile_core::budget::{
    BudgetEvent, Bytes, Decisions, DrapeChoice, DrawItem, Failure, Generation, ImageryNeed,
    LayerId, LayerReach, Micros, Need, NeedSet, Pressure, ResourceId, Role, StepRecord, Thermal,
    TileId, UvTransform,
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

/// A view's worth of state: `tiles` tiles wanted (a third each of the
/// others' kinds: with a parent, with imagery, a blocker, an ancestor, a
/// candidate), the events of every kind, decisions of every list with
/// scores for the evictions, and a draw set of meshes with two drapes each.
struct Scene {
    need: NeedSet,
    events: Vec<BudgetEvent>,
    decisions: Decisions,
}

fn scene(tiles: u64) -> Scene {
    use tuile_core::budget::score::{ScoreEvent, Terms};
    use tuile_core::budget::{Class, Source, Start, TexelFootprint};
    let footprint = TexelFootprint::new(1_000.0, 1.0, 1_000.0, 1.0, 1.0).expect("a footprint");
    let mut need = NeedSet::new();
    for i in 0..tiles {
        let member = Membership::ALL[(i % 4) as usize];
        let mut n = Need::new(5 + (i % 3) as u32, Class::TerrainMesh)
            .with_sse_excess(0.25 * i as f32 - 3.0)
            .with_distance(1_234.5 + 17.25 * i as f32);
        if i % 3 == 0 {
            n = n.with_parent(tile(i / 3));
        }
        if i % 2 == 0 {
            let mut img = ImageryNeed::base(footprint, 12);
            img.layers.push(LayerReach {
                layer: LayerId(1),
                max_level: 9,
            });
            n = n.with_imagery(img);
        }
        need.list_mut(member).push((tile(i), n));
    }
    let events = vec![
        BudgetEvent::Loaded(
            ResourceId::Mesh(tile(1)),
            Generation(3),
            Cost::flat(Bytes(10)),
        ),
        BudgetEvent::Failed(ResourceId::Mesh(tile(2)), Generation(4), Failure::Permanent),
        BudgetEvent::StoreMiss(ResourceId::Mesh(tile(3)), Generation(5)),
        BudgetEvent::Drawable(ResourceId::Mesh(tile(1)), Generation(3), Bytes(10)),
        BudgetEvent::Discarded(ResourceId::Mesh(tile(4)), Generation(6)),
        BudgetEvent::Compressed(ResourceId::Mesh(tile(5)), Generation(7), Bytes(4)),
        BudgetEvent::Retarget(Bytes(5)),
    ];
    let mut d = Decisions::default();
    let sea = |t, level| ResourceId::Sea {
        tile: tile(t),
        layer: LayerId(0),
        level,
    };
    for i in 0..tiles / 4 {
        let (resource, class) = match i % 3 {
            0 => (ResourceId::Mesh(tile(i)), Class::TerrainMesh),
            1 => (ResourceId::drape(tile(i), LayerId(2), 4), Class::Drape),
            _ => (sea(i, 3), Class::Drape),
        };
        d.start.push(Start {
            resource,
            gen: Generation(100 + i),
            class,
            source: if i % 2 == 0 {
                Source::Network
            } else {
                Source::Local
            },
        });
        d.cancel
            .push((ResourceId::Mesh(tile(i + 1)), Generation(i)));
        d.deliver
            .push((ResourceId::Mesh(tile(i + 2)), Generation(i)));
        d.compress
            .push((ResourceId::Mesh(tile(i + 3)), Generation(i)));
        d.release.push(ResourceId::Mesh(tile(i + 4)));
        let evicted = ResourceId::Mesh(tile(i + 5));
        d.evict.push(evicted);
        // A reason for most, none for the others, twice for one.
        if i % 5 != 0 {
            for reason in [Reason::Sweep, Reason::Pressure] {
                d.scores.push(ScoreEvent {
                    resource: evicted,
                    class: Class::TerrainMesh,
                    level: 5,
                    band: 0,
                    side: Side::Evict,
                    reason,
                    terms: Terms::default(),
                });
            }
        }
        // A score that is not an eviction's names no reason.
        d.scores.push(ScoreEvent {
            resource: evicted,
            class: Class::TerrainMesh,
            level: 5,
            band: 0,
            side: Side::Preload,
            reason: Reason::Preload,
            terms: Terms::default(),
        });
        let mut item = DrawItem::new(
            ResourceId::Mesh(tile(i)),
            if i % 2 == 0 { Role::Exact } else { Role::Held },
        );
        for layer in 0..2u16 {
            item.drapes.push(DrapeChoice {
                resource: ResourceId::drape(tile(i), LayerId(layer), 3 + u32::from(layer)),
                layer: LayerId(layer),
                level: 3 + u32::from(layer),
                need: 4,
                capped: 0,
                uv: UvTransform::IDENTITY,
                sea: false,
            });
        }
        d.draw.items.push(item);
    }
    d.stats.cancels = [2, 3, 5];
    d.draw.fade = Micros(250_000);
    Scene {
        need,
        events,
        decisions: d,
    }
}

/// The golden messages: what the step topics said of `scene(120)` at step 7
/// when the stepping thread built the JSON itself, one `topic message` per
/// line after the file's comment.
const GOLDEN: &str = include_str!("golden_step_messages.txt");
const GOLDEN_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/control/topics/golden_step_messages.txt"
);

/// What the sink writes of `scene(120)` at step 7, topic by topic, as the
/// tape holds it.
fn written_step_messages() -> Vec<(String, String)> {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let s = scene(120);
    sink.step(&record(7, &s.need, &s.events, &s.decisions));
    let messages = rig.close();
    [
        "/budget/need",
        "/budget/events",
        "/budget/decisions",
        "/budget/draw",
    ]
    .iter()
    .map(|name| {
        let written: Vec<&tuile_tape::Message> =
            messages.iter().filter(|m| m.topic == *name).collect();
        assert_eq!(written.len(), 1, "{name} is written once");
        (
            (*name).to_owned(),
            String::from_utf8(written[0].data.to_vec()).expect("UTF-8"),
        )
    })
    .collect()
}

/// The log's bytes did not change when the copying moved to the stepping
/// thread and the encoding to the writer: every step topic's message, as the
/// sink writes it and the tape reads it back, is the golden line byte for
/// byte.
#[test]
fn the_step_messages_are_the_golden_bytes() {
    let golden: Vec<(&str, &str)> = GOLDEN
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split_once(' ').expect("a topic, a space, a message"))
        .collect();
    let written = written_step_messages();
    assert_eq!(golden.len(), written.len(), "the golden file's topics");
    for ((topic, expected), (name, got)) in golden.iter().zip(&written) {
        assert_eq!(topic, name);
        assert_eq!(got, expected, "{name} differs from the golden message");
    }
}

/// Rewrites the golden file from what the sink writes now, keeping its
/// comment: for a deliberate change of format, whose diff is then read.
#[test]
#[ignore = "rewrites the golden file"]
fn regenerate_the_golden_messages() {
    let comment = GOLDEN.lines().next().expect("a comment line");
    let mut out = format!("{comment}\n");
    for (topic, body) in written_step_messages() {
        out.push_str(&format!("{topic} {body}\n"));
    }
    std::fs::write(GOLDEN_PATH, out).expect("writes");
}

/// `/budget/handover` closes the log: every topic's messages offered, and
/// the step observer's calls.
#[test]
fn the_handover_is_written_as_the_log_closes() {
    let rig = Rig::new(64, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let s = scene(12);
    for step in 0..3 {
        sink.step(&record(step, &s.need, &s.events, &s.decisions));
    }
    let messages = rig.close();
    let body = &topic(&messages, "/budget/handover")[0];
    assert_eq!(body["step"]["calls"], 3);
    assert_eq!(body["topics"]["/budget/need"]["offered"], 3);
    assert_eq!(body["topics"]["/budget/draw"]["offered"], 1, "one change");
    assert_eq!(body["topics"]["/budget/frame"]["offered"], 0);
    assert!(body["topics"]["/budget/need"]["worst_us"].is_u64());
}

/// What handing a step over costs the stepping thread: it copies plain
/// records. A view of five hundred tiles, a hundred and twenty-five starts,
/// as many of each other list, a draw set of as many meshes with two drapes
/// each, a thousand steps. Printed, for a release run (`--nocapture`);
/// asserts only that the work was done, since a time is not a thing to
/// assert in a debug build.
#[test]
fn the_step_handover_over_a_view_of_five_hundred_tiles() {
    const STEPS: u64 = 1_000;
    const TILES: u64 = 500;
    let s = scene(TILES);
    let rig = Rig::new(1 << 20, Duration::ZERO);
    let mut sink = Sink::new(rig.writer.line());
    let mut took = Vec::with_capacity(STEPS as usize);
    for step in 0..STEPS {
        let r = record(step, &s.need, &s.events, &s.decisions);
        let began = Instant::now();
        sink.step(&r);
        took.push(began.elapsed());
    }
    let messages = rig.close();
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.topic == "/budget/need")
            .count(),
        STEPS as usize,
        "nothing was dropped"
    );
    took.sort_unstable();
    let total: Duration = took.iter().sum();
    eprintln!(
        "step hand-over: {TILES} tiles, {STEPS} steps: mean {:?}, median {:?}, p99 {:?}, worst {:?}",
        total / u32::try_from(took.len()).unwrap_or(1),
        took[took.len() / 2],
        took[took.len() * 99 / 100],
        took[took.len() - 1],
    );
}
