// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

#![doc = include_str!("../README.md")]

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use image::ImageEncoder;

#[derive(Debug, thiserror::Error)]
pub enum TapeError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("mcap: {0}")]
    Mcap(#[from] mcap::McapError),
    #[error("not a camera path: {0}")]
    NotAPath(String),
    /// A channel this reader cannot decode.
    #[error("{topic} is encoded as {encoding}: {why}")]
    Undecodable {
        topic: String,
        encoding: String,
        why: String,
    },
    /// A time was asked of a tape that states no frame period, and none was
    /// given.
    #[error("this tape states no frame period, and none was given: it cannot be played on the wall clock")]
    NoPace,
    /// A pose was asked of a tape that is being written.
    #[error("a tape being recorded has no poses to read back")]
    NotReplaying,
}
pub mod follow;
pub mod message;
pub mod pace;
pub use pace::{Pace, Pose};
pub mod film;
pub mod path;
pub mod scan;
pub mod session;
pub mod timelapse;
pub mod travel;
pub mod waypoints;

/// The topic a tape states its frames' instants on: one message, a
/// versioned record (`{"version":1,"start_utc":…,"seconds_per_frame":…}`).
pub const CLOCK_TOPIC: &str = "/clock";
const CLOCK_SCHEMA: &str = "tuile.Clock";
const CLOCK_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "version":           {"type": "integer", "const": 1},
    "start_utc":         {"type": "number", "description": "the first frame's instant, Unix seconds UTC"},
    "seconds_per_frame": {"type": "number", "description": "the seconds between two frames' instants"}
  },
  "required": ["version", "start_utc", "seconds_per_frame"]
}"#;

/// The instants of a tape's frames: frame `n` (from 1) shows
/// `start_utc + (n − 1) · seconds_per_frame`. Written into the tape itself
/// ([`Tape::set_clock`]), on the same timeline as its cameras.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    pub start_utc: f64,
    pub seconds_per_frame: f64,
}

impl Clock {
    /// The instant frame `frame` (from 1) shows, Unix seconds UTC.
    pub fn instant(&self, frame: u32) -> f64 {
        self.start_utc + f64::from(frame.saturating_sub(1)) * self.seconds_per_frame
    }

    /// As a command line writes it: `<start>,<seconds a frame>`, the start
    /// an ISO 8601 UTC instant or Unix seconds.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (start, step) = text
            .split_once(',')
            .ok_or_else(|| format!("a clock is <start>,<seconds a frame>, not {text}"))?;
        let start_utc =
            timelapse::parse_utc(start).ok_or_else(|| format!("not an instant: {start}"))?;
        let seconds_per_frame: f64 = step
            .parse()
            .map_err(|_| format!("not seconds a frame: {step}"))?;
        if !(seconds_per_frame.is_finite() && seconds_per_frame >= 0.0) {
            return Err(format!("not seconds a frame: {step}"));
        }
        Ok(Self {
            start_utc,
            seconds_per_frame,
        })
    }

    /// `<start>,<seconds a frame>`, the start in Unix seconds: what
    /// [`Clock::parse`] reads back exactly.
    pub fn to_arg(&self) -> String {
        format!("{},{}", self.start_utc, self.seconds_per_frame)
    }

    fn to_json(self) -> String {
        format!(
            r#"{{"version":1,"start_utc":{},"seconds_per_frame":{}}}"#,
            self.start_utc, self.seconds_per_frame
        )
    }

    fn from_json(text: &str) -> Result<Self, TapeError> {
        let field = |name: &str| -> Result<f64, TapeError> {
            let key = format!("\"{name}\":");
            let at = text
                .find(&key)
                .ok_or_else(|| TapeError::NotAPath(format!("a clock without {name}: {text}")))?;
            let rest = &text[at + key.len()..];
            let end = rest.find([',', '}']).unwrap_or(rest.len());
            rest[..end].trim().parse().map_err(|_| {
                TapeError::NotAPath(format!("a clock's {name} is not a number: {text}"))
            })
        };
        if field("version")? != 1.0 {
            return Err(TapeError::NotAPath(format!(
                "a clock of another version: {text}"
            )));
        }
        Ok(Self {
            start_utc: field("start_utc")?,
            seconds_per_frame: field("seconds_per_frame")?,
        })
    }

    /// The clock the tape at `path` states, if it states one.
    pub fn of_tape(path: impl AsRef<Path>) -> Result<Option<Self>, TapeError> {
        let bytes = std::fs::read(path.as_ref())?;
        Self::in_tape(&bytes)
    }

    /// [`Clock::of_tape`], of a tape already in memory.
    pub fn in_tape(bytes: &[u8]) -> Result<Option<Self>, TapeError> {
        for message in mcap::MessageStream::new(bytes)? {
            let message = message?;
            if message.channel.topic == CLOCK_TOPIC {
                let text = message::Decoder::default().text(&message.channel, &message.data)?;
                return Self::from_json(&text).map(Some);
            }
        }
        Ok(None)
    }
}

/// The frame period a tape's bytes state, if they do: its metadata record,
/// read through the summary (the footer's index), not by streaming the data.
fn stated_pace(bytes: &[u8]) -> Result<Option<Pace>, TapeError> {
    let Some(summary) = mcap::Summary::read(bytes)? else {
        return Ok(None);
    };
    for index in &summary.metadata_indexes {
        if index.name != pace::PACE_RECORD {
            continue;
        }
        let record = mcap::read::metadata(bytes, index)?;
        let text = record.metadata.get(pace::PACE_KEY).ok_or_else(|| {
            TapeError::NotAPath(format!(
                "{} states no {}",
                pace::PACE_RECORD,
                pace::PACE_KEY
            ))
        })?;
        return Pace::from_text(text).map(Some).map_err(TapeError::NotAPath);
    }
    Ok(None)
}

/// One frame's camera. ECEF metres; `direction` and `up` are unit vectors;
/// `fovy` is the vertical field of view in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub position: [f64; 3],
    pub direction: [f64; 3],
    pub up: [f64; 3],
    pub fovy: f64,
}

/// A camera, and how many consecutive frames it was held for.
///
/// A viewer samples at its refresh rate, so a hand off the controls writes
/// sixty identical rows a second — 2599 of them at the head of the first real
/// recording, nearly half the file. Storing the run instead of the repeats
/// costs one integer and replays to the identical frame sequence, because
/// `hold` is a count of frames rather than a duration: nothing is resampled,
/// nothing is interpolated, and a replay is still frame-for-frame what was
/// flown.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Run {
    frame: Frame,
    hold: u32,
}

/// The ten `f64` columns, in the order they are written. Flat rather than
/// nested lists so the file opens cleanly in every tool that reads it.
const COLUMNS: [&str; 10] = [
    "position_x",
    "position_y",
    "position_z",
    "direction_x",
    "direction_y",
    "direction_z",
    "up_x",
    "up_y",
    "up_z",
    "fovy",
];

/// The topic the camera path is published on.
const CAMERA_TOPIC: &str = "/camera";

/// The schema name recorded alongside it.
const CAMERA_SCHEMA: &str = "tuile.Camera";

/// Frames are indexed, not timed, but a reader wants a clock. Sixty a second is
/// what a viewer runs at, so a path opened in any MCAP tool spans the wall time
/// it actually took to fly.
pub(crate) const NANOS_PER_FRAME: u64 = 1_000_000_000 / 60;

/// Enough for a reader to interpret the channel without asking anyone.
const CAMERA_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "position":  {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
    "direction": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
    "up":        {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
    "fovy":      {"type": "number"},
    "hold":      {"type": "integer", "description": "consecutive frames this camera was held for"}
  },
  "required": ["position", "direction", "up", "fovy"]
}"#;

/// How often the journal reaches the disk, in frames.
///
/// A session worth recording is usually one that ends badly, so what is lost
/// when it does has to be small. A few seconds of flying is a reasonable amount
/// to lose; a `write` per frame is not a reasonable amount to pay.
const BATCH: usize = 256;

/// The suffix of the crash journal that sits beside the MCAP file while a
/// recording is running. See [`Tape::recording`].
pub const JOURNAL_SUFFIX: &str = ".journal";

/// One run: ten little-endian `f64` then a little-endian `u32` hold. Fixed
/// width and no framing, which is what makes the journal readable at any byte
/// offset after a crash.
const JOURNAL_ROW: usize = COLUMNS.len() * 8 + 4;

fn journal_path(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(JOURNAL_SUFFIX);
    name.into()
}

/// A camera path being written, or being flown.
///
/// A struct around a private enum rather than a public one: the run-length
/// encoding is an implementation detail, and a host that could match on it
/// would be coupled to it.
pub struct Tape(Inner);

/// Recording carries an open MCAP writer and Replaying a vector of frames, and
/// the two differ in size by a wide margin. Boxed would move the writer to the
/// heap for no gain: a `Tape` is one per session and lives for its whole
/// duration, so the enum is never copied, never in an array, and the difference
/// costs a few hundred bytes once.
#[allow(clippy::large_enum_variant)]
enum Inner {
    Recording {
        /// Where the MCAP file goes, when it goes to one. Written into as
        /// the session runs, not at the end: an hour of frames does not fit
        /// in memory, and a trace whose value is highest when the process
        /// dies must already be on disk when it does. `None` for a tape kept
        /// in memory ([`Tape::in_memory`]), which has no disk to go to.
        destination: Option<std::path::PathBuf>,
        writer: mcap::Writer<Sink>,
        camera_channel: u16,
        /// Les canaux autres que celui de la caméra, par sujet, chacun
        /// déclaré au premier message écrit, et pas avant.
        ///
        /// Une tape de trajectoire n'écrit que des poses. Annoncer un canal
        /// d'images qu'elle n'utilisera jamais coûtait un second schéma dans
        /// le résumé, et donc un ordre d'itération à deux éléments — que
        /// `mcap` tire d'un `HashMap`. Avec un seul canal, l'ordre est celui
        /// qu'il y a, et le fichier est le même à chaque génération.
        channels: std::collections::BTreeMap<String, u16>,
        /// The crash journal: raw, append-only, readable at any byte offset.
        /// Camera only — it is what a replay needs, and it is the part that has
        /// to survive a kill. A tape in memory keeps none: what it would
        /// save goes with the process.
        journal: Option<BufWriter<File>>,
        pending: Vec<Run>,
        /// The run still being extended: the camera has not changed since it
        /// started, so its length is not known yet.
        open: Option<Run>,
        /// Frames accounted for, repeats included. Also the timeline: message
        /// timestamps are frame indices, so a camera and the picture it made
        /// carry the same stamp and no reader has to guess.
        written: u64,
        /// The bytes a tape in memory holds so far ([`Tape::held_bytes`]):
        /// counted by its sink as it grows. `None` for a tape on disk.
        held: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    },
    Replaying {
        frames: Vec<Frame>,
        at: usize,
        /// The frame period the tape states, if it does.
        pace: Option<Pace>,
        /// Its messages under [`CARRIED_PREFIX`], in the tape's order.
        carried: Vec<Carried>,
    },
}

/// The topics a tape carries into the session it is flown in: the flight
/// as composed (`/flight/segments`, `/flight/frame`), which a session
/// recorded from the tape keeps beside the cameras it actually flew.
pub const CARRIED_PREFIX: &str = "/flight/";

/// A JSON message of a tape that a session flying it writes again, as it
/// was: see [`Tape::carried`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    pub topic: String,
    /// The schema's name, `tuile.FlightFrame` say.
    pub schema: String,
    /// The schema itself, a JSON schema.
    pub json_schema: String,
    /// The message.
    pub json: String,
}

/// A writer whose bytes depend only on what is written, not on when.
///
/// # The unordered part, and why it is not fixed here
///
/// `mcap` builds its summary section from `HashMap<u16, _>` and writes the
/// repeated schema and channel records in iteration order — which Rust
/// randomises per process. Two tapes generated from the same six parameters
/// therefore differed in their last 1300 bytes: in one, `tuile.Camera` came
/// first; in the other, `foxglove.CompressedImage` did. The 121808 bytes of
/// poses before them were identical.
///
/// The cost was real. A bake names its pack after a digest that includes the
/// tape, so the same scene baked twice landed under two different names —
/// measured on 16 September 2026, when a Cloud Run bake announced
/// `05274f175b83df6a` for the trajectory a local bake had called
/// `fb45fe68fb26e559`.
///
/// The fix belongs upstream and is two lines — sort `all_schemas` and
/// `all_channels` by id before writing them (`mcap-0.25.0/src/write.rs:1298`
/// and `:1312`). Dropping the repetition instead would make the file
/// deterministic by making it poorer: a reader that seeks to the summary could
/// no longer learn the schemas without streaming the data section.
///
/// So the records stay, and the ambiguity is removed at the other end: a tape
/// declares a channel when it first writes to one (see [`Tape::push_image`]),
/// and once the writer has closed the file [`canonical_summary`] puts the
/// summary's schema and channel records in id order. A tape of several
/// channels — a scenario's, with its flight beside its cameras — is then the
/// same bytes every time it is written; a tape of one channel is unchanged.
fn deterministic_writer<W: std::io::Write + std::io::Seek>(
    w: W,
) -> Result<mcap::Writer<W>, TapeError> {
    Ok(mcap::Writer::new(w)?)
}

/// A writer whose chunks any reader opens.
///
/// `mcap` compresses its chunks with zstd wherever that is built, and zstd
/// is C: a page's module has none, and refuses such a file with
/// "unsupported compression". A tape a page records in memory
/// ([`Tape::in_memory`]) is read by a page too, so its chunks go out as
/// they are. What is lost is small: the pictures are JPEG already, and the
/// records beside them are a few hundred bytes a frame. A tape on disk —
/// a trajectory, a desktop's session or trace — keeps
/// [`deterministic_writer`] and its compression: a bake names its pack
/// after a digest of a trajectory, and its bytes must not move.
fn portable_writer<W: std::io::Write + std::io::Seek>(w: W) -> Result<mcap::Writer<W>, TapeError> {
    let options = mcap::WriteOptions::default().compression(None);
    Ok(mcap::Writer::with_options(w, options)?)
}

/// Where a recording's bytes go: a file on disk, or a buffer in memory.
///
/// One type rather than a generic `Tape<W>`, so a host holds a `Tape`
/// whatever it records into — and a page, which has no file, records into
/// memory and hands the bytes on ([`Tape::finish_in_memory`]).
enum Sink {
    File(BufWriter<File>),
    /// The buffer, and how long it is so far, for [`Tape::held_bytes`] to
    /// read while the writer owns the sink.
    Memory(
        std::io::Cursor<Vec<u8>>,
        std::sync::Arc<std::sync::atomic::AtomicU64>,
    ),
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::File(f) => f.write(buf),
            Self::Memory(m, held) => {
                let wrote = m.write(buf)?;
                held.store(
                    m.get_ref().len() as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
                Ok(wrote)
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::File(f) => f.flush(),
            Self::Memory(m, _) => m.flush(),
        }
    }
}

impl std::io::Seek for Sink {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(f) => f.seek(pos),
            Self::Memory(m, _) => m.seek(pos),
        }
    }
}

impl Tape {
    /// Whether this tape is being written rather than flown.
    pub fn is_recording(&self) -> bool {
        matches!(self.0, Inner::Recording { .. })
    }

    /// Whether this tape is written in memory ([`Tape::in_memory`]): closed
    /// with [`Tape::finish_in_memory`], which gives the bytes back.
    pub fn is_in_memory(&self) -> bool {
        matches!(
            &self.0,
            Inner::Recording {
                destination: None,
                ..
            }
        )
    }

    /// Opens a path for writing, truncating anything already there.
    ///
    /// # Surviving a bad ending
    ///
    /// An MCAP file ends with a summary and a footer, and a writer killed before
    /// [`Tape::finish`] leaves a file most readers will refuse. That is the
    /// opposite of what a recording is for: the sessions worth recording are the
    /// ones that crash.
    ///
    /// So the frames go first to a journal beside the destination — ten
    /// little-endian `f64` per frame, no header, no framing — which is readable
    /// at any byte offset by construction, and is converted to MCAP on the
    /// way out. Kill the process at any moment and
    /// [`Tape::recover`] still yields every frame that reached the disk.
    pub fn recording(path: impl AsRef<Path>) -> Result<Self, TapeError> {
        let destination = path.as_ref().to_path_buf();
        let writer = deterministic_writer(Sink::File(BufWriter::new(File::create(&destination)?)))?;
        let journal = BufWriter::new(File::create(journal_path(&destination))?);
        Self::opened(writer, Some(destination), Some(journal), None)
    }

    /// A session recorded in memory, for a host with no file to record
    /// into: a page. [`Tape::finish_in_memory`] gives the bytes of the
    /// finished MCAP back, for the host to hand on — a download, a
    /// message. Its chunks are not compressed (`portable_writer`), so a
    /// page's reader, which has no zstd, opens them.
    ///
    /// No journal: there is no disk for one, and what a kill would lose is
    /// the page itself. A page records minutes, not hours — a session at a
    /// few pictures a second is some twenty megabytes a minute — and holds
    /// them as a `Vec<u8>` that grows as the session runs: a host bounds it
    /// by [`Tape::held_bytes`].
    pub fn in_memory() -> Result<Self, TapeError> {
        let held = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let sink = Sink::Memory(std::io::Cursor::new(Vec::new()), held.clone());
        Self::opened(portable_writer(sink)?, None, None, Some(held))
    }

    /// The bytes a tape in memory ([`Tape::in_memory`]) holds so far, as
    /// its buffer has grown: what a host bounds a recording by. The chunk
    /// being filled is not in it yet, so the tape holds up to one chunk
    /// more. `None` for a tape on disk, or one flown.
    pub fn held_bytes(&self) -> Option<u64> {
        match &self.0 {
            Inner::Recording {
                held: Some(held), ..
            } => Some(held.load(std::sync::atomic::Ordering::Relaxed)),
            _ => None,
        }
    }

    fn opened(
        mut writer: mcap::Writer<Sink>,
        destination: Option<std::path::PathBuf>,
        journal: Option<BufWriter<File>>,
        held: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    ) -> Result<Self, TapeError> {
        let camera_schema =
            writer.add_schema(CAMERA_SCHEMA, "jsonschema", CAMERA_JSON_SCHEMA.as_bytes())?;
        let camera_channel = writer.add_channel(
            camera_schema,
            CAMERA_TOPIC,
            "json",
            &std::collections::BTreeMap::new(),
        )?;
        Ok(Self(Inner::Recording {
            journal,
            destination,
            writer,
            camera_channel,
            // Déclarés au premier usage, pas d'avance : voir `push_image`.
            channels: std::collections::BTreeMap::new(),
            pending: Vec::with_capacity(BATCH),
            open: None,
            written: 0,
            held,
        }))
    }

    /// Turns an abandoned journal into the MCAP file it was going to become.
    ///
    /// Returns how many whole frames were salvaged. A journal truncated
    /// mid-frame — the process died between two `write` calls — loses only that
    /// last partial frame.
    pub fn recover(journal: impl AsRef<Path>, into: impl AsRef<Path>) -> Result<u64, TapeError> {
        let bytes = std::fs::read(journal.as_ref())?;
        let runs: Vec<Run> = bytes
            .as_chunks::<JOURNAL_ROW>()
            .0
            .iter()
            .map(|row| {
                let at = |n: usize| {
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&row[n * 8..n * 8 + 8]);
                    f64::from_le_bytes(b)
                };
                let mut h = [0u8; 4];
                h.copy_from_slice(&row[COLUMNS.len() * 8..]);
                Run {
                    frame: Frame {
                        position: [at(0), at(1), at(2)],
                        direction: [at(3), at(4), at(5)],
                        up: [at(6), at(7), at(8)],
                        fovy: at(9),
                    },
                    hold: u32::from_le_bytes(h),
                }
            })
            .collect();
        let frames: u64 = runs.iter().map(|r| u64::from(r.hold)).sum();
        write_mcap(into.as_ref(), &runs)?;
        Ok(frames)
    }

    /// Reads a whole path into memory. A path is small — a camera per run,
    /// so an hour at sixty frames a second is under twenty megabytes — and
    /// having it all up front means a replay never stalls on IO and so never
    /// perturbs the thing it is measuring.
    pub fn replaying(path: impl AsRef<Path>) -> Result<Self, TapeError> {
        let bytes = std::fs::read(path.as_ref())?;
        Self::replaying_bytes(&bytes).map_err(|e| match e {
            TapeError::NotAPath(why) => {
                TapeError::NotAPath(format!("{}: {why}", path.as_ref().display()))
            }
            other => other,
        })
    }

    /// [`Tape::replaying`], from the bytes of a tape already in memory: one
    /// a page was handed, say, which has no path to read it from.
    pub fn replaying_bytes(bytes: &[u8]) -> Result<Self, TapeError> {
        let mut frames = Vec::new();
        let mut carried = Vec::new();
        let mut decoder = message::Decoder::default();
        for message in mcap::MessageStream::new(bytes)? {
            let message = message?;
            if message.channel.topic.starts_with(CARRIED_PREFIX) {
                carried.push(carried_of(&mut decoder, &message)?);
                continue;
            }
            if message.channel.topic != CAMERA_TOPIC {
                continue;
            }
            let text = decoder.text(&message.channel, &message.data)?;
            let (frame, hold) = parse_camera(&text)?;
            // `hold` is a count of frames, never a duration: nothing is
            // resampled and nothing is interpolated, so a replay is
            // frame-for-frame what was flown.
            frames.extend(std::iter::repeat_n(frame, hold.max(1) as usize));
        }
        if frames.is_empty() {
            return Err(TapeError::NotAPath(format!(
                "the tape carries no {CAMERA_TOPIC} messages"
            )));
        }
        Ok(Self(Inner::Replaying {
            frames,
            at: 0,
            pace: stated_pace(bytes)?,
            carried,
        }))
    }

    /// The messages of a tape being replayed that a session flying it
    /// writes again: every message on a topic under [`CARRIED_PREFIX`], in
    /// the tape's order. Empty while recording, and for a tape with none.
    pub fn carried(&self) -> &[Carried] {
        match &self.0 {
            Inner::Replaying { carried, .. } => carried,
            Inner::Recording { .. } => &[],
        }
    }

    /// Writes `messages` — another tape's [`Tape::carried`] — as they were,
    /// on the frame whose camera was pushed last ([`Tape::push_json`]).
    pub fn push_carried(&mut self, messages: &[Carried]) {
        for m in messages {
            self.push_json(&m.topic, &m.schema, &m.json_schema, &m.json);
        }
    }

    /// Appends one frame. Buffered; see [`Tape::finish`].
    pub fn push(&mut self, frame: Frame) {
        let Inner::Recording {
            writer,
            camera_channel,
            journal,
            pending,
            open,
            written,
            ..
        } = &mut self.0
        else {
            return;
        };
        // A camera that has not moved extends the run it is already in. Bitwise
        // equality on purpose: anything looser would coalesce two genuinely
        // different views and quietly rewrite the path.
        match open {
            Some(run) if run.frame == frame && run.hold < u32::MAX => {
                run.hold += 1;
                *written += 1;
                return;
            }
            _ => {}
        }
        if let Some(finished) = open.replace(Run { frame, hold: 1 }) {
            // The run is closed, so its length is known and it can go out. Its
            // timestamp is the frame it *started* on, which is what makes a
            // camera line up with the picture taken under it.
            let started = *written - u64::from(finished.hold);
            if let Err(e) = write_camera(writer, *camera_channel, &finished, started) {
                tracing::error!("cannot write the camera path: {e}");
            }
            pending.push(finished);
        }
        *written += 1;
        if pending.len() >= BATCH {
            if let Some(journal) = journal.as_mut() {
                if let Err(e) = write_journal(journal, pending) {
                    tracing::error!("cannot write the camera journal: {e}");
                }
            }
            pending.clear();
        }
    }

    /// States the instants of the tape's frames: one record on
    /// [`CLOCK_TOPIC`], before or after its cameras.
    pub fn set_clock(&mut self, clock: Clock) -> Result<(), TapeError> {
        let Inner::Recording { writer, .. } = &mut self.0 else {
            return Ok(());
        };
        let schema = writer.add_schema(CLOCK_SCHEMA, "jsonschema", CLOCK_JSON_SCHEMA.as_bytes())?;
        let channel = writer.add_channel(
            schema,
            CLOCK_TOPIC,
            "json",
            &std::collections::BTreeMap::new(),
        )?;
        writer.write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id: channel,
                sequence: 0,
                log_time: 0,
                publish_time: 0,
            },
            Clock::to_json(clock).as_bytes(),
        )?;
        Ok(())
    }

    /// States the wall time one frame lasts, as one metadata record
    /// ([`pace::PACE_RECORD`]). Nothing else in the tape changes, and a tape
    /// that never calls this is byte for byte what it was.
    pub fn set_pace(&mut self, pace: Pace) -> Result<(), TapeError> {
        let Inner::Recording { writer, .. } = &mut self.0 else {
            return Ok(());
        };
        writer.write_metadata(&mcap::records::Metadata {
            name: pace::PACE_RECORD.to_owned(),
            metadata: std::collections::BTreeMap::from([(
                pace::PACE_KEY.to_owned(),
                pace.to_text(),
            )]),
        })?;
        Ok(())
    }

    /// The frame period a tape being replayed states, if it states one.
    pub fn pace(&self) -> Option<Pace> {
        match &self.0 {
            Inner::Replaying { pace, .. } => *pace,
            Inner::Recording { .. } => None,
        }
    }

    /// The period a wall-clock playback uses: the tape's own when it states
    /// one, else `given`; else the tape is refused ([`TapeError::NoPace`]).
    /// Nothing is assumed.
    pub fn pace_or(&self, given: Option<Pace>) -> Result<Pace, TapeError> {
        self.pace().or(given).ok_or(TapeError::NoPace)
    }

    /// The camera `seconds` into a replay on the wall clock, interpolated
    /// between frames ([`pace::pose_at`]), and whether the tape is over. The
    /// period is the tape's, or `given` when it states none.
    pub fn pose_at(&self, seconds: f64, given: Option<Pace>) -> Result<Pose, TapeError> {
        let pace = self.pace_or(given)?;
        let Inner::Replaying { frames, .. } = &self.0 else {
            return Err(TapeError::NotReplaying);
        };
        Ok(pace::pose_at(frames, pace, seconds))
    }

    /// How long a replay lasts on the wall clock: its last frame is shown
    /// at this time, seconds. The period is the tape's, or `given`.
    pub fn duration_s(&self, given: Option<Pace>) -> Result<f64, TapeError> {
        let pace = self.pace_or(given)?;
        let Inner::Replaying { frames, .. } = &self.0 else {
            return Err(TapeError::NotReplaying);
        };
        Ok(pace.time_of(frames.len() as u64 - 1))
    }

    /// Appends the picture that frame produced.
    ///
    /// `rgba` is tightly packed RGBA8, `width * height * 4` long — a readback
    /// straight from the render target. It goes into the **same** file as the
    /// camera, on the same timeline: two files would be two clocks, and nothing
    /// could then say which picture went with which pose, which is the only
    /// question a trace exists to answer.
    ///
    /// PNG rather than raw. A trace is minutes of frames and raw RGBA is a
    /// megabyte each; a globe is mostly smooth ground and compresses hard. The
    /// encode is the cost, and it is paid on whatever thread calls this — a
    /// caller recording every frame of a live session should hand it every
    /// *n*th, and one recording a headless run should hand it all of them.
    ///
    /// Silent on failure, by design: a trace that killed the session it was
    /// observing would be worse than no trace. Failures are logged.
    pub fn push_image(&mut self, rgba: &[u8], width: u32, height: u32) {
        self.push_image_on(IMAGE_TOPIC, rgba, width, height);
    }

    /// [`Tape::push_image`], on a topic of the caller's: one per eye of a
    /// stereo pair, say, each beside the others on the same timeline.
    pub fn push_image_on(&mut self, topic: &str, rgba: &[u8], width: u32, height: u32) {
        let Some((writer, channel, frame_index)) =
            self.channel_for(topic, IMAGE_SCHEMA, IMAGE_JSON_SCHEMA)
        else {
            return;
        };
        if let Err(e) = write_image(writer, channel, rgba, width, height, frame_index) {
            tracing::error!("cannot write a trace frame: {e}");
        }
    }

    /// Appends a JSON document of the caller's to `topic`, on the frame whose
    /// camera was pushed last — what a session observed of that frame, say,
    /// beside the camera and the picture. `schema` names the document's
    /// shape and `json_schema` states it, once, when the channel is declared.
    ///
    /// Silent on failure like [`Tape::push_image`]: failures are logged.
    pub fn push_json(&mut self, topic: &str, schema: &str, json_schema: &str, json: &str) {
        let Some((writer, channel, frame_index)) = self.channel_for(topic, schema, json_schema)
        else {
            return;
        };
        let stamp = frame_index * NANOS_PER_FRAME;
        let written = writer.write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id: channel,
                sequence: frame_index as u32,
                log_time: stamp,
                publish_time: stamp,
            },
            json.as_bytes(),
        );
        if let Err(e) = written {
            tracing::error!("cannot write to {topic}: {e}");
        }
    }

    /// The writer, the channel of `topic` — declared now if this is its
    /// first message — and the frame a message written now belongs to.
    /// `None` on a replay, or when the channel cannot be declared.
    pub(crate) fn channel_for(
        &mut self,
        topic: &str,
        schema: &str,
        json_schema: &str,
    ) -> Option<(&mut mcap::Writer<Sink>, u16, u64)> {
        let Inner::Recording {
            writer,
            channels,
            written,
            ..
        } = &mut self.0
        else {
            return None;
        };
        // `written` counts frames *pushed*, and a host pushes the camera before
        // what it observed under it — so the message belongs to the frame just
        // closed, not the one about to open. Stamping with `written` put every
        // image one frame late: invisible standing still, and exactly wrong in
        // the fast movement a trace is opened to explain. A test holds this.
        let frame_index = written.saturating_sub(1);
        // Le canal naît ici, au premier message. MCAP autorise un schéma et
        // un canal à apparaître n'importe où dans la section de données, tant
        // que c'est avant le premier message qui s'y réfère.
        let channel = match channels.get(topic) {
            Some(id) => *id,
            None => {
                let declared = writer
                    .add_schema(schema, "jsonschema", json_schema.as_bytes())
                    .and_then(|schema| {
                        writer.add_channel(
                            schema,
                            topic,
                            "json",
                            &std::collections::BTreeMap::new(),
                        )
                    });
                match declared {
                    Ok(id) => {
                        channels.insert(topic.to_owned(), id);
                        id
                    }
                    Err(e) => {
                        tracing::error!("cannot declare the channel {topic}: {e}");
                        return None;
                    }
                }
            }
        };
        Some((writer, channel, frame_index))
    }

    /// The next recorded frame, or `None` at the end of the path.
    pub fn next_frame(&mut self) -> Option<Frame> {
        let Inner::Replaying { frames, at, .. } = &mut self.0 else {
            return None;
        };
        let frame = frames.get(*at).copied()?;
        *at += 1;
        Some(frame)
    }

    /// The recorded frame `k` frames after the one [`Self::next_frame`]
    /// returned last (`k = 1` is the next one), without flying to it: the
    /// known future a replay announces. `None` past the end, and while
    /// recording.
    pub fn peek(&self, k: usize) -> Option<Frame> {
        let Inner::Replaying { frames, at, .. } = &self.0 else {
            return None;
        };
        frames.get((*at + k).checked_sub(1)?).copied()
    }

    /// How far a replay has got, as `(flown, total)`.
    pub fn progress(&self) -> (usize, usize) {
        match &self.0 {
            Inner::Replaying { frames, at, .. } => (*at, frames.len()),
            Inner::Recording { written, .. } => {
                let n = *written as usize;
                (n, n)
            }
        }
    }

    /// Writes what is buffered and closes the file. Returns how many frames the
    /// path holds.
    ///
    /// Consuming, because an MCAP file without its footer is one most readers
    /// refuse — leaving that to a `Drop` that cannot report failure would make a
    /// truncated path look like a short one.
    pub fn finish(self) -> Result<u64, TapeError> {
        self.close().map(|(frames, _)| frames)
    }

    /// [`Tape::finish`] for a tape written in memory ([`Tape::in_memory`]):
    /// how many frames it holds, and the bytes of the finished MCAP file,
    /// which read back as any tape does ([`Tape::replaying_bytes`],
    /// [`session::read_bytes`]). A tape on disk is finished with
    /// [`Tape::finish`], and is refused here rather than read back whole.
    pub fn finish_in_memory(self) -> Result<(u64, Vec<u8>), TapeError> {
        if !self.is_in_memory() {
            return Err(TapeError::NotAPath(
                "not a tape in memory: finish it with finish()".into(),
            ));
        }
        match self.close()? {
            (frames, Some(Sink::Memory(buffer, _))) => Ok((frames, buffer.into_inner())),
            (frames, _) => Ok((frames, Vec::new())),
        }
    }

    /// Writes what is buffered and closes the sink: the frames written, and
    /// the sink itself when there was one to write into.
    fn close(self) -> Result<(u64, Option<Sink>), TapeError> {
        match self.0 {
            Inner::Replaying { frames, .. } => Ok((frames.len() as u64, None)),
            Inner::Recording {
                destination,
                mut writer,
                camera_channel,
                journal,
                mut pending,
                open,
                written,
                ..
            } => {
                if let Some(last) = open {
                    let started = written - u64::from(last.hold);
                    write_camera(&mut writer, camera_channel, &last, started)?;
                    pending.push(last);
                }
                if let Some(mut journal) = journal {
                    if !pending.is_empty() {
                        write_journal(&mut journal, &pending)?;
                    }
                    journal.flush()?;
                    drop(journal);
                }
                // The summary and footer, which is what makes the file readable
                // by anything that is not a streaming reader.
                writer.finish()?;
                let sink = match writer.into_inner() {
                    // The file is written and flushed; closed before its
                    // summary is put in order.
                    Sink::File(mut file) => {
                        file.flush()?;
                        drop(file);
                        None
                    }
                    memory => Some(memory),
                };
                if let Some(destination) = &destination {
                    canonical_summary(destination)?;
                }
                // Only once the file is complete on disk: a failure above leaves
                // the journal in place, which is the whole point of having one.
                if let Some(destination) = destination {
                    let _ = std::fs::remove_file(journal_path(&destination));
                }
                Ok((written, sink))
            }
        }
    }
}

/// A message of a tape as [`Carried`]: its topic, its schema's name and
/// JSON schema, and its JSON. A stored session's channel carries a protobuf
/// schema, which a JSON tape cannot take: what is carried then says only
/// that the message is an object.
fn carried_of(
    decoder: &mut message::Decoder,
    message: &mcap::Message<'_>,
) -> Result<Carried, TapeError> {
    let topic = &message.channel.topic;
    let json = decoder.text(&message.channel, &message.data)?.into_owned();
    let (schema, json_schema) = match &message.channel.schema {
        Some(s) if s.encoding == "jsonschema" => (
            s.name.clone(),
            String::from_utf8(s.data.to_vec()).map_err(|e| {
                TapeError::NotAPath(format!("{topic}: its schema is not utf-8: {e}"))
            })?,
        ),
        Some(s) => (s.name.clone(), r#"{"type":"object"}"#.to_owned()),
        None => {
            return Err(TapeError::NotAPath(format!("{topic} has no schema")));
        }
    };
    Ok(Carried {
        topic: topic.clone(),
        schema,
        json_schema,
        json,
    })
}

/// The footer record: opcode, length, `summary_start`, `summary_offset_start`
/// and `summary_crc` (MCAP's own layout).
const FOOTER_LEN: usize = 1 + 8 + 8 + 8 + 4;
/// The magic that closes an MCAP file.
const MAGIC_LEN: usize = 8;
const OP_FOOTER: u8 = 0x02;
const OP_SCHEMA: u8 = 0x03;
const OP_CHANNEL: u8 = 0x04;

/// Puts the schema and channel records of the closed MCAP file at `path`'s
/// summary section in id order, and its footer's checksum after them.
///
/// `mcap` 0.25 lists them in a `HashMap`'s order, which differs from one
/// writer to the next: a file of more than one channel was not the same
/// bytes twice (see [`deterministic_writer`]). The records are only
/// permuted within their group, so every offset the summary states stays
/// true; a file whose order is already that one is not written to. Only the
/// summary section and the footer are read, never the data.
fn canonical_summary(path: &Path) -> Result<(), TapeError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let len = file.metadata()?.len();
    let tail = (FOOTER_LEN + MAGIC_LEN) as u64;
    if len < tail {
        return Ok(());
    }
    let footer_at = len - tail;
    let mut footer = [0u8; FOOTER_LEN];
    file.seek(SeekFrom::Start(footer_at))?;
    file.read_exact(&mut footer)?;
    if footer[0] != OP_FOOTER {
        return Err(TapeError::NotAPath(format!(
            "{}: no footer where one closes the file",
            path.display()
        )));
    }
    let summary_start = le_u64(&footer[9..17]);
    let stated_crc = u32::from_le_bytes([footer[25], footer[26], footer[27], footer[28]]);
    if summary_start == 0 || summary_start > footer_at {
        return Ok(());
    }
    let mut summary = vec![0u8; (footer_at - summary_start) as usize];
    file.seek(SeekFrom::Start(summary_start))?;
    file.read_exact(&mut summary)?;
    if !sort_schemas_and_channels(&mut summary)? {
        return Ok(());
    }
    file.seek(SeekFrom::Start(summary_start))?;
    file.write_all(&summary)?;
    // The checksum runs from the summary's start through the footer's
    // `summary_offset_start`; a writer that computed none wrote 0.
    if stated_crc != 0 {
        let mut hasher = Crc32::default();
        hasher.update(&summary);
        hasher.update(&footer[..25]);
        file.seek(SeekFrom::Start(footer_at + 25))?;
        file.write_all(&hasher.finish().to_le_bytes())?;
    }
    file.flush()?;
    Ok(())
}

fn le_u64(bytes: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(b)
}

/// Sorts each run of consecutive schema records, and each of channel
/// records, of the summary section `summary` by their id (the first two
/// bytes of either body), in place. Says whether anything moved.
fn sort_schemas_and_channels(summary: &mut [u8]) -> Result<bool, TapeError> {
    // Every record's (opcode, start, end), in order.
    let mut records = Vec::new();
    let mut at = 0usize;
    while at < summary.len() {
        if at + 9 > summary.len() {
            return Err(TapeError::NotAPath("a summary record is cut short".into()));
        }
        let body = usize::try_from(le_u64(&summary[at + 1..at + 9]))
            .map_err(|_| TapeError::NotAPath("a summary record too long".into()))?;
        let end = at
            .checked_add(9)
            .and_then(|a| a.checked_add(body))
            .filter(|&end| end <= summary.len())
            .ok_or_else(|| TapeError::NotAPath("a summary record runs past it".into()))?;
        if body < 2 && matches!(summary[at], OP_SCHEMA | OP_CHANNEL) {
            return Err(TapeError::NotAPath(
                "a schema or channel without an id".into(),
            ));
        }
        records.push((summary[at], at, end));
        at = end;
    }
    let mut moved = false;
    let mut i = 0;
    while i < records.len() {
        let op = records[i].0;
        let mut j = i + 1;
        while j < records.len() && records[j].0 == op {
            j += 1;
        }
        if matches!(op, OP_SCHEMA | OP_CHANNEL) && j - i > 1 {
            let (start, end) = (records[i].1, records[j - 1].2);
            let id =
                |r: &(u8, usize, usize)| u16::from_le_bytes([summary[r.1 + 9], summary[r.1 + 10]]);
            let mut group: Vec<(u16, Vec<u8>)> = records[i..j]
                .iter()
                .map(|r| (id(r), summary[r.1..r.2].to_vec()))
                .collect();
            group.sort_by_key(|(key, _)| *key);
            let sorted: Vec<u8> = group.into_iter().flat_map(|(_, bytes)| bytes).collect();
            if sorted[..] != summary[start..end] {
                summary[start..end].copy_from_slice(&sorted);
                moved = true;
            }
        }
        i = j;
    }
    Ok(moved)
}

/// CRC-32 (IEEE 802.3, reflected, polynomial `0xEDB88320`), the checksum
/// MCAP states its sections with. Bitwise: it runs over a summary section
/// once a file, a few kilobytes.
#[derive(Debug)]
struct Crc32(u32);

impl Default for Crc32 {
    fn default() -> Self {
        Self(0xFFFF_FFFF)
    }
}

impl Crc32 {
    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (self.0 & 1).wrapping_neg();
                self.0 = (self.0 >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }

    fn finish(&self) -> u32 {
        !self.0
    }
}

/// Appends frames to the crash journal and gets them to the disk.
fn write_journal(out: &mut BufWriter<File>, runs: &[Run]) -> Result<(), TapeError> {
    let mut row = [0u8; JOURNAL_ROW];
    for run in runs {
        let frame = &run.frame;
        let values = [
            frame.position[0],
            frame.position[1],
            frame.position[2],
            frame.direction[0],
            frame.direction[1],
            frame.direction[2],
            frame.up[0],
            frame.up[1],
            frame.up[2],
            frame.fovy,
        ];
        for (n, value) in values.iter().enumerate() {
            row[n * 8..n * 8 + 8].copy_from_slice(&value.to_le_bytes());
        }
        row[COLUMNS.len() * 8..].copy_from_slice(&run.hold.to_le_bytes());
        out.write_all(&row)?;
    }
    // Past the process's own buffer, so a kill -9 does not take it with it.
    out.flush()?;
    Ok(())
}

/// Reads one camera message.
///
/// Hand-parsed rather than pulled through a JSON crate: the document is written
/// by [`write_mcap`] a few lines up and has exactly five keys, so a dependency
/// here would buy nothing but a build. A malformed message is a stated error,
/// never a silently dropped frame — a replay that quietly skips part of a path
/// is worse than one that refuses to start.
fn parse_camera(text: &str) -> Result<(Frame, u32), TapeError> {
    let bad = |what: &str| TapeError::NotAPath(format!("camera message has no {what}: {text}"));
    let after = |key: &str| -> Option<&str> {
        let at = text.find(&format!("\"{key}\":"))?;
        Some(&text[at + key.len() + 3..])
    };
    let triple = |key: &str| -> Option<[f64; 3]> {
        let rest = after(key)?;
        let inner = rest.strip_prefix('[')?;
        let end = inner.find(']')?;
        let mut out = [0.0; 3];
        for (slot, part) in out.iter_mut().zip(inner[..end].split(',')) {
            *slot = part.trim().parse().ok()?;
        }
        Some(out)
    };
    let scalar = |key: &str| -> Option<f64> {
        let rest = after(key)?;
        let end = rest.find([',', '}']).unwrap_or(rest.len());
        rest[..end].trim().parse().ok()
    };
    Ok((
        Frame {
            position: triple("position").ok_or_else(|| bad("position"))?,
            direction: triple("direction").ok_or_else(|| bad("direction"))?,
            up: triple("up").ok_or_else(|| bad("up"))?,
            fovy: scalar("fovy").ok_or_else(|| bad("fovy"))?,
        },
        // Absent in a path written before run lengths existed: one frame each,
        // which is exactly what those rows were.
        scalar("hold").map_or(1, |h| h as u32),
    ))
}

/// The topic the rendered frames are published on.
pub const IMAGE_TOPIC: &str = "/frame";

/// Foxglove's own name for it, so any MCAP viewer shows the pictures without
/// being taught anything.
pub(crate) const IMAGE_SCHEMA: &str = "foxglove.CompressedImage";

pub(crate) const IMAGE_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "timestamp": {"type": "object", "properties": {"sec": {"type": "integer"}, "nsec": {"type": "integer"}}},
    "frame_id":  {"type": "string"},
    "data":      {"type": "string", "contentEncoding": "base64"},
    "format":    {"type": "string"}
  },
  "required": ["data", "format"]
}"#;

/// Writes one closed run of camera to the path channel.
///
/// `started` is the frame the run began on, so a camera and the picture taken
/// under it carry the same stamp. Stamping with the frame it *ended* on would
/// put every pose one run late, which is invisible in a still session and
/// exactly wrong in the fast movement a trace is opened to explain.
fn write_camera<W: std::io::Write + std::io::Seek>(
    writer: &mut mcap::Writer<W>,
    channel: u16,
    run: &Run,
    started: u64,
) -> Result<(), TapeError> {
    let f = &run.frame;
    // Rust's shortest round-trip formatting, which is exact for `f64`: the
    // values come back bit-identical, and a globe at a metre of altitude does
    // not survive anything less.
    let json = format!(
        r#"{{"position":[{},{},{}],"direction":[{},{},{}],"up":[{},{},{}],"fovy":{},"hold":{}}}"#,
        f.position[0],
        f.position[1],
        f.position[2],
        f.direction[0],
        f.direction[1],
        f.direction[2],
        f.up[0],
        f.up[1],
        f.up[2],
        f.fovy,
        run.hold,
    );
    let stamp = started * NANOS_PER_FRAME;
    writer.write_to_known_channel(
        &mcap::records::MessageHeader {
            channel_id: channel,
            sequence: started as u32,
            log_time: stamp,
            publish_time: stamp,
        },
        json.as_bytes(),
    )?;
    Ok(())
}

/// One message of a tape, as it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub topic: String,
    /// The frame's instant on the tape's timeline, nanoseconds.
    pub log_time: u64,
    pub data: Vec<u8>,
}

/// Every message of the tape at `path`, by instant and, within one instant,
/// by topic — each channel's own in the order it was written.
///
/// What two tapes are compared by. The container is not: `mcap` writes its
/// summary records in a hash map's order, so two files carrying the same
/// messages on several channels differ in their last bytes. Their messages
/// do not.
pub fn messages(path: impl AsRef<Path>) -> Result<Vec<Message>, TapeError> {
    let bytes = std::fs::read(path.as_ref())?;
    messages_in(&bytes)
}

/// [`messages`], of a tape already in memory.
pub fn messages_in(bytes: &[u8]) -> Result<Vec<Message>, TapeError> {
    let mut out = Vec::new();
    for message in mcap::MessageStream::new(bytes)? {
        let message = message?;
        out.push(Message {
            topic: message.channel.topic.clone(),
            log_time: message.log_time,
            data: message.data.to_vec(),
        });
    }
    // Stable: a topic's messages of one instant keep their order.
    out.sort_by(|a, b| (a.log_time, &a.topic).cmp(&(b.log_time, &b.topic)));
    Ok(out)
}

/// Brings the channels of several files together in one.
///
/// A camera path is one channel, and what the camera follows is others; they
/// are one plan, and kept apart they are two files that must be found,
/// fetched and kept in step together. This writes them as one: every message
/// of every input, on its own channel, with its own schema and stamps, in
/// time order.
///
/// A topic present in two inputs is refused: there is no telling which of
/// the two the file should then say. Returns how many messages each topic
/// carries.
pub fn merge(
    inputs: &[impl AsRef<Path>],
    out: impl AsRef<Path>,
) -> Result<std::collections::BTreeMap<String, u64>, TapeError> {
    let files = inputs
        .iter()
        .map(|path| std::fs::read(path.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    // Each message with the file it came from: the ids a file gives its
    // channels and schemas are its own, and two files use the same ones.
    let mut messages = Vec::new();
    let mut owner = std::collections::BTreeMap::<String, usize>::new();
    for (index, bytes) in files.iter().enumerate() {
        for message in mcap::MessageStream::new(bytes)? {
            let message = message?;
            let topic = message.channel.topic.clone();
            match owner.get(&topic) {
                Some(first) if *first != index => {
                    return Err(TapeError::NotAPath(format!(
                        "{topic} is in {} and in {}: one file cannot say both",
                        inputs[*first].as_ref().display(),
                        inputs[index].as_ref().display()
                    )))
                }
                _ => {
                    owner.insert(topic, index);
                }
            }
            messages.push(message);
        }
    }
    // Stable: messages of one stamp keep the order of the inputs, and of
    // their own file within each.
    messages.sort_by_key(|m| m.log_time);
    let mut writer = mcap::Writer::new(BufWriter::new(File::create(out.as_ref())?))?;
    // Channels are declared afresh, by topic — a topic belongs to one input,
    // so it names one channel — each with the schema it had.
    let mut channels = std::collections::BTreeMap::<String, u16>::new();
    let mut counts = std::collections::BTreeMap::new();
    for message in &messages {
        let source = &message.channel;
        let channel = match channels.get(&source.topic) {
            Some(channel) => *channel,
            None => {
                let schema = match &source.schema {
                    Some(schema) => {
                        writer.add_schema(&schema.name, &schema.encoding, &schema.data)?
                    }
                    None => 0,
                };
                let channel = writer.add_channel(
                    schema,
                    &source.topic,
                    &source.message_encoding,
                    &source.metadata,
                )?;
                channels.insert(source.topic.clone(), channel);
                channel
            }
        };
        writer.write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id: channel,
                sequence: message.sequence,
                log_time: message.log_time,
                publish_time: message.publish_time,
            },
            &message.data,
        )?;
        *counts.entry(source.topic.clone()).or_insert(0u64) += 1;
    }
    writer.finish()?;
    Ok(counts)
}

/// Writes a camera path as a tape's `/camera` channel onto a writer the caller
/// owns, so the path can share one file with channels of the caller's own.
///
/// A tape is read by its `/camera` channel alone ([`Tape::replaying`] skips
/// every other topic), so a file that carries more — the subject a camera
/// follows, per-frame annotations, attachments — replays exactly the same
/// path. Frames are run-length coded as [`Tape::push`] codes them (bitwise
/// equality), and stamped from `first`, the index of `frames[0]` in the whole
/// path, so pieces of one path written separately keep their own timeline.
///
/// Declares the channel on first use; call it once per writer.
pub fn write_camera_channel<W: std::io::Write + std::io::Seek>(
    writer: &mut mcap::Writer<W>,
    frames: &[Frame],
    first: u64,
) -> Result<(), TapeError> {
    let schema = writer.add_schema(CAMERA_SCHEMA, "jsonschema", CAMERA_JSON_SCHEMA.as_bytes())?;
    let channel = writer.add_channel(
        schema,
        CAMERA_TOPIC,
        "json",
        &std::collections::BTreeMap::new(),
    )?;
    let mut started = first;
    let mut open: Option<Run> = None;
    for frame in frames {
        match &mut open {
            Some(run) if run.frame == *frame && run.hold < u32::MAX => run.hold += 1,
            _ => {
                if let Some(finished) = open.replace(Run {
                    frame: *frame,
                    hold: 1,
                }) {
                    write_camera(writer, channel, &finished, started)?;
                    started += u64::from(finished.hold);
                }
            }
        }
    }
    if let Some(finished) = open {
        write_camera(writer, channel, &finished, started)?;
    }
    Ok(())
}

/// Writes one rendered frame to the image channel, PNG-encoded.
fn write_image<W: std::io::Write + std::io::Seek>(
    writer: &mut mcap::Writer<W>,
    channel: u16,
    rgba: &[u8],
    width: u32,
    height: u32,
    frame_index: u64,
) -> Result<(), TapeError> {
    let expected = width as usize * height as usize * 4;
    if rgba.len() != expected {
        return Err(TapeError::NotAPath(format!(
            "a {width}×{height} frame needs {expected} bytes, got {}",
            rgba.len()
        )));
    }
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| TapeError::NotAPath(format!("cannot encode a trace frame: {e}")))?;
    write_encoded(writer, channel, "png", &png, frame_index)
}

/// Writes one picture, already encoded as `format` (`png`, `jpeg`), to an
/// image channel on frame `frame_index`.
pub(crate) fn write_encoded<W: std::io::Write + std::io::Seek>(
    writer: &mut mcap::Writer<W>,
    channel: u16,
    format: &str,
    encoded: &[u8],
    frame_index: u64,
) -> Result<(), TapeError> {
    let stamp = frame_index * NANOS_PER_FRAME;
    let json = format!(
        r#"{{"timestamp":{{"sec":{},"nsec":{}}},"frame_id":"globe","format":"{format}","data":"{}"}}"#,
        stamp / 1_000_000_000,
        stamp % 1_000_000_000,
        base64(encoded),
    );
    writer.write_to_known_channel(
        &mcap::records::MessageHeader {
            channel_id: channel,
            sequence: frame_index as u32,
            log_time: stamp,
            publish_time: stamp,
        },
        json.as_bytes(),
    )?;
    Ok(())
}

/// Standard base64, which is what the JSON schema says the bytes are in.
///
/// Twenty lines rather than a dependency: this crate exists to be small enough
/// that a host will take it, and an encoder with one caller and no branches is
/// not worth a version to track.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Writes the run-length path as MCAP.
///
/// MCAP rather than Parquet, and the reason is the *other* thing a session
/// records. A camera path is a column of doubles and Parquet held it well; a
/// trace is a camera path **and** the frames that came out of it, timestamped
/// together, and putting those in two files means two clocks and no way to say
/// which picture went with which pose. MCAP is a container for exactly that:
/// several channels, one timeline, and it streams — a reader can start on a
/// file whose writer died, which is the same property the journal beside this
/// one exists to give.
///
/// The camera goes out as JSON on one channel. Not for compactness — it is
/// larger than ten packed doubles — but because every tool that opens an MCAP
/// can then read it without a schema registry, and a path nobody can inspect is
/// a path nobody trusts.
fn write_mcap(path: &Path, runs: &[Run]) -> Result<(), TapeError> {
    let mut writer = deterministic_writer(BufWriter::new(File::create(path)?))?;
    let schema_id =
        writer.add_schema(CAMERA_SCHEMA, "jsonschema", CAMERA_JSON_SCHEMA.as_bytes())?;
    let channel_id = writer.add_channel(
        schema_id,
        CAMERA_TOPIC,
        "json",
        &std::collections::BTreeMap::new(),
    )?;

    // The timeline is the frame index, in nanoseconds at sixty frames a second.
    // A recording is frame-exact by construction — `hold` counts frames, never
    // durations — so this is a presentation choice for whoever opens the file,
    // and the replay recovers frames from the run lengths, not from the clock.
    let mut frame_index: u64 = 0;
    for (sequence, run) in runs.iter().enumerate() {
        let f = &run.frame;
        let json = format!(
            r#"{{"position":[{},{},{}],"direction":[{},{},{}],"up":[{},{},{}],"fovy":{},"hold":{}}}"#,
            f.position[0],
            f.position[1],
            f.position[2],
            f.direction[0],
            f.direction[1],
            f.direction[2],
            f.up[0],
            f.up[1],
            f.up[2],
            f.fovy,
            run.hold,
        );
        let stamp = frame_index * NANOS_PER_FRAME;
        writer.write_to_known_channel(
            &mcap::records::MessageHeader {
                channel_id,
                sequence: sequence as u32,
                log_time: stamp,
                publish_time: stamp,
            },
            json.as_bytes(),
        )?;
        frame_index += u64::from(run.hold.max(1));
    }
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {

    /// A path written onto a shared file, beside a channel the tape knows
    /// nothing about, replays exactly — held frames included.
    /// Two files, one path: the camera of one and the subject of the other.
    #[test]
    fn merged_files_replay_the_same_path_and_keep_every_channel() {
        let frame = |x: f64| Frame {
            position: [x, 0.0, 6_378_137.0],
            direction: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            fovy: 0.7,
        };
        let path: Vec<Frame> = (0..7).map(|i| frame(f64::from(i))).collect();
        let dir = tempfile::tempdir().expect("tempdir");
        let (camera, subject, merged) = (
            dir.path().join("camera.mcap"),
            dir.path().join("subject.mcap"),
            dir.path().join("plan.mcap"),
        );
        let mut tape = Tape::recording(&camera).expect("recording");
        for f in &path {
            tape.push(*f);
        }
        tape.finish().expect("finish");

        let mut writer = mcap::Writer::new(BufWriter::new(File::create(&subject).expect("create")))
            .expect("writer");
        let schema = writer
            .add_schema("other.Thing", "protobuf", b"descriptor")
            .expect("schema");
        let channel = writer
            .add_channel(
                schema,
                "/subject",
                "protobuf",
                &std::collections::BTreeMap::new(),
            )
            .expect("channel");
        for n in 0..5u64 {
            writer
                .write_to_known_channel(
                    &mcap::records::MessageHeader {
                        channel_id: channel,
                        sequence: n as u32,
                        log_time: n * NANOS_PER_FRAME,
                        publish_time: n * NANOS_PER_FRAME,
                    },
                    &[n as u8, 0xfe],
                )
                .expect("message");
        }
        writer.finish().expect("finish");
        drop(writer);

        let counts = merge(&[&subject, &camera], &merged).expect("merge");
        assert_eq!(counts.get("/subject"), Some(&5));
        assert!(counts.contains_key(CAMERA_TOPIC));

        // The path replays as it was flown.
        let mut replay = Tape::replaying(&merged).expect("replay");
        let mut read = Vec::new();
        while let Some(f) = replay.next_frame() {
            read.push(f);
        }
        assert_eq!(read, path);

        // The other channel is all there: bytes, schema, encoding, order.
        let bytes = std::fs::read(&merged).expect("read");
        let subject_messages: Vec<_> = mcap::MessageStream::new(&bytes)
            .expect("stream")
            .map(|m| m.expect("message"))
            .filter(|m| m.channel.topic == "/subject")
            .collect();
        assert_eq!(subject_messages.len(), 5);
        for (n, message) in subject_messages.iter().enumerate() {
            assert_eq!(&message.data[..], &[n as u8, 0xfe]);
            assert_eq!(message.channel.message_encoding, "protobuf");
            let schema = message.channel.schema.as_ref().expect("schema");
            assert_eq!(
                (schema.name.as_str(), &schema.data[..]),
                ("other.Thing", &b"descriptor"[..])
            );
        }

        // The same topic from two files is refused, not chosen between.
        let other = dir.path().join("camera-2.mcap");
        std::fs::copy(&camera, &other).expect("copy");
        assert!(matches!(
            merge(&[&camera, &other], dir.path().join("no.mcap")),
            Err(TapeError::NotAPath(_))
        ));
    }

    #[test]
    fn a_camera_channel_in_a_shared_file_replays_the_same_path() {
        use super::*;
        let still = Frame {
            position: [1.0, 2.0, 3.0],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            fovy: std::f64::consts::FRAC_PI_4,
        };
        let moved = Frame {
            position: [1.0, 2.0, 3.000_000_000_000_001],
            ..still
        };
        let path = [still, still, still, moved, still];

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("shared.mcap");
        let mut writer = mcap::Writer::new(BufWriter::new(File::create(&file).expect("create")))
            .expect("writer");
        write_camera_channel(&mut writer, &path, 0).expect("camera");
        let schema = writer
            .add_schema("other.Thing", "jsonschema", b"{}")
            .expect("schema");
        let channel = writer
            .add_channel(
                schema,
                "/athlete",
                "json",
                &std::collections::BTreeMap::new(),
            )
            .expect("channel");
        writer
            .write_to_known_channel(
                &mcap::records::MessageHeader {
                    channel_id: channel,
                    sequence: 0,
                    log_time: 0,
                    publish_time: 0,
                },
                br#"{"not":"a camera"}"#,
            )
            .expect("foreign message");
        writer.finish().expect("finish");
        drop(writer);

        let mut tape = Tape::replaying(&file).expect("replay");
        let mut read = Vec::new();
        while let Some(f) = tape.next_frame() {
            read.push(f);
        }
        assert_eq!(read, path, "the same poses, bit for bit, in order");
    }

    /// Deux tapes des mêmes paramètres sont le même fichier.
    ///
    /// Ce n'est pas une élégance : le digest de scène d'un pack porte sur les
    /// octets de la tape, donc une tape qui varie fait qu'une même scène cuite
    /// deux fois se range sous deux noms. Mesuré le 16 septembre 2026 — une
    /// cuisson Cloud Run a annoncé `05274f175b83df6a` pour la trajectoire
    /// qu'une cuisson locale appelait `fb45fe68fb26e559`, et les deux avaient
    /// raison.
    ///
    /// La cause était l'ordre d'itération d'un `HashMap` dans `mcap`, qui
    /// décide de l'ordre des schémas répétés dans le résumé. Elle ne mordait
    /// que parce qu'une tape déclarait deux canaux là où elle n'en écrit
    /// qu'un.
    #[test]
    fn two_tapes_of_the_same_path_are_the_same_bytes() {
        fn write(path: &std::path::Path) {
            let mut tape = Tape::recording(path).expect("recording");
            for i in 0..64 {
                let t = f64::from(i);
                tape.push(Frame {
                    position: [t, t * 2.0, t * 3.0],
                    direction: [0.0, 0.0, -1.0],
                    up: [0.0, 1.0, 0.0],
                    fovy: std::f64::consts::FRAC_PI_4,
                });
            }
            tape.finish().expect("close");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.mcap");
        let b = dir.path().join("b.mcap");
        write(&a);
        write(&b);
        let (a, b) = (
            std::fs::read(&a).expect("read a"),
            std::fs::read(&b).expect("read b"),
        );
        assert_eq!(
            a.len(),
            b.len(),
            "deux tapes de même contenu n'ont pas la même taille"
        );
        let differing = a.iter().zip(&b).filter(|(x, y)| x != y).count();
        assert_eq!(
            differing, 0,
            "{differing} octets diffèrent entre deux tapes identiques — \
             la construction du fichier dépend d'autre chose que son contenu"
        );
    }

    /// A tape of several channels — cameras and two JSON topics, as a
    /// scenario's tape with its flight — is the same bytes every time it is
    /// written, and still a file every reader opens: its summary, checksum
    /// included, and its messages, all of them.
    #[test]
    fn a_tape_of_several_channels_is_the_same_bytes_every_time() {
        fn write(path: &std::path::Path) {
            let mut tape = Tape::recording(path).expect("recording");
            for i in 0..16 {
                let t = f64::from(i);
                tape.push(Frame {
                    position: [t, t * 2.0, t * 3.0],
                    direction: [0.0, 0.0, -1.0],
                    up: [0.0, 1.0, 0.0],
                    fovy: std::f64::consts::FRAC_PI_4,
                });
                if i == 0 {
                    tape.push_json("/flight/segments", "tuile.A", r#"{"type":"object"}"#, "{}");
                }
                tape.push_json(
                    "/flight/frame",
                    "tuile.B",
                    r#"{"type":"object"}"#,
                    &format!(r#"{{"tape_frame":{i}}}"#),
                );
            }
            tape.finish().expect("close");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let first = std::fs::read({
            let p = dir.path().join("first.mcap");
            write(&p);
            p
        })
        .expect("read");
        // Many writers, each its own hash order: one ordering among them is
        // not luck.
        for k in 0..8 {
            let p = dir.path().join(format!("{k}.mcap"));
            write(&p);
            let again = std::fs::read(&p).expect("read");
            assert!(again == first, "writing {k} differs from the first");
        }
        let summary = mcap::Summary::read(&first)
            .expect("a summary that reads, checksum included")
            .expect("a summary");
        assert_eq!(summary.channels.len(), 3);
        let topics: Vec<String> = mcap::MessageStream::new(&first)
            .expect("stream")
            .map(|m| m.expect("message").channel.topic.clone())
            .collect();
        assert_eq!(topics.iter().filter(|t| *t == "/flight/frame").count(), 16);
        assert_eq!(
            topics.iter().filter(|t| *t == "/flight/segments").count(),
            1
        );
        assert_eq!(topics.iter().filter(|t| *t == CAMERA_TOPIC).count(), 16);
    }

    /// The checksum is MCAP's: CRC-32 of the standard check string.
    #[test]
    fn the_checksum_is_crc32() {
        let mut crc = Crc32::default();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xCBF4_3926);
    }

    /// A replay keeps the tape's messages under `/flight/`, in order and as
    /// written, and nothing else; a session that writes them again writes
    /// what the tape had.
    #[test]
    fn a_replay_carries_the_flight_topics_and_only_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tape.mcap");
        let mut tape = Tape::recording(&path).expect("recording");
        for i in 0..3 {
            tape.push(frame(f64::from(i)));
            tape.push_json(
                "/flight/frame",
                "tuile.FlightFrame",
                r#"{"type":"object"}"#,
                &format!(r#"{{"version":1,"tape_frame":{i}}}"#),
            );
            tape.push_json("/state", "tuile.Other", r#"{"type":"object"}"#, "{}");
        }
        tape.finish().expect("close");
        let replay = Tape::replaying(&path).expect("replay");
        let carried = replay.carried();
        assert_eq!(carried.len(), 3);
        for (i, c) in carried.iter().enumerate() {
            assert_eq!(c.topic, "/flight/frame");
            assert_eq!(c.schema, "tuile.FlightFrame");
            assert_eq!(c.json_schema, r#"{"type":"object"}"#);
            assert_eq!(c.json, format!(r#"{{"version":1,"tape_frame":{i}}}"#));
        }

        let session = dir.path().join("session.mcap");
        let mut log = Tape::recording(&session).expect("recording");
        log.push(frame(9.0));
        log.push_carried(carried);
        log.finish().expect("close");
        assert_eq!(
            Tape::replaying(&session).expect("replay").carried(),
            carried
        );
    }

    /// Une tape qui n'écrit pas d'image n'en déclare pas le canal.
    #[test]
    fn a_trajectory_tape_declares_only_what_it_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("t.mcap");
        let mut tape = Tape::recording(&path).expect("recording");
        tape.push(Frame {
            position: [1.0, 2.0, 3.0],
            direction: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            fovy: 1.0,
        });
        tape.finish().expect("close");
        let bytes = std::fs::read(&path).expect("read");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(CAMERA_SCHEMA), "le schéma caméra manque");
        assert!(
            !text.contains(IMAGE_SCHEMA),
            "le canal d'images est déclaré alors que rien ne l'utilise"
        );
    }

    use super::*;

    fn frame(n: f64) -> Frame {
        Frame {
            // Deliberately ugly numbers: an ECEF position near the surface has
            // seventeen significant digits, and losing the last of them moves
            // the camera by metres.
            position: [4517590.878123456 + n, 197461.2500000001, 4487348.5],
            // Two values one bit apart, so a round trip that quietly rounded
            // or renormalised would show up. Built rather than written out
            // because a literal that close to a known constant is a lint
            // magnet, and the point here is the bit, not the number.
            direction: [
                -std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                -f64::from_bits(std::f64::consts::FRAC_1_SQRT_2.to_bits() - 1),
            ],
            up: [0.0, 1.0, 0.0],
            fovy: 0.9599310885968813,
        }
    }

    /// **The camera and the picture it produced are in one file, on one
    /// timeline.**
    ///
    /// That is the whole reason this crate left Parquet. A pose in one file and
    /// a frame in another means two clocks and nothing that can say which
    /// picture went with which pose — and "which pose was the globe in when
    /// that black square appeared" is the only question a trace is opened to
    /// answer.
    #[test]
    fn a_trace_carries_the_camera_and_the_frame_it_produced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("trace.mcap");

        // Two distinct cameras, a picture under each.
        let red = vec![255u8, 0, 0, 255];
        let blue = vec![0u8, 0, 255, 255];
        let mut tape = Tape::recording(&path).expect("open");
        tape.push(frame(0.0));
        tape.push_image(&red, 1, 1);
        tape.push(frame(1.0));
        tape.push_image(&blue, 1, 1);
        assert_eq!(tape.finish().expect("close"), 2);

        let bytes = std::fs::read(&path).expect("read");
        let mut cameras = Vec::new();
        let mut images = Vec::new();
        for message in mcap::MessageStream::new(&bytes).expect("stream") {
            let message = message.expect("message");
            match message.channel.topic.as_str() {
                CAMERA_TOPIC => cameras.push(message.log_time),
                IMAGE_TOPIC => images.push(message.log_time),
                other => panic!("unexpected topic {other}"),
            }
        }
        assert_eq!(cameras.len(), 2, "both cameras are in the file");
        assert_eq!(images.len(), 2, "and both pictures, in the same file");
        // Frame 0's camera and frame 0's picture carry the same stamp, and so
        // do frame 1's. Off-by-one here would put every pose one run late,
        // which is invisible standing still and exactly wrong in the fast
        // movement a trace is opened to explain.
        assert_eq!(cameras, images, "camera and frame share a timeline");
    }

    /// The whole point of the format: a path must come back bit-identical.
    /// Round the last digits off and the replay flies somewhere else while
    /// claiming to reproduce a session.
    #[test]
    fn a_path_round_trips_to_the_bit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("camera.mcap");
        let written: Vec<Frame> = (0..3).map(|n| frame(n as f64)).collect();

        let mut tape = Tape::recording(&path).expect("open for writing");
        for f in &written {
            tape.push(*f);
        }
        assert_eq!(tape.finish().expect("close"), 3);

        let mut tape = Tape::replaying(&path).expect("open for reading");
        let read: Vec<Frame> = std::iter::from_fn(|| tape.next_frame()).collect();
        assert_eq!(read, written, "the path came back changed");
    }

    /// More frames than one batch, so the multi-batch path is exercised — a
    /// recording that only ever wrote one batch would hide a bug that only
    /// shows up in a real session.
    #[test]
    fn a_path_longer_than_a_batch_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("long.mcap");
        let count = BATCH * 2 + 7;

        let mut tape = Tape::recording(&path).expect("open for writing");
        for n in 0..count {
            tape.push(frame(n as f64));
        }
        assert_eq!(tape.finish().expect("close"), count as u64);

        let mut tape = Tape::replaying(&path).expect("open for reading");
        assert_eq!(tape.progress(), (0, count));
        let read: Vec<Frame> = std::iter::from_fn(|| tape.next_frame()).collect();
        assert_eq!(read.len(), count);
        assert_eq!(read[count - 1], frame((count - 1) as f64));
    }

    /// The end of the path has to be visible, or a host cannot tell "flown" from
    /// "stalled" and a replay never terminates on its own.
    #[test]
    fn a_replay_reports_the_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("two.mcap");
        let mut tape = Tape::recording(&path).expect("open");
        tape.push(frame(0.0));
        tape.push(frame(1.0));
        tape.finish().expect("close");

        let mut tape = Tape::replaying(&path).expect("open");
        assert!(tape.next_frame().is_some());
        assert!(tape.next_frame().is_some());
        assert!(tape.next_frame().is_none(), "the end must be reported");
        assert_eq!(tape.progress(), (2, 2));
    }

    /// A replay's future can be read without flying it: the frames a viewer
    /// announces as its views ahead.
    #[test]
    fn a_replay_peeks_ahead_without_flying() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("three.mcap");
        let mut tape = Tape::recording(&path).expect("open");
        for x in [0.0, 1.0, 2.0] {
            tape.push(frame(x));
        }
        tape.finish().expect("close");
        let mut tape = Tape::replaying(&path).expect("open");
        let first = tape.next_frame().expect("a frame");
        assert_eq!(tape.peek(0).map(|f| f.position), Some(first.position));
        let second = tape.peek(1).expect("the next");
        assert_eq!(tape.peek(2).map(|f| f.position), Some(frame(2.0).position));
        assert!(tape.peek(3).is_none());
        assert_eq!(tape.next_frame().map(|f| f.position), Some(second.position));
        assert_eq!(tape.progress(), (2, 3));
    }

    /// The case the journal exists for: the process dies without ever calling
    /// [`Tape::finish`].
    ///
    /// Simulated by dropping the tape on the floor. A footer-terminated file
    /// would lose the
    /// whole session here, not just the tail — its schema and row-group index
    /// live in a footer that is only written at close, so a file without one is
    /// not a short path, it is not a path at all.
    #[test]
    fn a_session_that_dies_without_finishing_is_still_recoverable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("crashed.mcap");
        let journal = dir.path().join(format!("crashed.mcap{JOURNAL_SUFFIX}"));

        let mut tape = Tape::recording(&path).expect("open");
        // More than a batch, so some frames have reached the disk and some are
        // still in hand — the realistic shape of a crash.
        for n in 0..BATCH + 40 {
            tape.push(frame(n as f64));
        }
        drop(tape); // the process is gone; nothing was finished

        // The file is there — it has been written into all along — but nothing
        // closed it, so it has no summary and no footer. That is precisely the
        // state the journal exists for, and asserting the file's *absence*, as
        // this test did when the container was only written at the end, would
        // now pass for the wrong reason.
        assert!(path.exists(), "the trace was being written as it went");
        assert!(journal.exists(), "and the journal is beside it");
        // **The container itself is now the better rescue.** MCAP is a
        // streaming format: a reader walks it from the front and stops where
        // the writing stopped, so every run that was flushed is readable
        // without a footer. Parquet was not — its schema and index live in a
        // footer, and a torn file was not a Parquet file at all — and that,
        // not durability in general, was why the journal was invented.
        let from_the_container = Tape::replaying(&path)
            .map(|mut t| std::iter::from_fn(|| t.next_frame()).count())
            .unwrap_or(0);
        assert!(
            from_the_container >= BATCH,
            "a torn MCAP still reads from the front: got {from_the_container} \
             frames, expected at least the {BATCH} that were flushed"
        );

        // The journal stays as the second belt: it survives a container whose
        // own last chunk is torn mid-record, which a streaming reader cannot
        // do anything with.
        let salvaged = Tape::recover(&journal, &path).expect("recover");
        assert_eq!(
            salvaged, BATCH as u64,
            "everything that reached the journal comes back"
        );

        let mut tape = Tape::replaying(&path).expect("the recovered file is a real mcap");
        let read: Vec<Frame> = std::iter::from_fn(|| tape.next_frame()).collect();
        assert_eq!(read.len(), BATCH);
        assert_eq!(read[0], frame(0.0), "and it comes back unchanged");
        assert_eq!(read[BATCH - 1], frame((BATCH - 1) as f64));
    }

    /// A journal cut mid-frame — the process died between two writes — loses
    /// that frame and nothing else.
    #[test]
    fn a_journal_truncated_mid_frame_loses_only_that_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("torn.mcap");
        let journal = dir.path().join(format!("torn.mcap{JOURNAL_SUFFIX}"));

        let mut tape = Tape::recording(&path).expect("open");
        // Past a batch, so some runs have genuinely reached the disk.
        for n in 0..BATCH * 2 {
            tape.push(frame(n as f64));
        }
        drop(tape);

        let whole = Tape::recover(&journal, &path).expect("recover");
        assert!(whole > 0, "the journal reached the disk");

        // Lop off half a row and recover again.
        let bytes = std::fs::read(&journal).expect("read");
        std::fs::write(&journal, &bytes[..bytes.len() - JOURNAL_ROW / 2]).expect("truncate");
        let torn = Tape::recover(&journal, &path).expect("recover");
        assert_eq!(torn, whole - 1, "only the torn frame is lost");
    }

    /// A camera that does not move must not be written sixty times a second.
    /// Measured on the first real recording: 2599 identical rows at the head of
    /// the file, nearly half of it, from a hand off the controls.
    #[test]
    fn a_still_camera_is_stored_once_and_replays_the_same_number_of_frames() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("still.mcap");

        let mut tape = Tape::recording(&path).expect("open");
        for _ in 0..500 {
            tape.push(frame(0.0)); // never moves
        }
        tape.push(frame(1.0)); // one real move
        assert_eq!(tape.finish().expect("close"), 501, "every frame accounted");

        // Two messages on disk for 501 frames.
        let bytes = std::fs::read(&path).expect("read");
        let messages = mcap::MessageStream::new(&bytes)
            .expect("stream")
            .filter(|m| m.as_ref().is_ok_and(|m| m.channel.topic == CAMERA_TOPIC))
            .count();
        assert_eq!(
            messages, 2,
            "a still camera collapsed to one message, plus the move"
        );

        // And it still replays frame for frame.
        let mut tape = Tape::replaying(&path).expect("open");
        let read: Vec<Frame> = std::iter::from_fn(|| tape.next_frame()).collect();
        assert_eq!(read.len(), 501, "the run expanded back to what was flown");
        assert!(read[..500].iter().all(|f| *f == frame(0.0)));
        assert_eq!(read[500], frame(1.0));
    }

    /// A file that is not a camera path is refused with a named error rather
    /// than replayed as zero frames, which would look like a successful run.
    #[test]
    fn a_file_that_is_not_a_path_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nonsense.mcap");
        std::fs::write(&path, b"this is not mcap").expect("write");
        assert!(Tape::replaying(&path).is_err());
    }

    /// What a session observed of a frame sits on that frame's instant,
    /// beside its camera and its pictures, on as many topics as it has —
    /// and the tape still replays as the camera path it is.
    #[test]
    fn observations_and_pictures_land_on_the_frame_they_describe() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.mcap");
        let mut tape = Tape::recording(&path).expect("open");
        for n in 0..3 {
            tape.push(frame(f64::from(n)));
            tape.push_json("/state", "test.State", "{}", &format!("{{\"frame\":{n}}}"));
            tape.push_image_on("/eye/1/frame", &[0, 0, 0, 255], 1, 1);
        }
        tape.finish().expect("close");

        let read = messages(&path).expect("messages");
        let on = |topic: &str| -> Vec<u64> {
            read.iter()
                .filter(|m| m.topic == topic)
                .map(|m| m.log_time / NANOS_PER_FRAME)
                .collect()
        };
        assert_eq!(on("/state"), [0, 1, 2]);
        assert_eq!(on("/eye/1/frame"), [0, 1, 2]);
        assert_eq!(on(CAMERA_TOPIC), [0, 1, 2]);
        let second = read
            .iter()
            .find(|m| m.topic == "/state" && m.log_time == NANOS_PER_FRAME)
            .expect("the second frame's state");
        assert_eq!(second.data, b"{\"frame\":1}");

        let mut replay = Tape::replaying(&path).expect("replay");
        assert_eq!(replay.next_frame(), Some(frame(0.0)));
    }
}
