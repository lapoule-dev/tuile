// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! An entry read by a connector the host has is drawn by it, with the
//! credential the entry names; any other connector's entry stays not yet
//! drawable.

use std::sync::{Arc, Mutex};

use tuile_catalogue::Catalogue;
use tuile_core::fetch::{Credential, FsFetcher, TileFetcher};
use tuile_core::raster::ImageryProvider;
use tuile_planetary::{Sources, TilesetSource};
use tuile_terrain::{LayerJson, TerrainSource};

use super::{asset_of, CatalogueSources, Fetchers};

const CONNECTOR: &str = tuile_cesium_ion::CONNECTOR;

fn document() -> String {
    let entry = |id: &str, kind: &str, connector: &str, asset: u32, extra: &str| {
        format!(
            "[[source]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"{kind}\"\nreader = \"connector\"\n\
             connector = \"{connector}\"\nasset = {asset}\nlicence = \"x\"\nattribution = \"{id}\"\n{extra}\n"
        )
    };
    let named = "credential = { name = \"SERVICE_TOKEN\" }";
    [
        "schema_version = 1\n".to_owned(),
        entry("t.aerial", "imagery", CONNECTOR, 41, named),
        entry(
            "t.relief",
            "terrain",
            CONNECTOR,
            42,
            &format!("vertical_datum = \"ellipsoid\"\n{named}"),
        ),
        entry("t.mesh", "tileset", CONNECTOR, 43, named),
        entry(
            "t.ready",
            "imagery",
            CONNECTOR,
            44,
            &format!("in_account = false\n{named}"),
        ),
        entry("t.unnamed", "imagery", CONNECTOR, 45, ""),
        entry("t.elsewhere", "imagery", "another-service", 46, named),
    ]
    .concat()
}

fn catalogue() -> Catalogue {
    let loaded = Catalogue::read(document().as_bytes()).expect("a document");
    assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
    loaded.catalogue
}

/// The connector's sources, recording what it is asked.
struct Recorded {
    asked: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Sources for Recorded {
    async fn terrain(&self, asset: i64) -> Result<(LayerJson, Arc<dyn TerrainSource>), String> {
        self.asked
            .lock()
            .expect("lock")
            .push(format!("terrain {asset}"));
        Err("recorded".to_owned())
    }

    async fn imagery(&self, asset: i64) -> Result<Arc<dyn ImageryProvider>, String> {
        self.asked
            .lock()
            .expect("lock")
            .push(format!("imagery {asset}"));
        Err("recorded".to_owned())
    }

    async fn tileset(&self, asset: i64) -> Result<TilesetSource, String> {
        self.asked
            .lock()
            .expect("lock")
            .push(format!("tileset {asset}"));
        Ok(TilesetSource {
            url: url::Url::parse(&format!("https://t.example.org/{asset}/tileset.json"))
                .expect("url"),
            fetcher: Arc::new(FsFetcher),
            credits: Vec::new(),
        })
    }
}

/// The credential `SERVICE_TOKEN`, and the one connector.
struct Connected {
    asked: Arc<Mutex<Vec<String>>>,
}

impl Fetchers for Connected {
    fn plain(&self) -> Arc<dyn TileFetcher> {
        Arc::new(FsFetcher)
    }

    fn with(&self, _credential: Credential) -> Arc<dyn TileFetcher> {
        Arc::new(FsFetcher)
    }

    fn credential(&self, name: &str) -> Option<String> {
        (name == "SERVICE_TOKEN").then(|| "t0ken".to_owned())
    }

    fn connector(&self, name: &str, token: String) -> Option<Arc<dyn Sources>> {
        self.asked
            .lock()
            .expect("lock")
            .push(format!("{name} with {token}"));
        (name == CONNECTOR).then(|| {
            Arc::new(Recorded {
                asked: Arc::clone(&self.asked),
            }) as Arc<dyn Sources>
        })
    }
}

/// Imagery, terrain and 3D Tiles entries are each asked of the connector,
/// by the entry's asset, with the value of the credential the entry names;
/// no host is needed.
#[test]
fn a_connector_entry_is_answered_by_its_connector() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let sources = CatalogueSources {
        simplify: tuile_terrain::Simplification::default(),
        inner: Err("no host".to_owned()),
        catalogue: catalogue(),
        base: None,
        fetchers: Arc::new(Connected {
            asked: Arc::clone(&asked),
        }),
    };
    futures_executor::block_on(async {
        let _ = sources.imagery(asset_of("t.aerial")).await;
        let _ = sources.terrain(asset_of("t.relief")).await;
        let tiles = sources.tileset(asset_of("t.mesh")).await.expect("tiles");
        assert_eq!(tiles.url.path(), "/43/tileset.json");
    });
    let with = format!("{CONNECTOR} with t0ken");
    assert_eq!(
        *asked.lock().expect("lock"),
        vec![
            with.clone(),
            "imagery 41".to_owned(),
            with.clone(),
            "terrain 42".to_owned(),
            with,
            "tileset 43".to_owned(),
        ]
    );
    let refused = futures_executor::block_on(sources.imagery(asset_of("t.elsewhere")))
        .err()
        .expect("refused");
    assert!(refused.contains("not yet drawable"), "{refused}");
}

/// **A source no implementation answers for is refused at wiring, by
/// name.** Not a globe that finds nothing and not a silent fall back to
/// another layer: a globe with no source is not degraded, it is a black
/// screen, and what a refusal says has to be enough to act on — which
/// source, which connector, and which connectors this application has.
#[test]
fn a_source_with_no_implementation_is_refused_by_name() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let sources = CatalogueSources {
        simplify: tuile_terrain::Simplification::default(),
        inner: Err("no host".to_owned()),
        catalogue: catalogue(),
        base: None,
        fetchers: Arc::new(Connected { asked }),
    };
    let refused = futures_executor::block_on(sources.imagery(asset_of("t.elsewhere")))
        .err()
        .expect("a source with no implementation is refused");
    for said in ["t.elsewhere", "another-service", CONNECTOR] {
        assert!(refused.contains(said), "{said} is not in {refused:?}");
    }

    // The same when the implementation is there and the credential it
    // reads an entry with is not named.
    let refused = futures_executor::block_on(sources.imagery(asset_of("t.unnamed")))
        .err()
        .expect("an entry naming no credential is refused");
    for said in ["t.unnamed", CONNECTOR, "credential"] {
        assert!(refused.contains(said), "{said} is not in {refused:?}");
    }
}
