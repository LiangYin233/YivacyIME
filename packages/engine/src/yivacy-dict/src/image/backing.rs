//! Shared ownership of the bytes an image is read through.

pub trait DictionaryBacking: Send + Sync {
    fn as_bytes(&self) -> &[u8];
}

pub(crate) struct OwnedBacking(pub(crate) Vec<u8>);

impl DictionaryBacking for OwnedBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Read-only memory-mapped dictionary image file.
pub(crate) struct MappedImageBacking(memmap2::Mmap);

impl MappedImageBacking {
    pub(crate) fn new(mapping: memmap2::Mmap) -> Self {
        Self(mapping)
    }
}

impl DictionaryBacking for MappedImageBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
