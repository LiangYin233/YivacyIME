//! The Yivacy input-method engine, as a library.
//!
//! This crate is the single public entry point of `src/engine`. It owns the
//! algorithm itself — ranking, segmentation, dictionaries and profiles through
//! `yivacy-runtime` and the crates beneath it — the set of live input
//! `Session`s, and the projection of internal snapshots onto the engine wire
//! contract defined in `yivacy-ipc`.
//!
//! Every other crate under `src/engine` is an implementation detail of this
//! one: a front end depends on `yivacy-engine` (plus `yivacy-ipc`) and never on
//! `yivacy-runtime`, `yivacy-dict`, `yivacy-pack`, or any other inner crate.
//! The product-owned data layout and the pack container that a front end
//! legitimately needs are re-exported here as [`yivacy_data`] and
//! [`yivacy_pack`] instead of being depended on directly.
//!
//! It is platform-neutral by design: no Windows API, no socket, no thread, no
//! process management. A front end owns all of that and calls into
//! [`Backend`], which is the only entry point a host needs — it composes the
//! data root, the dictionary and the learning store, and answers validated
//! `yivacy_ipc::engine` requests one at a time.
//!
//! Boundaries:
//!
//! - No dependency on the Windows TSF bridge (`yivacy-tsf`) and none on the
//!   server process (`yivacy-server`): the product's process and platform
//!   concerns stay out of the algorithm.
//! - Internal model types (`Snapshot`, `Action`) never leave this crate; they
//!   are projected onto the `SessionView`/`EngineAction` mirrors instead.
//! - Diagnostics never contain pre-edit text, candidate text, or document
//!   content: only ids, counts, codes, and build strings.

pub mod backend;
pub mod host;
pub mod view;

pub use backend::{Backend, BackendError, BackendOptions};
pub use host::{ConnectionId, EngineHost};

/// Shared layout and versioned runtime configuration for product-owned data.
///
/// Re-exported so a front end manages product data through the engine rather
/// than linking the inner `yivacy-data` package directly.
pub use yivacy_data;

/// The versioned `.yvp` container and its defensive section validation.
///
/// Re-exported so a front end reads and writes packs through the engine rather
/// than linking the inner `yivacy-pack` package directly.
pub use yivacy_pack;

#[cfg(test)]
mod tests;
