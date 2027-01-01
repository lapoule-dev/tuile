// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Map sources from a catalogue, as layers of the Imagery menu.
//!
//! What *answers* for those entries — a surveyed relief, a layer over part
//! of the world — is [`tuile_catalogue_sources`], shared with every other
//! host. Here is how they are listed and chosen.
//!
//! A catalogue ([`tuile_catalogue`]) lists sources as data. Its raster
//! entries become imagery layers here, beside the host's own:
//!
//! - **drawable** — listed and chosen like any layer;
//! - **waiting for a credential** — listed greyed, with the name of the
//!   credential it needs ([`Listing::NeedsCredential`]): the name, never a
//!   value, is all the catalogue carries;
//! - **not yet drawable** — listed greyed, with the reason
//!   ([`Listing::NotYetDrawable`]): a projected tile matrix set, a body
//!   other than the Earth, a content format, an asset not added to the
//!   account. Never loaded as an empty layer.
//!
//! An entry whose terms do not allow commercial use says so in its name.
//!
//! A catalogue layer is asked for by an asset number of its own, negative
//! and derived from its id ([`asset_of`]), so that the switch, the store and
//! the menu treat it as any layer; [`CatalogueSources`] answers those
//! numbers and hands every other to the host's sources.
//!
//! A layer that does not cover the world — it starts deeper than level 0,
//! keeps to a box, or is an overlay — is drawn over what is under it: the
//! entry's fallback, else the host's first layer, else the catalogue's first
//! imagery entry that covers the world
//! ([`tuile_core::stack::StackedImagery`]). Shallower than its first level
//! and outside its box, the ground under it shows: never a hole; with
//! nothing at all under it, the layer is refused by name.
//!
//! Terrain entries are answered here too: a quantized mesh from its
//! `layer.json`, or a relief read from elevation tiles.
//!
//! An entry read by a connector this application has
//! ([`tuile_catalogue_sources::CONNECTORS`]) is answered by that
//! connector, asked for the entry's
//! asset with the credential the entry names: imagery, terrain or 3D Tiles
//! alike. An entry naming any other connector stays not yet drawable.
//!
//! Nothing here needs a server of ours: every entry is fetched from its
//! source's own endpoint, through the core's fetchers.
//!
//! A dated entry opens on its latest vintage here; the scene's date choosing
//! among them is the render-date control's.

use tuile_catalogue::entry::{Bbox, Permission};
use tuile_catalogue::{Catalogue, Kind, Source};

pub(crate) use tuile_catalogue_sources::{
    asset_of, is_survey, listing, CatalogueSources, Fetchers, HostToken, Listing, Provided,
};

use crate::embed::{ImageryChoice, SurveyChoice, TerrainChoice, TilesetChoice};
use crate::survey_terrain::SurveyTerrain;

/// The catalogue's 3D Tiles entries that can be drawn with what is
/// provided, as tilesets to switch on, in its order.
pub(crate) fn tilesets(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<TilesetChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| s.kind == Kind::Tileset && listing(s, provided) == Listing::Drawable)
        .map(|s| TilesetChoice::new(&listed_name(s), asset_of(&s.id)))
        .collect()
}

/// The terrain a chosen survey is laid as.
fn survey_terrain_of(source: &Source) -> TerrainChoice {
    TerrainChoice {
        asset: asset_of(&source.id),
        cache: format!("survey-{}", source.id),
    }
}

/// Whether an entry is a world relief: a `kind = "terrain"` entry that is
/// not a survey — a mesh or an elevation-image terrain that stands for the
/// globe's relief as a whole, in place of the host's own, rather than being
/// laid over it.
fn is_world_relief(source: &Source) -> bool {
    source.kind == Kind::Terrain && !is_survey(source)
}

/// The terrain a chosen world relief is drawn as. Its own namespace, and not
/// a survey's: the same service under two namespaces would serve whichever
/// was stored first.
fn world_terrain_of(source: &Source) -> TerrainChoice {
    TerrainChoice {
        asset: asset_of(&source.id),
        cache: format!("relief-{}", source.id),
    }
}

/// The world relief `chosen` names, of the catalogue's that can be drawn
/// with what is provided: the relief of the whole globe, **in place of the
/// host's own**.
///
/// `None` where the choice names none, where the one it names is a survey —
/// which is laid over the host's relief rather than put in its place
/// ([`surveys`]) — and for [`SurveyTerrain::Automatic`], which asks for
/// surveys and says nothing about the world under them.
pub(crate) fn world_relief(
    catalogue: &Catalogue,
    provided: &Provided<'_>,
    chosen: &SurveyTerrain,
) -> Option<TerrainChoice> {
    let SurveyTerrain::Chosen(_) = chosen else {
        return None;
    };
    catalogue
        .sources()
        .iter()
        .find(|s| {
            is_world_relief(s)
                && chosen.includes(&s.id)
                && listing(s, provided) == Listing::Drawable
        })
        .map(world_terrain_of)
}

/// Every world relief the catalogue holds, chosen or not, as the Relief menu
/// lists them — and, greyed, why one cannot be chosen. In the catalogue's
/// order; the menu puts them in its own.
pub(crate) fn world_listing(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<SurveyChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| is_world_relief(s))
        .map(|s| SurveyChoice {
            id: s.id.clone(),
            name: listed_name(s),
            terrain: world_terrain_of(s),
            attribution: s.attribution.clone(),
            provider: s.provider.clone(),
            depicts: survey_depicts(s),
            covers: s.coverage.bbox.as_ref().map(covered_box),
            note: listing(s, provided).note(),
            world: true,
        })
        .collect()
}

/// The survey `chosen` names, of the catalogue's that can be drawn with
/// what is provided: laid over the globe's terrain where it reaches, its
/// tiles stored under a namespace of its own.
///
/// **None at all where no survey is chosen** ([`crate::survey_terrain`]),
/// which is how a session comes: a survey nobody asked for is not named
/// here, so nothing downstream resolves it, lays it, selects a tile of it
/// or sends a request to its service. That is the whole of the guarantee —
/// this is the one place a catalogue entry becomes a survey of the globe.
///
/// **At most one**, whatever the choice names. Two surveys over one ground
/// is two requests asked of two services for every terrain tile while only
/// one answer can be the relief, so a choice that names several — which only
/// one kept by an older session, a configuration or a link can — comes down
/// to the first of them in the catalogue's order. `SurveyTerrain::Automatic`
/// is such a choice: it names every survey, and takes the first drawable.
pub(crate) fn surveys(
    catalogue: &Catalogue,
    provided: &Provided<'_>,
    chosen: &SurveyTerrain,
) -> Vec<TerrainChoice> {
    if !chosen.is_on() {
        return Vec::new();
    }
    catalogue
        .sources()
        .iter()
        .find(|s| {
            is_survey(s) && chosen.includes(&s.id) && listing(s, provided) == Listing::Drawable
        })
        .map(survey_terrain_of)
        .into_iter()
        .collect()
}

/// Every survey the catalogue holds, chosen or not, as the Relief menu lists
/// them: what each is, where it reaches, and — greyed — why one cannot be
/// chosen. In the catalogue's order; the menu puts them in its own
/// (`crate::embed::survey_menu_order`), as it does the imagery.
pub(crate) fn survey_listing(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<SurveyChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| is_survey(s))
        .map(|s| SurveyChoice {
            id: s.id.clone(),
            name: listed_name(s),
            terrain: survey_terrain_of(s),
            attribution: s.attribution.clone(),
            provider: s.provider.clone(),
            depicts: survey_depicts(s),
            covers: s.coverage.bbox.as_ref().map(covered_box),
            note: listing(s, provided).note(),
            world: false,
        })
        .collect()
}

/// What a survey is, in the words a menu says beside its name: the relief it
/// draws and how far apart its samples are, where its entry says.
fn survey_depicts(source: &Source) -> Option<String> {
    let surface = match source.accuracy.as_ref().and_then(|a| a.surface.as_deref()) {
        Some("dsm") => "surface model",
        // A survey of this kind is a bare-ground model unless it says
        // otherwise: that is what a national LiDAR survey publishes.
        _ => "terrain",
    };
    match source
        .tile_steps
        .as_ref()
        .and_then(|steps| steps.sample_spacing_m())
        .or_else(|| source.accuracy.as_ref().and_then(|a| a.gsd_m))
    {
        Some(spacing) if spacing > 0.0 => Some(format!("LiDAR {surface}, {}", metres(spacing))),
        _ => Some(format!("LiDAR {surface}")),
    }
}

/// `metres` as a person reads it: "0.5 m", "1 m", "2.5 m".
fn metres(m: f64) -> String {
    if (m - m.round()).abs() < 0.05 {
        format!("{} m", m.round() as i64)
    } else {
        format!("{m:.1} m")
    }
}

/// Where a survey reaches, in the words a menu says beside its name: the
/// box it declares, in whole degrees — "41–51°N 5°W–10°E".
fn covered_box(bbox: &Bbox) -> String {
    format!(
        "{} {}",
        degrees(bbox.south, bbox.north, 'S', 'N'),
        degrees(bbox.west, bbox.east, 'W', 'E'),
    )
}

/// One side of a box: "41–51°N" where both edges are of a hemisphere,
/// "5°W–10°E" where they straddle it.
fn degrees(from: f64, to: f64, below: char, above: char) -> String {
    let side = |d: f64| if d < 0.0 { below } else { above };
    let whole = |d: f64| d.abs().round() as i64;
    if side(from) == side(to) {
        format!("{}–{}°{}", whole(from), whole(to), side(to))
    } else {
        format!("{}°{}–{}°{}", whole(from), side(from), whole(to), side(to))
    }
}

/// The catalogue's raster entries as imagery layers, in its order: see the
/// module.
pub(crate) fn layers(catalogue: &Catalogue, provided: &Provided<'_>) -> Vec<ImageryChoice> {
    catalogue
        .sources()
        .iter()
        .filter(|s| s.kind.is_raster())
        .map(|s| layer_of(s, &listing(s, provided)))
        .collect()
}

/// The Imagery menu's layers: the host's, then the catalogue's
/// ([`layers`]), **one entry per map**. A host layer that is a catalogue
/// entry's map by another route stands for it: the entry is not listed
/// again, and what the entry says of the map — what it shows, who
/// publishes it — is said of the host's layer where the host says nothing.
///
/// A host layer is an entry's map when it says so
/// ([`ImageryChoice::same_as`]), or when its asset is the one the entry
/// reads at the asset service or through a connector: the host's sources
/// answer the account's assets by their numbers (a layer of its own has a
/// negative one).
pub(crate) fn listed(
    host: Vec<ImageryChoice>,
    catalogue: &Catalogue,
    provided: &Provided<'_>,
) -> Vec<ImageryChoice> {
    let raster = |s: &&Source| s.kind.is_raster();
    let entry = |id: &str| {
        catalogue
            .sources()
            .iter()
            .filter(raster)
            .find(|s| s.id == id)
    };
    let of_asset = |asset: i64| {
        (asset > 0)
            .then(|| {
                catalogue
                    .sources()
                    .iter()
                    .filter(raster)
                    .find(|s| s.asset() == Some(asset))
            })
            .flatten()
    };
    let mut listed: Vec<ImageryChoice> = host
        .into_iter()
        .map(|mut layer| {
            let same = match layer.same_as.as_deref() {
                Some(id) => entry(id),
                None => of_asset(layer.asset),
            };
            if let Some(same) = same {
                layer.same_as = Some(same.id.clone());
                if layer.depicts.is_none() {
                    layer.depicts = same.depicts.map(|d| d.words().to_owned());
                }
                if layer.provider.is_none() {
                    layer.provider = same.provider.clone();
                }
            }
            layer
        })
        .collect();
    let repeated: Vec<String> = listed.iter().filter_map(|l| l.same_as.clone()).collect();
    listed.extend(
        layers(catalogue, provided)
            .into_iter()
            .filter(|layer| !repeated.contains(&layer.key)),
    );
    listed
}

/// The name an entry is listed under: one whose terms do not allow
/// commercial use says so.
fn listed_name(source: &Source) -> String {
    let mut name = source.name.clone();
    if source.permissions.may_use_commercially == Permission::No {
        name.push_str(" (not for commercial use)");
    }
    name
}

fn layer_of(source: &Source, listing: &Listing) -> ImageryChoice {
    let name = listed_name(source);
    let mut choice =
        ImageryChoice::new(&source.id, &name, asset_of(&source.id), &source.attribution)
            .cached_as(&format!("catalogue-{}", source.id));
    choice.note = listing.note();
    choice.depicts = source.depicts.map(|d| d.words().to_owned());
    choice.provider = source.provider.clone();
    choice
}

#[cfg(test)]
mod connected;

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = r#"
schema_version = 1

[[source]]
id = "example.open"
name = "Open aerial"
kind = "imagery"
depicts = "aerial-photograph"
reader = "tile-template"
template = "https://a.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "CC-BY-4.0"
attribution = "(c) Open aerial"

[[source]]
id = "example.keyed"
name = "Keyed aerial"
kind = "imagery"
reader = "tile-template"
template = "https://k.example.org/{z}/{x}/{y}.jpg"
crs = 3857
licence = "proprietary"
attribution = "(c) Keyed aerial"
credential = { name = "EXAMPLE_KEY", header = "X-Key" }
permissions = { may_use_commercially = "no" }

[[source]]
id = "example.national"
name = "National grid"
kind = "imagery"
reader = "tile-template"
template = "https://n.example.org/{z}/{x}/{y}.jpg"
crs = 2154
licence = "CC-BY-4.0"
attribution = "(c) National"

[[source]]
id = "example.relief"
name = "Relief"
kind = "terrain"
reader = "quantized-mesh"
url = "https://t.example.org/layer.json"
vertical_datum = "ellipsoid"
licence = "CC-BY-4.0"
attribution = "(c) Relief"
"#;

    fn catalogue() -> Catalogue {
        let loaded = Catalogue::read(DOCUMENT.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue
    }

    /// **One entry per map.** A host layer that is a catalogue entry's map
    /// by another route stands for it: the entry is not listed again, and
    /// the host's layer says what the entry says the map shows. Every other
    /// entry is listed, saying what it shows where the catalogue says it.
    #[test]
    fn a_map_is_listed_once_saying_what_it_shows() {
        let host = vec![
            ImageryChoice::new("aerial", "Aerial", 2, "a").same_map_as("example.open"),
            ImageryChoice::new("mine", "Mine", 7, "b"),
        ];
        let listed = listed(host, &catalogue(), &Provided::everything());
        let titles: Vec<String> = listed.iter().map(ImageryChoice::listed_title).collect();
        assert_eq!(
            titles,
            [
                "Aerial · aerial photograph",
                "Mine",
                "Keyed aerial (not for commercial use)",
                "National grid",
            ]
        );
        assert_eq!(listed[0].asset, 2, "the host's layer stands");
        let keys: Vec<&str> = listed.iter().map(|l| l.key.as_str()).collect();
        assert!(!keys.contains(&"example.open"), "{keys:?}");
    }

    /// **A host layer of the asset a catalogue entry reads is that entry's
    /// map**, whether or not the host says so: a configuration file's
    /// layer of the account's asset 2 and the built-in entry reading asset
    /// 2 through the connector are one map, listed once, saying what it
    /// shows and who publishes it.
    #[test]
    fn a_host_layer_of_an_entrys_asset_stands_for_it() {
        let document = r#"
schema_version = 1

[[source]]
id = "ion.aerial"
name = "Connector aerial"
kind = "imagery"
depicts = "aerial-photograph"
provider = "Aerial publisher"
reader = "connector"
connector = "cesium-ion"
asset = 2
licence = "LicenseRef-provider-terms"
attribution = "Aerial publisher"
permissions = { may_store = "no", may_derive = "no", may_mix_with_others = "unknown", may_use_commercially = "unknown", may_prefetch = "no" }
credential = { name = "EXAMPLE_TOKEN" }

[[source]]
id = "ion.road"
name = "Connector road"
kind = "map"
depicts = "road-map"
provider = "Aerial publisher"
reader = "connector"
connector = "cesium-ion"
asset = 4
licence = "LicenseRef-provider-terms"
attribution = "Aerial publisher"
permissions = { may_store = "no", may_derive = "no", may_mix_with_others = "unknown", may_use_commercially = "unknown", may_prefetch = "no" }
credential = { name = "EXAMPLE_TOKEN" }
"#;
        let loaded = Catalogue::read(document.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let host = vec![
            ImageryChoice::new("photo", "Photo", 2, "a"),
            ImageryChoice::new("far", "Far", -1, "b"),
        ];
        let listed = listed(host, &loaded.catalogue, &Provided::everything());
        let keys: Vec<&str> = listed.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["photo", "far", "ion.road"]);
        assert_eq!(listed[0].depicts.as_deref(), Some("aerial photograph"));
        assert_eq!(listed[0].provider.as_deref(), Some("Aerial publisher"));
        assert_eq!(listed[2].provider.as_deref(), Some("Aerial publisher"));
    }

    /// Raster entries are listed; one whose credential is missing is greyed
    /// with the name it needs, one on a projected grid with its reason, and
    /// one whose terms forbid commercial use says so.
    #[test]
    fn entries_are_listed_greyed_with_what_they_lack() {
        let layers = layers(
            &catalogue(),
            &Provided {
                named: &|_| false,
                host: HostToken::Provided,
            },
        );
        let listed: Vec<(&str, Option<&str>)> = layers
            .iter()
            .map(|l| (l.name.as_str(), l.note.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                ("Open aerial", None),
                (
                    "Keyed aerial (not for commercial use)",
                    Some("needs EXAMPLE_KEY")
                ),
                (
                    "National grid",
                    Some("not yet drawable: projected tile matrix set (EPSG:2154)")
                ),
            ]
        );
        let provided = layers_with_key();
        assert_eq!(provided[1].note, None);
        assert_eq!(provided[0].attribution, "(c) Open aerial");
    }

    fn layers_with_key() -> Vec<ImageryChoice> {
        layers(
            &catalogue(),
            &Provided {
                named: &|name| name == "EXAMPLE_KEY",
                host: HostToken::Provided,
            },
        )
    }

    /// Every entry has a number of its own, the same in every revision,
    /// below every number a command line or a page gives.
    /// **Every survey the catalogue names is laid over the terrain once the
    /// surveys are on**: one whose datum has a model (the world geoid here)
    /// is drawable, one whose datum has no grid is not, nor is a terrain
    /// that is no survey.
    #[test]
    fn every_drawable_survey_is_laid_over_the_terrain() {
        let survey = |id: &str, datum: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"terrain\"\nreader = \"wms\"\n\
                 url = \"https://m.example.org/wms\"\nservice_version = \"1.3.0\"\nlayers = \"dtm\"\n\
                 format = \"image/x-bil;bits=32\"\ncrs = 4326\nvertical_datum = \"{datum}\"\n\
                 elevation_encoding = \"float32\"\nelevation_no_data = -9999.0\n\
                 bbox = [1.0, 43.0, 2.0, 44.0]\nzoom = [12, 19]\nlicence = \"CC0-1.0\"\nattribution = \"x\"\n"
            )
        };
        let text = format!(
            "schema_version = 1\n{}{}[[source]]\nid = \"example.world\"\nname = \"World\"\n\
             kind = \"terrain\"\nreader = \"quantized-mesh\"\nurl = \"https://t.example.org/layer.json\"\n\
             vertical_datum = \"ellipsoid\"\nlicence = \"CC0-1.0\"\nattribution = \"x\"\n",
            survey("example.geoid", "EPSG:5773"),
            survey("example.gridless", "EPSG:5720"),
        );
        let loaded = Catalogue::read(text.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let geoid = TerrainChoice {
            asset: asset_of("example.geoid"),
            cache: "survey-example.geoid".into(),
        };
        let laid =
            |chosen: SurveyTerrain| surveys(&loaded.catalogue, &Provided::everything(), &chosen);
        assert_eq!(laid(SurveyTerrain::Automatic), std::slice::from_ref(&geoid));
        assert!(
            laid(SurveyTerrain::Off).is_empty(),
            "and none at all while the Relief menu is off"
        );
        // Chosen by id: that one, and nothing the choice does not name.
        assert_eq!(
            laid(SurveyTerrain::Chosen(vec!["example.geoid".to_owned()])),
            [geoid]
        );
        assert!(
            laid(SurveyTerrain::Chosen(vec!["example.gridless".to_owned()])).is_empty(),
            "one that cannot be drawn is not laid, chosen or not"
        );
        assert!(
            laid(SurveyTerrain::Chosen(vec!["example.world".to_owned()])).is_empty(),
            "a terrain that is no survey is never laid as one"
        );
    }

    /// **The Relief menu lists every survey the catalogue holds**, chosen or
    /// not: what each is, where it reaches, and — greyed, with the
    /// credential named — the ones that cannot be chosen. In the
    /// catalogue's order here; the menu puts them in the imagery menu's
    /// (`crate::embed::survey_menu_order`, exercised in `crate::menu`).
    #[test]
    fn the_survey_listing_says_what_each_is_and_greys_what_needs_a_credential() {
        let survey = |id: &str, name: &str, provider: &str, spacing: &str, key: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{name}\"\nprovider = \"{provider}\"\n\
                 kind = \"terrain\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\n\
                 service_version = \"1.3.0\"\nlayers = \"dtm\"\nformat = \"image/x-bil;bits=32\"\n\
                 crs = 4326\nvertical_datum = \"ellipsoid\"\nelevation_encoding = \"float32\"\n\
                 elevation_no_data = -9999.0\ntile_steps = {{ steps = 152, sample_spacing_m = {spacing} }}\n\
                 bbox = [-5.0, 41.0, 10.0, 51.0]\nzoom = [12, 19]\nlicence = \"CC0-1.0\"\n\
                 attribution = \"(c) {provider}\"\n{key}"
            )
        };
        let text = format!(
            "schema_version = 1\n{}{}{}",
            survey("b.fine", "Fine", "Zeta", "0.5", ""),
            survey(
                "a.keyed",
                "Keyed",
                "Alpha",
                "1.0",
                // A credential is named in a table, as the schema has it
                // and as the built-in catalogue writes it: a bare string
                // is refused, and a refused entry is not listed at all.
                "credential = { name = \"EXAMPLE_KEY\" }\n"
            ),
            survey("c.coarse", "Coarse", "Zeta", "2.0", ""),
        );
        let loaded = Catalogue::read(text.as_bytes()).expect("a document");
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        let listed = survey_listing(
            &loaded.catalogue,
            &Provided {
                named: &|_| false,
                host: HostToken::Provided,
            },
        );
        let ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["b.fine", "a.keyed", "c.coarse"], "the catalogue's");
        let ordered: Vec<&str> = crate::embed::survey_menu_order(&listed)
            .into_iter()
            .map(|i| listed[i].id.as_str())
            .collect();
        assert_eq!(
            ordered,
            ["a.keyed", "b.fine", "c.coarse"],
            "by provider, then by what it is, then by name"
        );
        assert_eq!(
            listed[1].note.as_deref(),
            Some("needs EXAMPLE_KEY"),
            "greyed, with the credential it waits for"
        );
        assert!(!listed[1].can_be_chosen());
        assert!(listed[0].can_be_chosen() && listed[2].can_be_chosen());
        assert_eq!(
            listed[0].listed_title(),
            "Fine · LiDAR terrain, 0.5 m · 41–51°N 5°W–10°E",
            "what it is and where it reaches, beside its name"
        );
        assert_eq!(
            listed[2].listed_title(),
            "Coarse · LiDAR terrain, 2 m · 41–51°N 5°W–10°E"
        );
        assert_eq!(
            listed[0].terrain,
            TerrainChoice {
                asset: asset_of("b.fine"),
                cache: "survey-b.fine".into(),
            },
            "the terrain it is laid as when it is chosen"
        );
    }

    /// **A survey's declared grid survives the wrappers.**
    ///
    /// The declaration is what the graphics budget counts a tile at before
    /// it lands and what the quadtree prices its geometric error from
    /// (`tuile_terrain::TerrainTree::with_grid`). It reaches neither if a
    /// wrapper on the way forgets to forward the question — and `Datumed`,
    /// which every survey with a vertical datum goes through, forgot: the
    /// whole chain answered `None` for a relevé declaring 152 steps a side,
    /// so the budget counted its meshes at a grid it does not use and the
    /// tree refined them a level and more too far.
    ///
    /// Answered from the declaration and never from the datum's model, so
    /// that the answer is the same before and after the model lands.
    #[test]
    fn a_surveys_declared_grid_survives_its_wrappers() {
        use std::sync::Arc;
        use tuile_core::fetch::{FetchError, TileFetcher};

        /// Nothing is fetched here: the answer comes from the declaration,
        /// which is the point of the test.
        struct NoFetches;

        #[async_trait::async_trait]
        impl TileFetcher for NoFetches {
            async fn fetch(&self, url: &url::Url) -> Result<bytes::Bytes, FetchError> {
                Err(FetchError::NotFound(url.clone()))
            }
        }

        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        let declaring: Vec<&Source> = built_in
            .sources()
            .iter()
            .filter(|s| is_survey(s) && s.tile_steps.is_some())
            .collect();
        assert!(
            !declaring.is_empty(),
            "a built-in survey declares its grid, or this test proves nothing"
        );
        let mut finest = 0;
        for entry in declaring {
            let steps = entry.tile_steps.clone().expect("declared");
            let source = tuile_catalogue_sources::datumed(
                (*entry).clone(),
                Arc::new(NoFetches),
                Arc::new(NoFetches),
                tuile_terrain::Simplification::default(),
            );
            for level in 10..=20 {
                let coord = tuile_terrain::TileCoord::new(level, 0, 0);
                assert_eq!(
                    source.vertices_per_side(coord),
                    Some(steps.vertices_per_side(level)),
                    "{} at level {level}",
                    entry.id
                );
            }
            finest = finest.max(
                source
                    .vertices_per_side(tuile_terrain::TileCoord::new(18, 0, 0))
                    .expect("declared"),
            );
        }
        // And at least one of them is finer than the reader's default, or
        // the forwarding above would cost nothing to get wrong: the LiDAR
        // relevé lays 152 steps where the default is 76, which is four
        // times the triangles a tile. (Another declares only a sample
        // spacing, and is answered coarser than the default at fine levels
        // — the same law, the other way.)
        assert!(
            finest > 77,
            "nothing declares a grid finer than the default"
        );
    }

    /// **The survey terrain the viewer ships with is off until a person
    /// turns it on.** The built-in catalogue names national surveys — a
    /// metre a sample, read one box at a time from services that refuse a
    /// flood — and a session nobody asked lays none of them over the
    /// terrain, so none is resolved and none is asked for a tile.
    #[test]
    fn the_built_in_surveys_are_laid_only_once_they_are_turned_on() {
        let built_in = crate::built_in_sources::catalogue().expect("the built-in catalogue");
        assert!(
            built_in.sources().iter().any(is_survey),
            "the built-in catalogue names survey terrain"
        );
        let laid = surveys(
            &built_in,
            &Provided::everything(),
            &SurveyTerrain::default(),
        );
        assert!(
            laid.is_empty(),
            "no survey is laid over the terrain until a person chooses one: {laid:?}"
        );
        // **Never two over one ground**, whatever the choice names. Two
        // surveys is two services asked for every terrain tile while only
        // one answer can be the relief.
        let automatic = surveys(
            &built_in,
            &Provided::everything(),
            &SurveyTerrain::Automatic,
        );
        assert_eq!(
            automatic.len(),
            1,
            "automatic names every survey and lays one: {automatic:?}"
        );
        let several = surveys(
            &built_in,
            &Provided::everything(),
            &SurveyTerrain::Chosen(vec![
                "fr.ign.lidar-hd-terrain".to_owned(),
                "ch.swisstopo.swissalti3d".to_owned(),
            ]),
        );
        assert_eq!(
            several.len(),
            1,
            "a choice that names two lays the first: {several:?}"
        );
        // And each of them can be chosen on its own, by the id the menu
        // gives it: what is listed as drawable is what a choice lays.
        let listed = survey_listing(&built_in, &Provided::everything());
        for survey in listed.iter().filter(|s| s.can_be_chosen()) {
            let alone = surveys(
                &built_in,
                &Provided::everything(),
                &SurveyTerrain::Chosen(vec![survey.id.clone()]),
            );
            assert_eq!(
                alone,
                vec![survey.terrain.clone()],
                "{} is listed as drawable but is not what choosing it lays",
                survey.id
            );
        }
    }
}
