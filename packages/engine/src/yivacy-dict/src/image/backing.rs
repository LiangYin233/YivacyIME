//! Shared ownership of the bytes an image is read through.

use super::*;

pub trait DictionaryBacking: Send + Sync {
    fn as_bytes(&self) -> &[u8];
}

pub(crate) struct OwnedBacking(Arc<[u8]>);

impl OwnedBacking {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes.into())
    }
}

impl DictionaryBacking for OwnedBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
