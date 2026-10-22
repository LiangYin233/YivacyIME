//! Compiled dictionary image: layout, validation, queries and compiler.

mod backing;
mod compile;
mod dictionary;
mod format;
mod iter;
mod layout;
mod matches;
mod search;
mod validate;
mod view;

pub use backing::DictionaryBacking;
pub use dictionary::MemoryDictionary;
pub use iter::{CodePrefixMatch, CodePrefixMatches, DictionaryEntryIter};
pub use matches::{PinyinCodeMatch, PinyinGraphMatchCache, SpellingCodeMatch};
pub use view::{new_entry_owner_id, DictionaryEntryView, EntryIdentity, SyllableIter};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crc32fast::hash;
use yivacy_pinyin::{for_each_abbreviation_prefix, PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16};
use yivacy_types::{ErrorCode, YivacyError};

use crate::{
    flatten_code, is_erased_spelling, is_pinyin_syllable, DictionaryEntry, GroupedDictionaryRows,
};

pub(crate) use backing::*;
pub(crate) use compile::*;
pub(crate) use dictionary::*;
pub(crate) use format::*;
pub(crate) use iter::*;
pub(crate) use layout::*;
pub(crate) use matches::*;
pub(crate) use view::*;
