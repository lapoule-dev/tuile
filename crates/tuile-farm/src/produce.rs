// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A whole film on one machine: baked in packs, rendered in parts, joined.
//!
//! ```text
//! frames  1 ───────────────────────────────────────────────── 18000
//! packs   [   1–450   ][  451–900  ][  901–1350 ] …   baked, each once
//! parts   [   1–450   ][  451–900  ][  901–1350 ] …   rendered, each to a segment
//!         (a pack may be cut in several parts; by default it is one)
//! film    ═══════════════════════════════════════     the segments, joined
//! ```
//!
//! Each pack is a chunk: its bake, then its parts, each a step of its own
//! ([`tuile_film::make`]). What every chunk needs is made once, before the
//! first render ([`Host::shared`]). Bakes run beside each other, up to
//! [`Order::bakes`], and renders up to [`Order::renders`]; a chunk's renders
//! begin once its own pack is baked. Each step runs on a thread of the
//! runtime's blocking pool, in this process: a bake and a render are
//! functions of the [`Host`], called, not programs run.
//!
//! # Where it all is
//!
//! In the run store — a bucket, unless the environment names a directory —
//! and nowhere else: packs, segments, receipts and the film. A step writes
//! into a scratch directory that is gone when the production ends; what it
//! wrote is put in the store and removed.
//!
//! The [`Host`] says under which keys: [`Host::packs`] names the bake's own
//! parameters and [`Host::film`] the render's, so a pack or a segment found
//! there was made with the parameters asked for now, and one made with
//! others is somewhere else.
//!
//! # What counts as done, and is not done again
//!
//! A part is done when its **receipt** says so: put after the segment was
//! opened and found to hold exactly the part's frames, naming its size. Not
//! the segment's presence — a render that stopped mid-way leaves a file
//! behind — and not the render's own word alone. A pack is done when it is at
//! its key, where it is put only once its bake has ended well.
//!
//! What is done is not done again unless the order says so
//! ([`Order::render_again`], [`Order::bake_again`]). So a production can be
//! stopped at any moment and asked for again: it goes on from there. And the
//! film is joined only when every part is there, and must hold every frame:
//! a film with a hole in it is not written, the holes are named.
//!
//! # What a thread cannot do
//!
//! A step that never returns cannot be taken back: a thread is not killed.
//! Past [`Order::step_timeout`] the production stops and says so — its
//! process is then the thing to end — and asked again, goes on from what was
//! done.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use tuile_film::make::{make, Ended, Made, Many, Steps, Try};

use crate::{concat, RunStore, StoreError};

/// Why a step did not end well: see [`tuile_film::make`].
pub use tuile_film::make::{Failed, Retry};
/// The cut, which is a film's wherever it is made: see [`tuile_film::parts`].
pub use tuile_film::parts::{Lane, Stretch};

/// What to produce.
#[derive(Debug, Clone)]
pub struct Order {
    pub frames: Stretch,
    /// Frames to a pack, and to a part. A part never straddles two packs.
    pub pack_frames: u32,
    pub part_frames: u32,
    /// Bakes run at once.
    pub bakes: usize,
    /// Renders run at once: the cards there are to render on.
    pub renders: usize,
    /// How many times a step is tried.
    pub tries: u32,
    /// How many times a part that finds its pack out of date has it baked
    /// anew ([`Retry::Baked`]).
    pub recoveries: u32,
    /// How long a bake or a render may take. `None`: as long as it does.
    pub step_timeout: Option<Duration>,
    /// The film's cadence, checked against what was joined. `None`: not checked.
    pub fps: Option<f64>,
    /// Bakes the packs its parts need even where they are baked already.
    pub bake_again: bool,
    /// Renders every part even where it is rendered already.
    pub render_again: bool,
    /// This process's share of a production several run at once: task
    /// `index` of `count` takes the packs `index`, `index + count`, … in
    /// order. `None`: every pack.
    pub task: Option<(u32, u32)>,
}

impl Order {
    /// `frames`, cut and tried as a film usually is, nothing done again:
    /// packs and parts of 450 frames, one bake and one render at a time,
    /// three tries, three recoveries.
    pub fn of(frames: Stretch) -> Self {
        Self {
            frames,
            pack_frames: tuile_film::parts::PART_FRAMES,
            part_frames: tuile_film::parts::PART_FRAMES,
            bakes: 1,
            renders: 1,
            tries: 3,
            recoveries: 3,
            step_timeout: None,
            fps: None,
            bake_again: false,
            render_again: false,
            task: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProduceError {
    #[error("nothing to produce: {0}")]
    Order(String),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{} of {} parts are missing, the film is not written: frames {}", .missing.len(), .parts, named(.missing))]
    Missing { missing: Vec<Stretch>, parts: usize },
    #[error("stopped: {0} is there")]
    Stopped(String),
    #[error("the {step} of frames {frames} has not returned in {seconds} s: it cannot be taken back, end this process and ask again")]
    Stalled {
        step: &'static str,
        frames: Stretch,
        seconds: u64,
    },
    #[error("the film: {0}")]
    Film(String),
    /// A unit run on its own did not end well.
    #[error("{}", .0.why)]
    Unit(Failed),
    /// This task's packs are done and others' are not yet: the last of the
    /// tasks to finish joins the film.
    #[error("this task's share is done; {done} of {of} parts are, and the last task to finish joins the film")]
    Waiting { done: usize, of: usize },
}

fn named(stretches: &[Stretch]) -> String {
    stretches
        .iter()
        .map(Stretch::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The lanes of an order: its packs in order, each with its parts in order.
pub fn plan(order: &Order) -> Result<Vec<Lane>, ProduceError> {
    if let Some((index, count)) = order.task {
        if index >= count {
            return Err(ProduceError::Order(format!("task {index} of {count}")));
        }
    }
    let Stretch { first, last } = order.frames;
    if first > last {
        return Err(ProduceError::Order(format!("frames {first}-{last}")));
    }
    if order.pack_frames == 0 || order.part_frames == 0 {
        return Err(ProduceError::Order("a pack or a part of no frame".into()));
    }
    tuile_film::parts::lanes(order.frames, order.pack_frames, order.part_frames)
        .ok_or_else(|| ProduceError::Order("a cut of no frame".into()))
}

/// A step of the production.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Shared,
    Bake,
    Render,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Shared => "shared inputs",
            Step::Bake => "bake",
            Step::Render => "render",
        }
    }
}

/// What bakes a pack and renders a part on a machine, through files, and
/// says where they are kept. The production is the rest of the film's own
/// [`Steps`]: the store, the receipts, the threads and the
/// time a step may take.
/// [`Host::bake`] and [`Host::render`] are called on a thread of their own
/// and block it for as long as they take; several are called at once when
/// the order says so.
pub trait Host: Send + Sync + 'static {
    /// The prefix of the packs' keys. It names everything a pack depends
    /// on — the cameras, the picture's size, the selection's settings, the
    /// sources: two bakes that differ in any of them have two prefixes.
    fn packs(&self) -> String;
    /// The prefix of the film's keys: its parts, their receipts, the film.
    /// It names the packs and everything a rendered picture depends on.
    fn film(&self) -> String;
    /// Makes what every chunk of `frames` reads and no chunk makes, where
    /// the steps after it read it. Called once, before the first render; a
    /// host whose chunks share nothing has nothing to make.
    fn shared(&self, frames: Stretch) -> Result<(), Failed>;
    /// Bakes `frames` into a pack written at `out`, a scratch file.
    fn bake(&self, frames: Stretch, out: &Path) -> Result<(), Failed>;
    /// Renders `frames`, whose pack is in the store at the key `pack`, to a
    /// segment written at `out`, a scratch file.
    fn render(&self, frames: Stretch, pack: &str, out: &Path) -> Result<(), Failed>;
}

/// What is said as the production goes: on standard output as it is said,
/// and kept, to be put beside the film.
#[derive(Default)]
pub struct Journal {
    said: Mutex<Vec<String>>,
}

impl Journal {
    pub fn say(&self, line: &str) {
        let line = format!(
            "{} {line}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        println!("{line}");
        if let Ok(mut said) = self.said.lock() {
            said.push(line);
        }
    }

    /// Everything said so far, a line each.
    pub fn text(&self) -> String {
        self.said
            .lock()
            .map(|said| said.join("\n") + "\n")
            .unwrap_or_default()
    }
}

/// A part's receipt: beside its segment, written once the segment was found
/// whole.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Receipt {
    pub frames: Stretch,
    /// The segment's size: a segment of another size is not the one vouched for.
    pub bytes: u64,
    pub tries: u32,
    pub seconds: f64,
}

/// The keys of a production.
struct Keys {
    packs: String,
    film: String,
}

impl Keys {
    fn of(host: &dyn Host) -> Self {
        Self::new(&host.packs(), &host.film())
    }
    fn new(packs: &str, film: &str) -> Self {
        Self {
            packs: packs.trim_matches('/').to_string(),
            film: film.trim_matches('/').to_string(),
        }
    }
    fn pack(&self, frames: Stretch) -> String {
        format!("{}/{frames}.tuilepack", self.packs)
    }
    /// Where it is said that what every chunk needs is made: beside the
    /// packs, since what they share they share whatever the look.
    fn shared(&self) -> String {
        format!("{}/shared.json", self.packs)
    }
    fn parts(&self) -> String {
        format!("{}/parts", self.film)
    }
    fn segment(&self, frames: Stretch) -> String {
        format!("{}/parts/{frames}.mp4", self.film)
    }
    fn receipt(&self, frames: Stretch) -> String {
        format!("{}/parts/{frames}.json", self.film)
    }
    fn stop(&self) -> String {
        format!("{}/STOP", self.film)
    }
    fn journal(&self, task: Option<(u32, u32)>) -> String {
        match task {
            Some((index, _)) => format!("{}/journal-t{index}.log", self.film),
            None => format!("{}/journal.log", self.film),
        }
    }
    fn film(&self) -> String {
        format!("{}/film.mp4", self.film)
    }
    /// The film's receipt: what was joined, put once the film is.
    fn film_receipt(&self) -> String {
        format!("{}/film.json", self.film)
    }
    /// What a unit that failed said of it, for whoever dispatched it.
    fn failure(&self, unit: Unit) -> String {
        format!("{}/units/{}.json", self.film, unit.slug())
    }
}

/// The parts done: each one's receipt, and the segment it vouches for — of
/// the frames it says, of the size it says.
async fn done(
    store: &dyn RunStore,
    keys: &Keys,
    parts: &[Stretch],
) -> Result<Vec<Stretch>, StoreError> {
    let listed: HashMap<String, u64> = store
        .list(&keys.parts())
        .await?
        .into_iter()
        .map(|e| (e.key, e.size))
        .collect();
    let mut done = Vec::new();
    for part in parts {
        let (Some(size), Some(segment)) = (
            listed.get(&keys.receipt(*part)),
            listed.get(&keys.segment(*part)),
        ) else {
            continue;
        };
        let bytes = store.get_range(&keys.receipt(*part), 0..*size).await?;
        // A receipt that cannot be read vouches for nothing.
        let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes) else {
            continue;
        };
        if receipt.frames == *part && receipt.bytes == *segment {
            done.push(*part);
        }
    }
    Ok(done)
}

/// A production under way: what was asked, of whom. It is what bakes and
/// renders for [`make`]: the host's step on a thread of its own, within the
/// time it may take, its output looked at, then put in the store.
struct Run<'a> {
    order: &'a Order,
    store: &'a dyn RunStore,
    host: &'a Arc<dyn Host>,
    journal: &'a Journal,
    keys: &'a Keys,
    /// Where steps write, gone with the production.
    scratch: &'a Path,
}

/// What the journal adds of a failure.
fn said_of(retry: Retry) -> &'static str {
    match retry {
        Retry::Same => "",
        Retry::Baked => " — not from this pack",
        Retry::Never => " — not tried again",
    }
}

/// What ends a lane, and the production with it.
fn stop(e: impl Into<ProduceError>) -> Ended<ProduceError> {
    Ended::Stopped(e.into())
}

/// Removes what was written here: it is in the store, or worth nothing.
fn gone(path: &Path) {
    let _ = std::fs::remove_file(path);
}

impl Run<'_> {
    /// Nothing is begun once the store holds an object named `STOP`.
    async fn going_on(&self) -> Result<(), Ended<ProduceError>> {
        match self.store.exists(&self.keys.stop()).await.map_err(stop)? {
            true => Err(stop(ProduceError::Stopped(self.keys.stop()))),
            false => Ok(()),
        }
    }

    /// Calls a step once, on a thread of its own, and has `whole` look at
    /// its output: the seconds it took.
    async fn step(
        &self,
        step: Step,
        asked: Try,
        call: impl FnOnce(Arc<dyn Host>) -> Result<(), Failed> + Send + 'static,
        whole: impl FnOnce() -> Result<(), String> + Send,
    ) -> Result<f64, Ended<ProduceError>> {
        let Try { frames, number, .. } = asked;
        let began = Instant::now();
        let host = self.host.clone();
        let called = tokio::task::spawn_blocking(move || call(host));
        let joined = match self.order.step_timeout {
            Some(within) => match tokio::time::timeout(within, called).await {
                Ok(joined) => joined,
                Err(_) => {
                    let stalled = ProduceError::Stalled {
                        step: step.name(),
                        frames,
                        seconds: within.as_secs(),
                    };
                    self.journal.say(&stalled.to_string());
                    return Err(stop(stalled));
                }
            },
            None => called.await,
        };
        let seconds = began.elapsed().as_secs_f64();
        let ended = match joined {
            Ok(Ok(())) => whole().map_err(|why| {
                Failed::once(format!("it ended well, and its output is not whole: {why}"))
            }),
            Ok(Err(failed)) => Err(failed),
            // It panicked: said, and the lanes beside it go on.
            Err(e) => Err(Failed::once(e.to_string())),
        };
        let said = format!("{} {frames} try {number}", step.name());
        match ended {
            Ok(()) => {
                self.journal.say(&format!("{said}: done in {seconds:.0} s"));
                Ok(seconds)
            }
            Err(failed) => {
                self.journal.say(&format!(
                    "{said}: failed after {seconds:.0} s — {}{}",
                    failed.why,
                    said_of(failed.retry)
                ));
                Err(failed.into())
            }
        }
    }

    /// Bakes `asked` into the scratch file `baking`.
    async fn baked(&self, asked: Try, baking: &Path) -> Result<f64, Ended<ProduceError>> {
        let (out, found) = (baking.to_path_buf(), baking.to_path_buf());
        self.step(
            Step::Bake,
            asked,
            move |host| {
                gone(&out);
                host.bake(asked.frames, &out)
            },
            move || match std::fs::metadata(&found) {
                Ok(m) if m.len() > 0 => Ok(()),
                Ok(_) => Err("an empty pack".into()),
                Err(e) => Err(format!("no pack: {e}")),
            },
        )
        .await
    }

    /// Renders `asked` from the pack at the key `pack` into the scratch file
    /// `segment`.
    async fn rendered(
        &self,
        asked: Try,
        pack: &str,
        segment: &Path,
    ) -> Result<f64, Ended<ProduceError>> {
        let part = asked.frames;
        let (out, found) = (segment.to_path_buf(), segment.to_path_buf());
        let from = pack.to_string();
        self.step(
            Step::Render,
            asked,
            move |host| {
                gone(&out);
                host.render(part, &from, &out)
            },
            move || match concat::count_frames(&found) {
                Ok(frames) if frames == part.frames() => Ok(()),
                Ok(frames) => Err(format!("{frames} frames of {}", part.frames())),
                Err(e) => Err(e.to_string()),
            },
        )
        .await
    }

    /// Puts a part's segment in the store, then the receipt that vouches for
    /// it: a receipt is never there before what it names.
    async fn kept(&self, asked: Try, seconds: f64, segment: &Path) -> Result<(), ProduceError> {
        let part = asked.frames;
        let receipt = Receipt {
            frames: part,
            bytes: self.store.put(segment, &self.keys.segment(part)).await?,
            tries: asked.number,
            seconds,
        };
        let json =
            serde_json::to_vec_pretty(&receipt).map_err(|e| ProduceError::Film(e.to_string()))?;
        put_bytes(
            self.store,
            self.scratch,
            &format!("{part}.json"),
            &json,
            &self.keys.receipt(part),
        )
        .await
    }
}

#[async_trait]
impl Steps for Run<'_> {
    /// Its key in the store.
    type Pack = String;
    /// In the store, its receipt beside it.
    type Part = ();
    type Stop = ProduceError;

    async fn shared(&self, asked: Try) -> Result<(), Ended<ProduceError>> {
        let made = self.keys.shared();
        if asked.number == 1 {
            self.going_on().await?;
            if !self.order.bake_again && self.store.exists(&made).await.map_err(stop)? {
                return Ok(());
            }
        }
        let frames = asked.frames;
        let seconds = self
            .step(
                Step::Shared,
                asked,
                move |host| host.shared(frames),
                || Ok(()),
            )
            .await?;
        // Said only now: what is said made was made whole.
        let said = serde_json::json!({ "frames": frames, "seconds": seconds });
        put_bytes(
            self.store,
            self.scratch,
            "shared.json",
            said.to_string().as_bytes(),
            &made,
        )
        .await
        .map_err(stop)
    }

    async fn bake(&self, asked: Try) -> Result<String, Ended<ProduceError>> {
        let pack = self.keys.pack(asked.frames);
        // A pack a part found out of date is baked, whatever is at its key.
        if asked.number == 1 && !asked.renewing {
            self.going_on().await?;
            if !self.order.bake_again && self.store.exists(&pack).await.map_err(stop)? {
                return Ok(pack);
            }
        }
        let baking = self.scratch.join(format!("{}.tuilepack", asked.frames));
        let baked = self.baked(asked, &baking).await;
        // At its key only now: a pack found there is a pack baked whole.
        let put = match baked {
            Ok(_) => self.store.put(&baking, &pack).await.map_err(stop),
            Err(ended) => Err(ended),
        };
        gone(&baking);
        put.map(|_| pack)
    }

    async fn render(&self, asked: Try, pack: &String) -> Result<(), Ended<ProduceError>> {
        if asked.number == 1 && !asked.renewing {
            self.going_on().await?;
        }
        let segment = self.scratch.join(format!("{}.mp4", asked.frames));
        let rendered = self.rendered(asked, pack, &segment).await;
        let kept = match rendered {
            Ok(seconds) => self.kept(asked, seconds, &segment).await.map_err(stop),
            Err(ended) => Err(ended),
        };
        gone(&segment);
        kept
    }
}

/// The lanes left to this task: its share, in order, without the parts
/// already done, and without a lane whose parts all are.
fn left(order: &Order, lanes: &[Lane], done: &[Stretch]) -> Vec<Lane> {
    let mine = lanes.iter().enumerate().filter(|(at, _)| match order.task {
        Some((index, count)) => *at as u32 % count == index,
        None => true,
    });
    mine.map(|(_, lane)| Lane {
        pack: lane.pack,
        parts: lane
            .parts
            .iter()
            .copied()
            .filter(|part| order.render_again || !done.contains(part))
            .collect(),
    })
    .filter(|lane| !lane.parts.is_empty())
    .collect()
}

/// Makes the parts of `lanes` in the store, and gives those still missing.
async fn made(run: &Run<'_>, lanes: Vec<Lane>) -> Result<Vec<Stretch>, ProduceError> {
    let many = Many {
        bakes: run.order.bakes,
        renders: run.order.renders,
        tries: run.order.tries,
        recoveries: run.order.recoveries,
    };
    let mut parts = std::pin::pin!(make(lanes, many, run));
    let (mut missing, mut stopped) = (Vec::new(), None);
    while let Some(part) = parts.next().await {
        match part {
            Ok(Made { part: Ok(()), .. }) => {}
            Ok(Made { frames, .. }) => missing.push(frames),
            // The lanes already running end by themselves; none is begun.
            Err(ProduceError::Stopped(by)) => stopped = Some(by),
            Err(e) => return Err(e),
        }
    }
    match stopped {
        Some(by) => Err(ProduceError::Stopped(by)),
        None => Ok(missing),
    }
}

/// Puts `bytes` at `key`, by way of a scratch file that does not outlive it.
async fn put_bytes(
    store: &dyn RunStore,
    scratch: &Path,
    name: &str,
    bytes: &[u8],
    key: &str,
) -> Result<(), ProduceError> {
    let path = scratch.join(name);
    std::fs::write(&path, bytes).map_err(|source| ProduceError::Io {
        path: path.clone(),
        source,
    })?;
    let put = store.put(&path, key).await;
    let _ = std::fs::remove_file(&path);
    put?;
    Ok(())
}

/// The film an order made.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Film {
    /// Its key in the store.
    pub key: String,
    pub frames: u64,
    pub bytes: u64,
    pub parts: usize,
    pub seconds: f64,
}

/// Produces the film of `order` in `store`: bakes what is not baked, renders
/// what is not rendered, and joins the parts once all are there.
///
/// Stopped by an object named `STOP` under the film's prefix: nothing new is
/// begun, what is running ends, and the same order asked again goes on from
/// there.
pub async fn produce(
    order: &Order,
    store: &dyn RunStore,
    host: Arc<dyn Host>,
    journal: &Journal,
) -> Result<Film, ProduceError> {
    let lanes = plan(order)?;
    let keys = Keys::of(host.as_ref());
    let parts: Vec<Stretch> = lanes.iter().flat_map(|l| l.parts.iter().copied()).collect();
    let done = done(store, &keys, &parts).await?;
    journal.say(&format!(
        "frames {}: {} packs under {}, {} parts under {} ({}), {} bakes and {} renders at once, {} tries and {} recoveries each",
        order.frames,
        lanes.len(),
        keys.packs,
        parts.len(),
        keys.film,
        match order.render_again {
            true => format!("{} already done, rendered again", done.len()),
            false => format!("{} already done", done.len()),
        },
        order.bakes.max(1),
        order.renders.max(1),
        order.tries.max(1),
        order.recoveries
    ));
    let scratch = tempfile::tempdir().map_err(|source| ProduceError::Io {
        path: std::env::temp_dir(),
        source,
    })?;
    let made = lanes_then_film(
        order,
        store,
        &host,
        journal,
        &keys,
        &done,
        scratch.path(),
        &lanes,
    )
    .await;
    // Whatever came of it, what was said is beside the film.
    let said = journal.text();
    if let Err(e) = put_bytes(
        store,
        scratch.path(),
        "journal.log",
        said.as_bytes(),
        &keys.journal(order.task),
    )
    .await
    {
        tracing::warn!("the journal was not put in the store: {e}");
    }
    made
}

#[allow(clippy::too_many_arguments)]
async fn lanes_then_film(
    order: &Order,
    store: &dyn RunStore,
    host: &Arc<dyn Host>,
    journal: &Journal,
    keys: &Keys,
    done: &[Stretch],
    scratch: &Path,
    lanes: &[Lane],
) -> Result<Film, ProduceError> {
    let parts: Vec<Stretch> = lanes.iter().flat_map(|l| l.parts.iter().copied()).collect();
    let run = Run {
        order,
        store,
        host,
        journal,
        keys,
        scratch,
    };
    let missing = made(&run, left(order, lanes, done)).await;
    if let Err(ProduceError::Stopped(by)) = &missing {
        journal.say(&format!("stopped: {by} is there"));
    }
    let missing = missing?;
    if !missing.is_empty() {
        let e = ProduceError::Missing {
            missing,
            parts: parts.len(),
        };
        journal.say(&e.to_string());
        return Err(e);
    }
    // One task of several: the film is joined by whichever finds every part
    // there — the parts' receipts, read again now, not what this task did.
    if order.task.is_some() {
        let now = self::done(store, keys, &parts).await?;
        if now.len() < parts.len() {
            let e = ProduceError::Waiting {
                done: now.len(),
                of: parts.len(),
            };
            journal.say(&e.to_string());
            return Err(e);
        }
    }

    joined(order, store, journal, keys, scratch, &parts).await
}

/// Every part is in the store: brought here, joined, and the film put, its
/// receipt beside it.
async fn joined(
    order: &Order,
    store: &dyn RunStore,
    journal: &Journal,
    keys: &Keys,
    scratch: &Path,
    parts: &[Stretch],
) -> Result<Film, ProduceError> {
    let fetched: Vec<PathBuf> = futures_util::stream::iter(parts.iter().copied())
        .map(|part| async move {
            let local = scratch.join(format!("join-{part}.mp4"));
            store.get(&keys.segment(part), &local).await?;
            Ok::<_, StoreError>(local)
        })
        .buffered(crate::assemble_segments())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<_, _>>()?;
    let joining = scratch.join("film.mp4");
    let film = |e: String| ProduceError::Film(e);
    let (segments, joined) = (fetched, joining.clone());
    let probe = tokio::task::spawn_blocking(move || {
        concat::concat(&segments, &joined)?;
        concat::probe(&joined)
    })
    .await
    .map_err(|e| film(e.to_string()))?
    .map_err(|e| film(e.to_string()))?;
    if probe.frames != order.frames.frames() {
        return Err(film(format!(
            "{} frames joined of {}",
            probe.frames,
            order.frames.frames()
        )));
    }
    if let Some(fps) = order.fps {
        concat::check_cadence(probe, fps).map_err(film)?;
    }
    let key = keys.film();
    let bytes = store.put(&joining, &key).await?;
    journal.say(&format!(
        "film: {key} — {} frames, {:.1} s, {} parts, {:.1} MB",
        probe.frames,
        probe.seconds,
        parts.len(),
        bytes as f64 / 1e6
    ));
    let film = Film {
        key,
        frames: probe.frames,
        bytes,
        parts: parts.len(),
        seconds: probe.seconds,
    };
    let receipt =
        serde_json::to_vec_pretty(&film).map_err(|e| ProduceError::Film(e.to_string()))?;
    put_bytes(store, scratch, "film.json", &receipt, &keys.film_receipt()).await?;
    Ok(film)
}

/// One step of a production, run on its own: by another process on this
/// machine, by a remote job, by a workflow's activity. Its output is in the
/// run store when it ends well, and it makes nothing already made.
///
/// Written as a command line takes it (its `FromStr`): `shared`,
/// `bake:1-450`, `bake-again:1-450`, `render:1-450/1-450`, `join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// What every chunk needs ([`Host::shared`]).
    Shared,
    /// A chunk's pack; `again` bakes it whatever is already kept.
    Bake { pack: Stretch, again: bool },
    /// A part, from its chunk's pack.
    Render { pack: Stretch, part: Stretch },
    /// The parts joined into the film, once every one is there.
    Join,
}

impl Unit {
    /// A name a key can carry.
    fn slug(self) -> String {
        self.to_string().replace([':', '/'], "-")
    }
}

impl std::fmt::Display for Unit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unit::Shared => write!(f, "shared"),
            Unit::Bake { pack, again: false } => write!(f, "bake:{pack}"),
            Unit::Bake { pack, again: true } => write!(f, "bake-again:{pack}"),
            Unit::Render { pack, part } => write!(f, "render:{pack}/{part}"),
            Unit::Join => write!(f, "join"),
        }
    }
}

impl std::str::FromStr for Unit {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let stretch = |text: &str| -> Result<Stretch, String> {
            let (first, last) = text
                .split_once('-')
                .ok_or_else(|| format!("{text}: expected <first>-<last>"))?;
            let number = |n: &str| n.parse::<u32>().map_err(|e| format!("{n}: {e}"));
            let frames = Stretch {
                first: number(first)?,
                last: number(last)?,
            };
            match frames.first <= frames.last {
                true => Ok(frames),
                false => Err(format!("{text} is not a range of frames")),
            }
        };
        let (verb, what) = text.split_once(':').unwrap_or((text, ""));
        match (verb, what) {
            ("shared", "") => Ok(Unit::Shared),
            ("join", "") => Ok(Unit::Join),
            ("bake", pack) => Ok(Unit::Bake {
                pack: stretch(pack)?,
                again: false,
            }),
            ("bake-again", pack) => Ok(Unit::Bake {
                pack: stretch(pack)?,
                again: true,
            }),
            ("render", frames) => {
                let (pack, part) = frames
                    .split_once('/')
                    .ok_or_else(|| format!("{frames}: expected <pack>/<part>"))?;
                let (pack, part) = (stretch(pack)?, stretch(part)?);
                match pack.first <= part.first && part.last <= pack.last {
                    true => Ok(Unit::Render { pack, part }),
                    false => Err(format!("part {part} is not in pack {pack}")),
                }
            }
            _ => Err(format!(
                "{text}: a unit is shared, bake:<pack>, bake-again:<pack>, render:<pack>/<part> or join"
            )),
        }
    }
}

/// The environment variable a dispatched unit finds its attempt's name in:
/// what it writes of its failure carries it, so that a failure left by an
/// earlier attempt is never taken for this one's.
pub const ATTEMPT: &str = "TUILE_UNIT_ATTEMPT";

/// What a unit that failed writes of it ([`Keys::failure`]).
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Failure {
    unit: String,
    attempt: String,
    why: String,
    retry: String,
}

/// Runs `unit` of `order` here, once: its output put in `store`, nothing
/// made that is already there unless the order says so. A failure is
/// written beside the film under `attempt`'s name, for whoever dispatched
/// the unit to read ([`dispatch`]), and returned.
pub async fn run_unit(
    order: &Order,
    store: &dyn RunStore,
    host: Arc<dyn Host>,
    journal: &Journal,
    unit: Unit,
    attempt: Option<&str>,
) -> Result<(), ProduceError> {
    let keys = Keys::of(host.as_ref());
    let scratch = tempfile::tempdir().map_err(|source| ProduceError::Io {
        path: std::env::temp_dir(),
        source,
    })?;
    let run = Run {
        order,
        store,
        host: &host,
        journal,
        keys: &keys,
        scratch: scratch.path(),
    };
    let first = |frames: Stretch, renewing: bool| Try {
        frames,
        number: 1,
        renewing,
    };
    let ended = match unit {
        Unit::Shared => run.shared(first(order.frames, false)).await,
        Unit::Bake { pack, again } => run.bake(first(pack, again)).await.map(|_| ()),
        Unit::Render { pack, part } => {
            let kept = done(store, &keys, &[part]).await?;
            match !order.render_again && kept.contains(&part) {
                true => Ok(()),
                false => run.render(first(part, false), &keys.pack(pack)).await,
            }
        }
        Unit::Join => {
            let lanes = plan(order)?;
            let parts: Vec<Stretch> = lanes.iter().flat_map(|l| l.parts.clone()).collect();
            let now = done(store, &keys, &parts).await?;
            let missing: Vec<Stretch> =
                parts.iter().filter(|p| !now.contains(p)).copied().collect();
            if !missing.is_empty() {
                return Err(ProduceError::Missing {
                    missing,
                    parts: parts.len(),
                });
            }
            let joined_already = !order.render_again
                && store.exists(&keys.film_receipt()).await?
                && store.exists(&keys.film()).await?;
            match joined_already {
                true => Ok(()),
                false => joined(order, store, journal, &keys, scratch.path(), &parts)
                    .await
                    .map(|_| ())
                    .map_err(Ended::Stopped),
            }
        }
    };
    match ended {
        Ok(()) => Ok(()),
        Err(Ended::Stopped(e)) => Err(e),
        Err(Ended::Failed(failed)) => {
            if let Some(attempt) = attempt {
                let note = Failure {
                    unit: unit.to_string(),
                    attempt: attempt.to_string(),
                    why: failed.why.clone(),
                    retry: failed.retry.name().to_string(),
                };
                let json =
                    serde_json::to_vec(&note).map_err(|e| ProduceError::Film(e.to_string()))?;
                put_bytes(
                    store,
                    scratch.path(),
                    "failure.json",
                    &json,
                    &keys.failure(unit),
                )
                .await?;
            }
            Err(ProduceError::Unit(failed))
        }
    }
}

/// Where a unit runs: another process here, a remote job. Implemented in
/// [`crate::executor`].
#[async_trait]
pub trait Executor: Send + Sync {
    /// Runs `unit` to its end, its attempt named `attempt` (handed to it in
    /// [`ATTEMPT`]), and ends it once `within` has passed. Its output is in
    /// the store when it ends well; how it failed is what the executor saw
    /// of it — the unit's own word, if it left one, is read by [`dispatch`].
    async fn run(&self, unit: Unit, attempt: &str, within: Option<Duration>) -> Result<(), Failed>;
}

/// The steps of a production dispatched one unit at a time to an
/// [`Executor`], each one's output then looked for in the store.
struct Dispatched<'a> {
    order: &'a Order,
    store: &'a dyn RunStore,
    keys: &'a Keys,
    executor: &'a dyn Executor,
    journal: &'a Journal,
}

impl Dispatched<'_> {
    /// Nothing is begun once the store holds an object named `STOP`.
    async fn going_on(&self) -> Result<(), Ended<ProduceError>> {
        match self.store.exists(&self.keys.stop()).await.map_err(stop)? {
            true => Err(stop(ProduceError::Stopped(self.keys.stop()))),
            false => Ok(()),
        }
    }

    /// Runs `unit`, then asks `there` whether its output is in the store.
    async fn unit(
        &self,
        unit: Unit,
        asked: Try,
        there: impl std::future::Future<Output = Result<bool, StoreError>>,
    ) -> Result<(), Ended<ProduceError>> {
        let attempt = format!(
            "{}-{}-{}",
            unit.slug(),
            asked.number,
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let began = Instant::now();
        let ran = self
            .executor
            .run(unit, &attempt, self.order.step_timeout)
            .await;
        let seconds = began.elapsed().as_secs_f64();
        let ended = match ran {
            Ok(()) => match there.await.map_err(stop)? {
                true => Ok(()),
                false => Err(Failed::once(
                    "it ended well, and its output is not in the store",
                )),
            },
            Err(seen) => Err(self.said(unit, &attempt).await.unwrap_or(seen)),
        };
        let said = format!("{unit} try {}", asked.number);
        match ended {
            Ok(()) => {
                self.journal.say(&format!("{said}: done in {seconds:.0} s"));
                Ok(())
            }
            Err(failed) => {
                self.journal.say(&format!(
                    "{said}: failed after {seconds:.0} s — {}{}",
                    failed.why,
                    said_of(failed.retry)
                ));
                Err(failed.into())
            }
        }
    }

    /// What the unit wrote of its failure in this attempt, if it did.
    async fn said(&self, unit: Unit, attempt: &str) -> Option<Failed> {
        let bytes = small(self.store, &self.keys.failure(unit)).await.ok()??;
        let note: Failure = serde_json::from_slice(&bytes).ok()?;
        (note.attempt == attempt).then(|| Failed {
            why: note.why,
            retry: tuile_film::make::Retry::named(&note.retry).unwrap_or(Retry::Same),
        })
    }
}

#[async_trait]
impl Steps for Dispatched<'_> {
    /// Its frames: its key is the production's.
    type Pack = Stretch;
    /// In the store, its receipt beside it.
    type Part = ();
    type Stop = ProduceError;

    async fn shared(&self, asked: Try) -> Result<(), Ended<ProduceError>> {
        let made = self.keys.shared();
        if asked.number == 1 {
            self.going_on().await?;
            if !self.order.bake_again && self.store.exists(&made).await.map_err(stop)? {
                return Ok(());
            }
        }
        self.unit(Unit::Shared, asked, self.store.exists(&made))
            .await
    }

    async fn bake(&self, asked: Try) -> Result<Stretch, Ended<ProduceError>> {
        let pack = self.keys.pack(asked.frames);
        if asked.number == 1 && !asked.renewing {
            self.going_on().await?;
            if !self.order.bake_again && self.store.exists(&pack).await.map_err(stop)? {
                return Ok(asked.frames);
            }
        }
        let unit = Unit::Bake {
            pack: asked.frames,
            again: asked.renewing || self.order.bake_again,
        };
        self.unit(unit, asked, self.store.exists(&pack)).await?;
        Ok(asked.frames)
    }

    async fn render(&self, asked: Try, pack: &Stretch) -> Result<(), Ended<ProduceError>> {
        if asked.number == 1 && !asked.renewing {
            self.going_on().await?;
        }
        let part = asked.frames;
        let unit = Unit::Render { pack: *pack, part };
        let receipt = async {
            done(self.store, self.keys, &[part])
                .await
                .map(|done| done.contains(&part))
        };
        self.unit(unit, asked, receipt).await
    }
}

/// Produces the film of `order` in `store` one unit at a time, each run by
/// `executor`: what every chunk needs, each chunk's pack, each part, then
/// the join — the same steps, bounds, tries and recoveries as [`produce`],
/// and what is done not done again. `packs` and `film` are the prefixes the
/// production's [`Host`] names ([`Host::packs`], [`Host::film`]).
pub async fn dispatch(
    order: &Order,
    store: &dyn RunStore,
    packs: &str,
    film: &str,
    executor: &dyn Executor,
    journal: &Journal,
) -> Result<Film, ProduceError> {
    if order.task.is_some() {
        return Err(ProduceError::Order(
            "a production dispatched unit by unit is not shared among tasks".into(),
        ));
    }
    let lanes = plan(order)?;
    let keys = Keys::new(packs, film);
    let parts: Vec<Stretch> = lanes.iter().flat_map(|l| l.parts.iter().copied()).collect();
    let done = done(store, &keys, &parts).await?;
    journal.say(&format!(
        "frames {}: {} packs under {}, {} parts under {} ({} already done), dispatched: {} bakes and {} renders at once",
        order.frames,
        lanes.len(),
        keys.packs,
        parts.len(),
        keys.film,
        done.len(),
        order.bakes.max(1),
        order.renders.max(1),
    ));
    let steps = Dispatched {
        order,
        store,
        keys: &keys,
        executor,
        journal,
    };
    let many = Many {
        bakes: order.bakes,
        renders: order.renders,
        tries: order.tries,
        recoveries: order.recoveries,
    };
    let mut made = std::pin::pin!(make(left(order, &lanes, &done), many, &steps));
    let (mut missing, mut stopped) = (Vec::new(), None);
    while let Some(part) = made.next().await {
        match part {
            Ok(Made { part: Ok(()), .. }) => {}
            Ok(Made { frames, .. }) => missing.push(frames),
            Err(ProduceError::Stopped(by)) => stopped = Some(by),
            Err(e) => return Err(e),
        }
    }
    if let Some(by) = stopped {
        journal.say(&format!("stopped: {by} is there"));
        return Err(ProduceError::Stopped(by));
    }
    if !missing.is_empty() {
        let e = ProduceError::Missing {
            missing,
            parts: parts.len(),
        };
        journal.say(&e.to_string());
        return Err(e);
    }
    // The join, tried as any unit is; then the film its receipt names.
    let receipt = keys.film_receipt();
    let mut number = 1;
    loop {
        let asked = Try {
            frames: order.frames,
            number,
            renewing: false,
        };
        match steps.unit(Unit::Join, asked, store.exists(&receipt)).await {
            Ok(()) => break,
            Err(Ended::Stopped(e)) => return Err(e),
            Err(Ended::Failed(failed))
                if failed.retry != Retry::Same || number >= order.tries.max(1) =>
            {
                return Err(ProduceError::Film(failed.why));
            }
            Err(Ended::Failed(_)) => number += 1,
        }
    }
    let bytes = small(store, &receipt)
        .await?
        .ok_or_else(|| ProduceError::Film(format!("{receipt} is not there")))?;
    serde_json::from_slice(&bytes).map_err(|e| ProduceError::Film(format!("{receipt}: {e}")))
}

/// A small object's bytes, or `None` when it is not there: found in its
/// directory's listing, read whole.
async fn small(store: &dyn RunStore, key: &str) -> Result<Option<bytes::Bytes>, StoreError> {
    let parent = key.rsplit_once('/').map_or("", |(parent, _)| parent);
    let Some(entry) = store.list(parent).await?.into_iter().find(|e| e.key == key) else {
        return Ok(None);
    };
    Ok(Some(store.get_range(key, 0..entry.size).await?))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ObjectRunStore, Tuning};

    const SPS: &[u8] = &[0x67, 0x64, 0x00, 0x0a, 0xac, 0xd9, 0x5e];

    fn order(frames: (u32, u32)) -> Order {
        Order {
            pack_frames: 30,
            part_frames: 10,
            ..Order::of(Stretch {
                first: frames.0,
                last: frames.1,
            })
        }
    }

    type Share = Box<dyn Fn(Stretch) -> Result<(), Failed> + Send + Sync>;
    type Bake = Box<dyn Fn(Stretch, &Path) -> Result<(), Failed> + Send + Sync>;
    type Render = Box<dyn Fn(Stretch, &Path) -> Result<(), Failed> + Send + Sync>;

    /// A host that writes a pack of four bytes and a segment of the part's
    /// frames, says what it was asked, and can be told to do otherwise.
    struct Told {
        asked: Mutex<Vec<String>>,
        packs: String,
        film: String,
        shared: Share,
        bake: Bake,
        render: Render,
    }

    fn segment(frames: u64, out: &Path) -> Result<(), Failed> {
        concat::write_test_segment(out, frames as u32, SPS, 1)
            .map_err(|e| Failed::once(e.to_string()))
    }

    impl Told {
        fn new() -> Self {
            Self {
                asked: Mutex::new(Vec::new()),
                packs: "packs/scene-a".into(),
                film: "films/scene-a/look-1".into(),
                shared: Box::new(|_| Ok(())),
                bake: Box::new(|_, out| {
                    std::fs::write(out, b"pack").map_err(|e| Failed::once(e.to_string()))
                }),
                render: Box::new(|frames, out| segment(frames.frames(), out)),
            }
        }

        fn asked(&self, what: &str) -> Vec<String> {
            let asked = self.asked.lock().expect("lock");
            asked
                .iter()
                .filter_map(|a| a.strip_prefix(what))
                .map(String::from)
                .collect()
        }
    }

    impl Host for Told {
        fn packs(&self) -> String {
            self.packs.clone()
        }
        fn film(&self) -> String {
            self.film.clone()
        }
        fn shared(&self, frames: Stretch) -> Result<(), Failed> {
            self.asked
                .lock()
                .expect("lock")
                .push(format!("shared {frames}"));
            (self.shared)(frames)
        }
        fn bake(&self, frames: Stretch, out: &Path) -> Result<(), Failed> {
            self.asked
                .lock()
                .expect("lock")
                .push(format!("bake {frames}"));
            (self.bake)(frames, out)
        }
        fn render(&self, frames: Stretch, pack: &str, out: &Path) -> Result<(), Failed> {
            self.asked
                .lock()
                .expect("lock")
                .push(format!("render {frames} from {pack}"));
            (self.render)(frames, out)
        }
    }

    /// A store on a directory: the same reads and writes as a bucket's.
    struct World {
        root: tempfile::TempDir,
        store: ObjectRunStore,
        journal: Journal,
    }

    impl World {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("dir");
            let store = ObjectRunStore::local(root.path(), Tuning::default()).expect("store");
            Self {
                root,
                store,
                journal: Journal::default(),
            }
        }

        async fn made(&self, order: &Order, host: &Arc<Told>) -> Result<Film, ProduceError> {
            produce(order, &self.store, host.clone(), &self.journal).await
        }

        fn at(&self, key: &str) -> PathBuf {
            self.root.path().join(key)
        }

        /// Every key in the store, sorted.
        async fn keys(&self) -> Vec<String> {
            self.store
                .list("")
                .await
                .expect("list")
                .into_iter()
                .map(|e| e.key)
                .collect()
        }
    }

    fn missing(failed: &ProduceError) -> Vec<(u32, u32)> {
        match failed {
            ProduceError::Missing { missing, .. } => {
                missing.iter().map(|m| (m.first, m.last)).collect()
            }
            _ => Vec::new(),
        }
    }

    #[test]
    fn parts_cover_the_frames_once_and_never_straddle_two_packs() {
        let lanes = plan(&Order {
            pack_frames: 150,
            part_frames: 50,
            ..order((1, 18000))
        })
        .expect("plan");
        assert_eq!(lanes.len(), 120);
        assert_eq!(
            lanes[0].pack,
            Stretch {
                first: 1,
                last: 150
            }
        );
        assert_eq!(
            lanes[0].parts,
            [(1, 50), (51, 100), (101, 150)].map(|(first, last)| Stretch { first, last })
        );
        assert_eq!(
            lanes[119].pack,
            Stretch {
                first: 17851,
                last: 18000
            }
        );

        // Sizes that divide nothing: every frame still once, in order, and
        // each part within its pack.
        let lanes = plan(&Order {
            pack_frames: 7,
            part_frames: 3,
            ..order((5, 30))
        })
        .expect("plan");
        let mut next = 5;
        for lane in &lanes {
            assert!(lane.pack.frames() <= 7);
            assert_eq!(lane.parts.first().map(|p| p.first), Some(lane.pack.first));
            assert_eq!(lane.parts.last().map(|p| p.last), Some(lane.pack.last));
            for part in &lane.parts {
                assert_eq!(part.first, next);
                assert!(part.frames() <= 3 && part.last <= lane.pack.last);
                next = part.last + 1;
            }
        }
        assert_eq!(next, 31);
        // A part larger than a pack is the pack.
        let lanes = plan(&Order {
            pack_frames: 4,
            part_frames: 9,
            ..order((1, 8))
        })
        .expect("plan");
        assert_eq!(lanes[1].parts, [Stretch { first: 5, last: 8 }]);
        // The last frame there is does not overflow.
        let top = u32::MAX;
        let lanes = plan(&order((top - 3, top))).expect("plan");
        assert_eq!(
            lanes[0].parts,
            [Stretch {
                first: top - 3,
                last: top
            }]
        );

        assert!(plan(&order((9, 3))).is_err());
        assert!(plan(&Order {
            part_frames: 0,
            ..order((1, 9))
        })
        .is_err());
    }

    #[test]
    fn an_order_left_as_it_is_cuts_a_pack_and_a_part_of_fifteen_seconds_each() {
        // Measured on a 4K film: a part pays some eighty seconds before its
        // first frame, then a seventh of a second a frame. At 450 frames
        // that start is two fifths of the part; at 50 it was six sevenths.
        let order = Order::of(Stretch {
            first: 1,
            last: 18000,
        });
        assert_eq!(
            (
                order.pack_frames,
                order.part_frames,
                order.bakes,
                order.renders,
                order.tries,
                order.recoveries
            ),
            (450, 450, 1, 1, 3, 3)
        );
        assert!(!order.bake_again && !order.render_again);
        let lanes = plan(&order).expect("plan");
        assert_eq!(lanes.len(), 40);
        assert!(lanes.iter().all(|lane| lane.parts == [lane.pack]));
    }

    #[tokio::test]
    async fn a_film_is_baked_rendered_and_joined_in_the_store_and_nowhere_else() {
        let world = World::new();
        let host = Arc::new(Told::new());
        // 55 frames: two packs (30, 25), parts of 10, 10, 10 | 10, 10, 5.
        let film = world.made(&order((101, 155)), &host).await.expect("film");
        assert_eq!((film.frames, film.parts), (55, 6));
        assert_eq!(film.key, "films/scene-a/look-1/film.mp4");
        assert_eq!(
            concat::count_frames(&world.at(&film.key)).expect("film"),
            55
        );
        assert_eq!(host.asked("bake "), ["101-130", "131-155"]);
        assert_eq!(
            host.asked("render "),
            [
                "101-110 from packs/scene-a/101-130.tuilepack",
                "111-120 from packs/scene-a/101-130.tuilepack",
                "121-130 from packs/scene-a/101-130.tuilepack",
                "131-140 from packs/scene-a/131-155.tuilepack",
                "141-150 from packs/scene-a/131-155.tuilepack",
                "151-155 from packs/scene-a/131-155.tuilepack",
            ]
        );
        // Two packs and the mark of what every chunk needs; six segments
        // and their receipts, the film and its receipt, the journal.
        let keys = world.keys().await;
        assert_eq!(
            keys.iter()
                .filter(|k| k.starts_with("packs/scene-a/"))
                .count(),
            3
        );
        assert_eq!(
            keys.iter()
                .filter(|k| k.starts_with("films/scene-a/look-1/parts/"))
                .count(),
            12
        );
        assert_eq!(keys.len(), 3 + 12 + 3, "{keys:?}");
        let said =
            std::fs::read_to_string(world.at("films/scene-a/look-1/journal.log")).expect("journal");
        assert!(
            said.contains("film: films/scene-a/look-1/film.mp4"),
            "{said}"
        );
    }

    #[tokio::test]
    async fn what_is_done_is_not_done_again_unless_the_order_says_so() {
        let world = World::new();
        let order = order((1, 40));
        world
            .made(&order, &Arc::new(Told::new()))
            .await
            .expect("film");

        // Asked again: the film is joined from what is there, and nothing is
        // asked of the host.
        let idle = Arc::new(Told::new());
        assert_eq!(world.made(&order, &idle).await.expect("film").frames, 40);
        assert!(idle.asked("").is_empty(), "{:?}", idle.asked(""));

        // One segment lost: that part alone is rendered again, from the pack
        // that is there.
        std::fs::remove_file(world.at("films/scene-a/look-1/parts/21-30.mp4")).expect("remove");
        world.made(&order, &idle).await.expect("film");
        assert_eq!(
            idle.asked(""),
            ["render 21-30 from packs/scene-a/1-30.tuilepack"]
        );

        // Told to render again: every part, and no pack.
        let again = Arc::new(Told::new());
        world
            .made(
                &Order {
                    render_again: true,
                    ..order.clone()
                },
                &again,
            )
            .await
            .expect("film");
        assert_eq!(again.asked("render ").len(), 4);
        assert!(again.asked("bake ").is_empty());

        // Told to bake again: nothing, since no part needs a pack…
        let again = Arc::new(Told::new());
        world
            .made(
                &Order {
                    bake_again: true,
                    ..order.clone()
                },
                &again,
            )
            .await
            .expect("film");
        assert!(again.asked("").is_empty());
        // …and both packs when the parts are rendered again too.
        let both = Order {
            bake_again: true,
            render_again: true,
            ..order.clone()
        };
        world.made(&both, &again).await.expect("film");
        assert_eq!(again.asked("bake "), ["1-30", "31-40"]);
    }

    #[tokio::test]
    async fn other_parameters_are_other_keys_and_share_nothing_they_should_not() {
        let world = World::new();
        let order = order((1, 30));
        world
            .made(&order, &Arc::new(Told::new()))
            .await
            .expect("film");

        // Another look over the same bake: its parts are rendered, from the
        // pack already there.
        let look = Arc::new(Told {
            film: "films/scene-a/look-2".into(),
            ..Told::new()
        });
        let film = world.made(&order, &look).await.expect("film");
        assert_eq!(film.key, "films/scene-a/look-2/film.mp4");
        assert!(look.asked("bake ").is_empty());
        assert_eq!(look.asked("render ").len(), 3);

        // Another bake: nothing of the first one is taken for it.
        let scene = Arc::new(Told {
            packs: "packs/scene-b".into(),
            film: "films/scene-b/look-1".into(),
            ..Told::new()
        });
        world.made(&order, &scene).await.expect("film");
        assert_eq!(scene.asked("bake "), ["1-30"]);
        assert_eq!(scene.asked("render ").len(), 3);
    }

    #[tokio::test]
    async fn a_part_that_fails_is_tried_again_and_one_that_never_ends_well_is_named() {
        let world = World::new();
        let once = Mutex::new(false);
        let host = Arc::new(Told {
            // Part 11-20 fails its first try; part 21-30 always does.
            render: Box::new(move |frames, out| match frames.first {
                21 => Err(Failed::once("no")),
                11 if !std::mem::replace(&mut *once.lock().expect("lock"), true) => {
                    Err(Failed::once("not yet"))
                }
                _ => segment(frames.frames(), out),
            }),
            ..Told::new()
        });
        let order = order((1, 40));

        let failed = world.made(&order, &host).await.expect_err("a hole");
        assert_eq!(missing(&failed), [(21, 30)], "{failed}");
        // No film with a hole in it; the other parts are done all the same,
        // the second lane's too.
        assert!(!world.at("films/scene-a/look-1/film.mp4").exists());
        let renders: Vec<String> = host
            .asked("render ")
            .iter()
            .map(|r| r.split(' ').next().unwrap_or_default().to_string())
            .collect();
        assert_eq!(renders.iter().filter(|r| *r == "11-20").count(), 2);
        assert_eq!(renders.iter().filter(|r| *r == "21-30").count(), 3);
        assert_eq!(renders.iter().filter(|r| *r == "31-40").count(), 1);
        // What was said is in the store all the same.
        let said =
            std::fs::read_to_string(world.at("films/scene-a/look-1/journal.log")).expect("journal");
        assert!(said.contains("1 of 4 parts are missing"), "{said}");

        // The fault gone, the same order renders the hole alone and joins.
        let mended = Arc::new(Told::new());
        assert_eq!(world.made(&order, &mended).await.expect("film").frames, 40);
        assert_eq!(
            mended.asked(""),
            ["render 21-30 from packs/scene-a/1-30.tuilepack"]
        );
    }

    #[tokio::test]
    async fn a_failure_another_try_would_repeat_is_tried_once() {
        let world = World::new();
        let host = Arc::new(Told {
            render: Box::new(|_, _| Err(Failed::for_good("tiles the store lacks"))),
            ..Told::new()
        });
        let failed = world
            .made(&order((1, 10)), &host)
            .await
            .expect_err("for good");
        assert_eq!(missing(&failed), [(1, 10)]);
        assert_eq!(host.asked("render ").len(), 1);
        assert!(world
            .journal
            .text()
            .contains("tiles the store lacks — not tried again"));
    }

    /// A tile renewed since the bake: the pack is baked again and that part
    /// rendered from it, the parts already done kept as they are.
    #[tokio::test]
    async fn a_part_whose_pack_has_aged_is_rendered_from_it_baked_again() {
        let world = World::new();
        let once = Mutex::new(false);
        let host = Arc::new(Told {
            render: Box::new(move |frames, out| {
                // Its first render only, whatever the others do meanwhile.
                let met =
                    frames.first == 11 && std::mem::replace(&mut *once.lock().expect("lock"), true);
                match frames.first {
                    11 if !met => Err(Failed::until_baked("tile 3/4/5 was renewed")),
                    _ => segment(frames.frames(), out),
                }
            }),
            ..Told::new()
        });
        let film = world.made(&order((1, 30)), &host).await.expect("film");
        assert_eq!(film.frames, 30);
        assert_eq!(host.asked("bake "), ["1-30", "1-30"]);
        let from = " from packs/scene-a/1-30.tuilepack";
        let mut rendered = host.asked("render ");
        rendered.sort();
        assert_eq!(
            rendered,
            ["1-10", "11-20", "11-20", "21-30"].map(|part| format!("{part}{from}"))
        );
        let said = world.journal.text();
        assert!(said.contains("tile 3/4/5 was renewed"), "{said}");
    }

    /// As many times as the order says: a part that meets a renewed tile
    /// once more is the film's failure.
    #[tokio::test]
    async fn a_part_whose_pack_ages_past_its_recoveries_ends_the_film() {
        let world = World::new();
        let host = Arc::new(Told {
            render: Box::new(|_, _| Err(Failed::until_baked("tile 3/4/5 was renewed"))),
            ..Told::new()
        });
        let twice = Order {
            recoveries: 2,
            ..order((1, 10))
        };
        let failed = world.made(&twice, &host).await;
        assert_eq!(missing(&failed.expect_err("aged thrice")), [(1, 10)]);
        assert_eq!(host.asked("bake ").len(), 3);
        assert_eq!(host.asked("render ").len(), 3);
    }

    /// What every chunk needs is made once, before the first render; when
    /// it cannot be, no part is rendered and every one is named.
    #[tokio::test]
    async fn the_shared_inputs_are_made_once_before_the_first_render() {
        let world = World::new();
        let host = Arc::new(Told::new());
        let together = Order {
            bakes: 2,
            renders: 2,
            ..order((1, 60))
        };
        world.made(&together, &host).await.expect("film");
        assert_eq!(host.asked("shared "), ["1-60"]);
        let asked = host.asked.lock().expect("lock").clone();
        let at = |start: &str| asked.iter().position(|a| a.starts_with(start));
        assert!(at("shared ") < at("render "), "{asked:?}");

        let world = World::new();
        let host = Arc::new(Told {
            shared: Box::new(|_| Err(Failed::once("the ground went away"))),
            ..Told::new()
        });
        let failed = world.made(&order((1, 30)), &host).await;
        assert_eq!(
            missing(&failed.expect_err("no ground")),
            [(1, 10), (11, 20), (21, 30)]
        );
        assert_eq!(host.asked("shared ").len(), 3);
        assert!(host.asked("render ").is_empty());
    }

    #[tokio::test]
    async fn a_segment_short_of_its_frames_is_not_a_part_done() {
        let world = World::new();
        // Ends well, with seven frames where ten were asked.
        let host = Arc::new(Told {
            render: Box::new(|_, out| segment(7, out)),
            ..Told::new()
        });
        let failed = world
            .made(
                &Order {
                    tries: 2,
                    ..order((1, 10))
                },
                &host,
            )
            .await
            .expect_err("short");
        assert_eq!(missing(&failed), [(1, 10)], "{failed}");
        assert_eq!(host.asked("render ").len(), 2);
        assert!(
            world.keys().await.iter().all(|k| !k.contains("/parts/")),
            "{:?}",
            world.keys().await
        );
        assert!(world.journal.text().contains("7 frames of 10"));
    }

    #[tokio::test]
    async fn a_bake_that_fails_leaves_no_pack_at_its_key_and_its_parts_missing() {
        let world = World::new();
        let host = Arc::new(Told {
            bake: Box::new(|_, out| {
                std::fs::write(out, b"half").map_err(|e| Failed::once(e.to_string()))?;
                Err(Failed::once("the source went away"))
            }),
            ..Told::new()
        });
        let failed = world
            .made(
                &Order {
                    tries: 2,
                    ..order((1, 30))
                },
                &host,
            )
            .await
            .expect_err("no pack");
        assert_eq!(missing(&failed), [(1, 10), (11, 20), (21, 30)], "{failed}");
        assert_eq!(host.asked("bake ").len(), 2);
        assert!(host.asked("render ").is_empty());
        // What every chunk needs was made, and nothing of the chunk.
        assert_eq!(
            world.keys().await,
            [
                "films/scene-a/look-1/journal.log",
                "packs/scene-a/shared.json"
            ]
        );
    }

    #[tokio::test]
    async fn a_step_that_panics_fails_its_part_and_not_the_production() {
        let world = World::new();
        let host = Arc::new(Told {
            render: Box::new(|frames, out| {
                assert!(frames.first != 11, "the renderer gave up");
                segment(frames.frames(), out)
            }),
            ..Told::new()
        });
        let failed = world
            .made(
                &Order {
                    tries: 1,
                    ..order((1, 30))
                },
                &host,
            )
            .await
            .expect_err("a hole");
        assert_eq!(missing(&failed), [(11, 20)], "{failed}");
        assert_eq!(host.asked("render ").len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chunks_at_once_run_together_and_give_the_same_film_as_one_at_a_time() {
        let world = World::new();
        // Each bake waits until three are in at once: with fewer lanes than
        // that, none would ever return.
        let gate = Arc::new(std::sync::Barrier::new(3));
        let host = Arc::new(Told {
            bake: Box::new(move |_, out| {
                gate.wait();
                std::fs::write(out, b"pack").map_err(|e| Failed::once(e.to_string()))
            }),
            ..Told::new()
        });
        let together = Order {
            bakes: 3,
            renders: 2,
            step_timeout: Some(Duration::from_secs(20)),
            ..order((1, 90))
        };
        let film = world.made(&together, &host).await.expect("film");
        assert_eq!((film.frames, film.parts), (90, 9));

        let alone = World::new();
        let one = alone
            .made(&order((1, 90)), &Arc::new(Told::new()))
            .await
            .expect("film");
        assert_eq!(
            std::fs::read(world.at(&film.key)).expect("film"),
            std::fs::read(alone.at(&one.key)).expect("film")
        );
    }

    #[tokio::test]
    async fn a_step_that_does_not_return_stops_the_production_and_says_which() {
        let world = World::new();
        let host = Arc::new(Told {
            render: Box::new(|frames, out| {
                if frames.first == 11 {
                    std::thread::sleep(Duration::from_secs(3));
                }
                segment(frames.frames(), out)
            }),
            ..Told::new()
        });
        let order = Order {
            step_timeout: Some(Duration::from_millis(300)),
            ..order((1, 30))
        };
        let stalled = world.made(&order, &host).await.expect_err("stalled");
        assert!(
            matches!(stalled, ProduceError::Stalled { step: "render", frames, .. } if frames.first == 11),
            "{stalled}"
        );
        // What was done before it is kept.
        assert!(world.at("films/scene-a/look-1/parts/1-10.json").exists());
        assert!(!world.at("films/scene-a/look-1/film.mp4").exists());
    }

    #[tokio::test]
    async fn tasks_of_one_production_share_its_packs_and_the_last_to_finish_joins() {
        let world = World::new();
        // 90 frames: three packs of 30, parts of 10; two tasks.
        let whole = order((1, 90));
        let first = Arc::new(Told::new());
        let second = Arc::new(Told::new());

        // Task 0 takes packs 0 and 2, task 1 pack 1.
        let waiting = world
            .made(
                &Order {
                    task: Some((0, 2)),
                    ..whole.clone()
                },
                &first,
            )
            .await
            .expect_err("not all parts are there yet");
        assert!(
            matches!(waiting, ProduceError::Waiting { done: 6, of: 9 }),
            "{waiting}"
        );
        assert_eq!(first.asked("bake "), ["1-30", "61-90"]);
        assert!(!world.at("films/scene-a/look-1/film.mp4").exists());

        let film = world
            .made(
                &Order {
                    task: Some((1, 2)),
                    ..whole.clone()
                },
                &second,
            )
            .await
            .expect("the last joins");
        assert_eq!((film.frames, film.parts), (90, 9));
        assert_eq!(second.asked("bake "), ["31-60"]);
        assert_eq!(second.asked("render ").len(), 3);
        // Each task said what it did in a journal of its own.
        for t in 0..2 {
            assert!(world
                .at(&format!("films/scene-a/look-1/journal-t{t}.log"))
                .exists());
        }

        // Whichever order they finish in: the first to end joins nothing.
        let other = World::new();
        other
            .made(
                &Order {
                    task: Some((1, 2)),
                    ..whole.clone()
                },
                &Arc::new(Told::new()),
            )
            .await
            .expect_err("waiting");
        let film = other
            .made(
                &Order {
                    task: Some((0, 2)),
                    ..whole.clone()
                },
                &Arc::new(Told::new()),
            )
            .await
            .expect("joined");
        assert_eq!(film.frames, 90);
        // More tasks than packs: those with none join if they find it all done.
        let idle = Arc::new(Told::new());
        let film = other
            .made(
                &Order {
                    task: Some((5, 6)),
                    ..whole
                },
                &idle,
            )
            .await
            .expect("all done already");
        assert_eq!(film.frames, 90);
        assert!(idle.asked("").is_empty());
    }

    #[tokio::test]
    async fn a_stop_object_begins_nothing_and_the_order_goes_on_once_it_is_gone() {
        let world = World::new();
        let host = Arc::new(Told::new());
        let stop = world.at("films/scene-a/look-1/STOP");
        std::fs::create_dir_all(stop.parent().expect("parent")).expect("dir");
        std::fs::write(&stop, "").expect("stop");
        let stopped = world
            .made(&order((1, 30)), &host)
            .await
            .expect_err("stopped");
        assert!(matches!(stopped, ProduceError::Stopped(_)), "{stopped}");
        assert!(host.asked("").is_empty());
        std::fs::remove_file(&stop).expect("remove");
        assert_eq!(
            world
                .made(&order((1, 30)), &host)
                .await
                .expect("film")
                .frames,
            30
        );
    }

    #[test]
    fn a_unit_reads_back_from_what_it_is_written_as_and_nothing_else_is_one() {
        let s = |first, last| Stretch { first, last };
        for unit in [
            Unit::Shared,
            Unit::Join,
            Unit::Bake {
                pack: s(1, 450),
                again: false,
            },
            Unit::Bake {
                pack: s(451, 900),
                again: true,
            },
            Unit::Render {
                pack: s(1, 450),
                part: s(151, 300),
            },
        ] {
            assert_eq!(unit.to_string().parse::<Unit>(), Ok(unit), "{unit}");
        }
        assert_eq!(
            "render:1-30/11-20".parse::<Unit>(),
            Ok(Unit::Render {
                pack: s(1, 30),
                part: s(11, 20)
            })
        );
        for wrong in [
            "",
            "bake",
            "bake:9-3",
            "render:1-30",
            "render:1-30/25-40",
            "shared:1-2",
            "paint:1-2",
        ] {
            assert!(wrong.parse::<Unit>().is_err(), "{wrong}");
        }
    }

    /// An executor that runs each unit here, as a process would: the unit's
    /// own entry point, a host of its own, the store shared — and that can
    /// be told to fail a unit as a process that crashed would.
    struct HereExecutor {
        order: Order,
        root: PathBuf,
        host: fn() -> Told,
        crash: fn(Unit, u32) -> bool,
        ran: Mutex<Vec<String>>,
    }

    impl HereExecutor {
        fn new(order: &Order, world: &World) -> Self {
            Self {
                order: order.clone(),
                root: world.root.path().to_path_buf(),
                host: Told::new,
                crash: |_, _| false,
                ran: Mutex::new(Vec::new()),
            }
        }
        fn ran(&self) -> Vec<String> {
            self.ran.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl Executor for HereExecutor {
        async fn run(
            &self,
            unit: Unit,
            attempt: &str,
            _within: Option<Duration>,
        ) -> Result<(), Failed> {
            let times = {
                let mut ran = self.ran.lock().expect("lock");
                ran.push(unit.to_string());
                ran.iter().filter(|u| **u == unit.to_string()).count() as u32
            };
            if (self.crash)(unit, times) {
                return Err(Failed::once("the process was killed"));
            }
            let store = ObjectRunStore::local(&self.root, Tuning::default()).expect("store");
            let host: Arc<dyn Host> = Arc::new((self.host)());
            run_unit(
                &self.order,
                &store,
                host,
                &Journal::default(),
                unit,
                Some(attempt),
            )
            .await
            .map_err(|e| Failed::once(e.to_string()))
        }
    }

    async fn dispatched(
        order: &Order,
        world: &World,
        executor: &HereExecutor,
    ) -> Result<Film, ProduceError> {
        dispatch(
            order,
            &world.store,
            "packs/scene-a",
            "films/scene-a/look-1",
            executor,
            &world.journal,
        )
        .await
    }

    /// The film dispatched unit by unit is the one made in one process, to
    /// the byte: the same parts, joined at the same seams.
    #[tokio::test]
    async fn a_film_dispatched_unit_by_unit_is_the_film_made_in_one_process() {
        let together = Order {
            bakes: 2,
            renders: 3,
            ..order((101, 155))
        };
        let world = World::new();
        let executor = HereExecutor::new(&together, &world);
        let film = dispatched(&together, &world, &executor)
            .await
            .expect("film");
        assert_eq!((film.frames, film.parts), (55, 6));
        let mut ran = executor.ran();
        ran.sort();
        assert_eq!(
            ran,
            [
                "bake:101-130",
                "bake:131-155",
                "join",
                "render:101-130/101-110",
                "render:101-130/111-120",
                "render:101-130/121-130",
                "render:131-155/131-140",
                "render:131-155/141-150",
                "render:131-155/151-155",
                "shared",
            ]
        );
        assert_eq!(executor.ran().last().map(String::as_str), Some("join"));

        let alone = World::new();
        let one = alone
            .made(&order((101, 155)), &Arc::new(Told::new()))
            .await
            .expect("film");
        assert_eq!(
            std::fs::read(world.at(&film.key)).expect("film"),
            std::fs::read(alone.at(&one.key)).expect("film")
        );
        assert_eq!(film.frames, one.frames);

        // Asked again: nothing is dispatched but the join, which finds the
        // film there and makes nothing.
        let again = HereExecutor::new(&together, &world);
        assert_eq!(
            dispatched(&together, &world, &again).await.expect("film"),
            film
        );
        assert_eq!(again.ran(), ["join"]);
    }

    /// A unit that crashes is dispatched again; one that fails for good is
    /// tried once and named — by what the unit itself wrote, under its
    /// attempt.
    #[tokio::test]
    async fn a_unit_s_own_word_on_its_failure_says_what_is_dispatched_next() {
        let world = World::new();
        let order = order((1, 30));
        let mut executor = HereExecutor::new(&order, &world);
        // The first render of 11-20 dies with its process.
        executor.crash = |unit, times| unit.to_string() == "render:1-30/11-20" && times == 1;
        let film = dispatched(&order, &world, &executor).await.expect("film");
        assert_eq!(film.frames, 30);
        let ran = executor.ran();
        let count = |unit: &str| ran.iter().filter(|u| *u == unit).count();
        assert_eq!(count("render:1-30/11-20"), 2, "{ran:?}");
        assert_eq!(count("render:1-30/21-30"), 1, "{ran:?}");
        let said = world.journal.text();
        assert!(said.contains("the process was killed"), "{said}");

        // A render that fails for good: tried once, named, no film.
        let world = World::new();
        let mut executor = HereExecutor::new(&order, &world);
        executor.host = || Told {
            render: Box::new(|frames, out| match frames.first {
                11 => Err(Failed::for_good("tiles the store lacks")),
                _ => segment(frames.frames(), out),
            }),
            ..Told::new()
        };
        let failed = dispatched(&order, &world, &executor).await;
        assert_eq!(missing(&failed.expect_err("a hole")), [(11, 20)]);
        assert_eq!(
            executor
                .ran()
                .iter()
                .filter(|u| *u == "render:1-30/11-20")
                .count(),
            1
        );
        assert!(world.journal.text().contains("tiles the store lacks"));
    }

    /// Going back: a part whose render finds its pack out of date has the
    /// pack baked anew — dispatched as `bake-again` — then is rendered again.
    #[tokio::test]
    async fn a_render_refused_for_its_pack_has_it_baked_again_then_renders() {
        let world = World::new();
        let order = order((1, 10));
        // The first render refuses its pack; every one after takes it.
        let refusing = HereExecutor {
            host: || Told {
                render: Box::new(|frames, out| {
                    let marker =
                        std::env::temp_dir().join(format!("tuile-renewed-{}", std::process::id()));
                    match std::fs::metadata(&marker) {
                        Ok(_) => segment(frames.frames(), out),
                        Err(_) => {
                            let _ = std::fs::write(&marker, b"");
                            Err(Failed::until_baked("tile 3/4/5 was renewed"))
                        }
                    }
                }),
                ..Told::new()
            },
            ..HereExecutor::new(&order, &world)
        };
        let marker = std::env::temp_dir().join(format!("tuile-renewed-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let film = dispatched(&order, &world, &refusing).await.expect("film");
        let _ = std::fs::remove_file(&marker);
        assert_eq!(film.frames, 10);
        let ran = refusing.ran();
        let at = |unit: &str| ran.iter().position(|u| u == unit);
        let renders: Vec<usize> = (0..ran.len())
            .filter(|i| ran[*i] == "render:1-10/1-10")
            .collect();
        assert_eq!(renders.len(), 2, "{ran:?}");
        assert!(at("bake:1-10") < Some(renders[0]), "{ran:?}");
        let again = at("bake-again:1-10").expect("baked again");
        assert!(renders[0] < again && again < renders[1], "{ran:?}");
        assert_eq!(ran.last().map(String::as_str), Some("join"));
        assert_eq!(ran.iter().filter(|u| u.starts_with("bake")).count(), 2);
    }

    /// The child side of the test below: this test binary run again as the
    /// unit process, by [`crate::executor::LocalProcess`]. Run on its own it
    /// does nothing.
    #[tokio::test]
    async fn unit_process() {
        let (Ok(unit), Ok(root)) = (
            std::env::var("TUILE_TEST_UNIT"),
            std::env::var("TUILE_TEST_STORE"),
        ) else {
            return;
        };
        let unit: Unit = unit.parse().expect("unit");
        let store = ObjectRunStore::local(Path::new(&root), Tuning::default()).expect("store");
        let attempt = std::env::var(ATTEMPT).ok();
        let order = Order {
            bakes: 2,
            renders: 2,
            ..order((1, 60))
        };
        let ended = run_unit(
            &order,
            &store,
            Arc::new(Told::new()),
            &Journal::default(),
            unit,
            attempt.as_deref(),
        )
        .await;
        if let Err(e) = ended {
            eprintln!("{unit}: {e}");
            std::process::exit(1);
        }
    }

    /// End to end on this machine: each unit a process of its own (this
    /// test binary, run as [`unit_process`]), the store a directory both
    /// sides share, the film joined by a unit too.
    #[tokio::test]
    async fn a_film_made_by_local_processes_one_a_unit() {
        let world = World::new();
        let together = Order {
            bakes: 2,
            renders: 2,
            step_timeout: Some(Duration::from_secs(120)),
            ..order((1, 60))
        };
        let this = std::env::current_exe().expect("this test binary");
        // `sh -c <script> <this> --unit <unit>`: the unit reaches the child
        // in its environment, the test harness taking no flag of ours.
        let executor = crate::executor::LocalProcess {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                "TUILE_TEST_UNIT=\"$2\" exec \"$0\" produce::tests::unit_process --exact --test-threads 1 >/dev/null".into(),
                this.to_string_lossy().into_owned(),
            ],
            env: vec![(
                "TUILE_TEST_STORE".into(),
                world.root.path().to_string_lossy().into_owned(),
            )],
        };
        let film = dispatch(
            &together,
            &world.store,
            "packs/scene-a",
            "films/scene-a/look-1",
            &executor,
            &world.journal,
        )
        .await
        .expect("film");
        assert_eq!((film.frames, film.parts), (60, 6));
        assert_eq!(
            concat::count_frames(&world.at(&film.key)).expect("film"),
            60
        );
        let alone = World::new();
        let one = alone
            .made(&order((1, 60)), &Arc::new(Told::new()))
            .await
            .expect("film");
        assert_eq!(
            std::fs::read(world.at(&film.key)).expect("film"),
            std::fs::read(alone.at(&one.key)).expect("film")
        );
    }

    /// A process that does not end in the time it is given is killed, and
    /// fails; one that exits badly fails, after being given its unit and its
    /// attempt.
    #[tokio::test]
    async fn a_local_unit_that_outlives_its_time_is_killed() {
        let unit = Unit::Shared;
        let sleeper = crate::executor::LocalProcess {
            program: "sh".into(),
            args: vec!["-c".into(), "exec sleep 30".into()],
            env: Vec::new(),
        };
        let began = std::time::Instant::now();
        let failed = sleeper
            .run(unit, "a-1", Some(Duration::from_millis(300)))
            .await
            .expect_err("killed");
        assert!(began.elapsed() < Duration::from_secs(10));
        assert!(failed.why.contains("killed"), "{}", failed.why);

        let bad = crate::executor::LocalProcess {
            program: "sh".into(),
            args: vec!["-c".into(), "[ \"$1\" = --unit ] && [ \"$2\" = shared ] && [ \"$TUILE_UNIT_ATTEMPT\" = a-2 ] && exit 7".into(), "sh".into()],
            env: Vec::new(),
        };
        let failed = bad.run(unit, "a-2", None).await.expect_err("exit 7");
        assert!(failed.why.contains('7'), "{}", failed.why);
        assert_eq!(failed.retry, Retry::Same);
    }
}
