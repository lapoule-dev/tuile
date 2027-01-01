// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Tilesets named by their own address.

use super::*;

#[test]
fn an_http_address_is_read_and_named_after_the_directory_it_sits_in() {
    let named = NamedTileset::parse("https://example.org/data/wilhelmina/tileset.json")
        .expect("an https tileset");
    assert_eq!(named.name, "wilhelmina");
    assert_eq!(
        named.url.as_str(),
        "https://example.org/data/wilhelmina/tileset.json"
    );
}

/// A menu of three entries all reading "tileset.json" names nothing, which
/// is why the name is the directory and not the document.
#[test]
fn the_document_itself_is_not_the_name() {
    for address in [
        "https://example.org/a/mesh/tileset.json",
        "https://example.org/a/mesh/",
        "https://example.org/a/mesh",
    ] {
        assert_eq!(
            NamedTileset::parse(address).expect(address).name,
            "mesh",
            "{address}"
        );
    }
    // Nothing but a host: the host is the name.
    assert_eq!(
        NamedTileset::parse("https://tiles.example.org/tileset.json")
            .expect("named")
            .name,
        "tiles.example.org"
    );
}

#[test]
fn a_path_on_this_machine_is_read_as_a_file_url() {
    let named = NamedTileset::parse("/tmp/a-field/tileset.json").expect("a path");
    assert_eq!(named.url.scheme(), "file");
    assert_eq!(named.url.path(), "/tmp/a-field/tileset.json");
    assert_eq!(named.name, "a-field");
}

/// A scheme a tileset is not fetched over is refused by its own name, not
/// read and then found empty.
#[test]
fn a_scheme_that_is_not_fetched_is_refused() {
    for address in ["ftp://example.org/tileset.json", "mailto:a@example.org"] {
        let why = NamedTileset::parse(address).expect_err(address);
        assert!(why.contains("http"), "{address}: {why}");
    }
}

/// The numbers a named tileset answers to are negative, where no service's
/// asset can reach: a session that keeps its switched-on tilesets by number
/// can never resurrect a URL that is no longer on the command line, and a
/// named tileset can never stand for one of the host's.
#[test]
fn a_named_tileset_answers_to_a_number_no_service_issues() {
    assert_eq!(asset_of(0), -1);
    assert_eq!(asset_of(1), -2);
    assert_eq!(asset_of(7), -8);
    for n in 0..64 {
        assert!(asset_of(n) < 0, "{n}");
    }
}

/// A host with nothing named is the host itself, unwrapped: the flag costs
/// a session that did not use it nothing at all.
#[test]
fn naming_nothing_leaves_the_host_as_it_was() {
    let host: Arc<dyn ViewerHost> = Arc::new(Bare);
    let wrapped = Opened::wrap(Arc::clone(&host), Vec::new());
    assert!(wrapped.tilesets().is_empty());
    let named = Opened::wrap(
        host,
        vec![NamedTileset::parse("https://example.org/a/field/tileset.json").expect("named")],
    );
    let offered = named.tilesets();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].name, "field");
    assert_eq!(offered[0].asset, -1);
}

/// A host that offers nothing, to wrap.
struct Bare;

#[async_trait::async_trait]
impl ViewerHost for Bare {
    fn identity(&self) -> Identity {
        Identity::default()
    }
    fn terrain(&self) -> TerrainChoice {
        TerrainChoice {
            asset: 1,
            cache: "terrain-1".into(),
        }
    }
    fn imagery(&self) -> Vec<ImageryChoice> {
        Vec::new()
    }
    async fn connect(&self) -> Result<Arc<dyn Sources>, String> {
        Err("no sources".to_owned())
    }
}
