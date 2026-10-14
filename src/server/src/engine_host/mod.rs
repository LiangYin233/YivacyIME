mod backend;
mod host;
mod view;

pub use backend::{Backend, BackendError, BackendOptions};
pub use host::{input_appends_to_composition, ConnectionId};

#[cfg(test)]
mod tests;
