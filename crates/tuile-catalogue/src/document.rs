// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A catalogue document, read: its sources, the entries refused and why,
//! and its revision.
//!
//! The document is untrusted input. It is read in two steps so that one bad
//! entry costs that entry and nothing else: the head first — its
//! `schema_version` must be [`SCHEMA_VERSION`], or the whole document is
//! refused — then each entry on its own, from a generic value. An entry that
//! does not read, or reads and does not check, is a [`Refusal`] naming it
//! (its `id` when it has one, its place otherwise) and the field at fault.
//! An `id` given twice keeps its first entry.

use std::collections::BTreeMap;

use crate::entry::{Fault, Source};
use crate::raw::{RawDocument, RawSource};

/// The schema version this crate reads and writes.
pub const SCHEMA_VERSION: u32 = 1;

/// Why a whole document was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DocumentError {
    #[error("the catalogue is neither JSON nor TOML: {0}")]
    Syntax(String),
    #[error("the catalogue's head does not read: {0}")]
    Head(String),
    #[error("the catalogue is schema version {found}; this reader reads version {expected}")]
    Version { found: u32, expected: u32 },
}

/// An entry refused: which, where, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Its `id`, or `#<place>` (from 0) when it gave none.
    pub entry: String,
    /// The field at fault, when one is.
    pub field: Option<String>,
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.field {
            Some(field) => write!(f, "{}: {field}: {}", self.entry, self.reason),
            None => write!(f, "{}: {}", self.entry, self.reason),
        }
    }
}

/// Which catalogue this is: the server's label, if it gives one, and a
/// digest of the very bytes — what a report names it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub version: Option<String>,
    /// When the server rendered the document, as it wrote it.
    pub generated_at: Option<String>,
    /// FNV-1a 64 of the document's bytes, in hex.
    pub digest: String,
}

impl std::fmt::Display for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.version {
            Some(version) => write!(f, "{version} ({})", self.digest),
            None => f.write_str(&self.digest),
        }
    }
}

/// The sources of a document, in its order, by unique id.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalogue {
    sources: Vec<Source>,
    revision: Revision,
}

/// A document read: the catalogue, and the entries it refused.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub catalogue: Catalogue,
    pub refusals: Vec<Refusal>,
}

/// What changed from one catalogue to the next, by id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Changes {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

impl Catalogue {
    /// Reads a document: JSON when its first character is `{`, TOML
    /// otherwise.
    pub fn read(bytes: &[u8]) -> Result<Loaded, DocumentError> {
        let value = parse(bytes)?;
        let (head, entries) = split(value)?;
        if head.schema_version != SCHEMA_VERSION {
            return Err(DocumentError::Version {
                found: head.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        let revision = Revision {
            version: head.version,
            generated_at: head.generated_at,
            digest: digest(bytes),
        };
        let mut sources: Vec<Source> = Vec::new();
        let mut refusals = Vec::new();
        for (place, entry) in entries.into_iter().enumerate() {
            match read_entry(place, entry) {
                Ok(source) if sources.iter().any(|s| s.id == source.id) => refusals.push(Refusal {
                    entry: source.id,
                    field: Some("id".to_owned()),
                    reason: "given twice: the first entry stands".to_owned(),
                }),
                Ok(source) => sources.push(source),
                Err(refusal) => refusals.push(refusal),
            }
        }
        let (sources, mut fallbacks) = refuse_missing_fallbacks(sources);
        refusals.append(&mut fallbacks);
        let (sources, mut footprints) = refuse_missing_footprints(sources);
        refusals.append(&mut footprints);
        Ok(Loaded {
            catalogue: Catalogue { sources, revision },
            refusals,
        })
    }

    /// The sources, in the document's order.
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    /// The source `id`.
    pub fn get(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    /// Which catalogue this is.
    pub fn revision(&self) -> &Revision {
        &self.revision
    }

    /// This catalogue over `under`: its own entries, in its order, then
    /// those of `under` whose id it does not give. An entry of this one
    /// wins over an entry of `under` with its id. Its revision is this
    /// one's version, and a digest of both digests: either changing changes
    /// it.
    pub fn over(&self, under: &Catalogue) -> Catalogue {
        self.laid_over(under, |s| self.get(&s.id).is_none())
    }

    /// This catalogue, then the entries of `listed` that name neither an id
    /// nor an asset number this one names: what a listing of an account
    /// adds beyond the entries already written, which win.
    pub fn over_listed(&self, listed: &Catalogue) -> Catalogue {
        let named: std::collections::BTreeSet<i64> =
            self.sources.iter().filter_map(Source::asset).collect();
        self.laid_over(listed, |s| {
            self.get(&s.id).is_none() && s.asset().is_none_or(|a| !named.contains(&a))
        })
    }

    fn laid_over(&self, under: &Catalogue, keep: impl Fn(&Source) -> bool) -> Catalogue {
        let mut sources = self.sources.clone();
        sources.extend(under.sources.iter().filter(|s| keep(s)).cloned());
        let both = format!("{}{}", self.revision.digest, under.revision.digest);
        Catalogue {
            sources,
            revision: Revision {
                version: self.revision.version.clone(),
                generated_at: self.revision.generated_at.clone(),
                digest: digest(both.as_bytes()),
            },
        }
    }

    /// What `next` adds, changes and removes from this one, by id, each in
    /// its document's order.
    pub fn changes_to(&self, next: &Catalogue) -> Changes {
        let before: BTreeMap<&str, &Source> =
            self.sources.iter().map(|s| (s.id.as_str(), s)).collect();
        let after: BTreeMap<&str, &Source> =
            next.sources.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut changes = Changes::default();
        for source in &next.sources {
            match before.get(source.id.as_str()) {
                None => changes.added.push(source.id.clone()),
                Some(old) if *old != source => changes.changed.push(source.id.clone()),
                Some(_) => {}
            }
        }
        changes.removed = self
            .sources
            .iter()
            .filter(|s| !after.contains_key(s.id.as_str()))
            .map(|s| s.id.clone())
            .collect();
        changes
    }
}

/// FNV-1a 64 of `bytes`, in hex: the address key the core files stores
/// under, over bytes rather than text.
fn digest(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn parse(bytes: &[u8]) -> Result<serde_json::Value, DocumentError> {
    let text = std::str::from_utf8(bytes).map_err(|e| DocumentError::Syntax(e.to_string()))?;
    if text.trim_start().starts_with('{') {
        return serde_json::from_str(text).map_err(|e| DocumentError::Syntax(e.to_string()));
    }
    let table: toml::Table =
        toml::from_str(text).map_err(|e| DocumentError::Syntax(e.to_string()))?;
    serde_json::to_value(table).map_err(|e| DocumentError::Syntax(e.to_string()))
}

fn split(value: serde_json::Value) -> Result<(RawDocument, Vec<serde_json::Value>), DocumentError> {
    let mut head: RawDocument =
        serde_json::from_value(value).map_err(|e| DocumentError::Head(e.to_string()))?;
    let entries = std::mem::take(&mut head.source);
    Ok((head, entries))
}

fn read_entry(place: usize, value: serde_json::Value) -> Result<Source, Refusal> {
    let named = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| format!("#{place}"), str::to_owned);
    let raw: RawSource = serde_json::from_value(value).map_err(|e| Refusal {
        entry: named.clone(),
        field: None,
        reason: e.to_string(),
    })?;
    Source::read(raw).map_err(|Fault { field, reason }| Refusal {
        entry: named,
        field,
        reason,
    })
}

/// The sources whose fallback names an entry of the document, and a
/// refusal for each of the others: a fallback is drawn under a hole, and one
/// that names nothing would leave the hole.
fn refuse_missing_fallbacks(sources: Vec<Source>) -> (Vec<Source>, Vec<Refusal>) {
    let ids: std::collections::BTreeSet<String> = sources.iter().map(|s| s.id.clone()).collect();
    let (kept, refused): (Vec<Source>, Vec<Source>) = sources
        .into_iter()
        .partition(|s| s.fallback.as_ref().is_none_or(|f| ids.contains(f)));
    let refusals = refused
        .into_iter()
        .map(|s| Refusal {
            reason: format!(
                "{:?} is no entry of the document",
                s.fallback.unwrap_or_default()
            ),
            entry: s.id,
            field: Some("fallback".to_owned()),
        })
        .collect();
    (kept, refusals)
}

/// The sources whose footprints name a footprints entry of the document,
/// and a refusal for each of the others.
fn refuse_missing_footprints(sources: Vec<Source>) -> (Vec<Source>, Vec<Refusal>) {
    let ids: std::collections::BTreeSet<String> = sources
        .iter()
        .filter(|s| s.kind == crate::entry::Kind::Footprints)
        .map(|s| s.id.clone())
        .collect();
    let (kept, refused): (Vec<Source>, Vec<Source>) = sources
        .into_iter()
        .partition(|s| s.footprints.as_ref().is_none_or(|f| ids.contains(f)));
    let refusals = refused
        .into_iter()
        .map(|s| Refusal {
            reason: format!(
                "{:?} is no footprints entry of the document",
                s.footprints.unwrap_or_default()
            ),
            entry: s.id,
            field: Some("footprints".to_owned()),
        })
        .collect();
    (kept, refusals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{Carried, Kind, Level, Permission, Reader, VerticalDatum};

    const EXAMPLE: &str = include_str!("../example-catalogue.toml");

    fn read(text: &str) -> Loaded {
        Catalogue::read(text.as_bytes()).expect("a document")
    }

    /// The repository's example catalogue loads whole, every reader level
    /// in it.
    #[test]
    fn the_example_catalogue_loads_whole() {
        let loaded = read(EXAMPLE);
        assert_eq!(loaded.refusals, [], "{:?}", loaded.refusals);
        let catalogue = loaded.catalogue;
        assert_eq!(catalogue.sources().len(), 16);
        assert_eq!(catalogue.revision().version.as_deref(), Some("example-1"));
        let topo = catalogue.get("example.topo").unwrap();
        let Reader::TileTemplate(reader) = &topo.reader else {
            panic!("a template")
        };
        let at = tuile_contracts::raster::ImageryCoord {
            level: 5,
            x: 16,
            y: 11,
        };
        assert_eq!(
            reader
                .template
                .url(at, &reader.tiling(&topo.coverage).unwrap()),
            "https://maps.example.org/wmts/1.0.0/topo/default/default/05/11/16.png"
        );
        let lights = catalogue.get("example.global-lights").unwrap();
        let Reader::TileTemplate(reader) = &lights.reader else {
            panic!("a template")
        };
        let scheme = reader.tiling(&lights.coverage).unwrap();
        assert_eq!(reader.grid, crate::entry::Grid::Geographic);
        assert_eq!((scheme.tile_size, scheme.maximum_level), (512, 8));
        let keyed = catalogue.get("example.keyed-aerial").unwrap();
        assert_eq!(
            keyed.credential.as_ref().unwrap().name,
            "EXAMPLE_IMAGERY_KEY"
        );
        assert_eq!(keyed.permissions.may_mix_with_others, Permission::No);
        assert_eq!(keyed.permissions.may_use_commercially, Permission::No);
        assert_eq!(keyed.permissions.may_prefetch, Permission::No);
        let open = catalogue.get("example.aerial").unwrap();
        assert_eq!(open.permissions.may_prefetch, Permission::Unknown);
        let terrain = catalogue.get("example.terrain").unwrap();
        assert_eq!(
            (terrain.kind, terrain.vertical_datum),
            (Kind::Terrain, Some(VerticalDatum::Ellipsoid))
        );
        assert_eq!(
            catalogue.get("example.hosted-terrain").unwrap().level(),
            Level::AssetService
        );
        let aerial = catalogue.get("example.aerial").unwrap();
        assert!(aerial.coverage.bbox.unwrap().contains(7.0, 46.0));
        assert_eq!(aerial.accuracy.as_ref().unwrap().gsd_m, Some(0.1));
        let relief = catalogue.get("example.relief").unwrap();
        assert_eq!(
            relief.elevation_encoding,
            Some(crate::entry::ElevationEncoding::Terrarium)
        );
        assert_eq!(relief.ellipsoidal_heights(), Ok(()));
        let geoid = catalogue.get("example.geoid-relief").unwrap();
        let refused = geoid.ellipsoidal_heights().unwrap_err();
        assert!(refused.contains("EPSG:5773"), "{refused}");
        let regional = catalogue.get("example.regional-ortho").unwrap();
        let Reader::Wms(get) = &regional.reader else {
            panic!("a map service")
        };
        let at = tuile_contracts::raster::ImageryCoord {
            level: 1,
            x: 2,
            y: 1,
        };
        let url = get.template().url(at, &get.tiling());
        assert!(
            url.contains("CRS=EPSG:4326") && url.ends_with("BBOX=-90,0,0,90"),
            "{url}"
        );
        let described = catalogue.get("example.described").unwrap();
        assert!(matches!(
            &described.reader,
            Reader::TileJson { tile_size: 512, url } if url.host_str() == Some("described.example.org")
        ));
    }

    /// The same document in JSON reads the same, digest apart.
    #[test]
    fn json_and_toml_are_one_schema() {
        let toml_value: toml::Table = toml::from_str(EXAMPLE).unwrap();
        let json = serde_json::to_string(&toml_value).unwrap();
        let (a, b) = (read(EXAMPLE).catalogue, read(&json).catalogue);
        assert_eq!(a.sources(), b.sources());
        assert_ne!(a.revision().digest, b.revision().digest);
    }

    /// An entry the schema refuses is refused by its id and its field; the
    /// others load.
    #[test]
    fn a_bad_entry_is_refused_by_name_and_the_rest_loads() {
        let text = format!(
            "{EXAMPLE}\n[[source]]\nid = \"example.broken\"\nname = \"Broken\"\nkind = \"imagery\"\n\
             reader = \"tile-template\"\ntemplate = \"https://x.example.org/{{z}}/{{x}}.png\"\ncrs = 3857\n\
             licence = \"CC0-1.0\"\nattribution = \"x\"\n\n[[source]]\nname = \"No id\"\n"
        );
        let loaded = read(&text);
        assert_eq!(loaded.catalogue.sources().len(), 16);
        assert_eq!(loaded.refusals.len(), 2, "{:?}", loaded.refusals);
        assert_eq!(loaded.refusals[0].entry, "example.broken");
        assert_eq!(loaded.refusals[0].field.as_deref(), Some("template"));
        assert!(
            loaded.refusals[0].reason.contains("row"),
            "{}",
            loaded.refusals[0]
        );
        assert_eq!(loaded.refusals[1].entry, "#17");
    }

    /// A catalogue over another keeps its own entries first and wins by id;
    /// the other's entries it does not give follow, and its revision changes
    /// with either.
    #[test]
    fn a_catalogue_over_another_wins_by_id() {
        let entry = |id: &str, name: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{name}\"\nkind = \"imagery\"\n\
                 reader = \"tile-template\"\ntemplate = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n\
                 crs = 3857\nlicence = \"CC0-1.0\"\nattribution = \"x\"\n"
            )
        };
        let given = read(&format!(
            "schema_version = 1\n{}{}",
            entry("example.a", "Given A"),
            entry("example.c", "Given C")
        ))
        .catalogue;
        let built_in = read(&format!(
            "schema_version = 1\n{}{}",
            entry("example.b", "Built-in B"),
            entry("example.a", "Built-in A")
        ))
        .catalogue;
        let merged = given.over(&built_in);
        let names: Vec<&str> = merged.sources().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Given A", "Given C", "Built-in B"]);
        assert_ne!(merged.revision().digest, given.revision().digest);
        assert_ne!(
            merged.revision().digest,
            given.over(&given).revision().digest
        );
    }

    /// A listing adds what the catalogue does not name: an entry naming an
    /// asset an entry of the catalogue already names, at the asset service
    /// or through a connector, is left out, and so is one of the same id.
    #[test]
    fn a_listing_adds_only_the_assets_not_named() {
        let entry = |id: &str, reader: &str| {
            format!(
                "[[source]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"imagery\"\n{reader}\n\
                 licence = \"x\"\nattribution = \"x\"\n"
            )
        };
        let service = |asset: u32| format!("reader = \"asset-service\"\nasset = {asset}");
        let connector =
            |asset: u32| format!("reader = \"connector\"\nconnector = \"svc\"\nasset = {asset}");
        let written = read(&format!(
            "schema_version = 1\n{}{}",
            entry("example.one", &service(1)),
            entry("example.two", &connector(2))
        ))
        .catalogue;
        let listed = read(&format!(
            "schema_version = 1\n{}{}{}{}",
            entry("svc.1", &connector(1)),
            entry("svc.2", &connector(2)),
            entry("example.one", &connector(5)),
            entry("svc.3", &connector(3))
        ))
        .catalogue;
        let merged = written.over_listed(&listed);
        let ids: Vec<&str> = merged.sources().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["example.one", "example.two", "svc.3"]);
        assert_eq!(merged.get("example.two").unwrap().asset(), Some(2));
    }

    /// One entry, written with `extra` lines, as the only one of a document.
    fn refusal_of(extra: &str) -> Refusal {
        let text = format!(
            "schema_version = 1\n[[source]]\nid = \"example.one\"\nname = \"One\"\nlicence = \"CC0-1.0\"\n\
             attribution = \"x\"\n{extra}"
        );
        let mut loaded = read(&text);
        assert!(loaded.catalogue.sources().is_empty(), "{extra} loaded");
        loaded.refusals.remove(0)
    }

    const TEMPLATE: &str = "kind = \"imagery\"\nreader = \"tile-template\"\ncrs = 3857\n";

    /// A raster layer says what its pictures show, in a word a menu turns
    /// into words; left out, it says nothing.
    #[test]
    fn a_raster_layer_says_what_it_depicts() {
        use crate::entry::Depicts;
        let entry = |extra: &str| {
            let text = format!(
                "schema_version = 1\n[[source]]\nid = \"example.one\"\nname = \"One\"\n\
                 licence = \"CC0-1.0\"\nattribution = \"x\"\n{TEMPLATE}\
                 template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n{extra}"
            );
            let loaded = read(&text);
            assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
            loaded.catalogue.sources()[0].depicts
        };
        for depicts in Depicts::ALL {
            let said = entry(&format!("depicts = \"{}\"\n", depicts.word()));
            assert_eq!(said, Some(depicts));
        }
        assert_eq!(entry(""), None);
        assert_eq!(Depicts::AerialPhotograph.words(), "aerial photograph");
        assert_eq!(Depicts::TopographicMap.words(), "topographic map");
    }

    /// A credential is a name: a value, a token in the URL or in a
    /// parameter, or a name that is not one, is refused.
    #[test]
    fn a_credential_is_named_never_given() {
        let valued = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n\
             credential = {{ name = \"KEY\", value = \"s3cr3t\" }}\n"
        ));
        assert!(valued.reason.contains("value"), "{valued}");
        let in_query = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}?token=abc\"\n"
        ));
        assert_eq!(in_query.field.as_deref(), Some("template"));
        let in_params = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}?k={{apiKey}}\"\n\
             params = {{ apiKey = \"abc\" }}\n"
        ));
        assert_eq!(in_params.field.as_deref(), Some("params"));
        let lower = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\ncredential = {{ name = \"my key\" }}\n"
        ));
        assert_eq!(lower.field.as_deref(), Some("credential.name"));
    }

    /// A credential travels in a header unless the entry names a query
    /// parameter; both at once, or a parameter that is not a name, is
    /// refused.
    #[test]
    fn a_credential_travels_in_a_header_or_the_query() {
        let source = |credential: &str| {
            let text = format!(
                "schema_version = 1\n[[source]]\nid = \"example.keyed\"\nname = \"Keyed\"\n\
                 {TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n\
                 licence = \"CC0-1.0\"\nattribution = \"Keyed\"\ncredential = {credential}\n"
            );
            read(&text).catalogue.get("example.keyed").cloned()
        };
        let header = source("{ name = \"KEY\" }").expect("header");
        assert_eq!(
            header.credential.expect("credential").carried,
            Carried::Header("Authorization".to_owned())
        );
        let query = source("{ name = \"KEY\", query = \"key\" }").expect("query");
        assert_eq!(
            query.credential.expect("credential").carried,
            Carried::Query("key".to_owned())
        );
        let both = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n\
             credential = {{ name = \"KEY\", header = \"X-Key\", query = \"key\" }}\n"
        ));
        assert_eq!(both.field.as_deref(), Some("credential.query"));
        let spaced = refusal_of(&format!(
            "{TEMPLATE}template = \"https://t.example.org/{{z}}/{{x}}/{{y}}\"\n\
             credential = {{ name = \"KEY\", query = \"a key\" }}\n"
        ));
        assert_eq!(spaced.field.as_deref(), Some("credential.query"));
    }

    /// The order of preference: a level below the generic readers given a
    /// generic reader's fields is refused.
    #[test]
    fn a_connector_is_refused_where_a_generic_reader_suffices() {
        let connector = refusal_of(
            "kind = \"imagery\"\nreader = \"connector\"\nconnector = \"some-service\"\n\
             template = \"https://t.example.org/{z}/{x}/{y}\"\n",
        );
        assert_eq!(connector.field.as_deref(), Some("template"));
        assert!(connector.reason.contains("generic"), "{connector}");
        let hidden = refusal_of(
            "kind = \"imagery\"\nreader = \"connector\"\nconnector = \"some-service\"\n\
             options = { template = \"https://t.example.org/{z}/{x}/{y}\" }\n",
        );
        assert_eq!(hidden.field.as_deref(), Some("options"));
        let asset = refusal_of(
            "kind = \"tileset\"\nreader = \"asset-service\"\nasset = 7\nurl = \"https://t.example.org/tileset.json\"\n",
        );
        assert_eq!(asset.field.as_deref(), Some("url"));
    }

    const QUANTIZED: &str =
        "kind = \"terrain\"\nreader = \"quantized-mesh\"\nurl = \"https://t.example.org/layer.json\"\n";
    const DATUM_GRID: &str = "vertical_grid = { url = \"https://grids.example.org/datum.f32\", \
         columns = 2, rows = 2, bbox = [2.0, 44.0, 6.0, 47.0], no_data = -88.888 }\n";

    fn one_source(extra: &str) -> crate::entry::Source {
        let text = format!(
            "schema_version = 1\n[[source]]\nid = \"example.one\"\nname = \"One\"\nlicence = \"CC0-1.0\"\n\
             attribution = \"x\"\n{extra}"
        );
        let loaded = read(&text);
        assert!(loaded.refusals.is_empty(), "{:?}", loaded.refusals);
        loaded.catalogue.get("example.one").expect("loaded").clone()
    }

    /// Serves a 2 × 2 grid of 50 m offsets at the one address it knows, and
    /// counts what it is asked.
    struct GridServer {
        asked: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl tuile_contracts::fetch::TileFetcher for GridServer {
        async fn fetch(
            &self,
            url: &url::Url,
        ) -> Result<bytes::Bytes, tuile_contracts::fetch::FetchError> {
            self.asked.lock().unwrap().push(url.to_string());
            if url.as_str() == "https://grids.example.org/datum.f32" {
                Ok(bytes::Bytes::from(50f32.to_le_bytes().repeat(4)))
            } else {
                Err(tuile_contracts::fetch::FetchError::NotFound(url.clone()))
            }
        }
    }

    /// A terrain above a national datum gives its grid: a model is made of
    /// it through the host's fetcher, the grid answering inside its box and
    /// the world geoid outside. Its heights are still not ellipsoidal as
    /// given, for a host that converts nothing.
    #[test]
    fn a_terrain_above_a_datum_is_made_ellipsoidal_by_its_grid() {
        let source = one_source(&format!(
            "{QUANTIZED}vertical_datum = \"EPSG:5720\"\n{DATUM_GRID}"
        ));
        let Ok(tuile_geoid::VerticalReference::Grid { epsg, source: grid }) =
            source.vertical_reference()
        else {
            panic!("a grid: {:?}", source.vertical_reference())
        };
        assert_eq!((epsg, grid.columns, grid.rows), (5720, 2, 2));
        assert_eq!(
            (grid.west, grid.north, grid.no_data),
            (2.0, 47.0, Some(-88.888))
        );
        assert!(source.ellipsoidal_heights().is_err());

        let server = std::sync::Arc::new(GridServer {
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let model =
            futures_executor::block_on(source.vertical_model(server.clone())).expect("model");
        assert_eq!(server.asked.lock().unwrap().len(), 1);
        assert!((model.ellipsoidal(3.0, 45.0, 1000.0) - 1050.0).abs() < 1e-9);
        let world = tuile_geoid::WorldGeoid::new();
        assert_eq!(model.offset(10.0, 45.0), world.undulation(10.0, 45.0));
    }

    /// EGM96 heights are made ellipsoidal with no grid and no download; a
    /// datum given with no grid has no model, and says why.
    #[test]
    fn egm96_needs_no_grid_and_another_datum_does() {
        let geoid = one_source(&format!("{QUANTIZED}vertical_datum = \"EPSG:5773\"\n"));
        assert_eq!(
            geoid.vertical_reference(),
            Ok(tuile_geoid::VerticalReference::Egm96)
        );
        let server = std::sync::Arc::new(GridServer {
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let model =
            futures_executor::block_on(geoid.vertical_model(server.clone())).expect("model");
        assert!(server.asked.lock().unwrap().is_empty(), "nothing fetched");
        // About 17 m at 0° 0° (NGA's test value nearby: 17.329 m).
        assert!((model.offset(0.0, 0.0) - 17.2).abs() < 0.5);

        let bare = one_source(&format!("{QUANTIZED}vertical_datum = \"EPSG:5720\"\n"));
        let refused = bare.vertical_reference().unwrap_err();
        assert!(refused.contains("vertical_grid"), "{refused}");
        let flat = one_source(&format!("{QUANTIZED}vertical_datum = \"ellipsoid\"\n"));
        assert_eq!(
            flat.vertical_reference(),
            Ok(tuile_geoid::VerticalReference::Ellipsoid)
        );
    }

    /// A grid is given only above a datum that needs one, and described as
    /// a grid can be: each refused by its field.
    #[test]
    fn a_vertical_grid_is_held_to_its_datum_and_its_layout() {
        let cases = [
            format!("{QUANTIZED}vertical_datum = \"ellipsoid\"\n{DATUM_GRID}"),
            format!("{QUANTIZED}vertical_datum = \"EPSG:5773\"\n{DATUM_GRID}"),
            format!(
                "{QUANTIZED}vertical_datum = \"EPSG:5720\"\n{}",
                DATUM_GRID.replace("columns = 2", "columns = 1")
            ),
            format!(
                "{QUANTIZED}vertical_datum = \"EPSG:5720\"\n{}",
                DATUM_GRID.replace("[2.0, 44.0", "[6.0, 44.0")
            ),
            // Dimensions whose bytes no address can count: refused when the
            // catalogue is read, nothing fetched or allocated.
            format!(
                "{QUANTIZED}vertical_datum = \"EPSG:5720\"\n{}",
                DATUM_GRID.replace("columns = 2", "columns = 9223372036854775807")
            ),
        ];
        for extra in &cases {
            assert_eq!(
                refusal_of(extra).field.as_deref(),
                Some("vertical_grid"),
                "{extra}"
            );
        }
        let badly = format!(
            "{QUANTIZED}vertical_datum = \"EPSG:5720\"\n{}",
            DATUM_GRID.replace("https://grids.example.org/datum.f32", "not a url")
        );
        assert_eq!(
            refusal_of(&badly).field.as_deref(),
            Some("vertical_grid.url")
        );
    }

    /// What the schema holds a source to, each refused by its field.
    #[test]
    fn each_field_is_held_to_the_schema() {
        let cases = [
            ("kind = \"vector\"\nreader = \"tile-template\"\n", "kind"),
            ("kind = \"imagery\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\nservice_version = \"1.2\"\nlayers = \"a\"\nformat = \"image/png\"\ncrs = 3857\n", "service_version"),
            ("kind = \"imagery\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\nservice_version = \"1.3.0\"\nformat = \"image/png\"\ncrs = 3857\n", "layers"),
            ("kind = \"imagery\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\nservice_version = \"1.3.0\"\nlayers = \"a\"\nformat = \"image/png\"\ncrs = 3857\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\n", "template"),
            ("kind = \"imagery\"\nreader = \"guess\"\n", "reader"),
            ("kind = \"imagery\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\n", "crs"),
            ("kind = \"terrain\"\nreader = \"quantized-mesh\"\nurl = \"https://t.example.org/layer.json\"\n", "vertical_datum"),
            ("kind = \"terrain\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\ncrs = 3857\nvertical_datum = \"ellipsoid\"\n", "elevation_encoding"),
            ("kind = \"imagery\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\ncrs = 3857\nelevation_encoding = \"terrarium\"\n", "elevation_encoding"),
            ("kind = \"imagery\"\nreader = \"quantized-mesh\"\nurl = \"https://t.example.org/layer.json\"\n", "kind"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\nsubdomains = [\"a\"]\n", "subdomains"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\nbbox = [10.0, 5.0, 20.0, 1.0]\n", "bbox"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\nzoom = [5, 2]\n", "zoom"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\nbody = \"pluto\"\n", "body"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\ndepicts = \"road-map\"\n", "depicts"),
            ("kind = \"imagery\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\ncrs = 3857\ndepicts = \"photo\"\n", "depicts"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\npermissions = { may_store = \"maybe\" }\n", "permissions.may_store"),
            ("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\ncapture = { grain = \"vintage\", datetime = \"2023\", end_datetime = \"2024\", documented_by = \"https://example.org\" }\n", "capture.datetime"),
        ];
        for (extra, field) in cases {
            assert_eq!(refusal_of(extra).field.as_deref(), Some(field), "{extra}");
        }
    }

    const SURVEY: &str = "kind = \"terrain\"\nreader = \"wms\"\nurl = \"https://m.example.org/wms\"\n\
         service_version = \"1.3.0\"\nlayers = \"dtm\"\nformat = \"image/x-bil;bits=32\"\ncrs = 4326\n\
         vertical_datum = \"EPSG:5773\"\n";

    /// **A survey is read from a map service as floats**: its heights
    /// drawn as 32-bit floats on the geographic grid, a no-data value its
    /// holes. Anything else said of it is refused at its field.
    #[test]
    fn a_survey_is_read_from_a_map_service_as_floats() {
        let survey = one_source(&format!(
            "{SURVEY}elevation_encoding = \"float32\"\nelevation_no_data = -9999.0\n"
        ));
        assert_eq!(
            survey.elevation_encoding,
            Some(crate::entry::ElevationEncoding::Float32)
        );
        assert_eq!(survey.elevation_no_data, Some(-9999.0));
        let cases: [(String, &str); 6] = [
            (SURVEY.to_owned(), "elevation_encoding"),
            (format!("{SURVEY}elevation_encoding = \"terrarium\"\n"), "elevation_encoding"),
            (
                format!("{}elevation_encoding = \"float32\"\n", SURVEY.replace("crs = 4326", "crs = 3857")),
                "elevation_encoding",
            ),
            (
                format!("{}elevation_encoding = \"float32\"\n", SURVEY.replace("x-bil;bits=32", "png")),
                "elevation_encoding",
            ),
            (
                "kind = \"terrain\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\n\
                 crs = 3857\nvertical_datum = \"ellipsoid\"\nelevation_encoding = \"float32\"\n"
                    .to_owned(),
                "elevation_encoding",
            ),
            (
                "kind = \"terrain\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\n\
                 crs = 3857\nvertical_datum = \"ellipsoid\"\nelevation_encoding = \"terrarium\"\nelevation_no_data = 0.0\n"
                    .to_owned(),
                "elevation_no_data",
            ),
        ];
        for (extra, field) in cases {
            assert_eq!(refusal_of(&extra).field.as_deref(), Some(field), "{extra}");
        }
    }

    const COVERAGE: &str =
        "kind = \"terrain\"\nreader = \"wcs\"\nurl = \"https://c.example.org/wcs\"\n\
         coverage = \"dtm\"\nformat = \"image/tiff\"\nvertical_datum = \"EPSG:5773\"\n";

    /// **A survey is read from a coverage service**, in either version,
    /// 2.0.1's axis labels its own or EPSG:4326's; anything else said of
    /// it is refused at its field.
    #[test]
    fn a_survey_is_read_from_a_coverage_service() {
        let survey = one_source(&format!(
            "{COVERAGE}service_version = \"2.0.1\"\nscale_axis_labels = [\"j\", \"i\"]\n\
             elevation_encoding = \"geotiff\"\nelevation_no_data = -9999.0\n"
        ));
        let crate::entry::Reader::Wcs(get) = &survey.reader else {
            panic!("{:?}", survey.reader)
        };
        assert_eq!(get.coverage, "dtm");
        assert_eq!(get.axes.latitude, "Lat");
        assert_eq!(get.scale_axes.longitude, "i");
        assert_eq!(
            survey.elevation_encoding,
            Some(crate::entry::ElevationEncoding::GeoTiff)
        );
        let cases: [(String, &str); 5] = [
            (format!("{COVERAGE}service_version = \"2.0.1\"\n"), "elevation_encoding"),
            (
                format!("{COVERAGE}service_version = \"1.1.1\"\nelevation_encoding = \"geotiff\"\n"),
                "service_version",
            ),
            (
                format!(
                    "{COVERAGE}service_version = \"1.0.0\"\naxis_labels = [\"y\", \"x\"]\n\
                     elevation_encoding = \"geotiff\"\n"
                ),
                "axis_labels",
            ),
            (
                format!("{}service_version = \"2.0.1\"\nelevation_encoding = \"geotiff\"\n", COVERAGE.replace("coverage = \"dtm\"\n", "")),
                "coverage",
            ),
            (
                format!("{COVERAGE}service_version = \"2.0.1\"\nelevation_encoding = \"geotiff\"\nlayers = \"a\"\n"),
                "layers",
            ),
        ];
        for (extra, field) in cases {
            assert_eq!(refusal_of(&extra).field.as_deref(), Some(field), "{extra}");
        }
    }

    /// **A coverage cut only on its projected grid is read there**, its
    /// axes by the labels given; one on a grid not read here is listed with
    /// what it needs.
    #[test]
    fn a_survey_is_read_from_a_coverage_on_a_projected_grid() {
        let projected = |crs: u32| {
            format!(
                "{COVERAGE}service_version = \"2.0.1\"\naxis_labels = [\"N\", \"E\"]\ncrs = {crs}\n\
                 elevation_encoding = \"geotiff\"\n"
            )
        };
        let grid = |source: &crate::entry::Source| -> Vec<crate::entry::Need> {
            source
                .needs()
                .into_iter()
                .filter(|n| matches!(n, crate::entry::Need::ProjectedGrid(_)))
                .collect()
        };
        let hessian = one_source(&projected(25832));
        let crate::entry::Reader::Wcs(get) = &hessian.reader else {
            panic!("{:?}", hessian.reader)
        };
        assert_eq!(get.crs, Some(25832));
        assert_eq!(
            (get.axes.latitude.as_str(), get.axes.longitude.as_str()),
            ("N", "E")
        );
        assert!(grid(&hessian).is_empty());
        let austrian = one_source(&projected(31287));
        assert_eq!(grid(&austrian), [crate::entry::Need::ProjectedGrid(31287)]);
        let centimetres = one_source(&format!("{}elevation_scale = 0.01\n", projected(25832)));
        assert_eq!(centimetres.elevation_scale, Some(0.01));
        for scale in ["0.0", "-1.0"] {
            let loaded = read(&format!(
                "schema_version = 1\n[[source]]\nid = \"example.one\"\nname = \"One\"\n\
                 licence = \"CC0-1.0\"\nattribution = \"x\"\n{}elevation_scale = {scale}\n",
                projected(25832)
            ));
            assert!(
                format!("{:?}", loaded.refusals).contains("elevation_scale"),
                "{:?}",
                loaded.refusals
            );
        }
        let geographic = one_source(&projected(4326));
        let crate::entry::Reader::Wcs(get) = &geographic.reader else {
            panic!("{:?}", geographic.reader)
        };
        assert_eq!(get.crs, None);
    }

    /// **A survey is read from its files named by their square**, with
    /// `{year}` from the index it lists them in; a template without its
    /// square, or naming a year without an index, is refused at its field.
    #[test]
    fn a_survey_is_read_from_files_named_by_their_square() {
        let grid = |template: &str, extra: &str| {
            format!(
                "kind = \"terrain\"\nreader = \"file-grid\"\ntemplate = \"{template}\"\ncrs = 25832\n\
                 square_size = 1000.0\nelevation_encoding = \"geotiff\"\nelevation_no_data = -9999.0\n\
                 vertical_datum = \"ellipsoid\"\n{extra}"
            )
        };
        let plain = one_source(&grid("https://f.example/dgm1/{e}_{n}.tif", ""));
        let crate::entry::Reader::FileGrid {
            crs,
            square_m,
            index,
            ..
        } = &plain.reader
        else {
            panic!("{:?}", plain.reader)
        };
        assert_eq!((*crs, *square_m, index.is_none()), (25832, 1000.0, true));
        assert!(plain.needs().is_empty(), "{:?}", plain.needs());
        let yearly = one_source(&grid(
            "https://f.example/tif/dgm1_{e}_{n}_{year}.tif",
            "url = \"https://f.example/tif/\"\n",
        ));
        assert!(matches!(
            &yearly.reader,
            crate::entry::Reader::FileGrid { index: Some(_), .. }
        ));
        let cases = [
            (grid("https://f.example/dgm1/{e}.tif", ""), "template"),
            (grid("https://f.example/{e}_{n}_{year}.tif", ""), "url"),
            (
                grid(
                    "https://f.example/{e}_{n}.tif",
                    "url = \"https://f.example/\"\n",
                ),
                "url",
            ),
            (
                grid("https://f.example/{e}_{n}.tif", "").replace("square_size = 1000.0\n", ""),
                "square_size",
            ),
        ];
        for (text, field) in cases {
            assert_eq!(refusal_of(&text).field.as_deref(), Some(field), "{text}");
        }
    }

    /// **A survey is read from a STAC collection's files** on a projected
    /// grid; one on a grid not read here is listed with what it needs.
    #[test]
    fn a_survey_is_read_from_a_stac_collections_files() {
        let stac = |crs: u32| {
            format!(
                "kind = \"terrain\"\nreader = \"stac\"\nurl = \"https://s.example.org/collections/dtm/items\"\n\
                 asset_suffix = \"_2_2056_5728.tif\"\ncrs = {crs}\nelevation_encoding = \"geotiff\"\n\
                 elevation_no_data = -9999.0\nvertical_datum = \"ellipsoid\"\n"
            )
        };
        let swiss = one_source(&stac(2056));
        let crate::entry::Reader::Stac {
            asset_suffix, crs, ..
        } = &swiss.reader
        else {
            panic!("{:?}", swiss.reader)
        };
        assert_eq!((asset_suffix.as_str(), *crs), ("_2_2056_5728.tif", 2056));
        assert!(swiss.needs().is_empty(), "{:?}", swiss.needs());
        let austrian = one_source(&stac(31287));
        assert_eq!(austrian.needs(), [crate::entry::Need::ProjectedGrid(31287)]);
        let bare = stac(2056).replace("asset_suffix = \"_2_2056_5728.tif\"\n", "");
        assert_eq!(refusal_of(&bare).field.as_deref(), Some("asset_suffix"));
    }

    /// A terrain made from height grids declares the steps along its tiles'
    /// sides, by level and with its sample spacing; unstated, it declares
    /// none and its reader's default applies. A quantized-mesh terrain's
    /// tiles have their own vertices: it declares none.
    #[test]
    fn a_terrain_made_from_grids_declares_its_tiles_steps() {
        const RELIEF: &str = "kind = \"terrain\"\nreader = \"tile-template\"\n\
             template = \"https://t.example.org/{z}/{x}/{y}.png\"\ncrs = 3857\n\
             elevation_encoding = \"terrarium\"\nvertical_datum = \"ellipsoid\"\n";
        assert_eq!(one_source(RELIEF).tile_steps, None);
        let every = one_source(&format!("{RELIEF}tile_steps = 128\n"));
        let steps = every.tile_steps.expect("declared");
        assert_eq!((steps.at(0), steps.at(20)), (128, 128));
        let by_level = one_source(&format!(
            "{RELIEF}tile_steps = {{ steps = 152, levels = [{{ from = 17, to = 18, steps = 200 }}], \
             sample_spacing_m = 0.5 }}\n"
        ));
        let steps = by_level.tile_steps.expect("declared");
        assert_eq!(steps.at(12), 152);
        assert_eq!(steps.at(17), 200);
        assert_eq!(steps.at(18), 152, "a level-18 tile holds 152 samples");
        assert_eq!(steps.at(19), 76);
        assert_eq!(steps.sample_spacing_m(), Some(0.5));
        // A survey is made from grids too: its coverage's samples.
        let survey = one_source(&format!(
            "{COVERAGE}service_version = \"2.0.1\"\nelevation_encoding = \"geotiff\"\n\
             tile_steps = {{ steps = 152, sample_spacing_m = 1.0 }}\n"
        ));
        assert_eq!(survey.tile_steps.expect("declared").at(12), 152);
        for bad in [
            format!("{RELIEF}tile_steps = 0\n"),
            format!("{RELIEF}tile_steps = 1000\n"),
            format!("{RELIEF}tile_steps = {{ sample_spacing_m = -2.0 }}\n"),
            format!("{RELIEF}tile_steps = {{ levels = [{{ from = 9, to = 3, steps = 8 }}] }}\n"),
            format!("{RELIEF}tile_steps = \"dense\"\n"),
            format!("{QUANTIZED}vertical_datum = \"ellipsoid\"\ntile_steps = 128\n"),
            "kind = \"imagery\"\nreader = \"tile-template\"\n\
             template = \"https://t.example.org/{z}/{x}/{y}.png\"\ncrs = 3857\ntile_steps = 64\n"
                .to_owned(),
        ] {
            assert_eq!(
                refusal_of(&bad).field.as_deref(),
                Some("tile_steps"),
                "{bad}"
            );
        }
    }

    /// A document of another schema version is refused whole; a second
    /// entry under an id keeps the first.
    #[test]
    fn a_document_is_refused_whole_only_for_its_head() {
        assert_eq!(
            Catalogue::read(b"schema_version = 2\n"),
            Err(DocumentError::Version {
                found: 2,
                expected: SCHEMA_VERSION
            })
        );
        assert!(matches!(
            Catalogue::read(b"{ not json"),
            Err(DocumentError::Syntax(_))
        ));
        assert!(matches!(
            Catalogue::read(b"schema = 1\n"),
            Err(DocumentError::Head(_))
        ));
        let twice = EXAMPLE.to_owned() + &EXAMPLE[EXAMPLE.find("[[source]]").unwrap()..];
        let loaded = read(&twice);
        assert_eq!(loaded.catalogue.sources().len(), 16);
        assert_eq!(loaded.refusals.len(), 16);
        assert_eq!(loaded.refusals[0].field.as_deref(), Some("id"));
    }

    /// What a server adds is kept, and a client reads it without a new
    /// schema version.
    #[test]
    fn a_source_says_what_drawing_it_needs() {
        use crate::entry::{Grid, Need, Reader};
        let catalogue = read(EXAMPLE).catalogue;
        let projected = catalogue.get("example.regional-ortho-projected").unwrap();
        let Reader::TileTemplate(reader) = &projected.reader else {
            panic!("a template")
        };
        assert_eq!(reader.grid, Grid::Projected(2154));
        assert_eq!(reader.tiling(&projected.coverage), None);
        assert_eq!(projected.needs(), vec![Need::ProjectedGrid(2154)]);
        assert_eq!(
            projected.needs()[0].to_string(),
            "projected tile matrix set (EPSG:2154)"
        );
        let cloud = catalogue.get("example.point-cloud").unwrap();
        assert_eq!(
            cloud.needs(),
            vec![Need::Content("pnts".to_owned()), Need::AddedToAccount]
        );
        assert_eq!(Need::AddedToAccount.to_string(), "not added to the account");
        let regional = catalogue.get("example.regional-ortho").unwrap();
        assert_eq!(regional.fallback.as_deref(), Some("example.aerial"));
        assert_eq!(
            regional.collection.as_deref(),
            Some("Example regional orthophotos")
        );
        assert!(regional.needs().is_empty());
        assert!(catalogue.get("example.aerial").unwrap().in_account);
    }

    /// A fallback naming no entry would leave the hole it is there to
    /// cover: the entry is refused, and the rest loads.
    #[test]
    fn a_fallback_names_an_entry_of_the_document() {
        // Only the first fallback, the regional orthophotos', is broken.
        let text = EXAMPLE.replacen(
            "fallback = \"example.aerial\"",
            "fallback = \"example.nowhere\"",
            1,
        );
        let loaded = read(&text);
        assert_eq!(loaded.catalogue.sources().len(), 15);
        let refusal = loaded
            .refusals
            .iter()
            .find(|r| r.entry == "example.regional-ortho")
            .unwrap();
        assert_eq!(refusal.field.as_deref(), Some("fallback"));
        let content = refusal_of("kind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/tileset.json\"\ncontent = [\"obj\"]\n");
        assert_eq!(content.field.as_deref(), Some("content"));
        let account = refusal_of("kind = \"imagery\"\nreader = \"tile-template\"\ntemplate = \"https://t.example.org/{z}/{x}/{y}\"\ncrs = 3857\nin_account = false\n");
        assert_eq!(account.field.as_deref(), Some("in_account"));
        let connector = read(
            "schema_version = 1\n[[source]]\nid = \"t.connected\"\nname = \"t\"\nkind = \"imagery\"\n\
             reader = \"connector\"\nconnector = \"some-service\"\nasset = 7\nin_account = false\n\
             licence = \"x\"\nattribution = \"t\"\n",
        );
        assert!(connector.refusals.is_empty(), "{:?}", connector.refusals);
        assert_eq!(
            connector.catalogue.get("t.connected").unwrap().needs(),
            vec![crate::entry::Need::AddedToAccount]
        );
    }

    #[test]
    fn a_vintage_is_asked_for_and_matched_by_its_capture() {
        use crate::date::Basis;
        use crate::entry::Reader;
        use crate::time::parse_period;
        let catalogue = read(EXAMPLE).catalogue;
        let archive = catalogue.get("example.ortho-archive").unwrap();
        let dates = archive.date.as_ref().unwrap();
        let choice = dates.choose(parse_period("2023").unwrap().start).unwrap();
        assert_eq!((choice.index, choice.basis), (1, Basis::Captured));
        assert_eq!(dates.vintages[1].label, "2021");
        assert!(dates.vintages[1].metadata.is_some());
        let Reader::TileTemplate(t) = archive.reader_for(choice.index) else {
            panic!("a template")
        };
        let at = tuile_contracts::raster::ImageryCoord {
            level: 7,
            x: 64,
            y: 44,
        };
        let url = t.template.url(at, &t.tiling(&archive.coverage).unwrap());
        assert!(url.contains("LAYER=ORTHO.2021&"), "{url}");
        let early = dates.choose(parse_period("2003").unwrap().start).unwrap();
        assert_eq!((early.index, early.basis), (0, Basis::Published));
    }

    #[test]
    fn a_layer_names_its_capture_footprints() {
        use crate::entry::{FootprintsAt, Kind, Reader};
        let catalogue = read(EXAMPLE).catalogue;
        let archive = catalogue.get("example.ortho-archive").unwrap();
        assert_eq!(
            archive.footprints.as_deref(),
            Some("example.ortho-footprints")
        );
        let footprints = catalogue.get("example.ortho-footprints").unwrap();
        assert_eq!(footprints.kind, Kind::Footprints);
        let Reader::Footprints(reader) = &footprints.reader else {
            panic!("a footprints reader")
        };
        assert!(matches!(reader.at, FootprintsAt::Service { .. }));
        assert_eq!(reader.date_property, "flown_on");
        let text = EXAMPLE.replace(
            "footprints = \"example.ortho-footprints\"",
            "footprints = \"example.aerial\"",
        );
        let loaded = read(&text);
        let refusal = loaded
            .refusals
            .iter()
            .find(|r| r.entry == "example.ortho-archive")
            .unwrap();
        assert_eq!(refusal.field.as_deref(), Some("footprints"));
        let two = refusal_of("kind = \"footprints\"\nreader = \"feature-service\"\ntemplate = \"https://f.example.org/?BBOX={bbox}&X={bbox}\"\ndate_property = \"d\"\n");
        assert_eq!(two.field.as_deref(), Some("template"));
        let undated = refusal_of(
            "kind = \"footprints\"\nreader = \"geojson\"\nurl = \"https://f.example.org/f.json\"\n",
        );
        assert_eq!(undated.field.as_deref(), Some("date_property"));
    }

    #[test]
    fn a_servers_fields_are_kept() {
        let text = "schema_version = 1\ngenerated_at = \"2026-12-20T10:00:00Z\"\n[[source]]\nid = \"example.kept\"\n\
                    name = \"Kept\"\nkind = \"tileset\"\nreader = \"3d-tiles\"\nurl = \"https://t.example.org/t.json\"\n\
                    licence = \"CC0-1.0\"\nattribution = \"x\"\nrevision = \"7\"\nretired_at = \"2027-01-01T00:00:00Z\"\n\
                    [source.store]\nbucket = \"tiles\"\nlevels = 12\n";
        let loaded = read(text);
        assert_eq!(loaded.refusals, []);
        let kept = loaded.catalogue.get("example.kept").unwrap();
        assert_eq!(kept.revision.as_deref(), Some("7"));
        assert!(kept.retired_at.is_some());
        assert_eq!(kept.store.as_ref().unwrap()["levels"], 12);
    }

    /// What changed between two catalogues, by id.
    #[test]
    fn changes_are_named_by_id() {
        let a = read(EXAMPLE).catalogue;
        let edited = EXAMPLE.replace("Example topographic map", "Renamed map");
        let b = read(&edited).catalogue;
        let changes = a.changes_to(&b);
        assert_eq!(changes.changed, ["example.topo"]);
        assert!(changes.added.is_empty() && changes.removed.is_empty());
        assert!(a.changes_to(&a).is_empty());
    }
}
