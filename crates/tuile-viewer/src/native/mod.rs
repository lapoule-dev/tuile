// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The desktop and phone shell: the command line, the async runtime with its
//! threads, the tile store on disk, the counters' endpoint, the signals —
//! everything around the shared application that a browser does not have.

#[cfg(target_os = "android")]
pub mod android;
// What the Android shell reads from the system, decoded: pure, and tested on
// the host.
#[cfg(any(target_os = "android", test))]
pub(crate) mod android_signals;
pub(crate) mod catalogued;
pub(crate) mod configured;
#[cfg(test)]
mod conformance;
pub(crate) mod launch;
pub(crate) mod limits;
mod listed;
pub(crate) mod open;
pub(crate) mod opened;
pub(crate) mod scene;
pub(crate) mod settings;
pub(crate) mod store;

use std::sync::Arc;

pub(crate) use launch::{free_tag, Budget, Gate, Joined, Started};

use crate::app::{App, ViewerConfig};
use crate::embed::{self, ViewerHost};
use crate::{desktop, host, journal, location, profile, signals, start, steer};
use tuile_camera::CameraController;
use tuile_core::traversal::Config;
use winit::event_loop::{ControlFlow, EventLoop};

/// Keeps `link` as the view the next session started from an icon opens on —
/// a file in the application's support directory — or, with `None`, removes
/// the one kept before.
pub(crate) fn keep_the_view(link: Option<&str>) {
    let Some(file) = host::last_view_file(&host::Machine) else {
        return;
    };
    let Some(link) = link else {
        let _ = std::fs::remove_file(&file);
        return;
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{link}\n"));
}

/// Keeps `on`, the 3D Tiles tilesets a person switched on, for the next
/// session — a file in the application's support directory, removed when
/// none is on.
pub(crate) fn keep_tilesets_on(on: &[i64]) {
    // The page's one switch is for all of them, and the next launch reads it
    // first: a choice made one by one takes its place.
    host::keep_switch(settings::SHOW_TILESETS_KEY, false);
    let Some(file) = host::tilesets_on_file(&host::Machine) else {
        return;
    };
    if on.is_empty() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let line: Vec<String> = on.iter().map(i64::to_string).collect();
    let _ = std::fs::write(&file, format!("{}\n", line.join(",")));
}

/// Keeps `choice`, how the person last asked for the imagery to be held,
/// for the next session — a file in the application's support directory,
/// removed when it is off, the default.
pub(crate) fn keep_compression(choice: tuile_wgpu::ImageryCompression) {
    host::keep_word(
        host::IMAGERY_COMPRESSION_KEY,
        crate::app::compression_name(choice),
    );
    let Some(file) = host::compression_file(&host::Machine) else {
        return;
    };
    if choice == tuile_wgpu::ImageryCompression::Off {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{}\n", crate::app::compression_name(choice)));
}

/// The imagery compression the last session left, if it left one: a file
/// that does not read as one is no choice at all.
pub(crate) fn compression_kept() -> Option<tuile_wgpu::ImageryCompression> {
    host::compression_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| tuile_wgpu::compression_named(text.trim()).ok())
}

/// Keeps `lighting`, whether the person last asked for the ground lit, for
/// the next session — a file in the application's support directory,
/// removed when it is off, the default, and the switch of a phone's settings
/// page, which the next launch reads first.
pub(crate) fn keep_lighting(lighting: crate::lighting::Lighting) {
    host::keep_switch(host::LIGHTING_KEY, lighting.is_on());
    let Some(file) = host::lighting_file(&host::Machine) else {
        return;
    };
    if !lighting.is_on() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{}\n", lighting.name()));
}

/// The lighting the last session left, if it left one: a file that does not
/// read as one is no choice at all.
pub(crate) fn lighting_kept() -> Option<crate::lighting::Lighting> {
    host::lighting_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| crate::lighting::Lighting::named(&text).ok())
}

/// Keeps `sea`, what the person last asked of the sea, for the next session:
/// a file in the application's support directory, removed for the default
/// (off) — and, on a phone, the switch of its settings page, which the next
/// launch reads first.
pub(crate) fn keep_sea(sea: crate::sea::Sea) {
    host::keep_switch(host::SEA_KEY, sea.is_on());
    if let Some(file) = host::sea_file(&host::Machine) {
        keep_sea_in(&file, sea);
    }
}

fn keep_sea_in(file: &std::path::Path, sea: crate::sea::Sea) {
    if sea == crate::sea::Sea::default() {
        let _ = std::fs::remove_file(file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, format!("{}\n", sea.name()));
}

/// The sea the last session left, if it left one: a file that does not read
/// as one is no choice at all.
pub(crate) fn sea_kept() -> Option<crate::sea::Sea> {
    sea_kept_in(&host::sea_file(&host::Machine)?)
}

/// Keeps `lens`, the lens the person last racked to, for the next session:
/// a file in the application's support directory, removed for the default
/// (the globe's own 38 mm) — and, on a phone, its settings page, which the
/// next launch reads first.
pub(crate) fn keep_lens(lens: crate::lens::Lens) {
    host::keep_word(host::LENS_KEY, &lens.name());
    let Some(file) = host::lens_file(&host::Machine) else {
        return;
    };
    if lens.is_default() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{}\n", lens.name()));
}

/// The lens the last session left, if it left one: a file that does not read
/// as one is no choice at all.
pub(crate) fn lens_kept() -> Option<crate::lens::Lens> {
    host::lens_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| crate::lens::Lens::named(&text).ok())
}

/// Keeps `chosen`, whether the person asked for a catalogue's survey
/// terrains to be laid over the globe, for the next session: a file in the
/// application's support directory, removed for the default (off) — and, on
/// a phone, the switch of its settings page, which the next launch reads
/// first. See [`crate::survey_terrain`].
pub(crate) fn keep_survey_terrain(chosen: &crate::survey_terrain::SurveyTerrain) {
    host::keep_switch(host::SURVEY_TERRAIN_KEY, chosen.is_on());
    let Some(file) = host::survey_terrain_file(&host::Machine) else {
        return;
    };
    if !chosen.is_on() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{}\n", chosen.name()));
}

/// The survey terrain the last session left, if it left one: a file that
/// does not read as one is no choice at all.
pub(crate) fn survey_terrain_kept() -> Option<crate::survey_terrain::SurveyTerrain> {
    host::survey_terrain_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| crate::survey_terrain::SurveyTerrain::named(&text).ok())
}

/// Keeps `chosen`, how far a tile's ground mesh may depart from the grid
/// its source samples, for the next session: a file in the application's
/// support directory, removed for the default. See [`crate::ground_mesh`].
pub(crate) fn keep_ground_mesh(chosen: &tuile_terrain::Simplification) {
    let Some(file) = host::ground_mesh_file(&host::Machine) else {
        return;
    };
    if *chosen == tuile_terrain::Simplification::default() {
        let _ = std::fs::remove_file(&file);
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{}\n", crate::ground_mesh::name(chosen)));
}

/// The ground mesh the last session left, if it left one: a file that does
/// not read as one is no choice at all.
pub(crate) fn ground_mesh_kept() -> Option<tuile_terrain::Simplification> {
    host::ground_mesh_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| crate::ground_mesh::named(&text).ok())
}

fn sea_kept_in(file: &std::path::Path) -> Option<crate::sea::Sea> {
    let text = std::fs::read_to_string(file).ok()?;
    crate::sea::Sea::named(&text).ok()
}

/// The 3D Tiles tilesets the last session left switched on. A file that
/// does not read as asset numbers is no choice at all.
pub(crate) fn tilesets_kept_on() -> Vec<i64> {
    host::tilesets_on_file(&host::Machine)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| crate::start::asset_list("tilesets-on", text.trim()).ok())
        .unwrap_or_default()
}

/// Whether this process was started from an application bundle — from an
/// icon, most likely, with no terminal behind it.
fn in_a_bundle() -> bool {
    std::env::current_exe().is_ok_and(|exe| host::is_bundled(&exe))
}

/// Runs the application for `host`, from the command line to the last flush
/// of the tile store, and ends the process.
///
/// This is a whole `main`: it reads the flags, opens the journal, asks the
/// host for its sources, opens the window and runs the event loop on the
/// calling thread — which must be the main one, as every windowing system
/// requires. Exit code 0 for a session that ended, 1 for one that failed, 2
/// for a command line that was not understood.
pub fn main(embedder: impl ViewerHost) -> ! {
    // The command line first, before the logger, the token, the network and
    // the window: a mistyped flag must cost nothing but the message that says
    // so. An Android application has no command line: its process is forked
    // from the system's, whose arguments are not the viewer's. Its knobs
    // arrive as launch settings instead (see `android`).
    let arguments: Vec<String> = if cfg!(target_os = "android") {
        Vec::new()
    } else {
        std::env::args().skip(1).collect()
    };
    let mut invocation = start::parse(&arguments);
    // The configuration: `--config`'s file, else the desktop's default one,
    // else what a file opened in the application kept. Its terrain and
    // layers take the host's place, and its start view fills in what the
    // flags did not say — a flag wins over the file.
    let identity = embedder.identity();
    let flag = match &invocation {
        Ok(start::Invocation::Run { config, .. }) => config.clone(),
        _ => None,
    };
    let mut configured = match crate::import::start(
        &identity.config_section,
        flag.as_deref(),
        &host::Machine,
        &identity.name,
        crate::import::DEFAULT_CONFIG_FILE,
    ) {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("{}: {error}", identity.executable);
            if in_a_bundle() {
                desktop::alert("The configuration file cannot be read", &error.to_string());
            }
            std::process::exit(2);
        }
    };
    if let Ok(start::Invocation::Run { view, .. }) = &mut invocation {
        start::fill_in(view, &arguments, &configured.start);
    }
    // `--scene`: what it says goes where the flags and the file put the
    // same things, over the file's and under the flags' (`scene`).
    let taken = match taken_from_the_scene(&embedder, &arguments, &mut invocation, &mut configured)
    {
        Ok(taken) => taken,
        Err(why) => {
            eprintln!("{}: {why}", identity.executable);
            if in_a_bundle() {
                desktop::alert("The scene cannot be opened", &why);
            }
            std::process::exit(2);
        }
    };
    // Sources the command line named by address take the host's place —
    // before the layers are adopted, since a template is then the only one.
    let addresses = match &invocation {
        Ok(start::Invocation::Run { addresses, .. }) => addresses.clone(),
        _ => start::Addresses::default(),
    };
    let built_in = configured.built_in_sources;
    // Which of the catalogue's survey terrains are laid over the globe.
    // None — as it comes — the globe is composed without them: none is
    // resolved, none is selected, none is asked for (`crate::survey_terrain`).
    let survey_terrain = settings::survey_terrain(&host::Machine, survey_terrain_kept);
    let ground_mesh = crate::ground_mesh::chosen(None, ground_mesh_kept);
    let embedder = configured::Configured::wrap(Arc::new(embedder), configured);
    let catalogue = addresses.catalogue.clone();
    let named_tilesets = addresses.tilesets.clone();
    let embedder = open::Addressed::wrap(embedder, addresses);
    // Tilesets named by their own address, beside the host's.
    let embedder = opened::Opened::wrap(embedder, named_tilesets);
    let embedder = catalogued::Catalogued::wrap(
        embedder,
        catalogue.as_deref(),
        built_in,
        survey_terrain,
        ground_mesh,
    );
    embed::adopt(embedder.identity(), embedder.imagery());
    journal::open();
    if let Err(error) = session(embedder, invocation, taken) {
        journal::note(&format!("session failed: {error:#}"));
        // From an icon, stderr is the system log and nobody is reading it: an
        // application that fails must say so in a window, or it has simply
        // not opened. This is not hypothetical — the first bundle did exactly
        // that, over a limit on open files that no terminal session has.
        if in_a_bundle() {
            desktop::alert(
                &format!("{} stopped", host::app_name()),
                &format!("{error:#}"),
            );
        } else {
            eprintln!("Error: {error:?}");
        }
        std::process::exit(1);
    }
    std::process::exit(0)
}

/// The event loop — on macOS, without the windowing layer's stock menu bar:
/// the application brings its own (`menu`), and two would be one too many.
fn event_loop() -> Result<EventLoop<()>, winit::error::EventLoopError> {
    // Android: bound to the activity the system started.
    #[cfg(target_os = "android")]
    return android::event_loop();
    #[cfg(all(target_os = "macos", feature = "application"))]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        EventLoop::builder().with_default_menu(false).build()
    }
    #[cfg(not(any(
        all(target_os = "macos", feature = "application"),
        target_os = "android"
    )))]
    EventLoop::new()
}

/// The scene `--scene` names, opened and handed to `invocation` and the
/// configuration's `settings`, for `host` — nothing when none is named.
pub(crate) fn taken_from_the_scene(
    host: &dyn ViewerHost,
    arguments: &[String],
    invocation: &mut Result<start::Invocation, String>,
    settings: &mut crate::config_file::Settings,
) -> Result<scene::Taken, String> {
    let Ok(run @ start::Invocation::Run { .. }) = invocation else {
        return Ok(scene::Taken::default());
    };
    let start::Invocation::Run {
        scene: Some(path), ..
    } = &*run
    else {
        return Ok(scene::Taken::default());
    };
    let path = path.clone();
    let opened = scene::read(&path)?;
    let layers = if settings.imagery.is_empty() {
        host.imagery()
    } else {
        configured::layers(&host.imagery(), &settings.imagery)
    };
    scene::apply(
        opened,
        arguments,
        &host.identity().config_section,
        &layers,
        run,
        settings,
    )
    .map_err(|refusal| format!("--scene {}: {refusal}", path.display()))
}

fn session(
    embedder: Arc<dyn ViewerHost>,
    invocation: Result<start::Invocation, String>,
    taken: scene::Taken,
) -> anyhow::Result<()> {
    // The command line, read by `main`. Exit code 2 is the usual one for a
    // command that was not understood.
    let (
        view,
        here,
        imagery,
        compression,
        encode_level,
        clock,
        max_altitude,
        record,
        tilesets,
        lighting,
        sea,
        lens,
        tileset_filter,
        steep_faces,
    ) = match invocation {
        Ok(start::Invocation::Run {
            view,
            here,
            imagery,
            compression,
            encode_level,
            clock,
            max_altitude,
            record,
            tilesets,
            lighting,
            sea,
            lens,
            tileset_filter,
            steep_faces,
            ..
        }) => (
            view,
            here,
            imagery,
            compression,
            encode_level,
            clock,
            max_altitude,
            record,
            tilesets,
            lighting,
            sea,
            lens,
            tileset_filter,
            steep_faces,
        ),
        Ok(start::Invocation::Help) => {
            println!("{}", start::usage());
            return Ok(());
        }
        Err(error) => {
            eprintln!(
                "{}: {error}\n\n{}",
                embed::identity().executable,
                start::usage()
            );
            std::process::exit(2);
        }
    };
    // Which layer `--imagery` meant is the host's list to say, and a name
    // that is not on it is a command that was not understood — said here,
    // with the list, before anything is connected to.
    let layers = embed::layers();
    let opening = match imagery
        .as_deref()
        .map(|name| steer::layer_named(layers, name))
    {
        Some(Ok(index)) => index,
        Some(Err(why)) => {
            eprintln!("{}: {why}", embed::identity().executable);
            std::process::exit(2);
        }
        None => 0,
    };
    // Started from an icon, there is no terminal: the log goes quiet and
    // what would have been an error line becomes a window. A phone's
    // application is only ever started from an icon.
    let bundled = in_a_bundle() || cfg!(any(target_os = "ios", target_os = "android"));
    // Started from an icon with nothing said about where: open where the last
    // such session ended. From a terminal the default view stays the default
    // — a command opens on what the command says.
    let view = if bundled && !here && view == start::StartView::default() {
        start::remembered(&host::Machine).unwrap_or(view)
    } else {
        view
    };
    settings::init_tracing(bundled);
    limits::lift_the_open_file_limit();
    // How the picture looks — the imagery's compression, the lighting, the
    // clock, the air's tuning: one construction, the one a shell without a
    // window uses too (`settings::scene`).
    let scene = match settings::scene(
        settings::SceneFlags {
            compression,
            encode_level,
            lighting,
            sea,
            lens,
            clock,
            scene: taken.opened.clone(),
        },
        &host::Machine,
        &settings::Kept::read(),
        &|name| std::env::var(name).ok(),
    ) {
        Ok(scene) => scene,
        Err(why) => {
            eprintln!("{}: {why}", embed::identity().executable);
            std::process::exit(2);
        }
    };
    let (compression, encode_level, lighting) =
        (scene.compression, scene.encode_level, scene.lighting);
    // The 3D Tiles drawn over the globe: the flag, else the settings page,
    // else TUILE_TILESETS; none when nothing says.
    let mut tilesets = match settings::tilesets(tilesets, &host::Machine) {
        Ok(tilesets) => tilesets,
        Err(why) => {
            eprintln!("{}: {why}", embed::identity().executable);
            std::process::exit(2);
        }
    };
    // Those on offer, each a switch; and those on: what was asked for, else
    // the phone's settings switch, else the person's choice last time —
    // none, until they turn one on.
    // A scene's tilesets are offered beside the host's, and when it names
    // any it says which are on — unless `--tileset` said.
    let offered = taken.offered(embedder.tilesets());
    // A tileset named by its own address — one of `--tileset-url`, which is
    // every offered tileset whose number is negative (`opened::asset_of`) —
    // is switched on. A person who typed a URL has said which tileset they
    // want, and an entry that appeared in the menu switched off would
    // answer that by drawing nothing.
    for choice in &offered {
        if choice.asset < 0 && !tilesets.contains(&choice.asset) {
            tilesets.push(choice.asset);
        }
    }
    let on = match taken.on {
        Some(on) => on,
        None => settings::tilesets_on(tilesets, &offered, &host::Machine, tilesets_kept_on),
    };
    // `TUILE_BACKEND=gl` forces one — a launch setting on Android.
    let backends = crate::app::backend_named(std::env::var("TUILE_BACKEND").ok().as_deref())
        .map_err(anyhow::Error::msg)?;
    // What that comes to on this machine's GPU, asked before there is a
    // window, so the first tiles decoded are already held as chosen; the
    // device confirms it when the window brings it up.
    let (imagery_plan, stored_imagery) =
        pollster::block_on(tuile_wgpu::adapter_plan(compression, backends));
    tracing::info!(
        ?compression,
        held = tuile_wgpu::format_name(imagery_plan.target),
        "imagery compression"
    );
    // How hard this machine may be pushed: the desktop's numbers, or a
    // phone's, sized from its memory. See `profile`.
    let mut profile = profile::Profile::current();
    tracing::info!(
        gpu_mib = profile.gpu_bytes >> 20,
        local_reads = profile.max_local_reads,
        decode_threads = profile.decode_threads,
        runtime_threads = profile.runtime_workers,
        "profile"
    );
    // Before the loop exists, so that a URL which *launched* the application
    // is not missed.
    let requests = desktop::listen();

    // The geometry server is async (fetches over reqwest): the scene is built
    // and the server run on a background multi-thread runtime, bounded by
    // the profile — a phone gets two workers, not one per core. The window
    // talks to the server over the in-process stream (channels).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(profile.runtime_workers)
        .max_blocking_threads(profile.blocking_threads)
        .thread_name("tuile-runtime")
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();
    // What the session may hold, load and upload: the graphics budget, sized
    // from the device by the profile — a desktop's quarter of the machine, a
    // phone's share of what the system leaves the process. The floor it pins
    // (`TUILE_PIN_LEVEL` tunes it) is loaded first and never evicted.
    let mut budget = profile.budget();
    budget.pinned_level = settings::pinned_level(profile.pinned_level);
    // The GPU encoder's scratch, off the drapes' limits (CB4): nothing when
    // the plan does not encode on the GPU.
    budget.reserved[tuile_core::budget::Class::Drape] =
        tuile_wgpu::encode_reservation(imagery_plan, 1);
    let config = Config {
        // TUILE_NO_CULL=1 keeps every tile the traversal reaches, however far
        // off screen. Expensive and not a mode anyone should run in — it exists
        // to answer one question: whether geometry that is missing was culled.
        cull: std::env::var("TUILE_NO_CULL").is_err(),
        // And TUILE_NO_HORIZON_CULL=1 keeps the far side of the planet, which
        // the frustum alone cannot drop: from near the ground the frustum runs
        // straight through the Earth. Same purpose as the flag above — when
        // ground is missing, each of the two things that can remove it has to
        // be switchable off on its own.
        horizon_culling: std::env::var("TUILE_NO_HORIZON_CULL").is_err(),
        ..profile.traversal()
    };
    // Everything between here and a running server is network, and runs on
    // the runtime: see `launch`. The host's credentials and sources, the
    // store, the globe.
    let plan = launch::Plan {
        host: Arc::clone(&embedder),
        terrain: embedder.terrain(),
        layers,
        opening,
        store: tuile_storage_foyer::default_cache_dir().join(&embed::identity().store),
        config,
        budget: budget.clone(),
        profile: profile.clone(),
        timeout: crate::launch::START_TIMEOUT,
        imagery_plan,
        stored_imagery,
        instruments: None,
    };
    let launch = launch::start(&handle, plan.clone());
    // A phone tries again by itself; a desktop says why and stops, as it
    // always has — its command line is how it is tried again.
    let retry = {
        let handle = handle.clone();
        move || crate::launch::Retries::new(move || launch::start(&handle, plan.clone()))
    };
    let mut retries = None;
    // A desktop waits for it here, with no window yet: its window is held
    // shut until the globe has a floor anyway, and a refusal is a sentence
    // for the person — shown in a window when there is no terminal. A phone
    // opens its window now and collects the launch from its loop, drawing the
    // loading indicator meanwhile.
    //
    // Started from an icon, a desktop that cannot start — no token yet, most
    // often — does not quit: it opens its window as a phone does, says why,
    // and tries again by itself and as soon as a configuration file is
    // opened (File > Open, a double-click, a link).
    let launch = if profile.hold_window_until_warm {
        match launch.wait() {
            Ok(started) => crate::launch::Launch::finished(Ok(started)),
            Err(why) if bundled => {
                profile.hold_window_until_warm = false;
                retries = Some(retry());
                crate::launch::Launch::finished(Err(why))
            }
            Err(why) => anyhow::bail!("{why}"),
        }
    } else {
        retries = Some(retry());
        launch
    };

    // Where the command line said; straight down at France from ~2000 km up
    // when it said nothing.
    let camera = view.camera();
    // Clamped against the terrain, not the ellipsoid, once the globe is up:
    // a metre over the sea and a metre over a summit are the same request,
    // and only the relief tells them apart. The handle is shared and live, so
    // the floor sharpens as tiles land — see `App::adopt`.
    //
    // One metre, not the hundred and fifty it was. A floor that high is a
    // helicopter: it puts the eye above everything a person might want to stand
    // next to, and at the levels the source actually serves there is detail well
    // below it. The near plane follows — it is a quarter of the clearance — so
    // getting close costs nothing but the precision that rebasing already
    // provides.
    //
    // And under the ceiling, the camera's own unless `--max-altitude` says
    // otherwise: an `--altitude` above it opens at it.
    let controller = CameraController::new(camera)
        .with_min_altitude(1.0)
        .with_max_altitude(max_altitude.unwrap_or_else(tuile_camera::default_max_altitude));

    tracing::info!(
        "globe viewer — streaming terrain and imagery\n\
         drag: pan globe · right-drag: tilt/heading · wheel: zoom · N: north up · \
         L: current location · C: copy link · I: next imagery · W: wireframe · \
         F: freeze · Esc"
    );
    let app_config = ViewerConfig {
        controller,
        // The viewer's own binary is nobody's host: the person at the keyboard
        // owns this camera.
        frame_host: None,
        title: host::app_name().into(),
        layers,
        layer: opening,
        requests,
        remembers: bundled,
        // `--here`: the window opens on the view above, and moves over the
        // current location — same altitude, heading and pitch — when the
        // system says where that is.
        here: here.then_some(location::Placement {
            altitude: Some(view.altitude),
            heading: view.heading,
            pitch: view.pitch,
        }),
        clock: scene.clock,
        air: scene.air,
        compensation_ev: scene.compensation_ev,
        played: scene.played,
        pinned_level: budget.pinned_level,
        profile: profile.clone(),
        retries,
        window: winit::window::Window::default_attributes(),
        controls: true,
        air_toggle: true,
        refining_indicator: true,
        backends,
        imagery_compression: compression,
        imagery_encode_level: encode_level,
        lighting,
        sea: scene.sea,
        lens: scene.lens,
        // What the host was wrapped with in `main`, read the same way: the
        // globe was composed with it, the menu marks it, and switching it
        // is for the next session.
        survey_terrain: settings::survey_terrain(&host::Machine, survey_terrain_kept),
        ground_mesh: crate::ground_mesh::chosen(None, ground_mesh_kept),
        // Every one the host offers, an item each in the Relief menu, of
        // which exactly one is chosen.
        surveys: embedder.relief_listing(),
        record,
        tilesets: offered,
        tilesets_on: on.clone(),
        tileset_fit: taken.fit,
        tileset_filter,
        steep_faces,
        keeps_choices: true,
        extensions: embedder.extensions(),
    };

    // Everything the engine counts, scrapeable, so the log can stop being a
    // wall of numbers and go back to reporting events. Not on a phone: an
    // HTTP listener is a thread and a socket nobody there can reach. And,
    // on a phone too, pushed to a collector when one is configured — and
    // only then (`telemetry`).
    crate::telemetry::start(&handle, profile.metrics_endpoint);

    // Before the loop: Ctrl-C and `kill` must end the session, not the process,
    // or a recording dies with it. A phone's application is never sent
    // either, and could not leave its loop if it were.
    if !cfg!(any(target_os = "ios", target_os = "android")) {
        signals::catch_interruptions();
    }
    let event_loop = event_loop()?;
    desktop::adopt_the_loop();
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(app_config, launch);
    // On a phone this never returns: the system owns the loop, and the
    // session ends in `App::exiting`, or not at all.
    let outcome = event_loop.run_app(&mut app);
    // Belt and braces: `exiting` covers a loop that unwinds normally, this
    // covers one that does not. Closing an already-closed tape is a no-op.
    app.close_the_tape();
    let report = app.report();

    // Shut down in dependency order. The store is closed *before* the server
    // thread is joined: the thread blocks on the runtime, and the runtime
    // waits for the store's blocking workers — waiting for the thread first
    // and only then asking the store to close is a deadlock by construction.
    app.shut_down();
    drop(app);
    tracing::info!("{report}");
    drop(rt);
    outcome?;
    Ok(())
}

#[cfg(test)]
mod sea_tests {
    use super::*;
    use crate::sea::Sea;

    /// What the person chose is what the next session reads, state and all;
    /// the default leaves nothing behind.
    #[test]
    fn the_sea_chosen_is_read_back_by_the_next_session() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("not-made-yet").join("sea");
        assert_eq!(sea_kept_in(&file), None);
        let on = Sea::default().turned(true);
        for sea in [on, Sea { swell: 3.5, ..on }] {
            keep_sea_in(&file, sea);
            assert_eq!(sea_kept_in(&file), Some(sea));
        }
        keep_sea_in(&file, Sea::default());
        assert!(!file.exists());
        assert_eq!(sea_kept_in(&file), None);
    }
}
