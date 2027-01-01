// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's history: every run the bench has left in the store,
//! read and set one engine version against the next
//! (`docs/23-flight-bench.md`).
//!
//! A run is one `session.mcap` under
//! `runs/<half>/<relief>/<scenario>/<digest>/<version>/<run>/`, and it is
//! large: the pictures are in it. Nothing here downloads one. A run is told
//! finished, and its manifest and summary read, with three ranged reads of its
//! summary section ([`summary`]), over a store that is only ever read
//! ([`store`]).
//!
//! The pure halves — the ones a page compiled to wasm imports — are always
//! built; the reading of a store is behind the default `store` feature, which
//! brings the HTTP client a browser does not want.
//!
//! - [`key`]: where a run sits, and **which runs may be set against each
//!   other**. Only the interactive viewer records a session; the film records
//!   none by definition.
//! - [`align`]: two runs put on one axis by tape instant, never by frame
//!   number.
//! - [`compare`]: the five figures, their medians and spreads, and the
//!   statements a reader is owed when two runs are put side by side rather
//!   than differenced.
//! - [`wire`]: the answers the server sends and the page reads, in one place
//!   so the two cannot drift.
//! - [`summary`]: a session's footer, summary section and metadata records,
//!   parsed from bytes a caller fetched.
//! - [`sign`]: Signature Version 4 for those reads, no cloud SDK.
//! - [`store`]: the three read calls, over any S3-compatible endpoint.
//! - [`runs`]: the listing, one prefix listing per level of the key.
//! - [`session`]: a session's topics read by ranges, chunk by chunk.
//! - [`cache`]: what has been decoded, kept in memory under the run's own key.
//! - [`serve`]: the routes, and the binary that answers them.
//!
//! The page is Leptos compiled to wasm (`crates/tuile-bench-page`) and does
//! the comparison in the browser, from the answers of [`wire`]. The rules
//! above are imported by it rather than restated in another language, where
//! they would drift from the contract the checker writes.
//!
//! **This server checks no identity.** Who may reach it is decided in front of
//! the hostname, by the host's own access policy (`docs/23-flight-bench.md`
//! §8.1): nothing here reads a header, a cookie or a token, and nothing it
//! serves assumes a reader was named. A bench measurement is the project's own
//! and is not published, which is the deployment's business and not this
//! code's.

pub mod align;
#[cfg(feature = "store")]
pub mod cache;
pub mod compare;
pub mod key;
#[cfg(feature = "store")]
pub mod latest;
#[cfg(feature = "store")]
pub mod picture;
#[cfg(feature = "store")]
pub mod runs;
#[cfg(feature = "store")]
pub mod serve;
#[cfg(feature = "store")]
pub mod session;
#[cfg(feature = "store")]
pub mod sign;
#[cfg(feature = "store")]
pub mod store;
pub mod summary;
pub mod wire;
pub mod words;

pub use key::{comparable, Half, NotComparable, Relief, RunKey};
