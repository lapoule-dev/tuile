// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! **A film's substitute is fetched by its bake, from its template, with
//! the token its issuer hands out, and named by its packs** — or the bake
//! fails (`docs/explorations/imagery-layer-substitution.md`, §3.4 and §5).
//!
//! The memory bench's made-up globe, flown into a pack by reference, its
//! far imagery from a substitute served on this machine's loopback
//! (`template_server`): a URL template whose tiles answer only the token
//! an issuer hands out in a cookie.
//!
//! What it says:
//!
//! - served, the pack names the substitute's store layer, and every tile
//!   it refers to with the substitute's bit is one the server answered, its
//!   digest the digest of those bytes; every tile request carried the
//!   issued token, and the token is nowhere in the pack;
//! - absent (404), a tile of the substitute is an absence: the bake follows
//!   the substitute's ancestry, then the source's floor, and the pack names
//!   no substitute tile — what a bake does again the same;
//! - refused (401), or with an issuer that hands out nothing, the bake
//!   fails: it never quietly bakes the source's picture in the
//!   substitute's place.
//!
//! What it does not cover: the tile store's own publication of the
//! substitute's layer (the namespace is the one `TapeBake` declares, said
//! by its own test), and a substitute that is unreachable rather than
//! refused — the bake's patient transport retries that until the frame's
//! deadline, which fails it the same way, and which a test would wait for.

use super::flight;
use super::template_server;

use std::sync::Arc;
use std::time::Duration;

use flight::{pose, MadeUp};
use template_server::{Mode, Server, TOKEN};
use tuile_bake::bake::{bake_frames, BakeFrames, PackContent, PackedMirror, Poses, SceneName};
use tuile_bake::{Finish, GlobeConfig, Session, SourcesHandle, SubstituteSource};
use tuile_core::budget::{FallbackRule, LayerId};
use tuile_native_fetchers::template::{TemplateLayer, TokenIssuer};
use tuile_native_fetchers::IssuedAs;

const FRAMES: u32 = 4;

/// The longest one bake of this file may take. Four frames of the made-up
/// globe bake in about a second, and under five on a builder running the
/// whole suite: a bake that has not ended by this has stopped, and the test
/// says so — with what the server saw — instead of holding the run.
const BOUND: Duration = Duration::from_secs(20);
const VIEWPORT: (f64, f64) = (960.0, 540.0);

/// The server's layer, as a film's file names it.
fn layer_of(server: &Server) -> TemplateLayer {
    TemplateLayer {
        key: "far".into(),
        asset: -1000,
        template: server.template(),
        geographic: false,
        max_level: Some(18),
        token_header: Some("X-Tile-Token".into()),
        issuer: Some(TokenIssuer {
            url: server.issuer(),
            answer: IssuedAs::Cookie("Visit".into()),
        }),
    }
}

/// The flight baked by reference into `out`, its far tiles from the
/// server: the pack, or why the bake failed — within [`BOUND`], or the test
/// fails with what the server saw.
#[allow(clippy::panic, reason = "a test helper failing its test by panicking")]
fn baked(server: &Server, out: &std::path::Path) -> Result<Vec<u8>, String> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let layer = layer_of(server);
    let out = out.to_path_buf();
    let (tell, answer) = std::sync::mpsc::channel();
    let stage = Arc::new(std::sync::Mutex::new("opening the session"));
    let at = Arc::clone(&stage);
    std::thread::spawn(move || {
        let _ = tell.send(bake_into(layer, &out, &at));
    });
    match answer.recv_timeout(BOUND) {
        Ok(baked) => baked,
        Err(_) => panic!(
            "the bake did not end within {BOUND:?}, {}; the server saw {}; the bake was at {:?}; \
             the process's threads: {}",
            stage.lock().expect("stage"),
            server.seen.told(12),
            tuile_bake::progress::snapshot(),
            threads()
        ),
    }
}

/// Each thread of this process, by name, with its state and what it waits
/// in, where the system says (Linux): `name state wchan`, counted.
fn threads() -> String {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return "not said on this system".into();
    };
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for task in tasks.flatten() {
        let read = |what: &str| {
            std::fs::read_to_string(task.path().join(what))
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let stat = read("stat");
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("?")
            .to_owned();
        *seen
            .entry(format!("{} {state} {}", read("comm"), read("wchan")))
            .or_default() += 1;
    }
    seen.iter()
        .map(|(thread, n)| format!("{n}x {thread}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// [`baked`], unbounded: the bake itself.
/// `stage` says where it is, for a bake that runs out of time.
fn bake_into(
    layer: TemplateLayer,
    out: &std::path::Path,
    stage: &std::sync::Mutex<&'static str>,
) -> Result<Vec<u8>, String> {
    let now = |s: &'static str| *stage.lock().expect("stage") = s;
    let namespace = layer.namespace();
    let packed = PackedMirror::new();
    let cache = tempfile::tempdir().expect("the transport's cache");
    let mut config = GlobeConfig::new("");
    config.sources = Some(SourcesHandle(Arc::new(MadeUp { steps: 32 })));
    config.cache_dir = Some(cache.path().to_path_buf());
    config.session.traversal.maximum_screen_space_error = 3.0;
    config.session.finish = Finish::Identity;
    config.held_drape = Some(packed.held_drape());
    let rule = FallbackRule {
        gap: 1,
        hysteresis: 0,
        ..FallbackRule::new(LayerId(0))
    };
    let config = config.with_substitute(SubstituteSource::Template(layer), rule);
    let mut session = Session::globe(config).map_err(|e| e.to_string())?;
    now("baking the frames");
    let content = PackContent {
        content: tuile_pack::Content::References,
        terrain_layer: "terrain".into(),
        imagery_layer: "imagery".into(),
        night_layer: String::new(),
        substitute_layers: vec![namespace],
        ..PackContent::embedded()
    };
    let poses: Vec<tuile_tape::Frame> = (0..FRAMES).map(pose).collect();
    let baked = bake_frames(
        &mut session,
        &BakeFrames {
            first: 1,
            last: FRAMES,
            viewport: VIEWPORT,
            out,
            scene: SceneName::Given("substitute film".into()),
            culling: "full",
            content: &content,
            packed: &packed,
        },
        &mut Poses(&poses),
    );
    now("closing the session, the frames baked or failed");
    drop(session);
    now("letting go of the transport's cache");
    drop(cache);
    now("returning");
    baked.map_err(|e| e.to_string())?;
    Ok(std::fs::read(out).expect("the pack"))
}

/// Every imagery tile the pack refers to, each once, with its digest.
fn imagery_of(pack: &tuile_pack::Pack<'_>) -> Vec<tuile_pack::StoreTile> {
    let mut seen = std::collections::BTreeMap::new();
    for n in 1..=FRAMES {
        for tile in pack.frame(n).expect("a frame") {
            for placed in tuile_pack::refs_of(&tile)
                .map(|r| r.imagery)
                .unwrap_or_default()
            {
                let t = placed.tile;
                seen.insert((t.level, t.x, t.y), t);
            }
        }
    }
    seen.into_values().collect()
}

#[test]
fn a_served_substitute_is_named_by_the_pack_with_its_bytes_digest() {
    let server = Server::start(Mode::Serves);
    let dir = tempfile::tempdir().expect("tempdir");
    let bytes = baked(&server, &dir.path().join("far.tuilepack")).expect("baked");
    let pack = tuile_pack::Pack::open(&bytes).expect("the pack");
    let namespace = layer_of(&server).namespace();
    assert_eq!(pack.substitute_layers(), [namespace.as_str()]);
    let substituted: Vec<_> = imagery_of(&pack)
        .into_iter()
        .filter(tuile_pack::StoreTile::is_substitute)
        .collect();
    assert!(
        !substituted.is_empty(),
        "the far ground is draped from the substitute"
    );
    let served = server.served();
    for tile in &substituted {
        assert_eq!(tile.substitute_index(), Some(0));
        assert_eq!(
            pack.imagery_store_of(tile),
            Some((namespace.as_str(), tile.store_level()))
        );
        let (z, x, y) = (
            u32::from(tile.store_level()),
            u64::from(tile.x),
            u64::from(tile.y),
        );
        assert!(served.contains(&(z, x, y)), "{z}/{x}/{y} was served");
        assert_eq!(
            tile.digest,
            tuile_planetary::digest(&template_server::tile_png(z, x, y)),
            "{z}/{x}/{y}: the digest of the bytes served"
        );
    }
    let seen = &server.seen;
    assert!(seen.issued.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    assert_eq!(
        seen.untokened.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "every tile asked for with the issued token"
    );
    assert!(
        !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
        "the token is in no pack"
    );
}

#[test]
fn an_absent_substitute_falls_to_the_source_and_names_none_of_its_tiles() {
    let server = Server::start(Mode::Absent);
    let dir = tempfile::tempdir().expect("tempdir");
    let bytes = baked(&server, &dir.path().join("absent.tuilepack")).expect("baked");
    let pack = tuile_pack::Pack::open(&bytes).expect("the pack");
    let imagery = imagery_of(&pack);
    assert!(!imagery.is_empty(), "the ground is draped");
    assert!(
        imagery.iter().all(|t| !t.is_substitute()),
        "no tile of an absent substitute"
    );
    // The same answers, the same pack.
    let again = baked(&server, &dir.path().join("again.tuilepack")).expect("baked");
    let again = tuile_pack::Pack::open(&again).expect("the pack");
    assert_eq!(imagery_of(&again), imagery);
}

#[test]
fn a_refused_substitute_fails_the_bake() {
    for mode in [Mode::Refuses, Mode::IssuerDown] {
        let server = Server::start(mode);
        let dir = tempfile::tempdir().expect("tempdir");
        let failed = baked(&server, &dir.path().join("refused.tuilepack"))
            .expect_err("a refused substitute fails the bake");
        assert!(!failed.contains(TOKEN), "{mode:?}: {failed}");
        assert!(
            !dir.path().join("refused.tuilepack").exists(),
            "{mode:?}: no pack is written"
        );
    }
}
