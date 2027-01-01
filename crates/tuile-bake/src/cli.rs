// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Bakes a scene's frame range into a pack. Job A of a two-job pipeline.
//!
//! ```text
//! TUILE_ION_TOKEN=… tuile-bake --tape traj.mcap --frames 1:48 --out shot.tuilepack
//! ```
//!
//! # Why this is a separate job
//!
//! Frame 1 of a farm render costs about 500 seconds and is **89 % of a
//! 48-frame job**. All of it is CPU: fetching from ion and Bing, decoding
//! quantized-mesh, resampling, draping, baking mosaics, encoding PNG. Sixteen
//! processes on one pod each paid it from zero, on a machine rented for its
//! four GPUs — of which the render was using one.
//!
//! So the two halves separate along the line that was always there. This one
//! wants cores, bandwidth and patience, and has no use for a GPU; it does not
//! belong on a rented GPU pod at all. What it leaves behind is a file, and the
//! render job opens it.
//!
//! The second effect is the one worth having. A render fed from a pack has no
//! network, no access token and no traversal: it is reproducible **by
//! construction**, not because a convergence race was stabilised but because
//! there is no race left to lose.
//!
//! # What a pack freezes
//!
//! The selection. Ground this bake did not select is bare in every render made
//! from the pack, for ever, and no count of tiles will report it — a counter is
//! blind to ground nobody selected. That is why the cull setting is written
//! into the pack rather than merely applied: see `PackWriter::culling`.

use tuile_bake::bake::{
    bake_frames, bake_settings, baked_tile, digest_of_scene, BakeFrames, PackedMirror, Poses,
    SceneName,
};
use tuile_bake::tiles;
use tuile_pack::BakedTile;

/// CPU and heap profiling, when the build asked for it.
///
/// # Why this lives here and not in the plugin
///
/// Because of the split. What is worth profiling — fetch, decode, resample,
/// drape, bake, PNG — used to run inside Blender, where the plugin is stripped
/// and the allocator belongs to somebody else. It now runs in this binary,
/// which we own end to end, so a heap profiler governs exactly the code it is
/// meant to and nothing else.
///
/// # Driving it
///
/// ```text
/// TUILE_PROFILE=cpu,heap TUILE_PROFILE_DIR=/out/profile tuile-bake …
/// ```
///
/// Both flamegraphs are written when the bake ends **and when it fails**. The
/// profile of a failure is the interesting one, and a dump that only runs on
/// the success path is a dump that is never there when it is wanted.
#[cfg(feature = "profiling")]
mod profiling {
    use std::io::Write;

    /// jemalloc, with profiling compiled in and switched off.
    ///
    /// `prof_active:false` is what makes this affordable to ship: the machinery
    /// is present, costs a branch, and records nothing until `TUILE_PROFILE`
    /// asks. Turning it on at build time and leaving it running would tax every
    /// allocation in the process being measured.
    #[global_allocator]
    static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

    /// What jemalloc reads at init, before `main` exists to say anything.
    ///
    /// This works where `tikv-jemallocator`'s
    /// `unprefixed_malloc_on_supported_platforms` applies — Linux, which is
    /// the farm — and is **silently ignored on macOS**, where the symbols stay
    /// prefixed and Mach-O does not interpose this one. Measured: the same
    /// binary that produced a heap flamegraph on Linux answered "no jemalloc
    /// profiling compiled in" here until `_RJEM_MALLOC_CONF` was set in the
    /// environment.
    ///
    /// So the static stays (it is the zero-ceremony path on the machine that
    /// matters) and [`start`] names the environment variable when it finds the
    /// profiler unarmed, rather than shrugging.
    #[allow(non_upper_case_globals, reason = "the name jemalloc reads")]
    #[export_name = "malloc_conf"]
    pub static malloc_conf: &[u8] = b"prof:true,prof_active:false,lg_prof_sample:19\0";

    /// What to set when the static above did not take.
    const MALLOC_CONF_HINT: &str = "\
        jemalloc was not built for profiling in this process. On Linux the \
        `malloc_conf` static handles it; elsewhere set \
        _RJEM_MALLOC_CONF=prof:true,prof_active:false in the environment \
        before launching.";

    pub struct Session {
        cpu: Option<pprof::ProfilerGuard<'static>>,
        heap: bool,
        dir: std::path::PathBuf,
    }

    /// Starts whatever `TUILE_PROFILE` named. `None` when it named nothing.
    pub fn start() -> Option<Session> {
        let asked = std::env::var("TUILE_PROFILE").ok()?;
        let wants = |what: &str| asked.split(',').any(|p| p.trim() == what);
        let dir = std::path::PathBuf::from(
            std::env::var("TUILE_PROFILE_DIR").unwrap_or_else(|_| "profile".into()),
        );
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(dir = %dir.display(), "cannot profile into this directory: {e}");
            return None;
        }
        let cpu = wants("cpu")
            .then(|| {
                pprof::ProfilerGuardBuilder::default()
                    // 199 Hz rather than 200: a prime rate cannot beat against
                    // a periodic workload and report a phantom hot spot.
                    .frequency(199)
                    // The three families of threads this exists to see at once.
                    .blocklist(&["libc", "libgcc", "pthread", "vdso"])
                    .build()
                    .map_err(|e| tracing::warn!("cpu profiler: {e}"))
                    .ok()
            })
            .flatten();
        let heap = wants("heap");
        if heap {
            if let Err(e) = arm_heap() {
                tracing::warn!("heap profiler: {e}");
            }
        }
        if cpu.is_none() && !heap {
            return None;
        }
        tracing::info!(
            cpu = cpu.is_some(),
            heap,
            dir = %dir.display(),
            "profiling"
        );
        Some(Session { cpu, heap, dir })
    }

    /// Arms jemalloc's profiler without a tokio runtime.
    ///
    /// `jemalloc_pprof` guards its control block with a **tokio** mutex, and
    /// this binary's own work is synchronous — the session owns the runtime,
    /// not `main`. `blocking_lock` is the documented way in, and it is
    /// uncontended here: nothing else has touched this before the first frame.
    fn arm_heap() -> Result<(), String> {
        let ctl = jemalloc_pprof::PROF_CTL.as_ref().ok_or(MALLOC_CONF_HINT)?;
        ctl.blocking_lock().activate().map_err(|e| e.to_string())
    }

    impl Session {
        /// Writes what was collected. Called on the way out, whichever way out
        /// that is.
        pub fn dump(self) {
            if let Some(cpu) = self.cpu {
                match cpu.report().build() {
                    Ok(report) => write_flamegraph(&self.dir.join("cpu.svg"), |w| {
                        report.flamegraph(w).map_err(|e| e.to_string())
                    }),
                    Err(e) => tracing::warn!("cpu report: {e}"),
                }
            }
            if self.heap {
                match jemalloc_pprof::PROF_CTL.as_ref() {
                    Some(ctl) => {
                        let mut ctl = ctl.blocking_lock();
                        // SVG directly, not a pprof protobuf someone has to
                        // convert: the thing that answers "where did the
                        // memory go" is a picture, and a step between the run
                        // and the picture is a step that does not happen on a
                        // farm at two in the morning.
                        match ctl.dump_flamegraph() {
                            Ok(bytes) => {
                                let path = self.dir.join("heap.svg");
                                if let Err(e) = std::fs::write(&path, bytes) {
                                    tracing::warn!(path = %path.display(), "heap dump: {e}");
                                } else {
                                    tracing::info!(path = %path.display(), "heap profile");
                                }
                            }
                            Err(e) => tracing::warn!("heap dump: {e}"),
                        }
                    }
                    None => tracing::warn!("jemalloc profiling was not armed"),
                }
            }
        }
    }

    fn write_flamegraph(
        path: &std::path::Path,
        render: impl FnOnce(&mut dyn Write) -> Result<(), String>,
    ) {
        let mut buffer = Vec::new();
        if let Err(e) = render(&mut buffer) {
            tracing::warn!("flamegraph: {e}");
            return;
        }
        match std::fs::write(path, &buffer) {
            Ok(()) => tracing::info!(path = %path.display(), bytes = buffer.len(), "cpu profile"),
            Err(e) => tracing::warn!(path = %path.display(), "flamegraph: {e}"),
        }
    }
}

/// The same surface with the feature off: one `None`, and every call site reads
/// identically in both builds.
#[cfg(not(feature = "profiling"))]
mod profiling {
    pub struct Session;
    pub fn start() -> Option<Session> {
        if std::env::var_os("TUILE_PROFILE").is_some() {
            // Silence here would be the worst answer: a farm job asked to
            // profile, found no flamegraphs, and had no way to know the binary
            // simply could not.
            eprintln!(
                "TUILE_PROFILE is set but this build has no profiling — \
                 rebuild with `--features profiling`"
            );
        }
        None
    }
    impl Session {
        pub fn dump(self) {}
    }
}

/// What one run was asked to do.
enum Job {
    Bake(Args),
    /// Open a pack and say what is in it. The operator's half of the split
    /// pipeline: a pack is opaque, and "36 MB" is not an answer to "is this
    /// the right bake, and does it cover the shot".
    Inspect(std::path::PathBuf),
    /// Compare two packs and say what they disagree about.
    Diff(std::path::PathBuf, std::path::PathBuf),
    /// Write a pack's own cameras back out as a tape.
    ///
    /// A pack records the camera each frame was baked for, which makes it the
    /// only exact record of a trajectory that the generator no longer
    /// produces. `tuile-tape pyrenees` emitted a polyline when the first films were
    /// shot and emits a spline now: re-baking the same argument string gives a
    /// different path, so a pack cooked from it cannot be compared with the one
    /// before it. Replaying the poses removes the generator from the question.
    ///
    /// It is the right instrument for re-cooking a pack that is suspected of
    /// carrying the defect — the selection is frozen in the pack, so the only
    /// way to ask whether today's traversal still collapses over the same
    /// ground is to fly exactly the same ground.
    TapeFrom {
        pack: std::path::PathBuf,
        out: std::path::PathBuf,
    },
    /// Open one frame through the render's own path and lay its contents out
    /// on disk, so a person can look at them.
    Dump {
        pack: std::path::PathBuf,
        frame: u32,
    },
    /// Bring a reference imagery's tiles into the tile store over the ground
    /// a pack's imagery covers, and bake nothing.
    ///
    /// A film's imagery is brought to one tone against a reference: another
    /// imagery of the same ground, homogeneous where the film's is a
    /// patchwork of captures. It is not drawn, so no bake ever fetches it;
    /// this does, into the same store, as one more layer.
    Reference {
        pack: std::path::PathBuf,
        /// The ion asset of the reference imagery.
        asset: i64,
        /// No reference tile is asked for finer than this level of the
        /// film's own imagery: a tone is not a matter of detail.
        cap: u32,
    },
    /// Bake the same scene live, again, and compare it against a pack tile
    /// for tile and byte for byte.
    Verify {
        pack: std::path::PathBuf,
        /// Les mêmes sources que la cuisson, sinon la comparaison porte sur
        /// une autre scène et le digest la refusera avant même de comparer.
        imagery: Option<i64>,
        terrain: Option<i64>,
        tape: std::path::PathBuf,
        viewport: (f64, f64),
    },
}

struct Args {
    tape: std::path::PathBuf,
    out: std::path::PathBuf,
    first: u32,
    last: u32,
    viewport: (f64, f64),
    /// L'erreur d'écran maximale de la sélection, ou `None` pour le défaut.
    ///
    /// Un pack EST la cuisson des réglages qui l'ont produit, et celui-ci
    /// décide combien de tuiles y entrent — donc leur finesse, et par
    /// ricochet celle de l'imagerie, qui est choisie à partir du niveau de
    /// terrain. Il était le seul paramètre de cuisson que le lanceur savait
    /// nommer sans pouvoir le transmettre : `JOB_SSE` traversait
    /// `bake_job.sh`, s'y faisait afficher, et n'allait pas plus loin. Les
    /// packs de septembre 2026 ont tous été cuits à 16 pendant que la clé qui
    /// les nomme annonçait 3.
    sse: Option<f64>,
    /// L'asset d'imagerie ion, ou `None` pour le défaut (Bing Aerial).
    imagery: Option<i64>,
    /// L'asset de terrain ion, ou `None` pour le défaut (World Terrain).
    terrain: Option<i64>,
    /// The catalogue document `relief` and `surveyed` are entries of: see
    /// `--catalogue`. `None` and the bake names its relief by asset alone,
    /// as it always has.
    catalogue: Option<std::path::PathBuf>,
    /// The ground's relief, named as an entry of that catalogue rather than
    /// as an asset: see `--relief`.
    relief: Option<String>,
    /// What is draped over the ground, named as an entry of that
    /// catalogue rather than as an asset: see `--drape`.
    drape: Option<String>,
    /// The reliefs surveyed from the air laid over the ground, in the order
    /// they are laid: see `--surveyed`. Empty, and none is laid — a bake
    /// lays what it is asked for and nothing else.
    surveyed: Vec<String>,
    /// What the pack carries for its tiles: see `--content`.
    content: tuile_pack::Content,
    /// The pack this bake is the re-bake of: see `--rebake`.
    rebake: Option<std::path::PathBuf>,
    /// Whether `--frames` was given: a re-bake then bakes that part of the
    /// old pack's frames instead of all of them.
    frames_given: bool,
    /// Whether a re-bake that does not draw what the old pack drew is
    /// written anyway: see `--accept-drift`.
    accept_drift: bool,
    /// The file naming the imagery's substitute: see `--substitute`.
    substitute: Option<std::path::PathBuf>,
}

const USAGE: &str = "\
usage: tuile-bake --tape <path.mcap> --frames <first>:<last> --out <path.tuilepack>
                  [--viewport <w>x<h>] [--sse <error>]
                  [--imagery <ion asset>] [--terrain <ion asset>]
                  [--catalogue <path.toml|path.json>]
                  [--relief <catalogue id>] [--surveyed <catalogue id>]...
                     the ground's relief named as an entry of that
                     catalogue instead of as an asset, and the reliefs
                     surveyed from the air laid over it, in order; nothing
                     is laid that is not named
                  [--drape <catalogue id>]
                     what is drawn over the ground, named as an entry of
                     that catalogue instead of as an asset; with --relief,
                     a bake asks no asset service and needs no credential
                  [--content embedded|references|both]
                  [--substitute <layers.tuile>]   (the imagery's far tiles
                  from the substitute its layer names in that file — the
                  viewer's [[<section>.imagery]] layers; its tiles kept in
                  the tile store as a layer of their own)
       tuile-bake --rebake <old.tuilepack> --out <path.tuilepack> [--sse <error>]
                  [--content references|both]   (the old pack's own cameras,
                  frames and viewport; refuses unless every frame selects and
                  drapes what the old pack did)
       tuile-bake --inspect <path.tuilepack>
tuile-bake --reference <path.tuilepack> [--reference-asset 3954] [--reference-cap 14]
                     bring a reference imagery's tiles into the tile store
                     over the ground the pack's imagery covers; bakes nothing
       tuile-bake --diff <a.tuilepack> <b.tuilepack>
       tuile-bake --dump <path.tuilepack> --frame <n>
       tuile-bake --verify <path.tuilepack> --tape <path.mcap> [--viewport <w>x<h>]

environment:
  TUILE_ION_TOKEN    required, unless both --relief and --drape name
                     entries of a catalogue: then nothing is fetched from an
                     asset service and no credential is carried
  TUILE_CACHE_DIR    where to keep the tile cache (strongly advised: a bake is
                     the one process that pays for a cold one)
  TUILE_MAX_SSE      a le dernier mot sur --sse, et c'est voulu : c'est le
                     bouton d'un balayage machine, qui doit pouvoir répondre
                     « ce qu'un autre seuil aurait sélectionné » sans qu'on
                     reconstruise une image pour chaque valeur
  TUILE_SESSION_THREADS     session runtime workers (default: available threads)
  TUILE_TILES_THREADS       tile store runtime workers (default: available threads)
  TUILE_DECODE_THREADS      decode and resample threads (default: cores - 1)
  TUILE_FINISH_THREADS      tile finishing threads (default: one per core)
  TUILE_FETCHES             tile requests in flight (default 64)
  TUILE_HTTP_IDLE_PER_HOST  keep-alive connections per host (default 64)
  TUILE_PROJECTION_ZONES, TUILE_PROJECTION_RANGES, TUILE_FLUSH_ZONES,
  TUILE_UPLOAD_PARTS, TUILE_DEDUP, TUILE_EXTRACT_ZONES, TUILE_EXTRACT_TILES,
  TUILE_EXTRACT_PUT_PARTS   tile store concurrency (defaults in tuile-tile-server)
  TUILE_*            every traversal knob the render honours is honoured here,
                     because they are read by the same code — and a pack is the
                     bake of the settings it was made with, not of the defaults
";

fn parse_args() -> Result<Job, String> {
    parse_from(std::env::args().skip(1))
}

/// The job `argv` asks for, the program's own name already dropped. Taken
/// apart from [`parse_args`] so that what the command line means is a thing
/// the tests can state, argument by argument, without a process.
fn parse_from(argv: impl IntoIterator<Item = String>) -> Result<Job, String> {
    let mut tape = None;
    let mut out = None;
    let mut frames = None;
    let mut viewport = (1280.0, 960.0);
    let mut verify: Option<std::path::PathBuf> = None;
    let mut dump: Option<std::path::PathBuf> = None;
    let mut frame: u32 = 1;
    let mut sse: Option<f64> = None;
    let mut imagery: Option<i64> = None;
    let mut terrain: Option<i64> = None;
    let mut content: Option<tuile_pack::Content> = None;
    let mut rebake: Option<std::path::PathBuf> = None;
    let mut accept_drift = false;
    let mut substitute: Option<std::path::PathBuf> = None;
    let mut reference: Option<std::path::PathBuf> = None;
    let mut reference_asset: i64 = SENTINEL_2;
    let mut reference_cap: u32 = 14;
    let mut catalogue: Option<std::path::PathBuf> = None;
    let mut relief: Option<String> = None;
    let mut drape: Option<String> = None;
    let mut surveyed: Vec<String> = Vec::new();
    let mut argv = argv.into_iter();
    while let Some(arg) = argv.next() {
        let mut value = || argv.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--inspect" => return Ok(Job::Inspect(value()?.into())),
            "--verify" => verify = Some(std::path::PathBuf::from(value()?)),
            "--dump" => dump = Some(std::path::PathBuf::from(value()?)),
            "--frame" => frame = value()?.parse().map_err(|_| "--frame wants a number")?,
            "--tape-from" => {
                let pack = std::path::PathBuf::from(value()?);
                let out = std::path::PathBuf::from(value()?);
                return Ok(Job::TapeFrom { pack, out });
            }
            "--diff" => {
                let a = std::path::PathBuf::from(value()?);
                let b = std::path::PathBuf::from(value()?);
                return Ok(Job::Diff(a, b));
            }
            "--tape" => tape = Some(std::path::PathBuf::from(value()?)),
            "--out" => out = Some(std::path::PathBuf::from(value()?)),
            "--frames" => frames = Some(value()?),
            "--imagery" => {
                imagery = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--imagery wants an ion asset id")?,
                )
            }
            "--terrain" => {
                terrain = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--terrain wants an ion asset id")?,
                )
            }
            "--catalogue" => catalogue = Some(std::path::PathBuf::from(value()?)),
            "--relief" => relief = Some(value()?),
            "--drape" => drape = Some(value()?),
            "--surveyed" => surveyed.push(value()?),
            "--content" => {
                content = Some(match value()?.as_str() {
                    "embedded" => tuile_pack::Content::Embedded,
                    "references" => tuile_pack::Content::References,
                    "both" => tuile_pack::Content::Both,
                    _ => return Err("--content wants embedded, references or both".into()),
                })
            }
            "--rebake" => rebake = Some(std::path::PathBuf::from(value()?)),
            "--accept-drift" => accept_drift = true,
            "--substitute" => substitute = Some(std::path::PathBuf::from(value()?)),
            "--reference" => reference = Some(std::path::PathBuf::from(value()?)),
            "--reference-asset" => {
                reference_asset = value()?
                    .parse()
                    .map_err(|_| "--reference-asset wants an ion asset id")?
            }
            "--reference-cap" => {
                reference_cap = value()?
                    .parse()
                    .map_err(|_| "--reference-cap wants a level")?
            }
            "--sse" => {
                let v: f64 = value()?.parse().map_err(|_| "--sse wants a number")?;
                // Fini ET positif : `NaN` passerait un simple `<= 0.0`, et un
                // seuil `NaN` ne compare vrai avec rien — la traversée ne
                // raffinerait plus jamais, sans rien dire.
                if !v.is_finite() || v <= 0.0 {
                    return Err("--sse wants a finite, positive error".into());
                }
                sse = Some(v);
            }
            "--viewport" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or("--viewport wants <w>x<h>")?;
                viewport = (
                    w.parse().map_err(|_| "--viewport width")?,
                    h.parse().map_err(|_| "--viewport height")?,
                );
            }
            "-h" | "--help" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n\n{USAGE}")),
        }
    }
    if let Some(pack) = dump {
        return Ok(Job::Dump { pack, frame });
    }
    if let Some(pack) = reference {
        return Ok(Job::Reference {
            pack,
            asset: reference_asset,
            cap: reference_cap,
        });
    }
    if let Some(pack) = verify {
        return Ok(Job::Verify {
            pack,
            imagery,
            terrain,
            // Required, and this is the point of the mode. Comparing a pack
            // against itself proves nothing: the first version of this read
            // the pack twice — once through the render's session, once
            // through the reader — and both agreed perfectly about a byte
            // that had been flipped in the file. A pack is only shown to be a
            // substitute by comparing it against the thing it substitutes.
            tape: tape.ok_or(
                "--verify needs --tape: a pack compared against itself agrees \
                 with itself, including about its own corruption",
            )?,
            viewport,
        });
    }
    // A relief named in a catalogue is named once, and in a catalogue the
    // bake has. Said plainly here rather than read as a silent default:
    // a bake that quietly drew the world's coarse relief where a survey was
    // asked for would be a film nobody could tell from a correct one.
    if catalogue.is_none() && (relief.is_some() || drape.is_some() || !surveyed.is_empty()) {
        return Err(
            "--relief, --drape and --surveyed name entries of a catalogue: give \
             --catalogue <path> as well"
                .into(),
        );
    }
    if relief.is_some() && terrain.is_some() {
        return Err(
            "--relief and --terrain both name the ground's relief: give one of them".into(),
        );
    }
    if drape.is_some() && imagery.is_some() {
        return Err(
            "--drape and --imagery both name what is drawn over the ground: give one of them"
                .into(),
        );
    }
    // A re-bake takes its frames, like its cameras, from the pack it re-bakes.
    let frames_given = frames.is_some();
    let frames = match (&rebake, frames) {
        (_, Some(frames)) => frames,
        (Some(_), None) => "1:1".to_string(),
        (None, None) => return Err("--frames is required".into()),
    };
    let (first, last) = frames
        .split_once(':')
        .ok_or("--frames wants <first>:<last>")?;
    let first: u32 = first.parse().map_err(|_| "--frames first")?;
    let last: u32 = last.parse().map_err(|_| "--frames last")?;
    if last < first {
        return Err(format!("--frames {first}:{last} runs backwards"));
    }
    Ok(Job::Bake(Args {
        tape: match (&rebake, tape) {
            (_, Some(tape)) => tape,
            (Some(old), None) => old.clone(),
            (None, None) => return Err("--tape is required".into()),
        },
        out: out.ok_or("--out is required")?,
        first,
        last,
        viewport,
        sse,
        imagery,
        terrain,
        catalogue,
        relief,
        drape,
        surveyed,
        // A re-bake exists to turn a pack into references to the tile store;
        // a bake embeds, as it always has.
        content: content.unwrap_or(if rebake.is_some() {
            tuile_pack::Content::References
        } else {
            tuile_pack::Content::Embedded
        }),
        rebake,
        frames_given,
        accept_drift,
        substitute,
    }))
}

/// Worker threads of the runtime a store's requests run on.
const IO_THREADS: usize = 2;

/// The runtime a store's requests run on, kept by the caller for as long as
/// the store: threads of its own, so the store's own runtime only waits.
fn io_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(IO_THREADS)
        .thread_name("tuile-store-io")
        .enable_all()
        .build()
        .map_err(|e| format!("the store's I/O runtime: {e}"))
}

pub(crate) fn main() -> std::process::ExitCode {
    // The determinism trace (`tuile_det`) is off unless asked for, with
    // `TUILE_LOG=tuile_det=info` (a farm job's `--trace`). It writes a line per visited tile per
    // pass: on by default it was 136 MB for 96 frames, and it cost a pass
    // more than the traversal did (3.5 ms against 1.3).
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("TUILE_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,tuile_det=off")),
        )
        .init();

    // Started before anything and dumped on both ways out. A profile that only
    // exists when the run succeeded is missing exactly when it is wanted.
    let profile = profiling::start();
    let outcome = run();
    if let Some(profile) = profile {
        profile.dump();
    }
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            // Loud and on stderr: a bake that half-worked and exited zero would
            // hand the render job a pack with a hole in it.
            eprintln!("BAKE-FAIL {message}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    match parse_args()? {
        Job::Inspect(path) => inspect(&path),
        Job::Diff(a, b) => diff(&a, &b),
        Job::Dump { pack, frame } => dump_frame(&pack, frame),
        Job::TapeFrom { pack, out } => tape_from(&pack, &out),
        Job::Verify {
            pack,
            tape,
            viewport,
            imagery,
            terrain,
        } => verify(&pack, &tape, viewport, imagery, terrain),
        Job::Reference { pack, asset, cap } => reference(&pack, asset, cap),
        Job::Bake(args) => bake(args),
    }
}

/// ion's asset id for the cloudless Sentinel-2 composite: one picture of the
/// whole ground, which is what a reference is for.
const SENTINEL_2: i64 = 3954;
/// A reference imagery is kept as long as the film's own: it is a provider's
/// content like any other, and is not made durable here.
const REFERENCE_EXPIRY_DAYS: u64 = 152;

/// Brings a reference imagery into the tile store over a pack's ground: see
/// [`Job::Reference`].
fn reference(path: &std::path::Path, asset: i64, cap: u32) -> Result<(), String> {
    use tuile_core::raster::{ImageryCoord, Projection, TilingScheme};
    use tuile_tile_server::Grid;

    let token = std::env::var("TUILE_ION_TOKEN")
        .map_err(|_| "TUILE_ION_TOKEN is not set; the reference is read from ion")?;
    let head = {
        use std::io::Read;
        let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut head = vec![0u8; tuile_pack::PREAMBLE];
        file.read_exact(&mut head)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let start =
            tuile_pack::blob_start(&head).map_err(|e| format!("{}: {e}", path.display()))?;
        head.resize(start as usize, 0);
        file.read_exact(&mut head[tuile_pack::PREAMBLE..])
            .map_err(|e| format!("{}: {e}", path.display()))?;
        head
    };
    let pack =
        tuile_pack::Pack::open_table(&head).map_err(|e| format!("{}: {e}", path.display()))?;
    let (_, imagery_layer) = pack.store_layers().ok_or_else(|| {
        format!(
            "{}: a pack of no reference names no imagery to bring a reference under",
            path.display()
        )
    })?;
    let film = pack.imagery_tiles();
    if film.is_empty() {
        return Err(format!(
            "{}: the pack refers to no imagery tile",
            path.display()
        ));
    }
    let layer = tuile_bake::source_namespace(asset);

    let mut config = tuile_bake::GlobeConfig::new(&token);
    if let Ok(dir) = std::env::var("TUILE_CACHE_DIR") {
        config.cache_dir = Some(dir.into());
    }
    // The store's requests run on it too (`tiles` module).
    let runtime = io_runtime()?;
    // The reference first, to know what it is; then the store, with a layer
    // for it; then its tiles. Each on its own turn of the runtime: the store
    // drives one of its own.
    let reference = runtime
        .block_on(tuile_bake::ReferenceImagery::open(&config, asset))
        .map_err(|e| e.to_string())?;
    let grid = match reference.scheme.projection {
        Projection::WebMercator => Grid::WebMercator,
        Projection::Geographic => Grid::Geographic,
    };
    let (tile_type, content_type) = match reference.extension.as_str() {
        "jpg" | "jpeg" => ("jpeg", "image/jpeg"),
        "png" => ("png", "image/png"),
        other => {
            return Err(format!(
                "the reference serves .{other} tiles, which the store has no name for"
            ))
        }
    };
    let reference_layer = tuile_tile_server::LayerDef {
        name: layer.clone(),
        grid,
        tile_type: tile_type.into(),
        tile_compression: "none".into(),
        // As the store's other layers of each grid are cut.
        zone_level: match grid {
            Grid::WebMercator => 10,
            Grid::Geographic => 9,
        },
        expiry_days: Some(REFERENCE_EXPIRY_DAYS),
        content_type: content_type.into(),
        // Measured against, never named by a pack: no index.
        index: false,
        licence: None,
        attribution: None,
        derived_from: None,
    };
    let store = tiles::Tiles::from_env_with(runtime.handle(), Some(reference_layer))?
        .ok_or("TUILE_TILES_BUCKET is not set: there is no store to bring the reference into")?;
    // The grid the film's own imagery is addressed on, from the store.
    let own = match store.grid(imagery_layer) {
        Some(Grid::Geographic) => TilingScheme::geographic(),
        Some(Grid::WebMercator) => TilingScheme::web_mercator(),
        None => return Err(format!("the store has no layer {imagery_layer}")),
    };
    // Under each of the film's tiles, the reference's tiles of the finest
    // level that is no finer than the film's tile — nor than the cap.
    let scheme = reference.scheme;
    let mut wanted = std::collections::BTreeSet::new();
    for (level, x, y) in film.keys() {
        let coord = ImageryCoord {
            level: u32::from(*level),
            x: u64::from(*x),
            y: u64::from(*y),
        };
        let rect = own.tile_rect(coord);
        let as_wide = own
            .tile_rect(ImageryCoord {
                level: coord.level.min(cap),
                x: 0,
                y: 0,
            })
            .width();
        let at = (scheme.minimum_level..=scheme.maximum_level)
            .rev()
            .find(|l| {
                scheme
                    .tile_rect(ImageryCoord {
                        level: *l,
                        x: 0,
                        y: 0,
                    })
                    .width()
                    >= as_wide * 0.999
            })
            .unwrap_or(scheme.minimum_level);
        wanted.extend(
            scheme
                .tiles_in_rectangle(&rect, at)
                .into_iter()
                .map(|c| (c.level, c.x, c.y)),
        );
    }
    let wanted: Vec<ImageryCoord> = wanted
        .into_iter()
        .map(|(level, x, y)| ImageryCoord { level, x, y })
        .collect();
    let fetched = runtime.block_on(reference.fetch(&wanted, store.cache()));
    // Flushed whether or not every tile came: what was fetched is worth
    // keeping.
    store.flush()?;
    let fetched = fetched.map_err(|e| e.to_string())?;
    println!(
        "REFERENCE layer={layer} under={imagery_layer} film_tiles={} asked={} there={} absent={} mb={:.1}",
        film.len(),
        fetched.asked,
        fetched.there,
        fetched.absent,
        fetched.bytes as f64 / 1e6
    );
    Ok(())
}

/// Reads a pack back and reports what a render would get from it.
///
/// Deliberately reads the payloads rather than only the table: a pack whose
/// blocks do not decompress is a pack that fails on a farm node at 3 a.m., and
/// the cost of finding that out here is seconds.
/// Writes a pack's own cameras back out as a tape.
///
/// The exact poses, in frame order, so a re-bake flies the ground the pack was
/// cooked for rather than whatever the generator produces today. The viewport
/// travels in the pack too and is printed rather than written: it is a bake
/// argument, not a pose, and passing the wrong one changes the texel target
/// and therefore the selection — which would defeat the whole point.
fn tape_from(pack: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(pack).map_err(|e| format!("reading {}: {e}", pack.display()))?;
    let opened = tuile_pack::Pack::open(&bytes).map_err(|e| format!("{e}"))?;
    let (first, last) = opened.frame_range();

    let mut tape =
        tuile_tape::Tape::recording(out).map_err(|e| format!("opening {}: {e}", out.display()))?;
    let mut viewport: Option<[f64; 2]> = None;
    for number in first..=last {
        let view = opened
            .view_of(number)
            .map_err(|e| format!("frame {number}: {e}"))?;
        // Every frame of one shot shares a viewport; a pack whose frames
        // disagree was cooked by two different runs, and replaying it would
        // hand the re-bake a texel target that belongs to neither.
        match viewport {
            None => viewport = Some(view.viewport_px),
            Some(seen) if seen != view.viewport_px => {
                return Err(format!(
                    "frame {number} was baked at {:?} and an earlier one at {seen:?}: \
                     this pack does not describe one shot",
                    view.viewport_px
                ))
            }
            Some(_) => {}
        }
        tape.push(tuile_tape::Frame {
            position: view.position,
            direction: view.direction,
            up: view.up,
            fovy: view.fovy_rad,
        });
    }
    let written = tape.finish().map_err(|e| format!("{e}"))?;
    let [w, h] = viewport.unwrap_or([0.0, 0.0]);
    println!("{}: {written} frames ({first}..{last})", out.display());
    println!("rebake with: --viewport {w:.0}x{h:.0} --frames {first}:{last}");
    Ok(())
}

fn inspect(path: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let pack = tuile_pack::Pack::open(&bytes).map_err(|e| e.to_string())?;
    let (first, last) = pack.frame_range();
    println!("scene    {}", pack.scene_digest());
    println!("culling  {}", pack.culling());
    println!("frames   {first}..={last}");
    if let Ok(view) = pack.view_of(first) {
        println!("viewport {}×{}", view.viewport_px[0], view.viewport_px[1]);
    }
    println!("origin   {:?}", pack.render_origin());
    println!("tiles    {} distinct (id, drape)", pack.tile_count());
    println!("bytes    {}", bytes.len());
    println!("version  {}", pack.version());
    println!("content  {:?}", pack.content());
    // What relief went into it, in words rather than as a number: the one
    // line that says which ground a film was baked with, and the reliefs
    // surveyed from the air laid over it.
    println!("relief   {}", pack.relief());
    // What it was baked from: a pack of references names its terrain and its
    // imagery as the tile store's layers, which are named after the assets.
    match pack.store_layers() {
        Some((terrain, imagery)) => println!(
            "sources  terrain {terrain}, imagery {}",
            if imagery.is_empty() { "none" } else { imagery }
        ),
        None => {
            println!("sources  not recorded: an embedded pack does not say what it was baked from")
        }
    }
    for (index, layer) in pack.substitute_layers().iter().enumerate() {
        println!("substitute {index}  {layer}");
    }
    if let Some((terrain, imagery)) = pack.store_layers() {
        // What the references are into, and how much of the store they name.
        let mut referring = 0usize;
        let mut cut_from_an_ancestor = 0usize;
        let mut placements = 0usize;
        let mut terrain_tiles = std::collections::BTreeSet::new();
        let mut imagery_tiles = std::collections::BTreeSet::new();
        let mut imagery_levels = std::collections::BTreeMap::<u8, usize>::new();
        let mut seen = std::collections::BTreeSet::new();
        for frame in first..=last {
            for tile in pack.frame(frame).map_err(|e| e.to_string())? {
                if !seen.insert((tile.id(), tile.drape())) {
                    continue;
                }
                let Some(refs) = tuile_pack::refs_of(&tile) else {
                    continue;
                };
                referring += 1;
                let (level, x, y) = tuile_core::source::TileId(tile.id()).terrain_coord();
                let source = refs.terrain;
                if (
                    u32::from(source.level),
                    u64::from(source.x),
                    u64::from(source.y),
                ) != (level, x, y)
                {
                    cut_from_an_ancestor += 1;
                }
                terrain_tiles.insert((source.level, source.x, source.y));
                placements += refs.imagery.len();
                for placed in &refs.imagery {
                    if imagery_tiles.insert((placed.tile.level, placed.tile.x, placed.tile.y)) {
                        *imagery_levels.entry(placed.tile.level).or_default() += 1;
                    }
                }
            }
        }
        println!("store    terrain layer {terrain}, imagery layer {imagery}");
        println!(
            "refs     {referring} of {} tiles refer to the store; {cut_from_an_ancestor} meshes cut from an ancestor",
            seen.len()
        );
        println!(
            "         {} terrain tiles, {} imagery tiles ({placements} placements), by imagery level {imagery_levels:?}",
            terrain_tiles.len(),
            imagery_tiles.len()
        );
    }

    let mut total_selected = 0usize;
    let mut payload_bytes = 0usize;
    // Ce que la compression achète, PAR NATURE de charge utile.
    //
    // Le total seul ne répond pas à la question qui compte : un PNG est déjà
    // du DEFLATE, et le compresser une seconde fois peut très bien ne rien
    // gagner tout en coûtant du temps aux deux bouts. Des sommets en f32, eux,
    // sont pleins de motifs. Mélanger les deux dans un seul pourcentage cache
    // exactement ce qu'on voudrait décider.
    let mut by_kind: std::collections::BTreeMap<&'static str, (usize, usize, usize)> =
        std::collections::BTreeMap::new();
    for frame in first..=last {
        let tiles = pack.frame(frame).map_err(|e| e.to_string())?;
        total_selected += tiles.len();
        let mut textured = 0usize;
        for tile in &tiles {
            for (block, what) in [
                (tile.positions(), "positions"),
                (tile.normals(), "normals"),
                (tile.uvs(), "uvs"),
                (tile.indices(), "indices"),
                (tile.texture(), "texture"),
            ] {
                if let Some(block) = block {
                    // La texture passe par `Pack::texture`, qui sait que son
                    // format porte déjà sa compression ; la décompresser
                    // ici échouerait sur un pack parfaitement sain.
                    let decoded = if what == "texture" {
                        pack.texture(tile)
                    } else {
                        pack.payload(block, what)
                    }
                    .map_err(|e| format!("frame {frame}: {e}"))?;
                    payload_bytes += decoded.len();
                    let e = by_kind.entry(what).or_default();
                    e.0 += 1;
                    e.1 += block.raw() as usize;
                    e.2 += block.stored() as usize;
                    if what == "texture" {
                        textured += 1;
                    }
                }
            }
        }
        let view = pack.view_of(frame).map_err(|e| e.to_string())?;
        println!(
            "  frame {frame:>5}: {:>5} tiles, {textured} textured, eye {:?}",
            tiles.len(),
            view.position
        );
    }
    // The number the whole container exists for. A shot whose frames reuse
    // their ground stores it once; one that does not is a shot the pack cannot
    // help, and that is worth knowing before a farm waits on it.
    println!(
        "reuse    {total_selected} selections over {} stored tiles ({:.1}x)",
        pack.tile_count(),
        total_selected as f64 / pack.tile_count().max(1) as f64
    );
    println!(
        "payloads {payload_bytes} bytes raw, {:.0}% of it stored",
        100.0 * bytes.len() as f64 / payload_bytes.max(1) as f64
    );
    println!("what        selections        raw       stored   saved");
    for (what, (count, raw, stored)) in &by_kind {
        println!(
            "  {what:<10} {count:>10} {:>10.1} Mo {:>8.1} Mo {:>6.1}%",
            *raw as f64 / 1e6,
            *stored as f64 / 1e6,
            100.0 * (1.0 - *stored as f64 / (*raw).max(1) as f64)
        );
    }
    Ok(())
}

/// What a pack decided, without its payloads: enough to bake it again and
/// to tell whether the new bake decided the same.
struct Plan {
    first: u32,
    last: u32,
    viewport: (f64, f64),
    scene: String,
    poses: Vec<tuile_tape::Frame>,
    /// Per frame, the tiles drawn and how each is draped, in order.
    selection: Vec<Vec<(u64, u64)>>,
    /// The terrain and imagery the pack was baked from, where it says: a
    /// pack of references names them, an embedded one of an earlier version
    /// does not. No imagery at all is `Some((terrain, None))`.
    sources: Option<(i64, Option<i64>)>,
    /// What relief the pack says it was baked with, in words: unsaid by
    /// every pack written before it could say.
    relief: tuile_pack::Relief,
}

/// Reads a pack's plan from its table alone — a pack may be gigabytes, and
/// its table is what says all of this.
fn plan_of(path: &std::path::Path) -> Result<Plan, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = vec![0u8; tuile_pack::PREAMBLE];
    file.read_exact(&mut head)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let start = tuile_pack::blob_start(&head).map_err(|e| format!("{}: {e}", path.display()))?;
    head.resize(start as usize, 0);
    file.read_exact(&mut head[tuile_pack::PREAMBLE..])
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let pack =
        tuile_pack::Pack::open_table(&head).map_err(|e| format!("{}: {e}", path.display()))?;
    let (first, last) = pack.frame_range();
    let mut plan = Plan {
        first,
        last,
        viewport: (0.0, 0.0),
        scene: pack.scene_digest().to_string(),
        poses: Vec::new(),
        selection: Vec::new(),
        sources: pack.store_layers().and_then(|(terrain, imagery)| {
            Some((
                tuile_bake::asset_of_namespace(terrain)?,
                tuile_bake::asset_of_namespace(imagery),
            ))
        }),
        relief: pack.relief(),
    };
    for number in first..=last {
        let view = pack
            .view_of(number)
            .map_err(|e| format!("frame {number}: {e}"))?;
        let viewport = (view.viewport_px[0], view.viewport_px[1]);
        if number > first && viewport != plan.viewport {
            return Err(format!(
                "frame {number} was baked at another viewport: not one shot"
            ));
        }
        plan.viewport = viewport;
        plan.poses.push(tuile_tape::Frame {
            position: view.position,
            direction: view.direction,
            up: view.up,
            fovy: view.fovy_rad,
        });
        let tiles = pack
            .frame(number)
            .map_err(|e| format!("frame {number}: {e}"))?;
        plan.selection
            .push(tiles.iter().map(|t| (t.id(), t.drape())).collect());
    }
    Ok(plan)
}

/// Fails unless the pack at `new` draws, frame for frame, the tiles `old`
/// drew, under the same drapes.
///
/// A drape's identity is the imagery tiles it is composed of, so "same
/// tiles, same drapes" is "the same ground under the same pictures" — which
/// is what lets a pack of references stand in for the pack it was baked from.
fn same_plan(old: &Plan, new: &std::path::Path) -> Result<(), String> {
    let new = plan_of(new)?;
    if new.first < old.first || new.last > old.last {
        return Err(format!(
            "REBAKE-DIFFERS frames {}..{} against {}..{}",
            new.first, new.last, old.first, old.last
        ));
    }
    let mut differing = Vec::new();
    let then = &old.selection[(new.first - old.first) as usize..];
    for (index, (was, is)) in then.iter().zip(&new.selection).enumerate() {
        let (mut was, mut is) = (was.clone(), is.clone());
        was.sort_unstable();
        is.sort_unstable();
        if was != is {
            let same_ground = was.iter().map(|t| t.0).eq(is.iter().map(|t| t.0));
            differing.push((new.first + index as u32, was.len(), is.len(), same_ground));
        }
    }
    if differing.is_empty() {
        println!(
            "REBAKE-SAME frames={} tiles and drapes, frame for frame",
            new.selection.len()
        );
        return Ok(());
    }
    for (frame, was, is, same_ground) in differing.iter().take(8) {
        println!(
            "  frame {frame}: {was} tiles then, {is} now — {}",
            if *same_ground {
                "same ground, draped differently"
            } else {
                "another selection"
            }
        );
    }
    // How far apart, in tiles: what tells a wrong setting from a drift.
    let apart: usize = differing.iter().map(|d| d.1.abs_diff(d.2)).sum();
    Err(format!(
        "REBAKE-DIFFERS {} of {} frames do not draw what the old pack drew (tiles apart {apart})",
        differing.len(),
        new.selection.len()
    ))
}

fn bake(args: Args) -> Result<(), String> {
    tuile_bake::memory::export_metrics_if_asked();
    // The store's requests, for as long as the bake: see the `tiles` module.
    let io = io_runtime()?;
    let tiles = tiles::Tiles::from_env(io.handle())?;
    let result = bake_with(args, tiles.as_ref());
    // Whatever the bake fetched is published, even if it failed.
    let flushed = tiles.as_ref().map(tiles::Tiles::flush).transpose();
    result.and(flushed.map(|_| ()))
}

/// Bakes the frames asked for of the tape asked for, and says what a launcher
/// reads: the sources, then the key the pack belongs under.
fn bake_tape(token: String, args: &Args, tiles: Option<&tiles::Tiles>) -> Result<(), String> {
    // A relief named in a catalogue, and the reliefs surveyed from the air
    // laid over it: read from the document, refused here by name if a bake
    // cannot read one of them, and asked of the catalogue's own sources by
    // the numbers their ids give. With no catalogue the bake is the bake it
    // always was, its relief an asset and nothing laid over it.
    let catalogue = args
        .catalogue
        .as_deref()
        .map(tuile_bake::catalogued::read_document)
        .transpose()?;
    let (named, surveys) = match &catalogue {
        Some(catalogue) => {
            tuile_bake::catalogued::numbers_of(catalogue, args.relief.as_deref(), &args.surveyed)?
        }
        None => (None, Vec::new()),
    };
    // What is draped over it, named the same way and refused the same way.
    let draped = match (&catalogue, args.drape.as_deref()) {
        (Some(catalogue), Some(id)) => Some(tuile_bake::catalogued::drape_number(catalogue, id)?),
        _ => None,
    };
    let bake = tuile_bake::tape::TapeBake {
        token,
        cache_dir: std::env::var("TUILE_CACHE_DIR").ok().map(Into::into),
        poses: tuile_bake::tape::TapeBake::poses_of(&args.tape)?,
        viewport: args.viewport,
        sse: args.sse,
        terrain: named.or(args.terrain),
        imagery: draped.or(args.imagery),
        content: args.content,
        ground: tuile_bake::open::Ground::Ion,
        night_lights: None,
        night: Default::default(),
        substitute: None,
        sources: None,
        catalogue,
        surveys,
        addressed: Default::default(),
        detail: Vec::new(),
    };
    let bake = match &args.substitute {
        Some(path) => bake.with_substitute_file(path)?,
        None => bake,
    };
    let layers = bake.layers();
    println!(
        "BAKE-SOURCES terrain={} imagery={} ({})",
        layers.0,
        layers.1.as_deref().unwrap_or("none"),
        if args.terrain.is_some()
            || args.relief.is_some()
            || args.imagery.is_some()
            || args.drape.is_some()
        {
            "as asked"
        } else {
            "the defaults"
        }
    );
    // What relief it is the bake of, in the words the pack carries: the one
    // line a launcher and a reader can both read back.
    println!("BAKE-RELIEF {}", bake.baked_with());
    // Its store layer and rule: never its address's token, which is
    // issued at run time and held in memory.
    if let Some(substitute) = &bake.substitute {
        println!("BAKE-SUBSTITUTE {}", substitute.settings_line());
    }
    // The memory line, on a beat, from here to the end of the process: a
    // bake that dies of memory dies without saying so.
    tuile_bake::memory::watch(
        std::time::Duration::from_secs(
            std::env::var("TUILE_MEMORY_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(15),
        ),
        [
            std::env::var("TUILE_CACHE_DIR")
                .ok()
                .map(std::path::PathBuf::from),
            args.out.parent().map(std::path::Path::to_path_buf),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
    let wanted = (args.last as usize).min(bake.poses.len());
    bake.bake(args.first, args.last, &args.out, tiles)?;
    // On stdout, and parseable, because the launcher turns it into an object
    // key.
    println!(
        "BAKE-KEY {}/{}-{wanted}.tuilepack",
        bake.packs(),
        args.first
    );
    Ok(())
}

fn bake_with(args: Args, tiles: Option<&tiles::Tiles>) -> Result<(), String> {
    // **A bake that names both its ground and its drape in a catalogue asks
    // no asset service, so it needs no credential.** That is the point of
    // naming them there: a film of a national survey, over a national
    // imagery, is a film anybody can bake. Anything else still reaches for
    // an asset — the relief's default if no relief is named, the imagery's
    // if no drape is — and the token it is fetched with is required.
    let credential_free = args.rebake.is_none() && args.relief.is_some() && args.drape.is_some();
    let token = match std::env::var("TUILE_ION_TOKEN") {
        Ok(token) => token,
        Err(_) if credential_free => String::new(),
        Err(_) => {
            return Err(
                "TUILE_ION_TOKEN is not set; a bake is the one job that needs it, \
                        unless it names both --relief and --drape in a catalogue"
                    .into(),
            )
        }
    };
    // A tape's frames: the library's own bake, the one a film's production
    // calls too. What follows is the re-bake of an old pack.
    if args.rebake.is_none() {
        return bake_tape(token, &args, tiles);
    }
    if args.substitute.is_some() {
        return Err(
            "--substitute is a tape's bake's: a re-bake keeps the old pack's sources".into(),
        );
    }

    // La tape n'est lue qu'une fois, et pour ce qu'elle contient.
    //
    // Elle l'était deux fois : en octets, pour nommer la scène, et en frames,
    // pour la cuire. Nommer d'après le fichier faisait dépendre le nom de
    // l'emballage — version du writer, répétition des schémas, ordre d'un
    // HashMap — et non de la trajectoire. Voir `digest_of_scene`.
    // A re-bake flies the old pack's own cameras, at its own viewport, over
    // its own frames, and keeps its scene's name: the scene is the same one.
    let old = args.rebake.as_deref().map(plan_of).transpose()?;
    let mut args = args;
    let mut poses = Vec::new();
    match &old {
        Some(old) => {
            // Frame n is pose n − 1; a shard that begins at frame 1351 is
            // padded in front with poses nothing will ask for.
            let first = old
                .poses
                .first()
                .copied()
                .ok_or("the old pack holds no frame")?;
            poses.resize(old.first as usize - 1, first);
            poses.extend(old.poses.iter().copied());
            // All of the old pack's frames, or the part of them asked for.
            (args.first, args.last) = if args.frames_given {
                (args.first.max(old.first), args.last.min(old.last))
            } else {
                (old.first, old.last)
            };
            args.viewport = old.viewport;
        }
        None => {
            let mut tape = tuile_tape::Tape::replaying(&args.tape)
                .map_err(|e| format!("opening {}: {e}", args.tape.display()))?;
            while let Some(frame) = tape.next_frame() {
                poses.push(frame);
            }
        }
    }
    if poses.is_empty() {
        return Err(format!("{} holds no camera frames", args.tape.display()));
    }
    let wanted = (args.last as usize).min(poses.len());
    if args.first as usize > wanted {
        return Err(format!(
            "--frames {}:{} but the tape holds {} frames",
            args.first,
            args.last,
            poses.len()
        ));
    }

    let mut config = tuile_bake::GlobeConfig::new(&token);
    if let Ok(dir) = std::env::var("TUILE_CACHE_DIR") {
        config.cache_dir = Some(dir.into());
    }
    // Posé AVANT la résolution, donc avant le digest.
    //
    // `Session::from_parts` re-résout la traversée par `exact_traversal`
    // (`session.rs:635`) : mettre la valeur ici la fait passer par le même
    // chemin que celui dont le digest est pris, et les deux ne peuvent pas
    // diverger. Posée après, elle serait dans le pack et absente de son nom.
    if let Some(sse) = args.sse {
        config.session.traversal.maximum_screen_space_error = sse;
    }
    // The settings a pack is the bake of. **Resolved** first: every TUILE_*
    // knob the session honours is read by `exact_traversal`, and a digest
    // taken before that would give two packs baked at different screen-space
    // errors the same name — after which they answer for each other.
    // A re-bake is the same scene from the same sources: where the old pack
    // names its terrain and its imagery, those are used, and not whatever
    // the default happens to be — a pack baked from one imagery re-baked
    // from another is another film under the same name. What is asked for
    // on the command line still wins.
    let from_old = old.as_ref().and_then(|old| old.sources);
    if let Some((terrain, imagery)) = from_old {
        config.terrain_asset_id = terrain;
        config.imagery_asset_id = imagery;
    }
    if let Some(id) = args.terrain {
        config.terrain_asset_id = id;
    }
    if let Some(id) = args.imagery {
        // Négatif = pas d'imagerie du tout, la vue de débogage géométrique,
        // même convention que le C ABI (`ffi.rs:244`).
        config.imagery_asset_id = if id < 0 { None } else { Some(id) };
    }
    if let Some(tiles) = tiles {
        let mut namespaces = vec![tuile_bake::source_namespace(config.terrain_asset_id)];
        namespaces.extend(config.imagery_asset_id.map(tuile_bake::source_namespace));
        tiles.check(&namespaces);
        // The scene's slice of the store, local before the first frame, as
        // far as this traversal reads at this picture's height.
        let imagery_layer = config.imagery_asset_id.map(tuile_bake::source_namespace);
        let traversal = tuile_bake::exact_traversal(config.session.traversal.clone());
        let scene_poses = &poses[args.first.max(1) as usize - 1..wanted];
        let sight = tiles::Sight {
            terrain_layer: &namespaces[0],
            imagery_layer: imagery_layer.as_deref(),
            traversal: &traversal,
            viewport_height_px: args.viewport.1,
        };
        // A pack of references draws no imagery: its imagery is projected by
        // the archives' indexes, not their bytes.
        if args.content == tuile_pack::Content::References {
            tiles.project_by_reference(scene_poses, &sight)?;
        } else {
            tiles.project(scene_poses, &sight)?;
        }
        config.tile_cache = Some(tiles.cache());
    }
    // What the pack already holds, mirrored for the loader so it never fetches
    // a drape twice. See `PackedMirror`.
    let packed = PackedMirror::new();
    config.held_drape = Some(packed.held_drape());

    // The tile store's layers this globe's tiles live in: named after the
    // assets, as the store names them.
    let store_layers = (
        tuile_bake::source_namespace(config.terrain_asset_id),
        config.imagery_asset_id.map(tuile_bake::source_namespace),
    );
    println!(
        "BAKE-SOURCES terrain={} imagery={} ({})",
        store_layers.0,
        store_layers.1.as_deref().unwrap_or("none"),
        match (
            args.terrain.is_some() || args.imagery.is_some(),
            from_old.is_some(),
            old.is_some()
        ) {
            (true, ..) => "as asked",
            (false, true, _) => "the old pack's own",
            (false, false, true) =>
                "the defaults: the old pack does not say what it was baked from",
            (false, false, false) => "the defaults",
        }
    );
    let resolved = tuile_bake::exact_traversal(config.session.traversal.clone());
    // The whole tape names the scene, not the range: two shards of one shot
    // must agree on it. See `digest_of_scene`.
    let scene = match &old {
        Some(old) => old.scene.clone(),
        None => digest_of_scene(&poses, args.viewport, &bake_settings(&config, &resolved)),
    };
    let culling = if resolved.cull { "full" } else { "disabled" };
    // A pack of references names the tile store's layers its tiles come
    // from, which are named after the assets like the store itself names
    // them. Without imagery there is nothing to refer to on that side.
    // What it is the bake of, said in words. A re-bake is the same scene
    // from the same sources, so the old pack's own answer is carried
    // forward where it has one and the command line does not name another
    // relief — otherwise the re-bake of a pack baked from a catalogue
    // entry would forget which entry and claim a bare number instead.
    let relief = match (args.terrain, old.as_ref().map(|old| &old.relief)) {
        (Some(asset), _) => tuile_pack::Relief {
            ground: format!("asset:{asset}"),
            surveyed: Vec::new(),
        },
        (None, Some(said)) if !said.is_unsaid() => said.clone(),
        (None, _) => tuile_pack::Relief {
            ground: format!("asset:{}", config.terrain_asset_id),
            surveyed: Vec::new(),
        },
    };
    let pack_content = tuile_bake::bake::PackContent {
        content: args.content,
        terrain_layer: store_layers.0.clone(),
        imagery_layer: store_layers.1.clone().unwrap_or_default(),
        night_layer: String::new(),
        substitute_layers: Vec::new(),
        relief,
    };
    tracing::info!(
        scene,
        culling,
        sse = resolved.maximum_screen_space_error,
        frames = format!("{}:{}", args.first, wanted),
        viewport = format!("{}x{}", args.viewport.0, args.viewport.1),
        "BAKE-BEGIN"
    );

    // The memory line, on a beat, from here to the end of the process.
    //
    // A bake that dies of memory dies without saying so: status 137 arrives
    // from outside, the logs stop mid-sentence, and nothing in them says
    // whether it was the working set, the fetch cache or the pack. Started
    // before the session so the climb has a baseline, and watching the two
    // directories that are RAM on a container with no disk.
    tuile_bake::memory::watch(
        std::time::Duration::from_secs(
            std::env::var("TUILE_MEMORY_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(15),
        ),
        [
            std::env::var("TUILE_CACHE_DIR")
                .ok()
                .map(std::path::PathBuf::from),
            args.out.parent().map(std::path::Path::to_path_buf),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );

    // A pack that only refers to the tile store holds no mesh and no picture:
    // its tiles are named, not drawn, so none is composed or encoded.
    if args.content == tuile_pack::Content::References {
        config.session.finish = tuile_bake::Finish::Identity;
    }
    let mut session =
        tuile_bake::Session::globe(config).map_err(|e| format!("opening the globe: {e}"))?;
    bake_frames(
        &mut session,
        &BakeFrames {
            first: args.first,
            last: wanted as u32,
            viewport: args.viewport,
            out: &args.out,
            scene: SceneName::Given(scene.clone()),
            culling,
            content: &pack_content,
            packed: &packed,
        },
        &mut Poses(&poses),
    )?;

    // On stdout, and parseable, because the launcher turns it into an object
    // key: `packs/<scene>/<first>-<last>.tuilepack`.
    //
    // The scene is the same scene whatever the pack carries of it, so the
    // digest does not change; the key does, or a pack of references would
    // land on the pack that embeds the same frames and replace it.
    let kind = match args.content {
        tuile_pack::Content::References => ".references",
        tuile_pack::Content::Both => ".both",
        _ => "",
    };
    println!(
        "BAKE-KEY packs/{scene}{kind}/{}-{wanted}.tuilepack",
        args.first
    );
    // A re-bake answers for the pack it replaces only if it is the same plan.
    if let Some(old) = &old {
        match same_plan(old, &args.out) {
            Ok(()) => {}
            // Said, and written anyway: today's selection of the same shot,
            // which is what was asked for.
            Err(differs) if args.accept_drift => println!("{differs} — accepted"),
            Err(differs) => return Err(differs),
        }
    }
    Ok(())
}

/// Lays one frame out on disk, through the path a render actually takes.
///
/// Not a reader of its own: it opens the pack with `Session::from_pack` and
/// asks for the frame, so what lands on disk is exactly what a renderer is
/// handed — the same decode, the same texture files, the same URIs. A dump
/// that went round the render path would be a third implementation to keep
/// honest.
fn dump_frame(path: &std::path::Path, number: u32) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let pack = tuile_pack::Pack::open(&bytes).map_err(|e| e.to_string())?;
    let view = pack.view_of(number).map_err(|e| e.to_string())?;

    let mut session = tuile_bake::Session::from_pack(path, None).map_err(|e| e.to_string())?;
    let out = session
        .frame(vec![tuile_core::traversal::ViewStateParams {
            position: glam::DVec3::from_array(view.position),
            direction: glam::DVec3::from_array(view.direction),
            up: glam::DVec3::from_array(view.up),
            viewport_px: glam::dvec2(view.viewport_px[0], view.viewport_px[1]),
            fovy_rad: view.fovy_rad,
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: tuile_core::traversal::Projection::Rectilinear,
        }])
        .map_err(|e| format!("frame {number}: {e}"))?;

    let eye = glam::DVec3::from_array(view.position);
    let mut vertices = 0usize;
    let mut triangles = 0usize;
    let mut texture_bytes = 0usize;
    let mut sizes: std::collections::BTreeMap<(u32, u32), usize> =
        std::collections::BTreeMap::new();
    let mut nearest = f64::INFINITY;
    let mut farthest: f64 = 0.0;
    let mut first_uri = String::new();

    for (index, tile) in out.tiles.iter().enumerate() {
        let mesh = tile
            .content
            .meshes
            .first()
            .ok_or_else(|| format!("tile {} carries no mesh", tile.tile.0))?;
        vertices += mesh.positions.len();
        triangles += mesh.indices.len() / 3;
        let km = (tile.origin_ecef - eye).length() / 1000.0;
        nearest = nearest.min(km);
        farthest = farthest.max(km);
        if let Some(texture) = out
            .texture_png(index, 0)
            .map_err(|e| format!("tile {}: {e}", tile.tile.0))?
        {
            texture_bytes += texture.png.len();
            if first_uri.is_empty() {
                first_uri = texture.uri.clone();
            }
            // The PNG header carries the dimensions: bytes 16..24, big-endian.
            if texture.png.len() > 24 {
                let w = u32::from_be_bytes([
                    texture.png[16],
                    texture.png[17],
                    texture.png[18],
                    texture.png[19],
                ]);
                let h = u32::from_be_bytes([
                    texture.png[20],
                    texture.png[21],
                    texture.png[22],
                    texture.png[23],
                ]);
                *sizes.entry((w, h)).or_default() += 1;
            }
        }
    }

    println!("frame     {number} of {:?}", pack.frame_range());
    println!("tiles     {}", out.tiles.len());
    println!("distance  {nearest:.2} km .. {farthest:.2} km from the eye");
    // The histogram, not just the extremes. A single far tile and a hundred of
    // them are the same two numbers and completely different bugs — and the
    // far side of a planet is exactly what horizon culling exists to remove.
    let edges = [5.0, 10.0, 20.0, 50.0, 100.0, 500.0, 2000.0, f64::INFINITY];
    let mut buckets = [0usize; 8];
    for tile in &out.tiles {
        let km = (tile.origin_ecef - eye).length() / 1000.0;
        buckets[edges.iter().position(|&e| km < e).unwrap_or(7)] += 1;
    }
    let mut low = 0.0;
    print!("          ");
    for (i, &high) in edges.iter().enumerate() {
        if buckets[i] > 0 {
            print!("[{low:.0}-{high:.0}km]={} ", buckets[i]);
        }
        low = high;
    }
    println!();
    // …and by LEVEL, because the distance above is to a tile's rebasing
    // ORIGIN, not to its nearest surface. A level-1 tile spans a quarter of
    // the planet: its origin can sit eleven thousand kilometres away while the
    // tile itself covers the camera. Reading the first histogram alone would
    // report the far side of the world where there is only a coarse ancestor
    // doing its job — and asserting a cause from a proxy is the mistake this
    // whole investigation has been paying for.
    let mut levels: std::collections::BTreeMap<u32, (usize, f64)> =
        std::collections::BTreeMap::new();
    for tile in &out.tiles {
        let (level, _, _) = tile.tile.terrain_coord();
        let km = (tile.origin_ecef - eye).length() / 1000.0;
        let entry = levels.entry(level).or_insert((0, 0.0));
        entry.0 += 1;
        entry.1 = entry.1.max(km);
    }
    println!("by level  (count, farthest origin km)");
    for (level, (n, km)) in &levels {
        println!("   z{level:<3} {n:>4}   {km:>10.1}");
    }
    println!("geometry  {vertices} vertices, {triangles} triangles");
    println!(
        "imagery   {:.1} MB of PNG, sizes {:?}",
        texture_bytes as f64 / 1024.0 / 1024.0,
        sizes
    );
    println!("textures  {first_uri}");
    println!(
        "          (and {} more beside it)",
        out.tiles.len().saturating_sub(1)
    );
    Ok(())
}

/// Says what two packs disagree about, and at what level.
///
/// Built the moment two bakes of one scene, with one warm cache and one set of
/// settings, came out the same size and different bytes. "Different" is not a
/// finding; *which frames, which tiles, and whether it is the ground or the
/// imagery* is. The three questions are asked separately because they have
/// separate causes: a selection that differs is the traversal, a draping that
/// differs is the imagery level, and geometry that differs under an identical
/// id and draping is decoding.
fn diff(a_path: &std::path::Path, b_path: &std::path::Path) -> Result<(), String> {
    let a_bytes = std::fs::read(a_path).map_err(|e| format!("{}: {e}", a_path.display()))?;
    let b_bytes = std::fs::read(b_path).map_err(|e| format!("{}: {e}", b_path.display()))?;
    let a = tuile_pack::Pack::open(&a_bytes).map_err(|e| e.to_string())?;
    let b = tuile_pack::Pack::open(&b_bytes).map_err(|e| e.to_string())?;

    if a.scene_digest() != b.scene_digest() {
        println!(
            "scene    {} vs {} — these are bakes of different scenes",
            a.scene_digest(),
            b.scene_digest()
        );
        return Ok(());
    }
    println!("scene    {} (both)", a.scene_digest());
    if a.frame_range() != b.frame_range() {
        println!("frames   {:?} vs {:?}", a.frame_range(), b.frame_range());
    }

    let (first, last) = a.frame_range();
    let mut same = 0usize;
    for number in first..=last {
        let (Ok(ta), Ok(tb)) = (a.frame(number), b.frame(number)) else {
            println!("  frame {number}: present in only one of the two");
            continue;
        };
        let ids_a: Vec<u64> = ta.iter().map(|t| t.id()).collect();
        let ids_b: Vec<u64> = tb.iter().map(|t| t.id()).collect();
        let drapes_a: Vec<(u64, u64)> = ta.iter().map(|t| (t.id(), t.drape())).collect();
        let drapes_b: Vec<(u64, u64)> = tb.iter().map(|t| (t.id(), t.drape())).collect();

        if ids_a != ids_b {
            let set_a: std::collections::BTreeSet<_> = ids_a.iter().collect();
            let set_b: std::collections::BTreeSet<_> = ids_b.iter().collect();
            // By terrain level, because that is what tells a selection that
            // refined further from one that picked other ground.
            let levels = |only: Vec<&&u64>| {
                let mut by_level = std::collections::BTreeMap::<u32, usize>::new();
                for id in only {
                    *by_level
                        .entry(tuile_core::source::TileId(**id).terrain_coord().0)
                        .or_default() += 1;
                }
                by_level
            };
            println!(
                "  frame {number}: SELECTION differs — {} vs {} tiles; only in the \
                 first, by level {:?}; only in the second {:?}",
                ids_a.len(),
                ids_b.len(),
                levels(set_a.difference(&set_b).collect()),
                levels(set_b.difference(&set_a).collect()),
            );
            continue;
        }
        let redraped = drapes_a
            .iter()
            .zip(drapes_b.iter())
            .filter(|(x, y)| x.1 != y.1)
            .count();
        if redraped > 0 {
            println!(
                "  frame {number}: same {} tiles, but {redraped} are draped \
                 differently — the imagery level, not the ground",
                ids_a.len()
            );
            continue;
        }
        // Same ground, same draping: anything left is the bytes themselves —
        // where both packs carry any.
        if a.content() == tuile_pack::Content::References
            || b.content() == tuile_pack::Content::References
        {
            same += 1;
            continue;
        }
        let mut bytes_differ = 0usize;
        for (x, y) in ta.iter().zip(tb.iter()) {
            if a.baked(x).map_err(|e| e.to_string())? != b.baked(y).map_err(|e| e.to_string())? {
                bytes_differ += 1;
            }
        }
        if bytes_differ > 0 {
            println!(
                "  frame {number}: same {} tiles and drapings, {bytes_differ} \
                 differ in their bytes",
                ids_a.len()
            );
        } else {
            same += 1;
        }
    }
    println!(
        "identical {same} of {} frames",
        usize::try_from(last - first + 1).unwrap_or(0)
    );
    Ok(())
}

/// Bakes the scene again, live, and compares it against the pack.
///
/// This is the test the split pipeline stands on, and the only shape of it
/// that proves anything. A pack is a substitute for a live session; a
/// substitute that hands back *nearly* the same geometry is not a substitute,
/// it is a second implementation, and the difference appears as a render that
/// does not reproduce the one it was meant to.
///
/// It reads the pack through `Session::from_pack` — the render's own path,
/// including the little-endian decode, the texture URI and the vertex counts —
/// and it resolves the same cameras through a live session. Both sides then go
/// through `baked_tile`, so what is compared is what a renderer is handed.
///
/// What it will also catch, and this is worth knowing: a selection that is not
/// reproducible. If the live session picks different ground this time, the
/// comparison fails, and it should — a pack of a selection that cannot be
/// reproduced is a pack nobody can check.
fn verify(
    path: &std::path::Path,
    tape_path: &std::path::Path,
    viewport: (f64, f64),
    imagery: Option<i64>,
    terrain: Option<i64>,
) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let pack = tuile_pack::Pack::open(&bytes).map_err(|e| e.to_string())?;
    let (first, last) = pack.frame_range();

    let token = std::env::var("TUILE_ION_TOKEN")
        .map_err(|_| "TUILE_ION_TOKEN is not set; --verify bakes the scene again")?;
    // Les poses, pas le fichier : `digest_of_scene` nomme la trajectoire.
    let mut replay = tuile_tape::Tape::replaying(tape_path)
        .map_err(|e| format!("opening {}: {e}", tape_path.display()))?;
    let mut poses = Vec::new();
    while let Some(frame) = replay.next_frame() {
        poses.push(frame);
    }
    let mut config = tuile_bake::GlobeConfig::new(&token);
    if let Ok(dir) = std::env::var("TUILE_CACHE_DIR") {
        config.cache_dir = Some(dir.into());
    }
    if let Some(id) = terrain {
        config.terrain_asset_id = id;
    }
    if let Some(id) = imagery {
        config.imagery_asset_id = if id < 0 { None } else { Some(id) };
    }
    let resolved = tuile_bake::exact_traversal(config.session.traversal.clone());
    let scene = digest_of_scene(&poses, viewport, &bake_settings(&config, &resolved));
    if scene != pack.scene_digest() {
        return Err(format!(
            "this pack is a bake of scene {}, and the tape and settings given \
             here are scene {scene}",
            pack.scene_digest()
        ));
    }

    let mut live =
        tuile_bake::Session::globe(config).map_err(|e| format!("opening the globe: {e}"))?;
    let mut packed =
        tuile_bake::Session::from_pack(path, Some(&scene)).map_err(|e| e.to_string())?;

    let mut checked = 0usize;
    for number in first..=last {
        let view = pack.view_of(number).map_err(|e| e.to_string())?;
        let views = vec![tuile_core::traversal::ViewStateParams {
            position: glam::DVec3::from_array(view.position),
            direction: glam::DVec3::from_array(view.direction),
            up: glam::DVec3::from_array(view.up),
            viewport_px: glam::dvec2(view.viewport_px[0], view.viewport_px[1]),
            fovy_rad: view.fovy_rad,
            fov: None,
            scale: 1.0,
            casting: None,
            widened: 0.0,
            projection: tuile_core::traversal::Projection::Rectilinear,
        }];
        let from_pack = packed
            .frame(views.clone())
            .map_err(|e| format!("frame {number} from the pack: {e}"))?;
        let from_network = live
            .frame(views)
            .map_err(|e| format!("frame {number} from the network: {e}"))?;

        if from_pack.tiles.len() != from_network.tiles.len() {
            return Err(format!(
                "frame {number}: the pack holds {} tiles, a live session \
                 selects {}",
                from_pack.tiles.len(),
                from_network.tiles.len()
            ));
        }
        for (index, (packed_tile, live_tile)) in from_pack
            .tiles
            .iter()
            .zip(from_network.tiles.iter())
            .enumerate()
        {
            let a = baked_tile(&from_pack, index, packed_tile)?;
            let b = baked_tile(&from_network, index, live_tile)?;
            if a != b {
                // Which field, not merely "different". A comparison that says
                // two tiles disagree without saying how is half an instrument,
                // and the half it is missing is the one you need at the moment
                // it fires.
                return Err(format!(
                    "frame {number}, tile {} (live: {}): {}",
                    a.id,
                    b.id,
                    first_difference(&a, &b)
                ));
            }
            checked += 1;
        }
        println!(
            "VERIFY-FRAME {number} {} tiles identical",
            from_pack.tiles.len()
        );
    }
    println!(
        "VERIFY-OK {checked} tiles over frames {first}..={last} are byte for \
byte what a live session produces"
    );
    Ok(())
}

/// Names the first field on which two tiles disagree, with sizes rather than
/// contents — a buffer printed in full explains nothing.
fn first_difference(a: &BakedTile, b: &BakedTile) -> String {
    let buffers = [
        ("positions", &a.positions, &b.positions),
        ("normals", &a.normals, &b.normals),
        ("uvs", &a.uvs, &b.uvs),
        ("indices", &a.indices, &b.indices),
    ];
    if a.drape != b.drape {
        return format!(
            "the imagery was composed differently: drape {:016x} baked, \
             {:016x} live",
            a.drape, b.drape
        );
    }
    if a.origin_ecef != b.origin_ecef {
        return format!("origin {:?} baked, {:?} live", a.origin_ecef, b.origin_ecef);
    }
    for (what, x, y) in buffers {
        if x != y {
            let at = x.iter().zip(y.iter()).position(|(p, q)| p != q);
            return format!(
                "{what}: {} bytes baked, {} live, first difference at {at:?}",
                x.len(),
                y.len()
            );
        }
    }
    match (&a.texture, &b.texture) {
        (Some(x), Some(y)) if x != y => {
            let at = x.iter().zip(y.iter()).position(|(p, q)| p != q);
            format!(
                "texture: {} bytes baked, {} live, first difference at {at:?}",
                x.len(),
                y.len()
            )
        }
        (Some(x), None) => format!("textured in the pack ({} bytes), bare live", x.len()),
        (None, Some(y)) => format!("bare in the pack, textured live ({} bytes)", y.len()),
        _ => format!(
            "counts or material: {}/{} vertices, {}/{} indices, factor {:?}/{:?}",
            a.vertex_count,
            b.vertex_count,
            a.index_count,
            b.index_count,
            a.base_color_factor,
            b.base_color_factor
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_from, Job};

    /// The arguments every bake needs, and `extra` after them.
    fn with(extra: &[&str]) -> Vec<String> {
        [
            "--tape",
            "t.mcap",
            "--out",
            "o.tuilepack",
            "--frames",
            "1:2",
        ]
        .iter()
        .chain(extra)
        .map(|word| (*word).to_owned())
        .collect()
    }

    /// The bake `extra` asks for, beside a tape and a frame range.
    fn baked(extra: &[&str]) -> Result<super::Args, String> {
        match parse_from(with(extra))? {
            Job::Bake(args) => Ok(args),
            _ => Err("not a bake".to_owned()),
        }
    }

    /// Why `extra` is refused, said in the words the command line says it.
    fn refused(extra: &[&str]) -> String {
        parse_from(with(extra))
            .err()
            .expect("the command line is refused")
    }

    /// **The command line names a relief in a catalogue**, beside the asset
    /// it has always named, and names the reliefs surveyed from the air
    /// laid over it in the order they are laid. Until this, a bake could
    /// name a relief by an asset number of one service and by nothing
    /// else: a film of a national LiDAR survey was a film the viewer could
    /// draw and the bake could not.
    #[test]
    fn the_command_line_names_a_relief_in_a_catalogue() {
        let args = baked(&[
            "--catalogue",
            "sources.toml",
            "--relief",
            "a.relief",
            "--surveyed",
            "a.survey",
            "--surveyed",
            "b.survey",
        ])
        .expect("a relief named in a catalogue");
        assert_eq!(
            args.catalogue.as_deref(),
            Some(std::path::Path::new("sources.toml"))
        );
        assert_eq!(args.relief.as_deref(), Some("a.relief"));
        assert_eq!(args.surveyed, ["a.survey", "b.survey"]);
        assert_eq!(args.terrain, None);
    }

    /// **The asset the bake has always taken still works exactly as it
    /// did**, and a command line that names no catalogue names no survey:
    /// nothing is laid that was not asked for.
    #[test]
    fn an_asset_is_still_named_as_it_always_was() {
        let args = baked(&["--terrain", "3956", "--imagery", "3954"]).expect("an asset relief");
        assert_eq!(args.terrain, Some(3956));
        assert_eq!(args.imagery, Some(3954));
        assert_eq!(args.catalogue, None);
        assert_eq!(args.relief, None);
        assert!(args.surveyed.is_empty());
    }

    /// **A relief named in a catalogue is named once, and in a catalogue
    /// the bake has.** Neither is read as a silent default: a bake that
    /// quietly drew the world's coarse relief where a survey was asked for
    /// would give a film nothing could tell from a correct one.
    #[test]
    fn a_catalogue_relief_needs_its_catalogue_and_is_named_once() {
        let why = refused(&["--relief", "a.relief"]);
        assert!(why.contains("--catalogue"), "{why}");
        let why = refused(&["--surveyed", "a.survey"]);
        assert!(why.contains("--catalogue"), "{why}");
        let why = refused(&[
            "--catalogue",
            "sources.toml",
            "--relief",
            "a.relief",
            "--terrain",
            "3956",
        ]);
        assert!(
            why.contains("--relief") && why.contains("--terrain"),
            "{why}"
        );
    }

    /// Une trajectoire rejouée depuis un pack est la trajectoire du pack.
    ///
    /// C'est le seul enregistrement exact d'un tracé que le générateur ne
    /// produit plus : `tuile-tape pyrenees` sortait une polyligne quand les premiers
    /// films ont été tournés et sort une spline aujourd'hui, donc recuire la
    /// même chaîne d'arguments donne un autre chemin. Pour demander « la
    /// traversée d'aujourd'hui s'effondre-t-elle encore au-dessus de la même
    /// mer », il faut survoler exactement la même mer.
    #[test]
    fn a_tape_replayed_from_a_pack_carries_its_cameras() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut writer =
            tuile_pack::PackWriter::new("scene", [0.0; 3], dir.path().join("blob.part"))
                .expect("writer");
        let views: Vec<tuile_pack::BakedView> = (0..3)
            .map(|i| tuile_pack::BakedView {
                position: [1.0 + i as f64, 2.0, 3.0],
                direction: [0.0, 0.0, -1.0],
                up: [0.0, 1.0, 0.0],
                viewport_px: [3840.0, 2880.0],
                fovy_rad: std::f64::consts::FRAC_PI_4,
            })
            .collect();
        for (i, view) in views.iter().enumerate() {
            writer.frame(i as u32 + 1, *view, []);
        }
        let pack = dir.path().join("p.tuilepack");
        writer.finish_to(&pack).expect("pack");

        let tape = dir.path().join("t.mcap");
        super::tape_from(&pack, &tape).expect("replay");

        let mut replay = tuile_tape::Tape::replaying(&tape).expect("open");
        let mut read = Vec::new();
        while let Some(f) = replay.next_frame() {
            read.push(f);
        }
        assert_eq!(read.len(), views.len(), "une pose par frame");
        for (got, want) in read.iter().zip(&views) {
            assert_eq!(got.position, want.position);
            assert_eq!(got.direction, want.direction);
            assert_eq!(got.up, want.up);
            assert_eq!(got.fovy, want.fovy_rad);
        }
    }

    /// Un pack dont les frames ne partagent pas un viewport n'est pas un plan.
    ///
    /// Le viewport décide la cible texel, donc la sélection. Rejouer un pack
    /// bricolé de deux runs donnerait une bande valide et une recuisson qui ne
    /// correspond à aucun des deux — c'est exactement le genre de résultat qui
    /// se lit comme une réussite.
    #[test]
    fn a_pack_stitched_from_two_shots_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut writer =
            tuile_pack::PackWriter::new("scene", [0.0; 3], dir.path().join("blob.part"))
                .expect("writer");
        for (i, px) in [[3840.0, 2880.0], [1920.0, 1440.0]].iter().enumerate() {
            writer.frame(
                i as u32 + 1,
                tuile_pack::BakedView {
                    position: [1.0, 2.0, 3.0],
                    direction: [0.0, 0.0, -1.0],
                    up: [0.0, 1.0, 0.0],
                    viewport_px: *px,
                    fovy_rad: std::f64::consts::FRAC_PI_4,
                },
                [],
            );
        }
        let pack = dir.path().join("p.tuilepack");
        writer.finish_to(&pack).expect("pack");
        let err = super::tape_from(&pack, &dir.path().join("t.mcap"))
            .expect_err("deux viewports doivent être refusés");
        assert!(err.contains("one shot"), "{err}");
    }

    use super::*;

    /// Two shards of one shot must agree on the name of the scene.
    ///
    /// The range belongs in the object key, never in the digest: a pack of
    /// frames 49–96 that called itself a different scene from the pack of 1–48
    /// would make a mismatched pack indistinguishable from a neighbouring one.
    fn a_path(n: usize) -> Vec<tuile_tape::Frame> {
        (0..n)
            .map(|i| {
                let t = i as f64;
                tuile_tape::Frame {
                    position: [t, t * 2.0, t * 3.0],
                    direction: [0.0, 0.0, -1.0],
                    up: [0.0, 1.0, 0.0],
                    fovy: std::f64::consts::FRAC_PI_4,
                }
            })
            .collect()
    }

    /// Deux sources différentes, deux noms de scène différents.
    ///
    /// Mesuré le 17 septembre 2026 : deux cuissons de la même orbite, l'une à
    /// `--imagery-boost 1` et l'autre à 2, ont porté le même digest
    /// `9fb2b0f3559debc6`. Le digest ne hachait que la traversée résolue, et
    /// ni le plafond de boost ni l'asset n'en font partie — l'un est une
    /// option du chargeur, l'autre une propriété de la session. Deux packs qui
    /// portent le même nom de scène se répondent l'un pour l'autre : le
    /// contrôle `--scene` du rendu aurait accepté le mauvais globe sans un mot.
    ///
    /// Ce test tient sur `bake_settings`, qui est la composition réelle, et
    /// non sur une chaîne inventée pour l'occasion.
    #[test]
    fn two_sources_are_two_scenes() {
        let path = a_path(8);
        let resolved = tuile_core::traversal::Config::default();
        let mut bing = tuile_bake::GlobeConfig::new("jeton");
        let mut sentinel = tuile_bake::GlobeConfig::new("jeton");
        sentinel.imagery_asset_id = Some(3954);
        let mut sans = tuile_bake::GlobeConfig::new("jeton");
        sans.imagery_asset_id = None;
        let mut autre_terrain = tuile_bake::GlobeConfig::new("jeton");
        autre_terrain.terrain_asset_id = 2767062;

        let name = |c: &tuile_bake::GlobeConfig| {
            digest_of_scene(&path, (1280.0, 960.0), &bake_settings(c, &resolved))
        };
        let reference = name(&bing);
        assert_ne!(
            reference,
            name(&sentinel),
            "Bing et Sentinel doivent différer"
        );
        assert_ne!(
            reference,
            name(&sans),
            "avec et sans imagerie doivent différer"
        );
        assert_ne!(
            reference,
            name(&autre_terrain),
            "deux terrains doivent différer"
        );
        // Et la même configuration donne toujours le même nom.
        bing.cache_dir = Some("/ailleurs".into());
        assert_eq!(
            reference,
            name(&bing),
            "le cache n'est pas une propriété de la scène"
        );
    }

    #[test]
    fn the_scene_name_does_not_depend_on_which_frames_were_baked() {
        let path = a_path(8);
        let a = digest_of_scene(&path, (1280.0, 960.0), "cfg");
        let b = digest_of_scene(&path, (1280.0, 960.0), "cfg");
        assert_eq!(a, b);
        // …but everything that changes what a frame contains does.
        assert_ne!(a, digest_of_scene(&a_path(9), (1280.0, 960.0), "cfg"));
        assert_ne!(a, digest_of_scene(&path, (1920.0, 960.0), "cfg"));
        assert_ne!(a, digest_of_scene(&path, (1280.0, 960.0), "other cfg"));
    }

    /// Le nom décrit la trajectoire, pas le fichier qui l'a transportée.
    ///
    /// Un conteneur change pour ses propres raisons — version du writer,
    /// répétition des schémas dans le résumé, niveau de compression, ordre
    /// d'itération d'un `HashMap`. Aucune ne déplace une caméra, et toutes
    /// renommaient la scène : le 16 septembre 2026, deux cuissons d'une même
    /// trajectoire se sont rangées sous `fb45fe68fb26e559` et
    /// `05274f175b83df6a`, et les deux avaient raison.
    #[test]
    fn the_same_path_names_the_same_scene_whatever_carried_it() {
        // Deux relectures indépendantes de la même trajectoire : ce que
        // `Tape::replaying` rend, quel que soit l'octet-à-octet du fichier.
        let from_one_file = a_path(64);
        let from_another: Vec<_> = a_path(64).into_iter().collect();
        assert_eq!(
            digest_of_scene(&from_one_file, (1280.0, 960.0), "cfg"),
            digest_of_scene(&from_another, (1280.0, 960.0), "cfg"),
        );
    }

    /// Et un chemin qui diffère d'un bit est une autre scène.
    ///
    /// La prudence de l'ancienne version est gardée là où elle a un sens : sur
    /// le contenu. Un pack d'une trajectoire voisine ne doit jamais pouvoir
    /// passer pour celui d'à côté.
    #[test]
    fn one_different_bit_of_one_coordinate_is_another_scene() {
        let path = a_path(64);
        let mut nudged = path.clone();
        nudged[37].position[1] = f64::from_bits(nudged[37].position[1].to_bits() ^ 1);
        assert_ne!(
            digest_of_scene(&path, (1280.0, 960.0), "cfg"),
            digest_of_scene(&nudged, (1280.0, 960.0), "cfg"),
        );
        // Et l'ordre compte : la même caméra passée dans l'autre sens n'est
        // pas le même plan.
        let mut reversed = path.clone();
        reversed.reverse();
        assert_ne!(
            digest_of_scene(&path, (1280.0, 960.0), "cfg"),
            digest_of_scene(&reversed, (1280.0, 960.0), "cfg"),
        );
    }
}
