// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight bench's history: every run the bench has left in the store,
//! read and set one engine version against the next
//! (`docs/23-flight-bench.md`).
//!
//! A run is one `session.mcap` under
//! `runs/<scene>/<digest>/<mode>/<variant>/<version>/<run>/`, and it is large:
//! the pictures are in it. Nothing here downloads one. A run is told finished,
//! and its manifest and summary read, with three ranged reads of its summary
//! section ([`summary`]), over a store that is only ever read ([`store`]).
//!
//! - [`key`]: where a run sits, and **which runs may be set against each
//!   other** — the rule that a film run and a viewer run never are.
//! - [`summary`]: a session's footer, summary section and metadata records,
//!   parsed from bytes a caller fetched.
//! - [`sign`]: Signature Version 4 for those reads, no cloud SDK.
//! - [`store`]: the three read calls, over any S3-compatible endpoint.
//! - [`runs`]: the listing, one prefix listing per level of the key.
//!
//! The page itself is rendered on the server and sent as HTML: the reading of
//! a session happens here whatever the page is made of, so the page imports
//! these rules rather than restating them in another language, where they
//! would drift from the contract the checker writes.

pub mod key;
pub mod runs;
pub mod sign;
pub mod store;
pub mod summary;

pub use key::{comparable, Mode, NotComparable, RunKey, Variant};
