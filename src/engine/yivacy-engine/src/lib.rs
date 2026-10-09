//! Algorithm backend process for the Yivacy IME.
//!
//! This process owns every algorithm crate (`yivacy-runtime`, `yivacy-pack`,
//! dictionaries, profiles) and every live input `Session`. The Windows TSF
//! bridge talks to it over the engine channel defined in `yivacy-ipc`, so an
//! algorithm change is applied by rebuilding and restarting this process only.
//!
//! Boundaries:
//!
//! - This crate never depends on `yivacy-tsf` and never loads a TSF service.
//! - All commands arrive as validated `yivacy_ipc::engine` values; internal
//!   model types (`Snapshot`, `Action`) never cross the process boundary.
//! - Diagnostics never contain pre-edit text, candidate text, or document
//!   content: only ids, counts, codes, and build strings.

pub mod host;
pub mod view;

#[cfg(windows)]
pub mod server;

pub use host::EngineHost;
#[cfg(windows)]
pub use server::{serve, ServerError, ServerOptions};
