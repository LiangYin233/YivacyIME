//! Compiled dictionary image: layout, validation, queries and compiler.

mod backing;
mod compile;
mod dictionary;
mod format;
mod iter;
mod layout;
mod matches;
mod prefix_index;
mod search;
mod validate;
mod view;

pub use backing::DictionaryBacking;
pub use dictionary::MemoryDictionary;
pub use iter::{CodeIter, DictionaryEntryIter};
pub use matches::{PinyinCodeMatch, PinyinGraphMatchCache, SpellingCodeMatch};
pub use prefix_index::{PrefixIndexNode, PrefixIndexSummary, PrefixWordBounds};
pub use view::{new_entry_owner_id, DictionaryEntryView, EntryIdentity, SyllableIter};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use yivacy_pinyin::{flatten_code, is_erased_spelling, is_pinyin_syllable, PinyinGraph};
use yivacy_types::{ErrorCode, YivacyError};

use crate::DictionaryEntry;

/// Memory-maps a dictionary image file and validates it in place.
pub fn load_image_file(path: &Path) -> Result<MemoryDictionary, YivacyError> {
    let file = std::fs::File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let metadata = file
        .metadata()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    if metadata.len() < DATA_START as u64 {
        return Err(corrupt());
    }
    // SAFETY: the file handle stays alive while the read-only mapping is
    // created; the returned Arc-backed dictionary keeps the map alive for every
    // image view, and `from_backing` validates the mapped bytes before use.
    let mapping = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    MemoryDictionary::from_backing(Arc::new(MappedImageBacking::new(mapping)))
}

pub(crate) use backing::*;
pub(crate) use compile::*;
pub(crate) use dictionary::*;
pub(crate) use format::*;
pub(crate) use iter::*;
pub(crate) use layout::*;
pub(crate) use matches::*;
pub(crate) use prefix_index::LexicalPrefixIndex;
pub(crate) use view::*;
