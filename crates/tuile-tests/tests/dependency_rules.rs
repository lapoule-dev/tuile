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
        "tuile-bake",
        "a bake's root: it opens the stores and builds the providers a pack \
         is baked from",
    ),
    (
        "tuile-bench",
        "a tool that mirrors a service's own tiles, by name",
    ),
    (
        "tuile-viewer",
        "an application: it wires the sources its windows and its page draw",
    ),
    (
        "tuile-film-render",
        "an application: it wires the sources a film is rendered from",
    ),
    (
        "tuile-film-native",
        "an application: the desktop film's wiring",
    ),
    (
        "tuile-tests",
        "the workspace's one test binary: it links every crate, connectors \
         included, to compile their tests",
    ),
];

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
    let text = std::fs::read_to_string(root.join("Cargo.toml")).expect("the workspace manifest");
    let manifest: toml::Value = text.parse().expect("the workspace manifest parses");
    let listed = manifest["workspace"]["members"]
        .as_array()
        .expect("workspace.members is a list");
    let mut out = BTreeMap::new();
    for member in listed {
        let path = member.as_str().expect("a member is a path").to_owned();
        let crate_manifest = root.join(&path).join("Cargo.toml");
        let text = std::fs::read_to_string(&crate_manifest)
            .unwrap_or_else(|e| panic!("{}: {e}", crate_manifest.display()));
        let parsed: toml::Value = text
            .parse()
            .unwrap_or_else(|e| panic!("{}: {e}", crate_manifest.display()));
        let name = parsed["package"]["name"]
            .as_str()
            .expect("a crate has a name")
            .to_owned();
        out.insert(name, path);
    }
    out
}

/// Every crate `path`'s manifest declares as a dependency, of any kind:
/// normal, dev, build, and those under a `[target.…]` table. A dev
/// dependency counts — a trunk crate whose *tests* need a connector cannot
/// be built on its own either, and that is how a connector's test fixtures
/// came to be read from two trunk crates.
fn declared(root: &Path, path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root.join(path).join("Cargo.toml")).expect("a manifest");
    let manifest: toml::Value = text.parse().expect("a manifest parses");
    let mut out = Vec::new();
    let mut from_table = |value: Option<&toml::Value>| {
        if let Some(table) = value.and_then(toml::Value::as_table) {
            out.extend(table.keys().cloned());
        }
    };
    for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
        from_table(manifest.get(kind));
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for (_, per_target) in targets {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                from_table(per_target.get(kind));
            }
        }
    }
    out
}

/// No crate of the trunk names a connector: not as a dependency, not as a
/// dev-dependency.
///
/// What a failure says is what to do about it: the abstraction the trunk
/// crate wants belongs in the core, and the implementation belongs behind a
/// composition root.
#[test]
fn no_trunk_crate_names_a_connector() {
    let root = workspace_root();
    let members = members(&root);
    let mut faults = Vec::new();
    for (name, path) in &members {
        // A connector may know another connector; an example is a program,
        // which is a root of its own.
        if CONNECTORS.contains(&name.as_str()) || path.starts_with("examples/") {
            continue;
        }
        if COMPOSITION_ROOTS.iter().any(|(root, _)| root == name) {
            continue;
        }
        for dependency in declared(&root, path) {
            if CONNECTORS.contains(&dependency.as_str()) {
                faults.push(format!("{name} names {dependency}"));
            }
        }
    }
    assert!(
        faults.is_empty(),
        "a trunk crate names a connector, and so cannot be built without it:\n  {}\n\n\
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
