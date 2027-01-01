// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The knobs a session is started with, and the one it must be shut down by.
//!
//! Every one of these is an environment variable rather than a flag, because
//! they are all things one wants to change *between two runs of the same
//! command* while comparing — and a comparison whose two halves were launched
//! differently is not a comparison.

/// Logs to stderr; `RUST_LOG` overrides. From a terminal the default shows
/// tile streaming (`tuile_planetary=debug`) plus app-level info.
///
/// `quiet` is for a session started from an icon: its stderr is the system
/// log, where a line per tile is a flood nobody asked for and nobody reads.
/// Errors only, then — unless `RUST_LOG` says otherwise, as always.
pub(crate) fn init_tracing(quiet: bool) {
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if quiet {
            "error".into()
        } else {
            "info,tuile_planetary=debug".into()
        }
    });
    let log = tracing_subscriber::fmt::layer()
        .without_time()
        .with_target(false);
    // Android: no stderr anyone reads — logcat, a line at a time.
    #[cfg(target_os = "android")]
    let log = log
        .with_ansi(false)
        .with_writer(super::android::Logcat::new);
    // `RUST_LOG` filters the log alone; the events the telemetry's
    // configuration names reach the collector whatever it says
    // (`tuile_telemetry::bridge`), once the telemetry is started.
    tracing_subscriber::registry()
        .with(log.with_filter(filter))
        .with(tuile_telemetry::tracing_layer())
        .init();
}

pub(crate) use crate::host::{IMAGERY_COMPRESSION_KEY, LENS_KEY, LIGHTING_KEY, SEA_KEY};

/// How the imagery is held on the GPU: what `--imagery-compression` said,
/// else what the person chose in the system's settings page for the
/// application (a phone's *Settings › Tuile*, kept between launches), else
/// what they last chose in the menu (`kept`, the last session's), else off.
/// A value nobody can read is an error naming the four there are.
pub(crate) fn imagery_compression(
    flag: Option<tuile_wgpu::ImageryCompression>,
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Option<tuile_wgpu::ImageryCompression>,
) -> Result<tuile_wgpu::ImageryCompression, String> {
    if let Some(choice) = flag {
        return Ok(choice);
    }
    match host
        .setting(IMAGERY_COMPRESSION_KEY)
        .filter(|v| !v.trim().is_empty())
    {
        Some(value) => tuile_wgpu::compression_named(&value),
        None => Ok(kept().unwrap_or(tuile_wgpu::ImageryCompression::Off)),
    }
}

/// The key the phone's settings page keeps the imagery encode level under:
/// a number from 0 to [`tuile_wgpu::MAX_ENCODE_LEVEL`].
pub(crate) const IMAGERY_ENCODE_LEVEL_KEY: &str = "imagery_encode_level";

/// How hard the GPU encoder searches each block: what
/// `--imagery-encode-level` said, else the settings page, else
/// [`tuile_wgpu::DEFAULT_ENCODE_LEVEL`]. A value that is not a level is an
/// error that says so.
pub(crate) fn imagery_encode_level(
    flag: Option<u32>,
    host: &dyn crate::host::Host,
) -> Result<u32, String> {
    if let Some(level) = flag {
        return Ok(level);
    }
    match host
        .setting(IMAGERY_ENCODE_LEVEL_KEY)
        .filter(|v| !v.trim().is_empty())
    {
        Some(value) => tuile_wgpu::encode_level_named(&value),
        None => Ok(tuile_wgpu::DEFAULT_ENCODE_LEVEL),
    }
}

/// The key the phone's settings page keeps the 3D Tiles tilesets under, and
/// the environment variable that says the same where there is none: asset
/// numbers, comma-separated.
pub(crate) const TILESETS_KEY: &str = "tilesets";
pub(crate) const TILESETS_VARIABLE: &str = "TUILE_TILESETS";

/// The 3D Tiles tilesets drawn over the globe: what `--tileset` said, else
/// the settings page, else [`TILESETS_VARIABLE`], else none. A value that is
/// not a list of asset numbers is an error naming where it was read.
pub(crate) fn tilesets(
    flag: Option<Vec<i64>>,
    host: &dyn crate::host::Host,
) -> Result<Vec<i64>, String> {
    if let Some(flag) = flag {
        return Ok(flag);
    }
    let said = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    if let Some(page) = said(host.setting(TILESETS_KEY)) {
        return crate::start::asset_list(&format!("the setting {TILESETS_KEY:?}"), &page);
    }
    match said(host.var(TILESETS_VARIABLE)) {
        Some(env) => crate::start::asset_list(TILESETS_VARIABLE, &env),
        None => Ok(Vec::new()),
    }
}

/// The key of the phone's settings switch that turns the host's offered
/// 3D Tiles on: a boolean, off by default.
pub(crate) const SHOW_TILESETS_KEY: &str = "show_tilesets";

/// The tilesets on at the start: those asked for (`asked`, from
/// [`tilesets`]), else every one `offered` when the settings page's switch
/// is on, else what the person left on last time (`kept`). None by default.
pub(crate) fn tilesets_on(
    asked: Vec<i64>,
    offered: &[crate::embed::TilesetChoice],
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Vec<i64>,
) -> Vec<i64> {
    if !asked.is_empty() {
        return asked;
    }
    let switched = host.setting(SHOW_TILESETS_KEY).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if switched {
        return offered.iter().map(|c| c.asset).collect();
    }
    kept()
}

/// Whether the ground is lit: what `--lighting` said, else the phone's
/// settings switch, else what the person last chose in the menu (`kept`),
/// else off — see [`crate::lighting`]. A value nobody can read is an error
/// that says what it takes.
pub(crate) fn lighting(
    flag: Option<crate::lighting::Lighting>,
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Option<crate::lighting::Lighting>,
) -> Result<crate::lighting::Lighting, String> {
    let page = host
        .setting(LIGHTING_KEY)
        .filter(|v| !v.trim().is_empty())
        .map(|v| crate::lighting::Lighting::named(&v))
        .transpose()
        .map_err(|why| format!("the setting {LIGHTING_KEY:?}: {why}"))?;
    Ok(crate::lighting::chosen(flag.or(page), kept))
}

/// The procedural sea: what `--sea` said, else the phone's settings switch,
/// else what the person last chose (`kept`), else off — see [`crate::sea`].
/// The switch says on or off and nothing of the waves: their state is the one
/// last chosen.
/// A value nobody can read is an error that says what it takes.
pub(crate) fn sea(
    flag: Option<crate::sea::Sea>,
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Option<crate::sea::Sea>,
) -> Result<crate::sea::Sea, String> {
    let page = host
        .setting(SEA_KEY)
        .filter(|v| !v.trim().is_empty())
        .map(|v| crate::sea::Sea::named(&v))
        .transpose()
        .map_err(|why| format!("the setting {SEA_KEY:?}: {why}"))?;
    let kept = kept();
    let page = page.map(|page| kept.unwrap_or(page).turned(page.is_on()));
    Ok(crate::sea::chosen(flag.or(page), || kept))
}

/// The camera's lens: what the flag said (`--lens`), else the phone's
/// settings page, else what the person last racked to (`kept`), else the
/// globe's own field of view — which is what every session framed before
/// lenses existed (L-4 of `docs/24-camera-lens.md`).
pub(crate) fn lens(
    flag: Option<crate::lens::Lens>,
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Option<crate::lens::Lens>,
) -> Result<crate::lens::Lens, String> {
    let page = host
        .setting(LENS_KEY)
        .filter(|v| !v.trim().is_empty())
        .map(|v| crate::lens::Lens::named(&v))
        .transpose()
        .map_err(|why| format!("the setting {LENS_KEY:?}: {why}"))?;
    Ok(crate::lens::chosen(flag.or(page), kept()))
}

/// Whether a catalogue's survey terrains — the national LiDAR models — are
/// laid over the globe: the phone's settings switch, else what the person
/// last chose in the menu (`kept`), else **off**, which is what this costs
/// nothing to leave alone. See [`crate::survey_terrain`].
///
/// A value nobody can read is said in the log and taken as nothing said: a
/// setting that cannot be read must not keep a viewer from opening, and
/// what it falls back to asks nothing of anyone.
pub(crate) fn survey_terrain(
    host: &dyn crate::host::Host,
    kept: impl FnOnce() -> Option<crate::survey_terrain::SurveyTerrain>,
) -> crate::survey_terrain::SurveyTerrain {
    let page = host
        .setting(crate::host::SURVEY_TERRAIN_KEY)
        .filter(|v| !v.trim().is_empty())
        .and_then(|v| match crate::survey_terrain::SurveyTerrain::named(&v) {
            Ok(chosen) => Some(chosen),
            Err(why) => {
                tracing::warn!("the setting {:?}: {why}", crate::host::SURVEY_TERRAIN_KEY);
                None
            }
        });
    crate::survey_terrain::chosen(page, kept)
}

/// What a session says before it starts about how the picture looks: the
/// lighting, the clock, the air's tuning and how the imagery is held on the
/// GPU. **One construction**, for the window and for a shell without one (the
/// terminal): the same flags and the same host give the same look.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scene {
    pub compression: tuile_wgpu::ImageryCompression,
    pub encode_level: u32,
    pub lighting: crate::lighting::Lighting,
    pub sea: crate::sea::Sea,
    /// The camera's lens: its focal length is the field of view the session
    /// opens at (`crate::lens`).
    pub lens: crate::lens::Lens,
    pub clock: tuile_atmosphere::ClockSettings,
    pub air: tuile_atmosphere::AirTuning,
    pub compensation_ev: Option<tuile_scene::Expr<f64>>,
    /// The scene played, when it moves ([`crate::scene::Opened::played`]).
    pub played: Option<crate::scene::Played>,
}

/// What the flags said, each `None` or default where they said nothing.
#[derive(Debug, Clone, Default)]
pub(crate) struct SceneFlags {
    pub compression: Option<tuile_wgpu::ImageryCompression>,
    pub encode_level: Option<u32>,
    pub lighting: Option<crate::lighting::Lighting>,
    pub sea: Option<crate::sea::Sea>,
    pub lens: Option<crate::lens::Lens>,
    pub clock: tuile_atmosphere::ClockSettings,
    /// The scene `--scene` opened: its air and look over the environment's
    /// tuning ([`crate::scene::Opened::air`]).
    pub scene: Option<crate::scene::Opened>,
}

/// What the person's last session left: the choices of the menu.
#[derive(Debug, Clone, Default)]
pub(crate) struct Kept {
    pub compression: Option<tuile_wgpu::ImageryCompression>,
    pub lighting: Option<crate::lighting::Lighting>,
    pub sea: Option<crate::sea::Sea>,
    pub lens: Option<crate::lens::Lens>,
}

impl Kept {
    /// Read from the files the window keeps them in.
    pub(crate) fn read() -> Self {
        Self {
            compression: super::compression_kept(),
            lighting: super::lighting_kept(),
            sea: super::sea_kept(),
            lens: super::lens_kept(),
        }
    }
}

/// The scene's settings: the flags, else the host's settings page, else what
/// was kept, else the defaults; the environment's air and pinned instant,
/// under what a scene document says of the air and the look.
pub(crate) fn scene(
    flags: SceneFlags,
    host: &dyn crate::host::Host,
    kept: &Kept,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Scene, String> {
    let mut air = tuile_atmosphere::AirTuning::from_lookup(env).map_err(|e| e.to_string())?;
    if let Some(scene) = &flags.scene {
        scene.air.tune(&mut air);
    }
    Ok(Scene {
        compression: imagery_compression(flags.compression, host, || kept.compression)?,
        encode_level: imagery_encode_level(flags.encode_level, host)?,
        lighting: lighting(flags.lighting, host, || kept.lighting)?,
        sea: sea(flags.sea, host, || kept.sea)?,
        lens: lens(flags.lens, host, || kept.lens)?,
        clock: clock_in(flags.clock, env).map_err(|e| e.to_string())?,
        air,
        played: flags.scene.as_ref().and_then(|scene| scene.played.clone()),
        compensation_ev: flags.scene.and_then(|scene| scene.air.compensation_ev),
    })
}

/// The scene's clock: what the command line said (`--time`, `--time-offset`,
/// `--time-rate`), or — where it named no instant — `TUILE_LIT_AT`, UTC
/// seconds since the Unix epoch, a session pinned to a stated moment for
/// comparing two runs. Neither: the present, in real time.
pub(crate) fn clock_in(
    flags: tuile_atmosphere::ClockSettings,
    env: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<tuile_atmosphere::ClockSettings> {
    if flags.start != tuile_atmosphere::Start::Now {
        return Ok(flags);
    }
    if let Some(pinned) = env("TUILE_LIT_AT") {
        let seconds: f64 = pinned
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("TUILE_LIT_AT must be UTC seconds, got {pinned:?}"))?;
        tracing::info!("scene lit for the instant TUILE_LIT_AT={seconds}");
        return Ok(tuile_atmosphere::ClockSettings {
            start: tuile_atmosphere::Start::At(seconds),
            ..flags
        });
    }
    Ok(flags)
}

/// Which level is held in memory for the whole session, from `TUILE_PIN_LEVEL`.
///
/// The count is `4^level`, so the choice is a memory decision and a steep one:
/// level 5 is 1024 tiles over the globe and about 341 MiB of imagery if every
/// one were held; level 8 is 65 536 tiles and 21 GiB, which this machine does
/// not have. Unset means `default` — level 4 on a desktop, the backdrop's level
/// on a phone (see [`crate::profile::Profile::pinned_level`]); `none` disables
/// the pin.
///
/// Level 4 rather than 5 because the window is held shut until the whole pinned
/// pyramid is on the GPU, and the pyramid is a quarter of the size at each step
/// up: 2730 tiles through level 5 against 682 through level 4. What is bought
/// with the other three quarters is a fallback texel twice as wide — a blurrier
/// stand-in for the moment before real data lands, not a gap.
pub fn pinned_level(default: u32) -> Option<u32> {
    let Ok(setting) = std::env::var("TUILE_PIN_LEVEL") else {
        return Some(default);
    };
    if setting.trim().eq_ignore_ascii_case("none") {
        tracing::info!("no pinned level: every tile is evictable");
        return None;
    }
    match setting.trim().parse::<u32>() {
        Ok(level) => {
            let tiles = 4u64.saturating_pow(level);
            tracing::info!(
                level,
                tiles_over_the_globe = tiles,
                imagery_mib = tiles * 341 / 1024,
                "pinning a level in memory"
            );
            Some(level)
        }
        Err(_) => {
            tracing::warn!("TUILE_PIN_LEVEL={setting:?} is not a level; keeping the default");
            Some(default)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sea::Sea;
    use tuile_wgpu::ImageryCompression;

    /// **The window and a shell without one resolve the look alike**: the
    /// shell (`offscreen::from_command_line`) and the window
    /// (`native::session`) both call [`scene`], so what the person's last
    /// session kept — the menu's lighting — and the environment's pinned
    /// instant reach both. The values, not the pixels, are compared: the
    /// lighting kept on is on, with no flag, as it is in the window (a shell
    /// that read only its flags drew the ground unlit); a flag still wins.
    #[test]
    fn the_scene_is_resolved_alike_by_every_front_end() {
        let kept = Kept {
            compression: Some(ImageryCompression::Auto),
            lighting: Some(crate::lighting::Lighting::On),
            sea: Some(crate::sea::Sea::default().turned(true)),
            lens: Some(crate::lens::Lens::default().at_focal_mm(85.0)),
        };
        let none = |_: &str| None;
        let from = |flags: SceneFlags, kept: &Kept| scene(flags, &Page(None), kept, &none).unwrap();
        let said = from(SceneFlags::default(), &kept);
        assert_eq!(said.lighting, crate::lighting::Lighting::On);
        assert!(said.sea.is_on());
        assert_eq!(said.compression, ImageryCompression::Auto);
        // Nothing said, nothing kept: the viewers' defaults, lighting off.
        let bare = from(SceneFlags::default(), &Kept::default());
        assert_eq!(bare.lighting, crate::lighting::Lighting::Off);
        assert!(!bare.sea.is_on());
        assert_eq!(bare.compression, ImageryCompression::Off);
        assert_eq!(bare.encode_level, tuile_wgpu::DEFAULT_ENCODE_LEVEL);
        assert_eq!(bare.air, tuile_atmosphere::AirTuning::default());
        // A flag wins over what was kept.
        let flagged = from(
            SceneFlags {
                lighting: Some(crate::lighting::Lighting::Off),
                ..SceneFlags::default()
            },
            &kept,
        );
        assert_eq!(flagged.lighting, crate::lighting::Lighting::Off);
        // The pinned instant of the environment reaches the clock, unless
        // the flags named one.
        let pinned = |name: &str| (name == "TUILE_LIT_AT").then(|| "1750000000".to_owned());
        let at = scene(SceneFlags::default(), &Page(None), &kept, &pinned).unwrap();
        assert_eq!(at.clock.start, tuile_atmosphere::Start::At(1_750_000_000.0));
        // A scene's look over the environment's tuning; what it leaves out
        // stays the environment's.
        let tuned = |name: &str| {
            [
                ("TUILE_LOOK_SATURATION", "0.9"),
                ("TUILE_LOOK_CONTRAST", "0.8"),
            ]
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| (*v).to_owned())
        };
        let opened = crate::scene::open(
            "scene: 0\nlook:\n  contrast: 1.1\n",
            crate::scene::Notation::Yaml,
        )
        .unwrap();
        let said = scene(
            SceneFlags {
                scene: Some(opened),
                ..SceneFlags::default()
            },
            &Page(None),
            &kept,
            &tuned,
        )
        .unwrap();
        assert_eq!(said.air.look.contrast, Some(1.1));
        assert_eq!(said.air.look.saturation, Some(0.9));
    }

    /// A machine whose settings page holds `page`, if anything.
    struct Page(Option<&'static str>);

    impl crate::host::Host for Page {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            (key == IMAGERY_COMPRESSION_KEY)
                .then_some(self.0)
                .flatten()
                .map(str::to_owned)
        }
    }

    /// A machine whose settings page and environment hold what they are given.
    struct Said {
        page: Option<&'static str>,
        env: Option<&'static str>,
    }

    impl crate::host::Host for Said {
        fn var(&self, name: &str) -> Option<String> {
            (name == TILESETS_VARIABLE)
                .then_some(self.env)
                .flatten()
                .map(str::to_owned)
        }
        fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            (key == TILESETS_KEY)
                .then_some(self.page)
                .flatten()
                .map(str::to_owned)
        }
    }

    /// **The flag, then the settings page, then the environment, then
    /// none**; a value that is not asset numbers is said with where it was
    /// read, not guessed at.
    #[test]
    fn tilesets_are_the_flag_then_the_page_then_the_environment() {
        let none = Said {
            page: None,
            env: None,
        };
        assert_eq!(tilesets(None, &none), Ok(Vec::new()));
        let both = Said {
            page: Some("2275207"),
            env: Some("96188"),
        };
        assert_eq!(tilesets(Some(vec![7]), &both), Ok(vec![7]), "the flag wins");
        assert_eq!(tilesets(None, &both), Ok(vec![2_275_207]), "then the page");
        let env = Said {
            page: Some("  "),
            env: Some("96188,2275207"),
        };
        assert_eq!(tilesets(None, &env), Ok(vec![96_188, 2_275_207]));
        let bad = Said {
            page: None,
            env: Some("photoreal"),
        };
        let why = tilesets(None, &bad).expect_err("not a number");
        assert!(
            why.contains(TILESETS_VARIABLE) && why.contains("photoreal"),
            "{why}"
        );
    }

    /// A machine whose settings page holds the 3D Tiles switch.
    struct Switch(Option<&'static str>);

    impl crate::host::Host for Switch {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            (key == SHOW_TILESETS_KEY)
                .then_some(self.0)
                .flatten()
                .map(str::to_owned)
        }
    }

    /// **Off unless the person chose**: what was asked for, else the
    /// settings switch, else the last session's choice, else none — the
    /// viewer as it was before tilesets existed.
    #[test]
    fn offered_tilesets_are_off_unless_chosen() {
        let offered = [crate::embed::TilesetChoice::new("Mesh", 2275207)];
        let nothing = Vec::new;
        assert!(tilesets_on(Vec::new(), &offered, &Switch(None), nothing).is_empty());
        assert!(tilesets_on(Vec::new(), &offered, &Switch(Some("0")), nothing).is_empty());
        assert_eq!(
            tilesets_on(Vec::new(), &offered, &Switch(Some("1")), nothing),
            vec![2275207],
            "the settings switch"
        );
        assert_eq!(
            tilesets_on(vec![7], &offered, &Switch(Some("1")), nothing),
            vec![7],
            "what was asked for wins"
        );
        assert_eq!(
            tilesets_on(Vec::new(), &offered, &Switch(None), || vec![2275207]),
            vec![2275207],
            "the last session's choice"
        );
    }

    /// A machine whose settings page holds the sea's switch.
    struct SeaSwitch(Option<&'static str>);

    impl crate::host::Host for SeaSwitch {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
            LightSwitch(None).read(path)
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            (key == SEA_KEY)
                .then_some(self.0)
                .flatten()
                .map(str::to_owned)
        }
    }

    /// **No sea unless the person chose one**: the flag, then the settings
    /// switch, then the last choice, then off.
    #[test]
    fn the_sea_is_off_unless_chosen() {
        let (off, on) = (Sea::default(), Sea::default().turned(true));
        for (flag, page, kept, wanted) in [
            (None, None, None, off),
            (None, Some(""), None, off),
            (None, None, Some(on), on),
            (None, Some("1"), None, on),
            (None, Some("0"), Some(on), off),
            (Some(off), Some("1"), Some(on), off),
            (Some(on), Some("0"), None, on),
        ] {
            assert_eq!(
                sea(flag, &SeaSwitch(page), || kept),
                Ok(wanted),
                "{flag:?} {page:?} {kept:?}"
            );
        }
        let rough = Sea { swell: 3.0, ..on };
        for (page, wanted) in [("1", rough), ("0", rough.turned(false))] {
            let read = sea(None, &SeaSwitch(Some(page)), || Some(rough));
            assert_eq!(read, Ok(wanted), "the state chosen outlives the switch");
        }
        let why = sea(None, &SeaSwitch(Some("rough")), || None).expect_err("not a sea");
        assert!(why.contains(SEA_KEY), "{why}");
    }

    /// A machine whose settings page holds the lighting switch.
    struct LightSwitch(Option<&'static str>);

    impl crate::host::Host for LightSwitch {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn read(&self, path: &std::path::Path) -> std::io::Result<String> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
        fn is_macos(&self) -> bool {
            true
        }
        fn setting(&self, key: &str) -> Option<String> {
            (key == LIGHTING_KEY)
                .then_some(self.0)
                .flatten()
                .map(str::to_owned)
        }
    }

    /// **The ground unlit unless the person chose**: the flag, then the
    /// settings switch (a boolean, `1` or `0`), then the menu's last
    /// choice, then off.
    #[test]
    fn lighting_is_off_unless_chosen() {
        use crate::lighting::Lighting;
        let none = || None;
        let on = || Some(Lighting::On);
        assert_eq!(lighting(None, &LightSwitch(None), none), Ok(Lighting::Off));
        assert_eq!(
            lighting(None, &LightSwitch(Some("")), none),
            Ok(Lighting::Off)
        );
        assert_eq!(
            lighting(None, &LightSwitch(None), on),
            Ok(Lighting::On),
            "the menu's last choice"
        );
        assert_eq!(
            lighting(None, &LightSwitch(Some("1")), none),
            Ok(Lighting::On),
            "the settings switch"
        );
        assert_eq!(
            lighting(None, &LightSwitch(Some("0")), on),
            Ok(Lighting::Off),
            "the settings switch over the menu's last choice"
        );
        assert_eq!(
            lighting(Some(Lighting::Off), &LightSwitch(Some("1")), on),
            Ok(Lighting::Off),
            "the command line wins"
        );
        let why = lighting(None, &LightSwitch(Some("dim")), none).expect_err("not a lighting");
        assert!(why.contains(LIGHTING_KEY), "{why}");
    }

    /// **Off unless the person chose**: the flag first, then the settings
    /// page, and a value nobody can read is said, not guessed at.
    #[test]
    fn compression_is_the_flag_then_the_settings_page_then_the_menu_then_off() {
        let none = || None;
        let auto = || Some(ImageryCompression::Auto);
        assert_eq!(
            imagery_compression(None, &Page(None), none),
            Ok(ImageryCompression::Off)
        );
        assert_eq!(
            imagery_compression(None, &Page(Some("")), none),
            Ok(ImageryCompression::Off)
        );
        // The menu's choice, kept from the last session.
        assert_eq!(
            imagery_compression(None, &Page(None), auto),
            Ok(ImageryCompression::Auto)
        );
        assert_eq!(
            imagery_compression(None, &Page(Some("off")), auto),
            Ok(ImageryCompression::Off),
            "the settings page over the menu's last choice"
        );
        assert_eq!(
            imagery_compression(None, &Page(Some("auto")), none),
            Ok(ImageryCompression::Auto)
        );
        assert_eq!(
            imagery_compression(Some(ImageryCompression::Off), &Page(Some("astc")), auto),
            Ok(ImageryCompression::Off),
            "the command line wins"
        );
        assert!(imagery_compression(None, &Page(Some("etc2")), none).is_err());
    }
}
