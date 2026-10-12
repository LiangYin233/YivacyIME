//! Optional Named Pipe transport used by the Windows engine server.
//!
//! The wire contracts remain available without this feature; platform hosts
//! that need pipe I/O opt into this re-export explicitly.

pub use yivacy_winpipe::*;

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(transport);
}
