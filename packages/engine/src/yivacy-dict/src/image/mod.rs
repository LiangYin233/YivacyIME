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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use yivacy_pinyin::{flatten_code, is_erased_spelling, is_pinyin_syllable, PinyinGraph};
use yivacy_types::{ErrorCode, YivacyError};

use crate::DictionaryEntry;

pub(crate) use backing::*;
pub(crate) use compile::*;
pub(crate) use dictionary::*;
pub(crate) use format::*;
pub(crate) use iter::*;
pub(crate) use layout::*;
pub(crate) use matches::*;
pub(crate) use prefix_index::LexicalPrefixIndex;
pub(crate) use view::*;
