// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A film made in a browser. Its artifacts — what every chunk needs, the
//! packs, the parts, the film — are kept in the origin's private file system
//! (`opfs::Opfs`, built for wasm32 only), under the keys a farm uses
//! ([`tuile_film::artifacts::Keys`]).
//!
//! The same files are read as a bucket (`objects`: `Opfs` as
//! `tuile_repository::Objects`), which is how a render reads its packs.
//!
//! The chunks a render reads are kept there too (`chunks::OpfsChunks`), as
//! a machine keeps them on its disk.
//!
//! Its parts are encoded by the browser's WebCodecs into the MP4 a farm's
//! part is (`webcodecs::Encoder`, wasm32 only), and rendered by the renderer
//! every host makes a film with, on the page's WebGPU device
//! (`part::render_part`). What a render keeps by key between two reloads —
//! the store's small objects, the source tiles a bake reads — is kept there
//! too (`kept::OpfsKept`).
//!
//! A host's page makes a film from a scene document with `film::start`:
//! baked and rendered there, every tile downloaded by the browser, the
//! render reading them in a tile store served over HTTP (`ranged::Ranged`).
//!
//! How many workers it runs on, and how that falls when a worker's GPU
//! gives out, is `crew`: arithmetic, built and tested on every target.
//!
//! Everything else here exists only in a browser: built for a machine, the
//! crate is that arithmetic alone.

pub mod crew;

#[cfg(target_arch = "wasm32")]
pub mod chunks;
#[cfg(target_arch = "wasm32")]
pub mod film;
#[cfg(target_arch = "wasm32")]
pub mod kept;
#[cfg(target_arch = "wasm32")]
pub mod objects;
#[cfg(target_arch = "wasm32")]
pub mod opfs;
#[cfg(target_arch = "wasm32")]
pub mod part;
#[cfg(target_arch = "wasm32")]
pub mod ranged;
#[cfg(target_arch = "wasm32")]
pub mod webcodecs;
