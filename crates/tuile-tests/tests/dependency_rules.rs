// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the workspace's crates may depend on, read from their manifests.
//!
//! The engine **depends on no concrete source**. What a source is
//! (`TileFetcher`, `ImageryProvider`, `TerrainSource`, `Sources`) is stated by
//! `tuile-contracts`, which depends on no crate of this workspace, and the
//! implementations live in a repository of their own,
//! <https://github.com/lapoule-dev/tuile-sources>, which depends on the
//! contracts and, for the sources that mesh or drape, on the engine. A
//! dependency the other way round would be a cycle between the two
//! repositories, and would put two engines in one graph.
//!
//! The engine **reads no content format** either. It states what a codec is
//! (`tuile_core::content::ContentCodec`); the crates that implement it are
//! part of the sources and live in the same repository as they do.
//!
//! This is the same kind of guard that has kept `tuile-core` free of wgpu and
//! axum: a constraint a machine checks, not one a reader remembers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The crates of `tuile-sources`.
///
/// **A crate added there is one line here.**
const SOURCES: &[&str] = &[
    "tuile-bing",
    "tuile-catalogue-sources",
    "tuile-cesium-ion",
    "tuile-raster",
    "tuile-raster-bake",
    "tuile-relief",
    "tuile-tile-server",
];

/// What reads one concrete encoding of tile content: the codecs of
/// `tuile-sources`, and the third-party libraries they decode with. A host
/// registers the codecs it wants; nothing of the engine is built with one.
///
/// **Adding a format is one line here.** Nothing in this repository can tell
/// a misspelt name from an absent one: put the crate in a manifest and watch
/// these rules fail before trusting a new line.
const FORMATS: &[&str] = &[
    // Binary glTF.
    "gltf",
    "tuile-gltf",
    // The legacy (3D Tiles 1.0) containers.
    "tuile-b3dm",
    "tuile-pnts",
    // The compressed gaussian-splat container, carried by a glTF extension.
    "tuile-spz",
    // The compressed-geometry decoder a glTF extension carries.
    "draco-core",
];

/// One manifest, parsed. What it says on failure names the file: this test
/// walks a list of paths, and "no such file" without one says nothing.
fn read_manifest(path: &Path) -> toml::Table {
    let said = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path)
        .map_err(|e| said(&e))
        .expect("a manifest is read");
    toml::from_str(&text)
        .map_err(|e| said(&e))
        .expect("a manifest parses")
}

/// The workspace root, from this crate's place in it.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the workspace root is two above crates/tuile-tests")
        .to_path_buf()
}

/// Every workspace member: its name, and the path it is a member under.
fn members(root: &Path) -> BTreeMap<String, String> {
    let manifest = read_manifest(&root.join("Cargo.toml"));
    let listed = manifest["workspace"]["members"]
        .as_array()
        .expect("workspace.members is a list");
    let mut out = BTreeMap::new();
    for member in listed {
        let path = member.as_str().expect("a member is a path").to_owned();
        let parsed = read_manifest(&root.join(&path).join("Cargo.toml"));
        let name = parsed["package"]["name"]
            .as_str()
            .expect("a crate has a name")
            .to_owned();
        out.insert(name, path);
    }
    out
}

/// The crates a dependency table names, each by its package.
fn names(table: &toml::Table) -> impl Iterator<Item = String> + '_ {
    table.iter().map(|(key, value)| {
        value
            .get("package")
            .and_then(toml::Value::as_str)
            .unwrap_or(key)
            .to_owned()
    })
}

/// The crates a manifest depends on: normal and build dependencies, its dev
/// dependencies too when `with_dev`, and the same under each `[target.…]`. A
/// renamed dependency is named by its package, not by the key it is written
/// under, so a rename cannot smuggle a crate past these rules.
fn kinds(manifest: &toml::Table, with_dev: bool) -> Vec<String> {
    let wanted: &[&str] = if with_dev {
        &["dependencies", "dev-dependencies", "build-dependencies"]
    } else {
        &["dependencies", "build-dependencies"]
    };
    let mut out = Vec::new();
    let mut from_table = |value: Option<&toml::Value>| {
        if let Some(table) = value.and_then(toml::Value::as_table) {
            out.extend(names(table));
        }
    };
    for kind in wanted {
        from_table(manifest.get(*kind));
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for per_target in targets.values() {
            for kind in wanted {
                from_table(per_target.get(*kind));
            }
        }
    }
    out
}

/// Every workspace crate `path` declares, with `with_dev` deciding whether its
/// dev-dependencies count.
///
/// A crate's **own** dev-dependencies count: a crate whose *tests* need
/// something cannot be built and tested without it either. A dependency's
/// dev-dependencies do not: nothing builds them to build it.
fn declared(root: &Path, path: &str, with_dev: bool) -> Vec<String> {
    kinds(
        &read_manifest(&root.join(path).join("Cargo.toml")),
        with_dev,
    )
}

/// Every manifest line of the engine that names one of `banned`: the root
/// manifest's shared table, where a git dependency would be declared, and
/// every member's dependencies, dev-dependencies and build dependencies.
fn manifest_faults(root: &Path, banned: &[&str]) -> Vec<String> {
    let mut faults = Vec::new();
    let workspace = read_manifest(&root.join("Cargo.toml"));
    if let Some(shared) = workspace["workspace"]["dependencies"].as_table() {
        faults.extend(
            names(shared)
                .filter(|name| banned.contains(&name.as_str()))
                .map(|name| format!("[workspace.dependencies] → {name}")),
        );
    }
    for (name, path) in members(root) {
        let manifest = read_manifest(&root.join(&path).join("Cargo.toml"));
        faults.extend(
            kinds(&manifest, true)
                .iter()
                .filter(|dependency| banned.contains(&dependency.as_str()))
                .map(|dependency| format!("{name} → {dependency}")),
        );
    }
    faults
}

/// No crate of the engine depends on a crate that left it: not as a
/// dependency, a build dependency or a dev-dependency.
#[test]
fn no_crate_of_the_engine_depends_on_a_source() {
    let faults = manifest_faults(&workspace_root(), SOURCES);
    assert!(
        faults.is_empty(),
        "the engine depends on a source:\n  {}\n\n\
         State the trait the engine needs in tuile-contracts and implement it in \
         tuile-sources, which depends on the engine and never the reverse.",
        faults.join("\n  ")
    );
}

/// A name in the list that is a crate of this workspace again has come back:
/// the list, or the crate, is wrong.
#[test]
fn the_sources_are_not_members() {
    let members = members(&workspace_root());
    for name in SOURCES {
        assert!(!members.contains_key(*name), "{name} is a member again");
    }
}

/// **No crate of the engine depends on a content format**, its tests and
/// examples included: an engine whose tests need a codec is one that cannot
/// be tested without it.
///
/// What a failure means: the vocabulary a decode produces belongs in the
/// core; reading a format belongs in the format's crate, in `tuile-sources`.
/// A test of the engine drives a session with a fixture codec of its own.
#[test]
fn no_crate_of_the_engine_depends_on_a_format() {
    let faults = manifest_faults(&workspace_root(), FORMATS);
    assert!(
        faults.is_empty(),
        "the engine depends on a content format:\n  {}\n\n\
         Do not take the format off this list to make it pass.",
        faults.join("\n  ")
    );
}

#[test]
fn the_formats_are_not_members() {
    let members = members(&workspace_root());
    for name in FORMATS {
        assert!(!members.contains_key(*name), "{name} is a member again");
    }
}

/// **Nothing the engine builds holds a source or a format**, however it got
/// there: the manifests above say what is declared, the lockfile says what
/// arrives through another crate.
#[test]
fn the_resolved_graph_holds_no_source_and_no_format() {
    let lock = read_manifest(&workspace_root().join("Cargo.lock"));
    let packages: Vec<&str> = lock["package"]
        .as_array()
        .expect("the lockfile lists packages")
        .iter()
        .filter_map(|package| package["name"].as_str())
        .collect();
    assert!(
        packages.contains(&"tuile-core"),
        "the lockfile read is not the engine's"
    );
    let arrived: Vec<&str> = packages
        .into_iter()
        .filter(|name| SOURCES.contains(name) || FORMATS.contains(name))
        .collect();
    assert!(
        arrived.is_empty(),
        "the engine's graph holds {arrived:?}: `cargo tree -i <name>` says by which way"
    );
}

/// The chains from `from` to any crate `forbidden` names, followed through
/// the workspace's crates: a dependency laundered through another crate of the
/// graph is as unbuildable without it, and reads just as innocent in the
/// first manifest. `from`'s own dev-dependencies count, no other crate's.
fn chains_to(root: &Path, from: &str, forbidden: &[&str]) -> Vec<String> {
    let members = members(root);
    assert!(members.contains_key(from), "{from} is a member");
    let mut seen: Vec<String> = vec![from.to_owned()];
    let mut queue: Vec<Vec<String>> = vec![vec![from.to_owned()]];
    let mut faults: Vec<String> = Vec::new();
    while let Some(chain) = queue.pop() {
        let at = chain.last().expect("a chain has an end").clone();
        let at_path = match members.get(&at) {
            Some(p) => p.clone(),
            // Not a workspace member: a third-party library, already
            // checked as a dependency name below.
            None => continue,
        };
        for dependency in declared(root, &at_path, at == from) {
            if forbidden.contains(&dependency.as_str()) {
                let mut chain = chain.clone();
                chain.push(dependency);
                faults.push(chain.join(" → "));
                continue;
            }
            if !members.contains_key(&dependency) || seen.contains(&dependency) {
                continue;
            }
            seen.push(dependency.clone());
            let mut next = chain.clone();
            next.push(dependency);
            queue.push(next);
        }
    }
    faults.sort();
    faults
}

/// **The contracts are a leaf of the workspace**: `tuile-contracts` depends on
/// no other crate of it, normal, build or dev, on any target.
///
/// A host or a source that depends on it compiles it and nothing else, and
/// that is what lets it live in the engine's repository at no cost: the unit
/// of compilation is the crate, not the repository. One engine crate named
/// for one convenient type, and every one of them compiles the engine again,
/// with everything still building.
///
/// A `tuile-` name that is not a member counts too: it is a crate of the
/// project that depends on these contracts, or will.
#[test]
fn the_contracts_are_a_leaf() {
    let root = workspace_root();
    let members = members(&root);
    let path = members
        .get("tuile-contracts")
        .expect("tuile-contracts is a member");
    let workspace = read_manifest(&root.join("Cargo.toml"));
    // A dependency inherited with `workspace = true` may be renamed in the
    // root's table, where its package is said.
    let package = |name: &str| {
        workspace["workspace"]["dependencies"]
            .get(name)
            .and_then(|shared| shared.get("package"))
            .and_then(toml::Value::as_str)
            .unwrap_or(name)
            .to_owned()
    };
    let faults: Vec<String> = declared(&root, path, true)
        .iter()
        .map(|dependency| package(dependency))
        .filter(|dependency| members.contains_key(dependency) || dependency.starts_with("tuile-"))
        .collect();
    assert!(
        faults.is_empty(),
        "tuile-contracts is not a leaf, it depends on {faults:?}\n\n\
         Move what the contract mentions into it, or keep what needs that \
         crate where that crate is.",
    );
}

/// What the sources that neither mesh nor drape build on reaches no engine:
/// the catalogue is read by a connector, and a connector compiles the
/// contracts and the catalogue, not the traversal.
#[test]
fn the_catalogue_reaches_no_engine() {
    let faults = chains_to(
        &workspace_root(),
        "tuile-catalogue",
        &["tuile-core", "tuile-terrain", "tuile-planetary"],
    );
    assert!(
        faults.is_empty(),
        "tuile-catalogue reaches the engine:\n  {}",
        faults.join("\n  ")
    );
}

/// The libraries that read the files a relief survey publishes. The readers
/// are `tuile-relief`, a source: the ground the engine meshes is handed to it
/// through `TerrainSource`, already a quantized mesh.
///
/// `tuile-geoid` reads datum grids with one of them and is not among the
/// crates held to this.
const SURVEY_FORMATS: &[&str] = &["tiff"];

#[test]
fn the_ground_reads_no_survey_file() {
    let root = workspace_root();
    let mut faults = Vec::new();
    for from in ["tuile-contracts", "tuile-core", "tuile-terrain"] {
        faults.extend(chains_to(&root, from, SURVEY_FORMATS));
    }
    assert!(
        faults.is_empty(),
        "a survey's file is read inside the engine:\n  {}",
        faults.join("\n  ")
    );
}

/// The leading crate name of `text`.
fn crate_name(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(text.len());
    &text[..end]
}

/// The crates of this project a script or a workflow selects by name:
/// `-p x`, `--package x` and nextest's `package(x)`.
fn selected(text: &str) -> Vec<String> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '=' | '['))
        .filter(|word| !word.is_empty())
        .collect();
    let after_flag = words
        .windows(2)
        .filter(|pair| matches!(pair[0], "-p" | "--package"))
        .map(|pair| pair[1]);
    let in_filter = text.split("package(").skip(1);
    after_flag
        .chain(in_filter)
        .map(crate_name)
        .filter(|name| name.starts_with("tuile"))
        .map(str::to_owned)
        .collect()
}

/// Every file under `directory`.
fn files(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("a directory is listed") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            files(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// **Every crate a workflow, a script or the site names is a member.**
///
/// These lists are written by hand, and cargo only reads one when its job
/// runs: a crate that moves away stays named until a job, possibly one no
/// pull request runs, says `did not match any packages`.
#[test]
fn every_crate_named_by_hand_is_a_member() {
    let root = workspace_root();
    let members = members(&root);
    let mut paths = Vec::new();
    for directory in [".github", ".config", "scripts"] {
        files(&root.join(directory), &mut paths);
    }
    let mut named: Vec<(PathBuf, String)> = Vec::new();
    for path in paths {
        // A compiled script beside its source is not text.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        named.extend(selected(&text).into_iter().map(|n| (path.clone(), n)));
    }
    // The site's rustdoc selection: each quoted name.
    let documented = root.join("site/scripts/documented.json");
    let text = std::fs::read_to_string(&documented).expect("the site's list is read");
    named.extend(
        text.split('"')
            .filter(|s| s.starts_with("tuile") && crate_name(s) == *s)
            .map(|s| (documented.clone(), s.to_owned())),
    );
    assert!(
        !named.is_empty(),
        "no crate name was found: nothing checked"
    );

    let mut faults: Vec<String> = named
        .into_iter()
        .filter(|(_, name)| !members.contains_key(name))
        .map(|(path, name)| {
            let path = path.strip_prefix(&root).unwrap_or(&path);
            format!("{} → {name}", path.display())
        })
        .collect();
    faults.sort();
    faults.dedup();
    assert!(
        faults.is_empty(),
        "a crate that is not a member of the workspace is named:\n  {}",
        faults.join("\n  ")
    );
}
