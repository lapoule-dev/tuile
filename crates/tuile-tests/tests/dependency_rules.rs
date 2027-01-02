// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! What the workspace's crates may depend on, read from their manifests.
//!
//! The engine's rule is that **no trunk crate names a connector**. A
//! connector speaks one service's own protocol and names that service — the
//! single exception to the project's naming rule — and the connectors are
//! extracted into a repository of their own. A trunk crate that names one
//! cannot be built without it, so the extraction stops at that line, and the
//! engine has learnt which service it draws.
//!
//! This is the same kind of guard that has kept `tuile-core` free of wgpu and
//! axum: a constraint a machine checks, not one a reader remembers. Three
//! separate leaks of exactly this kind were found in one evening — a named
//! provider asked "is there a tile here?" from the globe and from the tile
//! store, and the wasm transport implementing a connector's own HTTP trait —
//! and the fourth would have come back without this.
//!
//! A source is configured by **inversion**: the core states the traits
//! ([`tuile_core::fetch::TileFetcher`], `ImageryProvider`), a catalogue lists
//! sources as data, and a composition root — which exists to choose
//! implementations, and is listed below by name — is the one place that
//! knows an implementation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The connectors: a crate that speaks one service's own protocol and is
/// named after it.
///
/// **Adding a connector is one line here.** The national orthophotography
/// services are expected to grow into a list of their own.
const CONNECTORS: &[&str] = &["tuile-bing", "tuile-cesium-ion"];

/// The crates that may name a connector, each for a reason: a composition
/// root exists to choose implementations, and an application is the root of
/// its own wiring.
///
/// Nothing is added here to make a build pass. A trunk crate that wants a
/// connector wants an abstraction it has not got.
const COMPOSITION_ROOTS: &[(&str, &str)] = &[
    (
        "tuile-catalogue-sources",
        "the composition root: it turns a catalogue's entries into a globe's \
         sources, and naming the implementations is its whole job",
    ),
    (
        "tuile-tests",
        "the workspace's one test binary: it links every crate, connectors \
         included, to compile their tests",
    ),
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

/// The dependency kinds under a table: normal, dev, build, and the same
/// three under each `[target.…]`.
fn kinds(manifest: &toml::Table, with_dev: bool) -> Vec<String> {
    let wanted: &[&str] = if with_dev {
        &["dependencies", "dev-dependencies", "build-dependencies"]
    } else {
        &["dependencies", "build-dependencies"]
    };
    let mut out = Vec::new();
    let mut from_table = |value: Option<&toml::Value>| {
        if let Some(table) = value.and_then(toml::Value::as_table) {
            out.extend(table.keys().cloned());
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

/// Every workspace crate `path` declares, with `with_dev` deciding whether
/// its dev-dependencies count.
///
/// A crate's **own** dev-dependencies count: a trunk crate whose *tests*
/// need a connector cannot be built and tested on its own either, and that
/// is how a connector's test fixtures came to be read from two trunk
/// crates. A dependency's dev-dependencies do not: nothing builds them to
/// build it.
fn declared(root: &Path, path: &str, with_dev: bool) -> Vec<String> {
    kinds(
        &read_manifest(&root.join(path).join("Cargo.toml")),
        with_dev,
    )
}

/// Whether `name` is allowed to reach a connector, and why.
fn is_root(name: &str, path: &str) -> bool {
    // A connector may know another connector; an example is a program,
    // which is a root of its own.
    CONNECTORS.contains(&name)
        || path.starts_with("examples/")
        || COMPOSITION_ROOTS.iter().any(|(root, _)| *root == name)
}

/// The chain by which `from` reaches a connector, if it does: the crates
/// it goes through, the connector last. `None` when it reaches none.
///
/// Follows the graph, not one manifest: a trunk crate that picked up a
/// connector through another **trunk** crate would be just as unbuildable
/// without it, and reads just as innocent in its own manifest.
///
/// The walk stops at a composition root. A root is where implementations
/// are chosen, and a program built on another program reaches through it by
/// design — the terminal viewer is the windowed one with another face, and
/// what the windowed one wires is not the engine's business. What the walk
/// does catch is a connector laundered through a crate that is *not* a
/// root, which is the leak a manifest read on its own misses.
fn reaches_a_connector(
    root: &Path,
    members: &BTreeMap<String, String>,
    from: &str,
) -> Option<Vec<String>> {
    let mut seen: Vec<String> = vec![from.to_owned()];
    // Breadth first, each crate remembering how it was reached, so what a
    // failure prints is the chain to fix and not a name in isolation.
    let mut queue: Vec<Vec<String>> = vec![vec![from.to_owned()]];
    while let Some(chain) = queue.pop() {
        let at = chain.last().expect("a chain has an end").clone();
        let Some(path) = members.get(&at) else {
            continue;
        };
        // A root chooses implementations: what it reaches is its own.
        if at != from && is_root(&at, path) {
            continue;
        }
        for dependency in declared(root, path, at == from) {
            if !members.contains_key(&dependency) || seen.contains(&dependency) {
                continue;
            }
            let mut next = chain.clone();
            next.push(dependency.clone());
            if CONNECTORS.contains(&dependency.as_str()) {
                return Some(next);
            }
            seen.push(dependency);
            queue.push(next);
        }
    }
    None
}

/// No crate of the trunk reaches a connector: not as a dependency, not as a
/// dev-dependency, and not through another crate.
///
/// What a failure says is what to do about it: the abstraction the trunk
/// crate wants belongs in the core, and the implementation belongs behind a
/// composition root.
#[test]
fn no_trunk_crate_reaches_a_connector() {
    let root = workspace_root();
    let members = members(&root);
    let faults: Vec<String> = members
        .iter()
        .filter(|(name, path)| !is_root(name, path))
        .filter_map(|(name, _)| {
            reaches_a_connector(&root, &members, name).map(|chain| chain.join(" → "))
        })
        .collect();
    assert!(
        faults.is_empty(),
        "a trunk crate reaches a connector, and so cannot be built without it:\n  {}\n\n\
         The core depends on no concrete source: it states the traits, a \
         catalogue lists sources as data, and a composition root chooses the \
         implementations. Move the abstraction down into tuile-core and the \
         implementation behind a root; do not add the crate to \
         COMPOSITION_ROOTS to make this pass.",
        faults.join("\n  ")
    );
}

/// Every name in the two lists is a crate of this workspace: a list that
/// has outlived what it names excuses a dependency nobody meant to allow.
#[test]
fn the_lists_name_crates_that_exist() {
    let members = members(&workspace_root());
    for name in CONNECTORS {
        assert!(members.contains_key(*name), "no such connector: {name}");
    }
    for (name, why) in COMPOSITION_ROOTS {
        assert!(
            members.contains_key(*name),
            "no such composition root: {name}"
        );
        assert!(!why.trim().is_empty(), "{name} is allowed for no reason");
    }
}

/// The content formats: a crate or a third-party library that reads one
/// concrete encoding of tile content.
///
/// **Adding a format is one line here**, and the line is what keeps the core
/// out of it. These are not connectors — they speak a published standard, not
/// one service's protocol — but they are governed by the same rule for the
/// same reason: a crate that names one cannot be built without it.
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

/// **`tuile-core` names no content format, as a dependency or through
/// another crate.**
///
/// The core hard-depended on four of them. It decoded glb, b3dm and pnts
/// itself, which made the set of formats this engine can read a property of
/// the engine: a host could not add one, could not leave one out, and every
/// consumer of the core — a wasm build, a server, a host's own renderer —
/// linked a glTF reader whether or not it would ever see a glTF.
///
/// It states [`tuile_core::content::ContentCodec`] now, and a host registers
/// the formats it wants. What a failure of this test means: the abstraction
/// is in the wrong place. The vocabulary a decode produces belongs in the
/// core; reading a format belongs in the crate named for that format.
///
/// The core's **own** dev-dependencies count, as they do above: the core's
/// tests drive a session with a fixture codec of their own, and a format
/// crate among them would be a format crate the core cannot be tested
/// without — which is how the tests of traversal, selection and the budget
/// came to need a glTF reader to produce bytes they asserted nothing about.
#[test]
fn the_core_reaches_no_content_format() {
    let root = workspace_root();
    let members = members(&root);
    assert!(members.contains_key("tuile-core"), "tuile-core is a member");

    // Follows the graph, not one manifest: a format laundered through
    // another crate of the core's graph would be just as unbuildable
    // without it, and reads just as innocent in the core's own manifest.
    let mut seen: Vec<String> = vec!["tuile-core".to_owned()];
    let mut queue: Vec<Vec<String>> = vec![vec!["tuile-core".to_owned()]];
    let mut faults: Vec<String> = Vec::new();
    while let Some(chain) = queue.pop() {
        let at = chain.last().expect("a chain has an end").clone();
        let at_path = match members.get(&at) {
            Some(p) => p.clone(),
            // Not a workspace member: a third-party library, already
            // checked as a dependency name below.
            None => continue,
        };
        for dependency in declared(&root, &at_path, at == "tuile-core") {
            if FORMATS.contains(&dependency.as_str()) {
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
    assert!(
        faults.is_empty(),
        "tuile-core reaches a content format, and so cannot be built without it:\n  {}\n\n\
         The core reads no format: it states `ContentCodec`, a host registers \
         the codecs it wants, and the crate named for a format is where that \
         format is read. Move the vocabulary into the core and the reading \
         into the format's crate; do not add the format to this test to make \
         it pass.",
        faults.join("\n  ")
    );
}

/// Every format named above is a crate of this workspace or a dependency
/// some crate of it declares: a list that has outlived what it names
/// excuses a dependency nobody meant to allow.
#[test]
fn the_format_list_names_crates_that_are_depended_on() {
    let root = workspace_root();
    let members = members(&root);
    let mut declared_anywhere: Vec<String> = Vec::new();
    for path in members.values() {
        declared_anywhere.extend(declared(&root, path, true));
    }
    for name in FORMATS {
        assert!(
            members.contains_key(*name) || declared_anywhere.iter().any(|d| d == name),
            "no crate depends on the format {name}: the list has outlived it"
        );
    }
}
