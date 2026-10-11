//! The Yivacy input-method engine, as a library.
//!
//! This crate is the single public entry point of `src/engine`. It owns the
//! algorithm itself — ranking, segmentation, dictionaries and profiles through
//! `yivacy-runtime` and the crates beneath it — the set of live input
//! `Session`s, and the projection of internal snapshots onto the engine wire
//! contract defined in `yivacy-ipc`.
//!
//! The engine is a *managed state*, not a service to look up. A front end holds
//! exactly one [`Backend`]: it builds it with [`Backend::open`], drives it with
//! [`Backend::handle`], reads it with [`Backend::status`], and releases it with
//! [`Backend::shutdown`]. There is no registry and no ambient lookup, so
//! ownership, thread affinity and teardown are all checked by the compiler; and
//! because a restart is cheap, reconfiguring the engine means replacing the
//! value rather than mutating it in place.
//!
//! Every other crate under `src/engine/src/` is an implementation detail of
//! this one: a front end depends on `yivacy-engine` (plus `yivacy-ipc`) and
//! never on `yivacy-runtime`, `yivacy-dict`, `yivacy-pack`, or any other inner
//! crate. The product data layout and the pack container a front end
//! legitimately touches are published as the curated [`data`] and [`pack`]
//! modules instead of as whole inner crates.
//!
//! It is platform-neutral by design: no Windows API, no socket, no thread, no
//! process management. A front end owns all of that and calls into [`Backend`],
//! which composes the data root, the dictionary and the learning store, and
//! answers validated `yivacy_ipc::engine` requests one at a time.
//!
//! Boundaries:
//!
//! - No dependency on the Windows TSF bridge (`yivacy-tsf`) and none on the
//!   server process (`yivacy-server`): the product's process and platform
//!   concerns stay out of the algorithm.
//! - The session host and the wire projection are private modules, and
//!   [`Backend`] is the only type a front end may drive: a front end cannot
//!   bypass the managed state and reach a session directly.
//! - Internal model types (`Snapshot`, `Action`) never leave this crate; they
//!   are projected onto the `SessionView`/`EngineAction` mirrors instead.
//! - Diagnostics never contain pre-edit text, candidate text, or document
//!   content: only ids, counts, codes, and build strings.

mod backend;
mod host;
mod view;

pub use backend::{Backend, BackendError, BackendOptions, EngineShutdown, LearningDrain};
pub use host::ConnectionId;

/// Product-owned data layout and its versioned runtime configuration.
///
/// A curated re-export rather than the whole inner `yivacy-data` crate: a front
/// end manages its data through these items, so refactoring the crate beneath
/// them cannot break it.
pub mod data {
    pub use yivacy_data::{DataError, DataRoot, RuntimeConfig};
}

/// The versioned `.yvp` container, as far as a front end may touch it.
///
/// Curated the same way: a front end reads a pack to list a dictionary and
/// writes one to install it, and nothing else about the container is its
/// business.
pub mod pack {
    pub use yivacy_pack::{decode_for_profile, write_atomic_for_profile};
}

#[cfg(test)]
mod tests;
