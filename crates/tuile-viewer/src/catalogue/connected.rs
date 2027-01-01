// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! How a connector's entries are listed in the menus: waiting for the
//! credential the entry names, or greyed with the reason they cannot be
//! drawn. What answers them is the sources' own
//! ([`tuile_catalogue_sources`]).

use tuile_catalogue::Catalogue;

use super::{asset_of, layers, tilesets, HostToken, Provided};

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

fn notes(provided: bool) -> Vec<(String, Option<String>)> {
    let named = move |name: &str| provided && name == "SERVICE_TOKEN";
    layers(
        &catalogue(),
        &Provided {
            named: &named,
            host: HostToken::Missing("HOST_TOKEN".to_owned()),
        },
    )
    .into_iter()
    .map(|layer| (layer.key, layer.note))
    .collect()
}

/// An entry of a connector the application has waits for the credential it
/// names — not the host's — then is drawable; one not added to the account,
/// one naming no credential and one of another connector are greyed with
/// their reason.
#[test]
fn a_connector_entry_is_listed_by_what_it_lacks() {
    let note = |s: &str| Some(s.to_owned());
    let without = notes(false);
    assert_eq!(
        without,
        vec![
            ("t.aerial".to_owned(), note("needs SERVICE_TOKEN")),
            (
                "t.ready".to_owned(),
                note("not yet drawable: not added to the account")
            ),
            (
                "t.unnamed".to_owned(),
                note("not yet drawable: a connector's entry names the credential it is read with")
            ),
            (
                "t.elsewhere".to_owned(),
                note("not yet drawable: a connector of its own, which this application lacks")
            ),
        ]
    );
    let with = notes(true);
    assert_eq!(with[0], ("t.aerial".to_owned(), None));
    let tilesets = tilesets(
        &catalogue(),
        &Provided {
            named: &|name| name == "SERVICE_TOKEN",
            host: HostToken::Missing("HOST_TOKEN".to_owned()),
        },
    );
    assert_eq!(tilesets.len(), 1);
    assert_eq!(tilesets[0].asset, asset_of("t.mesh"));
}
