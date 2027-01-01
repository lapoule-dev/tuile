// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The corridor format: what is read, what is refused, what is declared and
//! what answers a tile. On a synthetic corridor the tests build themselves.

use crate::common;

use std::path::{Path, PathBuf};

use common::{build, standard, Built, Plan, BOUNDS, GLOBE, TERRAIN_MAX};
use tuile_bench::corridor::{Corridor, Lookup, StageOptions};
use tuile_bench::scenario::Scenario;
use tuile_raster_bake::corridor::{Role, Spec};
use tuile_terrain::{HeightfieldSource, TileCoord};

async fn open(built: &Built) -> Corridor {
    Corridor::open(&built.dir, StageOptions::default())
        .await
        .expect("the corridor opens")
}

#[tokio::test]
async fn a_corridor_opens_and_its_digest_and_size_are_reported() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let corridor = open(&built).await;
    assert_eq!(corridor.digest, built.digest);
    assert_eq!(corridor.spec.name, "synthetic");
    assert_eq!(corridor.layers().len(), 4);
    let on_disk: u64 = corridor
        .spec
        .layers
        .iter()
        .map(|l| {
            std::fs::metadata(built.dir.join(l.tiles.archive().unwrap_or_default()))
                .expect("meta")
                .len()
        })
        .sum();
    assert_eq!(corridor.staged_bytes(), on_disk);
    assert_eq!(
        corridor.layers().iter().map(|s| s.bytes).sum::<u64>(),
        on_disk
    );
}

/// A byte changed in an archive: the corridor is refused, by layer.
#[tokio::test]
async fn a_wrong_sha256_refuses_the_corridor() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let path = built.dir.join("imagery-fine.pmtiles");
    let mut bytes = std::fs::read(&path).expect("archive");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, bytes).expect("write");
    let e = Corridor::open(&built.dir, StageOptions::default())
        .await
        .err()
        .expect("refused");
    assert!(
        e.contains("imagery-fine") && e.contains("sha256"),
        "the refusal names the layer and the checksum: {e}"
    );
}

/// The corridor.toml edited after the fact: its digest no longer names its
/// directory.
#[tokio::test]
async fn a_corridor_toml_that_is_not_its_directorys_is_refused() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let file = built.dir.join("corridor.toml");
    let text = std::fs::read_to_string(&file).expect("toml");
    std::fs::write(&file, format!("{text}\n")).expect("write");
    let e = Corridor::open(&built.dir, StageOptions::default())
        .await
        .err()
        .expect("refused");
    assert!(e.contains("digest"), "{e}");
}

#[tokio::test]
async fn a_corridor_in_another_corridors_directory_is_refused() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let other = root.path().join("corridors").join("another");
    std::fs::create_dir_all(&other).expect("dir");
    let moved = other.join(&built.digest);
    std::fs::rename(&built.dir, &moved).expect("move");
    let e = Corridor::open(&moved, StageOptions::default())
        .await
        .err()
        .expect("refused");
    assert!(e.contains("synthetic"), "{e}");
}

/// The limit is checked before any archive is read.
#[tokio::test]
async fn staging_beyond_the_limit_is_refused_before_reading() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    // A byte flipped too: were an archive read first, the refusal would be
    // the checksum's.
    let path = built.dir.join("terrain-fine.pmtiles");
    let mut bytes = std::fs::read(&path).expect("archive");
    bytes[0] ^= 0xff;
    std::fs::write(&path, bytes).expect("write");
    let e = Corridor::open(
        &built.dir,
        StageOptions {
            max_staged_bytes: Some(1),
        },
    )
    .await
    .err()
    .expect("refused");
    assert!(e.contains("allowed to stage"), "{e}");
}

/// A corridor whose terrain is read from a tile service: the bench keeps no
/// tiles of it (`docs/23-flight-bench.md` §3.1), so the layer states an
/// address and no archive, and nothing of it is staged.
const SERVICE_TERRAIN: &str = r#"
name = "read-through"
bounds = { west = 0.0, south = 43.0, east = 2.0, north = 45.0 }

[[layer]]
role = "terrain"
name = "world-terrain"
source = "a tile service"
licence = "the service's own"
attribution = "the service's own"
min_level = 0
max_level = 13
address = "http://127.0.0.1:1/terrain/{z}/{x}/{y}.terrain"

[[layer]]
role = "imagery"
name = "world-imagery"
source = "a tile service"
licence = "the service's own"
attribution = "the service's own"
min_level = 0
max_level = 17
address = "http://127.0.0.1:1/imagery/{z}/{x}/{y}.jpg"
"#;

#[test]
fn a_layer_read_from_a_service_states_an_address_and_keeps_nothing() {
    let spec = Spec::parse(SERVICE_TERRAIN).expect("a corridor read through to a service");
    let terrain: Vec<_> = spec.of(Role::Terrain).collect();
    assert_eq!(terrain.len(), 1);
    assert_eq!(terrain[0].name, "world-terrain");
    // Nothing is kept: no archive, no checksum of one.
    assert_eq!(terrain[0].tiles.archive(), None);
    assert_eq!(terrain[0].tiles.sha256(), None);
}

#[test]
fn what_cannot_be_a_service_layer_is_refused() {
    let refused = [
        // An address states where each tile is.
        (
            "address = \"http://127.0.0.1:1/terrain/{z}/{x}/{y}.terrain\"",
            "address = \"http://127.0.0.1:1/terrain.terrain\"",
        ),
        // A layer read from a service keeps nothing, so it has no checksum.
        (
            "min_level = 0\nmax_level = 13",
            "min_level = 0\nmax_level = 13\nsha256 = \"aa\"",
        ),
        // It takes its name from the file; without one it has none.
        (
            "name = \"world-terrain\"",
            "archive = \"world-terrain.pmtiles\"",
        ),
    ];
    for (from, to) in refused {
        let text = SERVICE_TERRAIN.replacen(from, to, 1);
        assert_ne!(text, SERVICE_TERRAIN, "{from} is in the file");
        assert!(Spec::parse(&text).is_err(), "{from} -> {to} is refused");
    }
}

/// A stub of a tile service: it answers every tile with the same small body
/// and an entity tag, and counts what it was asked for.
async fn stub_service(
    tag: &'static str,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let app = axum::Router::new().route(
        "/tiles/{z}/{x}/{y}",
        axum::routing::get(move || {
            let counted = Arc::clone(&counted);
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                // Slow enough that a second asker arrives while the first is
                // still waiting: a memo that serialised its reads, or fetched
                // twice, would show here.
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                ([(axum::http::header::ETAG, tag)], "a tile".to_owned())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let addr = listener.local_addr().expect("the address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, asked)
}

fn read_through_corridor(dir: &Path, addr: std::net::SocketAddr) -> PathBuf {
    let text = format!(
        "name = \"read-through\"\n\
         bounds = {{ west = -180.0, south = -90.0, east = 180.0, north = 90.0 }}\n\
         \n[[layer]]\nrole = \"terrain\"\nname = \"world-terrain\"\n\
         source = \"a tile service\"\nlicence = \"the service's own\"\n\
         attribution = \"the service's own\"\nmin_level = 0\nmax_level = 3\n\
         address = \"http://{addr}/tiles/{{z}}/{{x}}/{{y}}\"\n\
         \n[[layer]]\nrole = \"imagery\"\nname = \"world-imagery\"\n\
         source = \"a tile service\"\nlicence = \"the service's own\"\n\
         attribution = \"the service's own\"\nmin_level = 0\nmax_level = 3\n\
         address = \"http://{addr}/tiles/{{z}}/{{x}}/{{y}}\"\n"
    );
    let digest = tuile_raster_bake::corridor::digest_of(text.as_bytes());
    let at = dir.join("corridors").join("read-through").join(&digest);
    std::fs::create_dir_all(&at).expect("corridor dir");
    std::fs::write(at.join("corridor.toml"), text).expect("corridor.toml");
    at
}

/// A corridor read through to a service: nothing is staged, the identity the
/// service states is what the tile is answered with, and a tile asked for
/// twice at once is read from the service once.
#[tokio::test]
async fn a_service_is_read_once_a_tile_and_states_what_it_answered() {
    use std::sync::atomic::Ordering;
    let (addr, asked) = stub_service("W/\"a-version\"").await;
    let root = tempfile::tempdir().expect("dir");
    let at = read_through_corridor(root.path(), addr);
    let corridor = Corridor::open(&at, StageOptions::default())
        .await
        .expect("the corridor opens");
    // Nothing of the service is kept, before a tile or after one.
    assert_eq!(corridor.staged_bytes(), 0);

    let both = tokio::join!(
        corridor.lookup(Role::Terrain, 2, 1, 1),
        corridor.lookup(Role::Terrain, 2, 1, 1),
    );
    for answer in [both.0, both.1] {
        let Lookup::Held {
            bytes, identity, ..
        } = answer
        else {
            panic!("the service answered the tile");
        };
        assert_eq!(&bytes[..], b"a tile");
        // Neither the weak form's `W/` nor its quotes are in the record.
        assert_eq!(identity.as_deref(), Some("a-version"));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1, "one read for one tile");
    assert_eq!(corridor.staged_bytes(), 0);

    // Another tile is another read, and a level the layers do not declare is
    // not asked of the service at all.
    let _ = corridor.lookup(Role::Terrain, 2, 1, 0).await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(matches!(
        corridor.lookup(Role::Terrain, 9, 1, 1).await,
        Lookup::Outside
    ));
    assert_eq!(asked.load(Ordering::SeqCst), 2, "nothing outside is read");
}

/// The reads of one run are not serialised behind one another: twenty tiles
/// of a service that answers each in 120 ms are read together.
#[tokio::test]
async fn the_reads_of_a_run_run_together() {
    let (addr, _asked) = stub_service("\"v\"").await;
    let root = tempfile::tempdir().expect("dir");
    let at = read_through_corridor(root.path(), addr);
    let corridor = Corridor::open(&at, StageOptions::default())
        .await
        .expect("the corridor opens");
    let started = std::time::Instant::now();
    let asks = (0..4)
        .flat_map(|x| (0..4).map(move |y| (x, y)))
        .map(|(x, y)| {
            let corridor = &corridor;
            async move { corridor.lookup(Role::Imagery, 3, x, y).await }
        });
    let answers = futures_util::future::join_all(asks).await;
    let took = started.elapsed();
    assert_eq!(answers.len(), 16);
    assert!(
        answers.iter().all(|a| matches!(a, Lookup::Held { .. })),
        "every tile answered"
    );
    // One after another would be 1.9 s; together it is one answer's time and
    // a little. Half of the serial time is a bound no parallel run approaches
    // and no serial one meets.
    assert!(
        took < std::time::Duration::from_millis(960),
        "sixteen reads of 120 ms took {took:?}"
    );
}

fn spec_text(edit: impl Fn(String) -> String) -> String {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    edit(built.text)
}

#[test]
fn what_cannot_be_a_corridor_is_refused() {
    assert!(Spec::parse(&spec_text(|t| t)).is_ok());
    let refused = [
        ("name = \"synthetic\"", "name = \"Not Valid\""),
        (
            "west = 0.0\nsouth = 43.0\neast = 2.0",
            "west = 3.0\nsouth = 43.0\neast = 2.0",
        ),
        ("min_level = 4", "min_level = 9"),
        ("max_level = 3", "max_level = 31"),
        (
            "archive = \"imagery-fine.pmtiles\"",
            "archive = \"terrain-fine.pmtiles\"",
        ),
        (
            "archive = \"imagery-fine.pmtiles\"",
            "archive = \"imagery fine.pmtiles\"",
        ),
        ("licence = \"none\"", "licence = \"\""),
        ("role = \"imagery\"", "role = \"elevation\""),
        ("[bounds]", "extra = 1\n[bounds]"),
    ];
    for (from, to) in refused {
        let text = spec_text(|t| t.replacen(from, to, 1));
        assert!(Spec::parse(&text).is_err(), "{from} -> {to} is refused");
    }
    // A corridor without a terrain layer, or without an imagery one.
    for role in ["terrain", "imagery"] {
        let text = spec_text(|t| t.replace(&format!("role = \"{role}\""), "role = \"imagery\""));
        let has_both = text.contains("role = \"terrain\"") && text.contains("role = \"imagery\"");
        assert_eq!(Spec::parse(&text).is_ok(), has_both);
    }
}

fn scenario_naming(corridor: &str, digest: &str) -> String {
    format!(
        "[scenario]\nname = \"s\"\ncorridor = {corridor:?}\ncorridor_digest = {digest:?}\n\
         refresh_hz = 60\npace = \"wall\"\n\n[follow]\nlead_s = 2.0\nsmooth_s = 1.5\n\
         clearance_m = 60\n\n[[segment]]\nkind = \"hold\"\nseconds = 3\n\n[[segment]]\n\
         kind = \"path\"\nwaypoints = [\"0.10,42.80,agl=150:90,-6:120\", \
         \"0.30,42.75,agl=120:110,-4:120\"]\n"
    )
}

/// The scenario lot left `corridor_digest` unchecked: it is checked here,
/// against the corridor that was opened.
#[tokio::test]
async fn the_scenarios_corridor_digest_is_checked_against_the_corridor() {
    let root = tempfile::tempdir().expect("dir");
    let built = build(root.path(), "synthetic", &standard());
    let corridor = open(&built).await;
    let parse = |text: &str| Scenario::parse(text).expect("a scenario");
    corridor
        .check_scenario(&parse(&scenario_naming("synthetic", &built.digest)))
        .expect("the corridor it was composed over");
    let e = corridor
        .check_scenario(&parse(&scenario_naming("synthetic", "0123456789abcdef")))
        .expect_err("another digest");
    assert!(
        e.contains("0123456789abcdef") && e.contains(&built.digest),
        "{e}"
    );
    let e = corridor
        .check_scenario(&parse(&scenario_naming("elsewhere", &built.digest)))
        .expect_err("another corridor");
    assert!(e.contains("elsewhere"), "{e}");
    // A scenario that names no digest binds nothing: refused.
    let without = scenario_naming("synthetic", "x")
        .lines()
        .filter(|l| !l.starts_with("corridor_digest"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(corridor.check_scenario(&parse(&without)).is_err());
}

/// A terrain layer declares the tiles that touch its bounds, exactly the
/// ones the relief itself covers: tile-aligned, at every level of its band.
#[test]
fn a_terrain_layer_declares_what_the_relief_covers() {
    let spec = Spec::parse(&spec_text(|t| t)).expect("spec");
    let relief = HeightfieldSource::new(common::Slope, TERRAIN_MAX);
    let fine = spec
        .layers
        .iter()
        .find(|l| l.name == "terrain-fine")
        .expect("fine");
    for level in 0..=TERRAIN_MAX {
        let (nx, ny) = (1u64 << (level + 1), 1u64 << level);
        for x in 0..nx {
            for y in 0..ny {
                let want = (4..=TERRAIN_MAX).contains(&level)
                    && relief.covers(TileCoord::new(level, x, y));
                assert_eq!(fine.declares(level, x, y), want, "terrain {level}/{x}/{y}");
            }
        }
    }
}

/// The web-mercator tile holding a place.
fn mercator_tile(lon: f64, lat: f64, z: u32) -> (u64, u64) {
    let n = f64::from(1u32 << z);
    let x = ((lon + 180.0) / 360.0 * n).floor();
    let phi = lat.to_radians();
    let y = ((1.0 - (phi.tan() + 1.0 / phi.cos()).ln() / std::f64::consts::PI) / 2.0 * n).floor();
    (x as u64, y as u64)
}

#[test]
fn an_imagery_layer_declares_the_tiles_that_touch_its_bounds() {
    let spec = Spec::parse(&spec_text(|t| t)).expect("spec");
    let fine = spec
        .layers
        .iter()
        .find(|l| l.name == "imagery-fine")
        .expect("fine");
    let globe = spec
        .layers
        .iter()
        .find(|l| l.name == "imagery-globe")
        .expect("globe");
    for z in 6..=8 {
        // The four corners of the bounds, and the middle, are declared.
        for (lon, lat) in [
            (BOUNDS.west + 1e-6, BOUNDS.north - 1e-6),
            (BOUNDS.east - 1e-6, BOUNDS.south + 1e-6),
            (1.0, 44.0),
        ] {
            let (x, y) = mercator_tile(lon, lat, z);
            assert!(fine.declares(z, x, y), "{lon},{lat} at {z}: {x}/{y}");
        }
        // The neighbours beyond the corners are not.
        let (x0, y0) = mercator_tile(BOUNDS.west + 1e-6, BOUNDS.north - 1e-6, z);
        let (x1, y1) = mercator_tile(BOUNDS.east - 1e-6, BOUNDS.south + 1e-6, z);
        assert!(!fine.declares(z, x0 - 1, y0));
        assert!(!fine.declares(z, x0, y0 - 1));
        assert!(!fine.declares(z, x1 + 1, y1));
        assert!(!fine.declares(z, x1, y1 + 1));
    }
    // Outside its levels, nothing; the globe layer declares its whole band.
    assert!(!fine.declares(5, 16, 11));
    assert!(globe.declares(0, 0, 0));
    assert!(globe.declares(5, 31, 31));
    assert!(!globe.declares(6, 0, 0));
    let _ = GLOBE;
}

/// Terrain's `layer.json` advertises the union of what the terrain layers
/// declare, so a viewer asks for no terrain outside it.
#[test]
fn the_terrain_layer_json_is_the_union_of_what_the_layers_declare() {
    let spec = Spec::parse(&spec_text(|t| t)).expect("spec");
    let layer = spec.terrain_layer_json();
    assert_eq!((layer.minzoom, layer.maxzoom), (0, TERRAIN_MAX));
    assert!(layer.has_extension("octvertexnormals"));
    assert!(layer.is_quantized_mesh());
    let relief = HeightfieldSource::new(common::Slope, TERRAIN_MAX);
    for level in 0..=TERRAIN_MAX {
        let (nx, ny) = (1u64 << (level + 1), 1u64 << level);
        for x in 0..nx {
            for y in 0..ny {
                let c = TileCoord::new(level, x, y);
                assert_eq!(layer.is_available(c), relief.covers(c), "{level}/{x}/{y}");
            }
        }
    }
}

#[tokio::test]
async fn a_tile_is_answered_by_the_first_layer_that_declares_and_holds_it() {
    let root = tempfile::tempdir().expect("dir");
    // Two imagery layers that both declare level 6 over the corridor: file
    // order is the precedence.
    let plans = vec![
        Plan::terrain("terrain-all", 0, TERRAIN_MAX),
        Plan::imagery("imagery-first", 6, 7, None),
        Plan::imagery("imagery-second", 6, 8, None),
    ];
    let built = build(root.path(), "precedence", &plans);
    let corridor = open(&built).await;
    let (x, y) = mercator_tile(1.0, 44.0, 6);
    let Lookup::Held { layer, bytes, .. } = corridor.lookup(Role::Imagery, 6, x, y).await else {
        panic!("held");
    };
    assert_eq!(corridor.layers()[layer].layer.name, "imagery-first");
    assert_eq!(
        &bytes[..],
        &built.tiles[&("imagery-first".to_owned(), 6, x, y)][..]
    );
    // Level 8 is only the second layer's.
    let (x, y) = mercator_tile(1.0, 44.0, 8);
    let Lookup::Held { layer, bytes, .. } = corridor.lookup(Role::Imagery, 8, x, y).await else {
        panic!("held");
    };
    assert_eq!(corridor.layers()[layer].layer.name, "imagery-second");
    assert_eq!(
        &bytes[..],
        &built.tiles[&("imagery-second".to_owned(), 8, x, y)][..]
    );
}

#[tokio::test]
async fn a_declared_tile_no_archive_holds_is_incomplete_and_one_nobody_declares_is_outside() {
    let root = tempfile::tempdir().expect("dir");
    let (x, y) = mercator_tile(1.0, 44.0, 7);
    let mut hole = Plan::imagery("imagery-fine", 6, 8, None);
    hole.omit.push((7, x, y));
    let plans = vec![
        Plan::terrain("terrain-all", 0, TERRAIN_MAX),
        hole,
        Plan::imagery("imagery-globe", 0, 5, Some(GLOBE)),
    ];
    let built = build(root.path(), "defective", &plans);
    let corridor = open(&built).await;
    assert_eq!(
        corridor.lookup(Role::Imagery, 7, x, y).await,
        Lookup::Incomplete
    );
    // Level 9: no layer's band. Far from the corridor at level 7: none's box.
    assert_eq!(
        corridor.lookup(Role::Imagery, 9, 0, 0).await,
        Lookup::Outside
    );
    assert_eq!(
        corridor.lookup(Role::Imagery, 7, 0, 0).await,
        Lookup::Outside
    );
    assert_eq!(
        corridor.lookup(Role::Terrain, 2, 0, 0).await,
        Lookup::Outside
    );
}
