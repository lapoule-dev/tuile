// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! `tuile-film-produce`: a whole film from a tape of cameras or a scene file,
//! in one command. The command is here, a library, so that a build that
//! links more — a durable engine, a host's extensions — runs the same one
//! ([`main_with`], [`Drive`]).
//!
//! ```text
//! tuile-film-produce flight.mcap
//! tuile-film-produce walk.yaml
//! tuile-film-produce flight.mcap --resolution 3840x2160 --fps 30 --sse 3 --imagery 3954
//! ```
//!
//! A recorded session plays at the speed it was flown: its cameras are
//! resampled by the wall instants it states onto `--fps`. A tape that states
//! none, written frame by frame by a tool, is one picture a camera
//! ([`tuile_tape::film`]). `--frames` counts the film's frames.
//!
//! A scene file (`tuile-scene`: `.json`, `.yaml` or `.yml`) gives the film
//! its camera, held over the relief it is baked from, its route, its names,
//! each frame's light, its air and look, and the sources it names; a flag
//! wins over what it says.
//!
//! The tape's frames are cut in packs and each pack in parts; what every
//! pack needs is made once, each pack is baked and each part rendered to a
//! segment as soon as its own pack is there — so many bakes (`--bakes`) and
//! renders (`--renders`) at once — and the segments are joined. All of it in this process —
//! the bake and the render are the engine's own, called — and all of it kept
//! in the run store: the packs under `packs/<scene>…/`, the parts and the
//! film under `films/<scene>…/<look>/`, where the scene names everything a
//! pack depends on and the look everything a picture does beyond its pack.
//!
//! So what was made is found: a pack already baked with these parameters is
//! not baked again, a part already rendered with them is not rendered
//! again, and the same command stopped and asked again goes on from where
//! it was. `--bake-again` and `--render-again` say otherwise. Changing a
//! parameter of the picture renders another film from the same packs;
//! changing one of the bake bakes other packs.
//!
//! The stores are the environment's:
//!
//! ```text
//! TUILE_STORE_ENDPOINT, TUILE_STORE_BUCKET,
//! TUILE_STORE_ACCESS_KEY_ID, TUILE_STORE_SECRET_ACCESS_KEY   the run store, a bucket
//! TUILE_STORE_DIR                                            …or a directory, instead
//! TUILE_TILES_REMOTE (+ _HEADER, _SECRET) or TUILE_TILES_BUCKET   the tile store
//! TUILE_ION_TOKEN                                            the bake's sources
//! ```
//!
//! Nothing is left on this machine: steps write to a scratch directory, and
//! what the render reads of the stores is cached under `--cache`, both gone
//! when the film is made unless `--cache` names a directory to keep.
//!
//! Exit codes: 0 the film is in the store (its key is printed, `FILM <key>`),
//! 1 it is not (the parts missing are named), 2 usage, 3 stopped — by an
//! object named `STOP` under the film's prefix, or by a step that did not
//! return within `--step-minutes`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::{Engine, RenderSpec, StereoPacking, StereoSpec};
use crate::setup::tile_store;
use crate::Error;
use clap::Parser;
use tuile_bake::tape::TapeBake;
use tuile_farm::executor::{CloudRun, LocalProcess};
use tuile_farm::produce::{
    dispatch, produce, run_unit, Executor, Film, Host, Journal, Order, ProduceError, Stretch, Unit,
};
use tuile_farm::{ObjectRunStore, RunStore};

#[derive(Parser)]
#[command(
    name = "tuile-film-produce",
    about = "Bake, render in parts and join a whole film, kept in the run store"
)]
pub struct Args {
    /// The tape of cameras, a recorded session or one frame a camera, or a
    /// scene file (`.json`, `.yaml`, `.yml`): a file here, or
    /// `store:<key>`, an object of the run store.
    tape: String,
    /// First and last frame, `first:last`. Default: the whole tape.
    #[arg(long, value_parser = stretch)]
    frames: Option<Stretch>,

    // ── what is baked ──────────────────────────────────────────────────
    /// The picture's size, `<width>x<height>`. Default: the scene's
    /// `picture`, else 1920x1080.
    #[arg(long, value_parser = resolution)]
    resolution: Option<(u32, u32)>,
    /// The selection's largest screen-space error, in pixels. Default: the
    /// scene's `picture.error_px`, else the engine's.
    #[arg(long)]
    sse: Option<f64>,
    /// The imagery layer, as its source's asset; negative for none.
    /// Default: the engine's aerial imagery.
    #[arg(long, allow_negative_numbers = true)]
    imagery: Option<i64>,
    /// The terrain layer, as its source's asset. Default: the engine's.
    #[arg(long)]
    terrain: Option<i64>,
    /// Where the ground comes from: `ion` (its terrain and imagery assets,
    /// --terrain and --imagery; a token), `open-earth` (the ellipsoid and
    /// NASA's Blue Marble; no token) or `empty` (no ground: a sky, checked
    /// on its own; only with --atmosphere).
    #[arg(long, default_value = "ion", value_parser = tuile_bake::open::Ground::parse)]
    ground: tuile_bake::open::Ground,
    /// What a pack carries of its tiles: `references` into the tile store,
    /// the tiles themselves (`embedded`), or `both`.
    #[arg(long, default_value = "references", value_parser = content)]
    content: tuile_pack::Content,

    // ── how it is rendered ─────────────────────────────────────────────
    /// Frames a second. Default: the scene's `picture.fps`, else 30.
    #[arg(long)]
    fps: Option<u32>,
    /// The picture's size against the size baked for.
    #[arg(long, default_value_t = 1.0)]
    scale: f32,
    /// Samples a pixel, a side. Default: the scene's `picture.samples`,
    /// else 2.
    #[arg(long)]
    supersample: Option<u32>,
    /// The encoder: `h264` — the machine's own (NVENC on an NVIDIA card,
    /// VideoToolbox on a Mac) — or `nvenc-h264`; for a film of two eyes,
    /// `mv-hevc` (spatial video: AVFoundation on a Mac, NVENC on a card
    /// that encodes it). A film is joined from its parts, and the join
    /// reads H.264 and spatial films.
    /// `mezzanine` is the HEVC Main10 a render node writes for the final
    /// stage, on an NVIDIA card.
    /// Default: the scene's `picture.encode.codec`, else `h264`.
    #[arg(long, value_parser = ["h264", "nvenc-h264", "mezzanine", "mv-hevc", "nvenc-mv-hevc"])]
    codec: Option<String>,
    /// Megabits a second. Absent: the scene's `picture.encode.mbps`, else
    /// the encoder's own by the picture's size.
    #[arg(long)]
    mbps: Option<f64>,
    /// The sun, `<azimuth>,<elevation>` in degrees, where the film begins.
    #[arg(long, value_parser = pair, allow_hyphen_values = true)]
    sun: Option<(f64, f64)>,
    /// Stops of exposure.
    #[arg(long, allow_negative_numbers = true)]
    exposure: Option<f32>,
    #[arg(long)]
    contrast: Option<f32>,
    #[arg(long)]
    saturation: Option<f32>,
    /// How much of the sun a shadow takes, 0 to 1.
    #[arg(long)]
    shadow: Option<f32>,
    /// The air's extinction at the ground, per metre: asks for the air.
    #[arg(long)]
    haze_density: Option<f32>,
    /// The height over which the air thins by a factor of e, in metres.
    #[arg(long)]
    haze_height: Option<f32>,
    /// The air's colour at the horizon, `<r>,<g>,<b>` linear.
    #[arg(long)]
    haze_horizon: Option<String>,
    /// The sky's colour straight up, `<r>,<g>,<b>` linear.
    #[arg(long)]
    haze_zenith: Option<String>,
    /// The sun's light, `<r>,<g>,<b>` linear.
    #[arg(long)]
    sun_light: Option<String>,
    /// The sky's light, `<r>,<g>,<b>` linear.
    #[arg(long)]
    sky_light: Option<String>,
    /// The imagery as stored, without the film's tone correction.
    #[arg(long)]
    no_tone: bool,
    /// The physical atmosphere: sky, sun, Moon, air and light from the
    /// air (`tuile_film::Look::atmosphere`).
    #[arg(long)]
    atmosphere: bool,
    /// The atmosphere's turbidity (2 a clear day); implies --atmosphere.
    #[arg(long)]
    turbidity: Option<f32>,
    /// Each frame's instant, `<start>,<seconds a frame>`: every frame lit by
    /// its own sun, Moon and stars. Default: the instants the tape states
    /// (`tuile-film-timelapse` writes them into it).
    #[arg(long, allow_hyphen_values = true)]
    clock: Option<String>,
    /// Towns lit at night, under --atmosphere: NASA's Black Marble (public
    /// domain), written into the tile store as its layer over the film's
    /// footprint by the bake, and named by its packs (of references).
    #[arg(long)]
    night_lights: bool,
    /// The most texels the night lights' window over the film's ground may
    /// hold, under --night-lights: the finest level the film's cameras
    /// resolve whose window fits is the one read (default 16 Mi texels,
    /// 16 MiB of texture).
    #[arg(long)]
    night_texels: Option<u64>,
    /// A file naming the imagery's substitute for its far tiles: a
    /// viewer's `[[<section>.imagery]]` layers, the film's imagery layer
    /// naming its `substitute` and the rule (`substitute_gap`,
    /// `substitute_hysteresis`). The bake fetches its tiles into the tile
    /// store as a layer of their own, the packs name them, and the render
    /// reads them there. No token is read from it: a layer that takes one
    /// names its issuer (`token_url`). A file here, or `store:<key>`, an
    /// object of the run store, as the tape is.
    #[arg(long)]
    substitute: Option<String>,
    /// The catalogue a scene's `catalogue` sources are entries of: a
    /// catalogue document (JSON or TOML), its entries read with no
    /// credential. A file here, or `store:<key>`, an object of the run
    /// store, as the tape is.
    #[arg(long)]
    catalogue: Option<String>,
    /// How towns are drawn under --night-lights, each unset flag the look's
    /// default (`tuile_atmosphere::towns`, `DEFAULT_TOWN_*`). The display
    /// level the brightest town is raised to where the frame's least light
    /// would draw it dimmer (by default none: the least light's share
    /// alone).
    #[arg(long)]
    town_level: Option<f32>,
    /// The width of the rounding where the least light's share meets
    /// --town-level, as a share of that level.
    #[arg(long)]
    town_level_rounding: Option<f32>,
    /// The brightest town's share of the frame's least light.
    #[arg(long)]
    town_floor_share: Option<f32>,
    /// The centre of the towns' passage, in stops of the ground's own light
    /// over the night floor: where towns are half on.
    #[arg(long, allow_hyphen_values = true)]
    town_passage_centre: Option<f32>,
    /// The width of the towns' passage, in stops: fully on half of it under
    /// the centre, gone half of it over.
    #[arg(long)]
    town_passage_width: Option<f32>,
    /// A town's colour temperature, kelvin: a black body's colour against
    /// the sun's white.
    #[arg(long)]
    town_colour_kelvin: Option<f32>,
    /// The exponent that takes the night map's stored value back to light.
    #[arg(long)]
    town_lights_exponent: Option<f32>,
    /// The sun's disc drawn this many times its size (1: as it is).
    #[arg(long)]
    sun_scale: Option<f32>,
    /// The Moon's disc drawn this many times its size (1: as it is).
    #[arg(long)]
    moon_scale: Option<f32>,
    /// The lens's glare about the sun and the Moon (1: a clean lens's, 0:
    /// none).
    #[arg(long)]
    glare: Option<f32>,
    /// The penumbrae of projected shadows, this many times the sun's disc
    /// (1: the sun's own, 0: hard).
    #[arg(long)]
    penumbra_scale: Option<f32>,
    /// Frames past the one being drawn whose tiles are made from the store
    /// ahead of them (default 4). Changes no picture.
    #[arg(long)]
    read_ahead_frames: Option<u32>,
    /// MiB of what was made ahead and not taken yet, at most (default 512).
    #[arg(long)]
    read_ahead_mib: Option<u64>,
    /// A 3D Tiles tileset drawn over the globe, where it replaces the
    /// ground: `ion:<asset>` (resolved with TUILE_ION_TOKEN) or the URL of
    /// its root. Fetched while rendering, held in memory for the frames
    /// that draw it, written nowhere; its credits along the bottom of
    /// every picture.
    #[arg(long)]
    tileset: Option<String>,
    /// The screen-space error the tileset is traversed at, in pixels
    /// (default 16, the error 3D Tiles authors choose for).
    #[arg(long, requires = "tileset")]
    tileset_sse: Option<f64>,
    /// The tileset's brightness, when its material carries its light: its
    /// texels' luminance multiplied by this whatever the light (default:
    /// the light there over the reference light's).
    #[arg(long, requires = "tileset")]
    tileset_brightness: Option<f32>,
    /// Its contrast, a power on its texels' luminance about the pivot
    /// (default: following the share of the light that is a direct beam).
    #[arg(long, requires = "tileset")]
    tileset_contrast: Option<f32>,
    /// The luminance its contrast turns about, linear (default 0.18).
    #[arg(long, requires = "tileset")]
    tileset_pivot: Option<f32>,
    /// A probe: each frame's tileset selection printed, a tile a line —
    /// level, errors, triangles, the box its vertices span.
    #[arg(long, requires = "tileset")]
    probe_tiles: bool,
    /// A probe: the tileset's textures sampled at their finest level, not
    /// the level their gradients ask for. A film of its own.
    #[arg(long, requires = "tileset")]
    probe_base_level: bool,
    /// A probe: the triangles on each tileset tile's cut painted magenta,
    /// those bordering it cyan; a vertex is on the cut within this many
    /// times the tile's geometric error. A film of its own.
    #[arg(long, requires = "tileset")]
    probe_cuts: Option<f64>,
    /// For two eyes, packed into one picture: `side-by-side` or `top-bottom`.
    #[arg(long, value_parser = ["side-by-side", "top-bottom"])]
    stereo: Option<String>,
    /// Each eye squeezed into half the picture, for a 3D television.
    #[arg(long, requires = "stereo")]
    stereo_half: bool,
    /// How deep the furthest ground goes behind the screen, as a fraction
    /// of an eye's width.
    #[arg(long, requires = "stereo")]
    stereo_divergence: Option<f64>,
    /// The screen's distance from the eyes, metres; else where the camera's
    /// axis meets the ground.
    #[arg(long, requires = "stereo")]
    stereo_convergence: Option<f64>,
    /// The ground's height over the ellipsoid, metres, for the convergence.
    #[arg(long, requires = "stereo")]
    stereo_ground: Option<f64>,
    /// The eyes this many metres apart, whatever the distance (hyperstereo).
    #[arg(long, requires = "stereo")]
    stereo_baseline: Option<f64>,

    // ── how it is produced ─────────────────────────────────────────────
    /// Frames to a pack.
    #[arg(long, default_value_t = 450)]
    pack_frames: u32,
    /// Frames to a part: never more than a pack's. Each part pays its own
    /// start — its tiles read, its first frame — so few long parts are
    /// rendered sooner than many short ones.
    #[arg(long, default_value_t = 450)]
    part_frames: u32,
    /// Bakes run at once, each on a thread.
    #[arg(long, default_value_t = 1)]
    bakes: usize,
    /// Renders run at once, each on a thread: no more than the cards there
    /// are, and a 4K render holds 4 to 6.5 GB.
    #[arg(long, default_value_t = 1)]
    renders: usize,
    /// Times a step is tried.
    #[arg(long, default_value_t = 3)]
    tries: u32,
    /// Times a part that finds its pack out of date has it baked anew.
    #[arg(long, default_value_t = 3)]
    recoveries: u32,
    /// Minutes a bake or a render may take before the production stops.
    #[arg(long)]
    step_minutes: Option<u64>,
    /// Bake the packs the parts to render need, even those already baked.
    #[arg(long)]
    bake_again: bool,
    /// Render every part, even those already rendered.
    #[arg(long)]
    render_again: bool,
    /// Where what the render reads of the stores is kept while it runs.
    /// Default: a scratch directory, gone at the end.
    #[arg(long)]
    cache: Option<PathBuf>,
    /// This process's share of a production several run at once,
    /// `<index>/<count>`: the packs `index`, `index + count`, … Default: what
    /// Cloud Run says (`CLOUD_RUN_TASK_INDEX`, `CLOUD_RUN_TASK_COUNT`), else
    /// every pack. Every task is given the same command; the last to finish
    /// joins the film.
    #[arg(long, value_parser = share)]
    task: Option<(u32, u32)>,
    /// Also bring the film here once it is in the store.
    #[arg(long)]
    download: Option<PathBuf>,
    /// Runs this one unit of the production here, and ends: `shared`,
    /// `bake:<pack>`, `bake-again:<pack>`, `render:<pack>/<part>` or `join`
    /// (frames `<first>-<last>`). What a dispatched production runs, a
    /// process or a job each; its output goes to the run store.
    #[arg(long)]
    unit: Option<Unit>,
    /// Dispatches the production unit by unit instead of running its steps
    /// on threads here: `process`, each unit this command run again as a
    /// process of this machine; `cloud-run:<job>`, each unit an execution of
    /// that Cloud Run job, whose image runs this command
    /// (`TUILE_GCP_PROJECT`, `TUILE_GCP_REGION`; the tape and the substitute
    /// given as `store:<key>`). The same steps, bounds, tries and
    /// recoveries; `--step-minutes` ends a unit that outlives them.
    #[arg(long, value_parser = dispatch_to)]
    dispatch: Option<Dispatch>,
    /// Seconds between two looks at a dispatched Cloud Run execution.
    #[arg(long, default_value_t = 20)]
    poll_seconds: u64,
    /// Once the film is in the store, write at this key of the run store a
    /// receipt — `{"film": <key>, "frames": <n>}` — for whoever launched the
    /// production elsewhere to find it by (`tuile-launch-job film`).
    #[arg(long)]
    receipt: Option<String>,
    /// Keeps the production's history in this SQLite file and drives it
    /// through the durable engine: asked again after its process ended, it
    /// goes on from where the history stops. With `--dispatch` only, and
    /// only in a build that has the engine (`tuile-film-durable`).
    #[arg(long)]
    history: Option<PathBuf>,
}

/// A dispatched production, as its driver is given it.
pub struct Dispatched<'a> {
    pub order: &'a Order,
    pub store: Arc<dyn RunStore>,
    /// The prefix of the packs' keys.
    pub packs: String,
    /// The prefix of the film's keys: it names the production.
    pub film: String,
    pub executor: Arc<dyn Executor>,
    pub journal: Arc<Journal>,
    /// `--history`: where a durable driver keeps the production's history.
    pub history: Option<&'a std::path::Path>,
}

/// What drives a production dispatched unit by unit: this crate's
/// dispatch-and-wait ([`Plain`]), or a durable engine a build links.
#[async_trait::async_trait]
pub trait Drive: Send + Sync {
    async fn drive(&self, dispatched: Dispatched<'_>) -> Result<Film, ProduceError>;
}

/// The units dispatched and waited for, in this process: nothing kept of
/// the production but what the run store holds.
pub struct Plain;

#[async_trait::async_trait]
impl Drive for Plain {
    async fn drive(&self, d: Dispatched<'_>) -> Result<Film, ProduceError> {
        if d.history.is_some() {
            return Err(ProduceError::Order(
                "--history needs the durable engine, which this build has not: run tuile-film-durable"
                    .into(),
            ));
        }
        dispatch(d.order, d.store, &d.packs, &d.film, d.executor, d.journal).await
    }
}

fn stretch(text: &str) -> Result<Stretch, String> {
    let (first, last) = text.split_once(':').ok_or("expected <first>:<last>")?;
    let number = |n: &str| n.parse::<u32>().map_err(|e| format!("{n}: {e}"));
    let frames = Stretch {
        first: number(first)?,
        last: number(last)?,
    };
    if frames.first == 0 || frames.first > frames.last {
        return Err(format!(
            "{}:{} is not a range of frames",
            frames.first, frames.last
        ));
    }
    Ok(frames)
}

/// Where a dispatched production's units run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Dispatch {
    Process,
    CloudRun(String),
}

fn dispatch_to(text: &str) -> Result<Dispatch, String> {
    match text {
        "process" => Ok(Dispatch::Process),
        _ => text
            .strip_prefix("cloud-run:")
            .filter(|job| !job.is_empty())
            .map(|job| Dispatch::CloudRun(job.to_string()))
            .ok_or_else(|| format!("{text}: process or cloud-run:<job>")),
    }
}

/// This command line as a unit elsewhere takes it: without what only this
/// machine reads or what only the dispatcher does.
fn portable(argv: &[String]) -> Vec<String> {
    const HERE: [&str; 5] = [
        "--dispatch",
        "--cache",
        "--download",
        "--poll-seconds",
        "--history",
    ];
    let mut kept = Vec::new();
    let mut skip = false;
    for arg in argv {
        if std::mem::take(&mut skip) {
            continue;
        }
        if HERE.contains(&arg.as_str()) {
            skip = true;
        } else if !HERE.iter().any(|flag| arg.starts_with(&format!("{flag}="))) {
            kept.push(arg.clone());
        }
    }
    kept
}

/// What runs the units of a production dispatched so.
fn executor_for(args: &Args, dispatch: &Dispatch) -> Result<Arc<dyn Executor>, Error> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match dispatch {
        Dispatch::Process => Ok(Arc::new(LocalProcess {
            program: std::env::current_exe()?,
            args: portable(&argv),
            env: Vec::new(),
        })),
        Dispatch::CloudRun(job) => {
            let elsewhere = |what: &str, arg: &str| {
                format!("{what} {arg} is a file of this machine: put it in the run store and name it store:<key>")
            };
            if !args.tape.starts_with("store:") {
                return Err(elsewhere("the tape", &args.tape).into());
            }
            if let Some(file) = args
                .substitute
                .as_ref()
                .filter(|f| !f.starts_with("store:"))
            {
                return Err(elsewhere("the substitute", file).into());
            }
            if let Some(file) = args.catalogue.as_ref().filter(|f| !f.starts_with("store:")) {
                return Err(elsewhere("the catalogue", file).into());
            }
            Ok(Arc::new(CloudRun::from_env(
                job,
                portable(&argv),
                Vec::new(),
                Duration::from_secs(args.poll_seconds.max(1)),
            )?))
        }
    }
}

fn share(text: &str) -> Result<(u32, u32), String> {
    let (index, count) = text.split_once('/').ok_or("expected <index>/<count>")?;
    let number = |n: &str| n.parse::<u32>().map_err(|e| format!("{n}: {e}"));
    let (index, count) = (number(index)?, number(count)?);
    if index >= count {
        return Err(format!("task {index} of {count}"));
    }
    Ok((index, count))
}

/// This process's share: the one asked for, else the one Cloud Run gives a
/// task of a job, else none — every pack. A job of one task has no share.
fn task_of(
    asked: Option<(u32, u32)>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<(u32, u32)>, String> {
    if asked.is_some() {
        return Ok(asked);
    }
    match (env("CLOUD_RUN_TASK_INDEX"), env("CLOUD_RUN_TASK_COUNT")) {
        (Some(index), Some(count)) => {
            let (index, count) = share(&format!("{index}/{count}"))?;
            Ok((count > 1).then_some((index, count)))
        }
        _ => Ok(None),
    }
}

fn resolution(text: &str) -> Result<(u32, u32), String> {
    let (width, height) = text.split_once('x').ok_or("expected <width>x<height>")?;
    let side = |n: &str| match n.parse::<u32>() {
        Ok(side) if side > 0 => Ok(side),
        _ => Err(format!("{n} is not a number of pixels")),
    };
    Ok((side(width)?, side(height)?))
}

fn pair(text: &str) -> Result<(f64, f64), String> {
    let (a, b) = text
        .split_once(',')
        .ok_or("expected <azimuth>,<elevation>")?;
    let degrees = |n: &str| n.trim().parse::<f64>().map_err(|e| format!("{n}: {e}"));
    Ok((degrees(a)?, degrees(b)?))
}

fn content(text: &str) -> Result<tuile_pack::Content, String> {
    match text {
        "references" => Ok(tuile_pack::Content::References),
        "embedded" => Ok(tuile_pack::Content::Embedded),
        "both" => Ok(tuile_pack::Content::Both),
        other => Err(format!(
            "a pack carries references, embedded or both, not {other}"
        )),
    }
}

/// The picture to make: a flag of the command line where one is given,
/// what the scene says ([`tuile_scene::host::Picture`]) under it, and the
/// command's own defaults under both. A tape states no picture, so its
/// films are the defaults they always were.
#[derive(Debug, Clone, PartialEq)]
struct Picture {
    width: u32,
    height: u32,
    fps: u32,
    supersample: u32,
    codec: String,
    mbps: Option<f64>,
    /// The selection's largest screen-space error, the bake's `sse`.
    sse: Option<f64>,
}

impl Picture {
    fn of(args: &Args, stated: &tuile_scene::host::Picture) -> Self {
        let (width, height) = match args.resolution {
            Some(size) => size,
            None => (
                stated.width_px.unwrap_or(1920),
                stated.height_px.unwrap_or(1080),
            ),
        };
        Self {
            width,
            height,
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fps: args
                .fps
                .unwrap_or_else(|| stated.fps.unwrap_or(crate::scene::FPS).round().max(1.0) as u32),
            supersample: args.supersample.or(stated.samples).unwrap_or(2),
            codec: args
                .codec
                .clone()
                .or_else(|| stated.codec.clone())
                .unwrap_or_else(|| "h264".to_owned()),
            mbps: args.mbps.or(stated.mbps),
            sse: args.sse.or(stated.error_px),
        }
    }
}

/// How the film is rendered, as the command line and the scene say; the
/// tape's clock, if it states one, when `--clock` does not give another.
fn spec(args: &Args, made: &Picture, tape_clock: Option<tuile_tape::Clock>) -> RenderSpec {
    RenderSpec {
        fps: made.fps,
        scale: args.scale,
        supersample: made.supersample,
        codec: made.codec.clone(),
        mbps: made.mbps,
        sun: args.sun,
        exposure: args.exposure,
        contrast: args.contrast,
        saturation: args.saturation,
        shadow: args.shadow,
        haze_density: args.haze_density,
        haze_height: args.haze_height,
        haze_horizon: args.haze_horizon.clone(),
        haze_zenith: args.haze_zenith.clone(),
        sun_light: args.sun_light.clone(),
        sky_light: args.sky_light.clone(),
        no_tone: args.no_tone,
        atmosphere: args.atmosphere,
        turbidity: args.turbidity,
        clock: args
            .clock
            .clone()
            .or_else(|| tape_clock.map(|c| c.to_arg())),
        sun_scale: args.sun_scale,
        moon_scale: args.moon_scale,
        glare: args.glare,
        penumbra_scale: args.penumbra_scale,
        read_ahead_frames: args.read_ahead_frames,
        read_ahead_bytes: args.read_ahead_mib.map(|mib| mib << 20),
        tileset: args.tileset.clone(),
        tileset_sse: args.tileset_sse,
        night_texels: args.night_texels,
        town_level: args.town_level,
        town_level_rounding: args.town_level_rounding,
        town_floor_share: args.town_floor_share,
        town_passage_centre: args.town_passage_centre,
        town_passage_width: args.town_passage_width,
        town_colour_kelvin: args.town_colour_kelvin,
        town_lights_exponent: args.town_lights_exponent,
        tileset_brightness: args.tileset_brightness,
        tileset_contrast: args.tileset_contrast,
        tileset_pivot: args.tileset_pivot,
        probe_tiles: args.probe_tiles,
        probe_base_level: args.probe_base_level,
        probe_cuts: args.probe_cuts,
        stereo: args.stereo.as_deref().map(|packing| StereoSpec {
            packing: if packing == "top-bottom" {
                StereoPacking::TopBottom
            } else {
                StereoPacking::SideBySide
            },
            half: args.stereo_half,
            divergence: args
                .stereo_divergence
                .unwrap_or(tuile_film::DEFAULT_DIVERGENCE),
            convergence_m: args.stereo_convergence,
            ground_m: args.stereo_ground.unwrap_or(0.0),
            baseline_m: args.stereo_baseline,
        }),
        ..RenderSpec::default()
    }
}

/// What the film's cameras are read from.
enum Cameras {
    Tape {
        poses: Vec<tuile_tape::Frame>,
        clock: Option<tuile_tape::Clock>,
    },
    Scene(Box<tuile_film::SceneFilm>, tuile_scene::host::Picture),
}

impl Cameras {
    /// What the scene says is to be made of it; a tape says nothing.
    fn stated(&self) -> tuile_scene::host::Picture {
        match self {
            Self::Tape { .. } => tuile_scene::host::Picture::default(),
            Self::Scene(_, made) => made.clone(),
        }
    }
}

impl Cameras {
    /// The file `args` name, a scene's by its extension, a tape otherwise.
    async fn of(
        args: &Args,
        store: &Arc<dyn RunStore>,
        scratch: &std::path::Path,
        hosted: &tuile_film::Hosted,
    ) -> Result<Self, Error> {
        let extension = std::path::Path::new(&args.tape)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|_| tuile_scene::Notation::of_file(args.tape.as_ref()).is_some());
        if let Some(extension) = extension {
            let name = format!("scene.{extension}");
            let file = here_or_fetched(store.as_ref(), &args.tape, scratch, &name).await?;
            let modules = crate::scene::modules_of(store, &args.tape);
            let hosted = crate::scene::with_modules(&file, hosted, &modules).await?;
            let (film, made) = crate::scene::read_made(&file, args.fps.map(f64::from), &hosted)?;
            return Ok(Self::Scene(Box::new(film), made));
        }
        let tape = here_or_fetched(store.as_ref(), &args.tape, scratch, "tape.mcap").await?;
        let cameras = TapeBake::film_poses_of(&tape, args.fps.unwrap_or(30).max(1))?;
        println!("TAPE {}", cameras.timing);
        Ok(Self::Tape {
            poses: cameras.frames,
            clock: tuile_tape::Clock::of_tape(&tape).map_err(|e| e.to_string())?,
        })
    }

    fn frames(&self) -> u32 {
        match self {
            Self::Tape { poses, .. } => poses.len() as u32,
            Self::Scene(film, _) => film.frames(),
        }
    }
}

/// What it came to, as an exit code.
pub enum Ended {
    Film,
    NoFilm,
    Usage,
    Stopped,
    /// This task's share is done; another joins the film.
    Waiting,
}

/// A file the production is given: `arg` itself, or, for `store:<key>`,
/// that object of the run store fetched under `scratch` as `name`.
async fn here_or_fetched(
    store: &dyn RunStore,
    arg: &str,
    scratch: &std::path::Path,
    name: &str,
) -> Result<PathBuf, Error> {
    Ok(match arg.strip_prefix("store:") {
        Some(key) => {
            let here = scratch.join(name);
            store.get(key, &here).await?;
            here
        }
        None => PathBuf::from(arg),
    })
}

/// The production `args` ask for, its dispatched units driven by `drive`,
/// its scene read with what the host offers (`hosted`).
pub async fn run(
    args: Args,
    drive: &dyn Drive,
    hosted: &tuile_film::Hosted,
) -> Result<Ended, Error> {
    if args.history.is_some() && args.dispatch.is_none() {
        eprintln!(
            "tuile-film-produce: --history drives a dispatched production: give --dispatch too"
        );
        return Ok(Ended::Usage);
    }
    let task = task_of(args.task, |name| std::env::var(name).ok())?;
    // The run store: a bucket, unless the environment names a directory.
    let store = Arc::new(ObjectRunStore::from_env()?);
    // What the render reads is kept here while the film is made.
    let scratch = tempfile::tempdir()?;
    let runs: Arc<dyn RunStore> = store.clone();
    let cameras = Cameras::of(&args, &runs, scratch.path(), hosted).await?;
    // The picture to make: the flags over what the scene says. The rate is
    // the one a recording is resampled to, a scene is cut at, and the film
    // is joined at below.
    let made = Picture::of(&args, &cameras.stated());
    let fps = made.fps;
    let whole = Stretch {
        first: 1,
        last: cameras.frames(),
    };
    let frames = args.frames.unwrap_or(whole);
    if frames.last > whole.last {
        eprintln!(
            "tuile-film-produce: frames {}:{} of a tape that holds {}",
            frames.first, frames.last, whole.last
        );
        return Ok(Ended::Usage);
    }
    if args.ground == tuile_bake::open::Ground::Empty
        && !(args.atmosphere || args.turbidity.is_some())
    {
        eprintln!(
            "tuile-film-produce: --ground empty draws nothing but a sky: it wants --atmosphere"
        );
        return Ok(Ended::Usage);
    }
    let mut bake = TapeBake {
        // Needed only if a pack is to be baked: a production whose packs are
        // there renders without it, and a bake without it says so.
        token: std::env::var("TUILE_ION_TOKEN").unwrap_or_default(),
        cache_dir: std::env::var("TUILE_CACHE_DIR").ok().map(Into::into),
        poses: Vec::new(),
        viewport: (f64::from(made.width), f64::from(made.height)),
        sse: made.sse,
        terrain: args.terrain,
        imagery: args.imagery,
        content: args.content,
        ground: args.ground,
        night_lights: args
            .night_lights
            .then_some(tuile_bake::open::NightLightsSource::Gibs),
        night: tuile_bake::open::NightSpec {
            texels: args
                .night_texels
                .unwrap_or(tuile_bake::open::NightSpec::default().texels),
        },
        substitute: None,
        sources: None,
        catalogue: None,
        surveys: Vec::new(),
        addressed: Default::default(),
        detail: Vec::new(),
    };
    let rendering = match cameras {
        Cameras::Tape { poses, clock } => {
            bake.poses = poses;
            spec(&args, &made, clock).rendering()?
        }
        Cameras::Scene(film, _) => {
            let catalogue = match &args.catalogue {
                Some(file) => {
                    let here =
                        here_or_fetched(store.as_ref(), file, scratch.path(), "catalogue").await?;
                    Some(crate::scene::catalogue(&here)?)
                }
                None => None,
            };
            let film = crate::scene::set_out(*film, &mut bake, catalogue.as_ref()).await?;
            spec(&args, &made, None).rendering_of(&film)?
        }
    };
    let bake = match &args.substitute {
        Some(file) => {
            let here =
                here_or_fetched(store.as_ref(), file, scratch.path(), "substitute.tuile").await?;
            bake.with_substitute_file(&here)?
        }
        None => bake,
    };

    let cache = args
        .cache
        .clone()
        .unwrap_or_else(|| scratch.path().to_path_buf());
    let tiles = tile_store(&cache).await?;
    let engine = Engine::open(
        bake,
        rendering,
        frames.first,
        store.clone(),
        tiles.objects.clone(),
        &cache,
    )
    .await?;
    let host: Arc<dyn Host> = Arc::new(engine);

    let order = Order {
        pack_frames: args.pack_frames,
        part_frames: args.part_frames,
        bakes: args.bakes,
        renders: args.renders,
        tries: args.tries,
        recoveries: args.recoveries,
        step_timeout: args
            .step_minutes
            .map(|minutes| Duration::from_secs(minutes * 60)),
        fps: Some(f64::from(fps)),
        bake_again: args.bake_again,
        render_again: args.render_again,
        task,
        ..Order::of(frames)
    };
    let journal = Arc::new(Journal::default());
    if let Some(unit) = args.unit {
        let attempt = std::env::var(tuile_farm::produce::ATTEMPT).ok();
        let ran = run_unit(
            &order,
            store.as_ref(),
            host,
            &journal,
            unit,
            attempt.as_deref(),
        )
        .await;
        if let Some(blocks) = &tiles.block_store {
            let _ = blocks.close().await;
        }
        return Ok(match ran {
            Ok(()) => {
                println!("UNIT-DONE {unit}");
                Ended::Film
            }
            Err(ProduceError::Order(why)) => {
                eprintln!("tuile-film-produce: {why}");
                Ended::Usage
            }
            Err(e) => {
                println!("UNIT-FAILED {unit}: {e}");
                Ended::NoFilm
            }
        });
    }
    let made = match &args.dispatch {
        None => produce(&order, store.as_ref(), host, &journal).await,
        Some(how) => {
            let executor = executor_for(&args, how)?;
            let dispatched = Dispatched {
                order: &order,
                store: store.clone(),
                packs: host.packs(),
                film: host.film(),
                executor,
                journal: journal.clone(),
                history: args.history.as_deref(),
            };
            drive.drive(dispatched).await
        }
    };
    if let Some(blocks) = &tiles.block_store {
        // What it has not written by now is downloaded again next time.
        let _ = blocks.close().await;
    }
    match made {
        Ok(film) => {
            if let Some(dest) = &args.download {
                store.get(&film.key, dest).await?;
                println!("FILM-HERE {}", dest.display());
            }
            println!("FILM {} {} frames", film.key, film.frames);
            if let Some(key) = &args.receipt {
                let receipt = serde_json::json!({"film": film.key, "frames": film.frames});
                let here = scratch.path().join("receipt.json");
                std::fs::write(&here, receipt.to_string())?;
                store.put(&here, key).await?;
            }
            Ok(Ended::Film)
        }
        Err(ProduceError::Order(why)) => {
            eprintln!("tuile-film-produce: {why}");
            Ok(Ended::Usage)
        }
        Err(e @ ProduceError::Waiting { .. }) => {
            println!("FILM-WAITING {e}");
            Ok(Ended::Waiting)
        }
        Err(e @ (ProduceError::Stopped(_) | ProduceError::Stalled { .. })) => {
            println!("FILM-STOPPED {e}");
            Ok(Ended::Stopped)
        }
        Err(e) => {
            println!("FILM-FAILED {e}");
            Ok(Ended::NoFilm)
        }
    }
}

/// The command: its arguments parsed, its production run, its exit code.
/// A scene that uses an extension or names a module as its camera is
/// refused: see [`main_hosted`].
pub fn main_with(drive: &dyn Drive) -> ExitCode {
    main_hosted(drive, &tuile_film::Hosted::default())
}

/// The command of a host built with extensions and camera modules
/// (`hosted`): its scene is read with them, by the production and by every
/// unit it dispatches, which run this same program.
pub fn main_hosted(drive: &dyn Drive, hosted: &tuile_film::Hosted) -> ExitCode {
    dotenvy::dotenv().ok();
    tuile_farm::log_to_stderr();
    let args = Args::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("tuile-film-produce: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let ended = runtime.block_on(run(args, drive, hosted));
    // A step that did not return holds its thread for ever: the runtime is
    // not waited for.
    runtime.shutdown_background();
    match ended {
        Ok(Ended::Film | Ended::Waiting) => ExitCode::SUCCESS,
        Ok(Ended::NoFilm) => ExitCode::FAILURE,
        Ok(Ended::Usage) => ExitCode::from(2),
        Ok(Ended::Stopped) => ExitCode::from(3),
        Err(e) => {
            eprintln!("tuile-film-produce: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tone;
    use clap::CommandFactory;
    use tuile_film::Haze;

    fn parsed(line: &str) -> Result<Args, clap::Error> {
        Args::try_parse_from(line.split_whitespace())
    }

    /// `--substitute` travels as the tape does: `store:<key>` is that object
    /// of the run store, fetched into the scratch under its own name, byte
    /// for byte; a path is the path.
    #[test]
    fn a_substitute_in_the_run_store_is_fetched_as_the_tape_is() {
        let key = "renders/r/substitute.tuile";
        let args = parsed(&format!(
            "tuile-film-produce store:renders/r/traj.mcap --substitute store:{key}"
        ))
        .expect("parse");
        assert_eq!(args.substitute, Some(format!("store:{key}")));
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ObjectRunStore::local(&dir.path().join("store"), tuile_farm::Tuning::default())
            .expect("store");
        let file = dir.path().join("far.tuile");
        std::fs::write(&file, "[[ion.imagery]]\nkey = \"aerial\"\nasset = 2\n").expect("write");
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            store.put(&file, key).await.expect("put");
            let here = here_or_fetched(
                &store,
                &format!("store:{key}"),
                &scratch,
                "substitute.tuile",
            )
            .await
            .expect("fetched");
            assert_eq!(here, scratch.join("substitute.tuile"));
            assert_eq!(
                std::fs::read(&here).expect("fetched bytes"),
                std::fs::read(&file).expect("file bytes")
            );
            let path = file.to_string_lossy();
            let as_is = here_or_fetched(&store, &path, &scratch, "substitute.tuile")
                .await
                .expect("a path");
            assert_eq!(as_is, file);
        });
    }

    #[test]
    fn a_dispatched_production_names_where_its_units_run_and_takes_its_own_flags_along() {
        let args = parsed("tuile-film-produce t.mcap --dispatch process").expect("parse");
        assert_eq!(args.dispatch, Some(Dispatch::Process));
        let args = parsed("tuile-film-produce store:t.mcap --dispatch cloud-run:film-units")
            .expect("parse");
        assert_eq!(args.dispatch, Some(Dispatch::CloudRun("film-units".into())));
        assert!(parsed("tuile-film-produce t.mcap --dispatch cloud-run:").is_err());
        assert!(parsed("tuile-film-produce t.mcap --dispatch farm").is_err());
        let args = parsed("tuile-film-produce t.mcap --unit render:1-450/1-150").expect("parse");
        assert_eq!(
            args.unit.map(|u| u.to_string()).as_deref(),
            Some("render:1-450/1-150")
        );
        assert!(parsed("tuile-film-produce t.mcap --unit render:1-450").is_err());
        // What only this machine reads, or only the dispatcher, stays here.
        let argv: Vec<String> = "store:t.mcap --dispatch cloud-run:j --cache /c --fps 25 --download=/d.mp4 --poll-seconds 5 --renders 3"
            .split_whitespace()
            .map(String::from)
            .collect();
        assert_eq!(
            portable(&argv),
            ["store:t.mcap", "--fps", "25", "--renders", "3"]
        );
    }

    #[test]
    fn the_command_line_is_one_clap_accepts() {
        Args::command().debug_assert();
    }

    /// A scene says what is to be made of it; a flag on the command line
    /// says it louder. What neither says is the command's own.
    #[test]
    fn the_scene_states_the_picture_and_a_flag_overrides_it() {
        let stated = tuile_scene::host::Picture {
            width_px: Some(1280),
            height_px: Some(720),
            fps: Some(24.0),
            samples: Some(2),
            error_px: Some(3.0),
            codec: Some("mezzanine".to_owned()),
            mbps: Some(12.0),
        };

        // Nothing on the command line but the scene: the scene's picture.
        let args = parsed("tuile-film-produce flight.yaml").expect("parse");
        let made = Picture::of(&args, &stated);
        assert_eq!((made.width, made.height), (1280, 720));
        assert_eq!((made.fps, made.supersample), (24, 2));
        assert_eq!(made.sse, Some(3.0));
        assert_eq!(made.codec, "mezzanine");
        assert_eq!(made.mbps, Some(12.0));

        // A flag wins over the scene, value by value.
        let args =
            parsed("tuile-film-produce flight.yaml --resolution 3840x2160 --fps 60 --codec h264")
                .expect("parse");
        let made = Picture::of(&args, &stated);
        assert_eq!((made.width, made.height, made.fps), (3840, 2160, 60));
        assert_eq!(made.codec, "h264");
        // What the flag leaves alone is still the scene's.
        assert_eq!((made.supersample, made.sse), (2, Some(3.0)));

        // A scene that states no picture leaves the command's own.
        let args = parsed("tuile-film-produce flight.mcap").expect("parse");
        let made = Picture::of(&args, &tuile_scene::host::Picture::default());
        assert_eq!((made.width, made.height, made.fps), (1920, 1080, 30));
        assert_eq!((made.supersample, made.sse, made.mbps), (2, None, None));
        assert_eq!(made.codec, "h264");
    }

    #[test]
    fn a_tape_alone_is_a_film_with_every_default() {
        let args = parsed("tuile-film-produce flight.mcap").expect("parse");
        assert_eq!(args.frames, None);
        // Every picture flag left out: the scene's to state, and with no
        // scene the command's own (`Picture::of`, below).
        assert_eq!(args.resolution, None);
        assert_eq!(
            (
                args.fps,
                args.pack_frames,
                args.part_frames,
                args.bakes,
                args.renders,
                args.tries,
                args.recoveries
            ),
            (None, 450, 450, 1, 1, 3, 3)
        );
        assert_eq!(args.content, tuile_pack::Content::References);
        assert!(!args.bake_again && !args.render_again);
        assert!(args.imagery.is_none() && args.sse.is_none() && args.cache.is_none());
        // H.264, the one encoding whose parts join: the machine's own encoder
        // gives it, whichever the machine has.
        assert_eq!(args.codec, None);
        let made = Picture::of(&args, &tuile_scene::host::Picture::default());
        assert_eq!((made.width, made.height, made.fps), (1920, 1080, 30));
        // H.264, the one encoding whose parts join: the machine's own
        // encoder gives it, whichever the machine has.
        assert_eq!(made.codec, "h264");
        let rendering = spec(&args, &made, None).rendering().expect("rendering");
        assert_eq!(
            rendering.bitrate, 0,
            "the encoder's own, by the picture's size"
        );
        assert!(rendering.order.look.haze.is_none());
    }

    /// A scene file is told from a tape by its name, and a film reads it at
    /// the command's cadence; a refusal names the file and the node.
    #[tokio::test]
    async fn a_scene_file_is_a_film() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn RunStore> = Arc::new(
            ObjectRunStore::local(&dir.path().join("store"), tuile_farm::Tuning::default())
                .expect("store"),
        );
        let file = dir.path().join("walk.json");
        let text = include_str!("../../tuile-scene/tests/shared/film.json");
        std::fs::write(&file, text).expect("write");
        let asked = |file: &std::path::Path| {
            parsed(&format!("tuile-film-produce {} --fps 25", file.display())).expect("parse")
        };
        let read = Cameras::of(&asked(&file), &store, dir.path(), &Default::default())
            .await
            .expect("read");
        assert!(matches!(read, Cameras::Scene(..)));
        assert_eq!(read.frames(), 600);
        store.put(&file, "scenes/walk.json").await.expect("put");
        let kept = std::path::Path::new("store:scenes/walk.json");
        let read = Cameras::of(&asked(kept), &store, dir.path(), &Default::default()).await;
        assert_eq!(read.expect("fetched").frames(), 600);
        std::fs::write(&file, "{\"scene\":0}").expect("write");
        let e = Cameras::of(&asked(&file), &store, dir.path(), &Default::default()).await;
        let said = e.err().expect("no camera").to_string();
        assert!(
            said.contains("walk.json") && said.contains("/camera"),
            "{said}"
        );
    }

    /// A module whose eye sits 7 000 km along the Earth's x axis.
    const MODULE: &str = r#"(module
  (memory (export "memory") 1)
  (func (export "tuile_alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "tuile_init") (param i32 i32) (result i64) (i64.const 0))
  (func (export "tuile_at") (param f64) (result i32)
    (f64.store (i32.const 0) (f64.const 7e6))
    (f64.store (i32.const 24) (f64.const -1))
    (f64.store (i32.const 64) (f64.const 1))
    (f64.store (i32.const 72) (f64.const 40))
    (f64.store (i32.const 80) (f64.const nan))
    (i32.const 0)))"#;

    /// **A scene whose camera is a module is read with the module the
    /// launcher put in its run**, beside it: every task's eyes are its, and
    /// no address is fetched. Read from another run, it is found nowhere.
    #[tokio::test]
    async fn a_scenes_module_is_read_from_its_run() {
        use tuile_module::ModuleStore as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let store: Arc<dyn RunStore> = Arc::new(
            ObjectRunStore::local(&dir.path().join("store"), tuile_farm::Tuning::default())
                .expect("store"),
        );
        let bytes = wat::parse_str(MODULE).expect("a module");
        let named = tuile_module::digest(&bytes);
        tuile_farm::modules::RunModules::new(store.clone(), "renders/r1")
            .put(&named, bytes.into())
            .await
            .expect("staged");
        let file = dir.path().join("scene.yaml");
        let text = format!(
            "scene: 0\n\
             time: {{ at: \"2026-06-21T06:00:00Z\", chapters: {{ end: 4 }} }}\n\
             define:\n  \
               rig: {{ module: {{ from: {{ url: \"https://example.invalid/rig.wasm\" }}, digest: \"{named}\", implements: pose-signal }} }}\n\
             camera: {{ use: rig, until: end }}\n"
        );
        std::fs::write(&file, text).expect("write");
        store
            .put(&file, "renders/r1/scene.yaml")
            .await
            .expect("put");
        let asked =
            |key: &str| parsed(&format!("tuile-film-produce store:{key} --fps 25")).expect("parse");
        let read = Cameras::of(
            &asked("renders/r1/scene.yaml"),
            &store,
            dir.path(),
            &Default::default(),
        )
        .await
        .expect("read");
        assert!(matches!(read, Cameras::Scene(..)));
        if let Cameras::Scene(film, _) = read {
            let views = film.views([960.0, 540.0]).expect("cameras");
            assert_eq!(views.len(), 100);
            assert!(views.iter().all(|view| view.position == [7e6, 0.0, 0.0]));
        }
        store
            .put(&file, "renders/r2/scene.yaml")
            .await
            .expect("put");
        let elsewhere = Cameras::of(
            &asked("renders/r2/scene.yaml"),
            &store,
            dir.path(),
            &Default::default(),
        )
        .await;
        let said = elsewhere.err().expect("found nowhere").to_string();
        assert!(said.contains("found nowhere"), "{said}");
    }

    #[test]
    fn what_is_said_of_the_film_is_what_it_is_made_with() {
        let args = parsed(
            "tuile-film-produce flight.mcap --frames 12800:14599 --resolution 3840x2160 --fps 25 \
             --sse 3 --imagery 3954 --terrain 1 --content both --sun 255,10 --exposure -0.5 \
             --shadow 1 --haze-horizon 1.0,0.42,0.16 --sun-light 3.2,1.7,0.8 --mbps 45 \
             --codec h264 --no-tone --bakes 3 --renders 2 --render-again --step-minutes 30",
        )
        .expect("parse");
        assert_eq!(
            args.frames,
            Some(Stretch {
                first: 12800,
                last: 14599
            })
        );
        assert_eq!(args.resolution, Some((3840, 2160)));
        assert_eq!(
            (args.sse, args.imagery, args.terrain),
            (Some(3.0), Some(3954), Some(1))
        );
        assert_eq!(args.content, tuile_pack::Content::Both);
        assert!(args.render_again && !args.bake_again);
        assert_eq!(
            (args.bakes, args.renders, args.step_minutes),
            (3, 2, Some(30))
        );
        let made = Picture::of(&args, &tuile_scene::host::Picture::default());
        let rendering = spec(&args, &made, None).rendering().expect("rendering");
        assert_eq!(rendering.order.fps, 25);
        assert_eq!(rendering.sun, Some((255.0, 10.0)));
        assert_eq!(rendering.bitrate, 45_000_000);
        assert_eq!(rendering.codec.as_deref(), Some("h264"));
        assert!(matches!(rendering.order.tone, Tone::Off));
        let look = rendering.order.look;
        assert_eq!((look.exposure_ev, look.shadow), (-0.5, 1.0));
        assert_eq!(look.sun.to_array(), [3.2, 1.7, 0.8]);
        // Naming one end of the air asks for the air, the rest of it as it is.
        let haze = look.haze.expect("haze");
        assert_eq!(haze.horizon.to_array(), [1.0, 0.42, 0.16]);
        assert_eq!(haze.density, Haze::default().density);
        // No imagery at all is a negative asset.
        assert_eq!(
            parsed("tuile-film-produce t.mcap --imagery -1")
                .expect("parse")
                .imagery,
            Some(-1)
        );
    }

    #[test]
    fn a_task_s_share_is_the_one_asked_else_cloud_run_s_else_none() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let cloud = env(&[("CLOUD_RUN_TASK_INDEX", "3"), ("CLOUD_RUN_TASK_COUNT", "8")]);
        assert_eq!(task_of(None, cloud), Ok(Some((3, 8))));
        assert_eq!(task_of(Some((1, 2)), cloud), Ok(Some((1, 2))));
        assert_eq!(task_of(None, env(&[])), Ok(None));
        // A job of one task, or half of what Cloud Run says: every pack.
        let alone = env(&[("CLOUD_RUN_TASK_INDEX", "0"), ("CLOUD_RUN_TASK_COUNT", "1")]);
        assert_eq!(task_of(None, alone), Ok(None));
        assert_eq!(
            task_of(None, env(&[("CLOUD_RUN_TASK_INDEX", "2")])),
            Ok(None)
        );
        // What cannot be a share is refused, not taken for every pack.
        let wrong = env(&[("CLOUD_RUN_TASK_INDEX", "8"), ("CLOUD_RUN_TASK_COUNT", "8")]);
        assert!(task_of(None, wrong).is_err());
        assert_eq!(
            parsed("tuile-film-produce t.mcap --task 2/5")
                .expect("parse")
                .task,
            Some((2, 5))
        );
        assert!(parsed("tuile-film-produce t.mcap --task 5/5").is_err());
    }

    #[test]
    fn what_cannot_be_a_film_is_refused_at_the_command_line() {
        for line in [
            "tuile-film-produce",
            "tuile-film-produce t.mcap --frames 9:3",
            "tuile-film-produce t.mcap --frames 0:3",
            "tuile-film-produce t.mcap --resolution 1920",
            "tuile-film-produce t.mcap --resolution 0x1080",
            "tuile-film-produce t.mcap --content pictures",
            "tuile-film-produce t.mcap --sun 255",
            // Parts that cannot be joined make no film.
            "tuile-film-produce t.mcap --codec av1",
            "tuile-film-produce t.mcap --codec nvenc-av1",
        ] {
            assert!(parsed(line).is_err(), "{line}");
        }
        let args = parsed("tuile-film-produce t.mcap --sky-light 1,2").expect("parse");
        assert!(spec(&args, &Picture::of(&args, &Default::default()), None)
            .rendering()
            .is_err());
        // An error for no tileset.
        assert!(parsed("tuile-film-produce t.mcap --tileset-sse 8").is_err());
    }

    /// A tileset over the globe is an input of the render: the order
    /// carries it, at the error asked for.
    #[test]
    fn a_tileset_is_drawn_over_the_globe_as_asked() {
        let args =
            parsed("tuile-film-produce t.mcap --tileset ion:7 --tileset-sse 8").expect("parse");
        let tileset = spec(&args, &Picture::of(&args, &Default::default()), None)
            .rendering()
            .expect("rendering")
            .order
            .tileset
            .expect("a tileset");
        assert_eq!(tileset.from, crate::tileset::TilesetFrom::Ion(7));
        assert_eq!(tileset.sse, 8.0);
        let none = parsed("tuile-film-produce t.mcap").expect("parse");
        assert!(spec(&none, &Picture::of(&none, &Default::default()), None)
            .rendering()
            .expect("rendering")
            .order
            .tileset
            .is_none());
    }
}
