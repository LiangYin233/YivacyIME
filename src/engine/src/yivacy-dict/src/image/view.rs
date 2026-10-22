//! Borrowed entry views and their stable identity.

use super::*;

static NEXT_ENTRY_OWNER_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_entry_owner_id() -> u64 {
    NEXT_ENTRY_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EntryIdentity {
    pub owner_id: u64,
    pub row_id: u32,
}

#[derive(Clone, Copy)]
enum EntryViewSource<'a> {
    Image {
        dictionary: &'a MemoryDictionary,
        key_id: u32,
        row_id: u32,
    },
    Owned {
        entry: &'a DictionaryEntry,
        identity: EntryIdentity,
    },
}

#[derive(Clone, Copy)]
pub struct DictionaryEntryView<'a> {
    source: EntryViewSource<'a>,
}

impl DictionaryEntry {
    pub fn view(&self, identity: EntryIdentity) -> DictionaryEntryView<'_> {
        DictionaryEntryView {
            source: EntryViewSource::Owned {
                entry: self,
                identity,
            },
        }
    }
}

impl<'a> DictionaryEntryView<'a> {
    pub(crate) fn from_image(dictionary: &'a MemoryDictionary, key_id: u32, row_id: u32) -> Self {
        Self {
            source: EntryViewSource::Image {
                dictionary,
                key_id,
                row_id,
            },
        }
    }

    pub fn identity(self) -> EntryIdentity {
        match self.source {
            EntryViewSource::Image {
                dictionary, row_id, ..
            } => EntryIdentity {
                owner_id: dictionary.owner_id,
                row_id,
            },
            EntryViewSource::Owned { identity, .. } => identity,
        }
    }

    pub fn key_id(self) -> Option<u32> {
        match self.source {
            EntryViewSource::Image { key_id, .. } => Some(key_id),
            EntryViewSource::Owned { .. } => None,
        }
    }

    pub fn text(self) -> &'a str {
        match self.source {
            EntryViewSource::Image {
                dictionary, row_id, ..
            } => dictionary.row_text(row_id as usize),
            EntryViewSource::Owned { entry, .. } => entry.text.as_str(),
        }
    }

    pub fn code(self) -> &'a str {
        match self.source {
            EntryViewSource::Image {
                dictionary, key_id, ..
            } => dictionary.key_code(key_id),
            EntryViewSource::Owned { entry, .. } => entry.code.as_str(),
        }
    }

    pub fn syllables(self) -> SyllableIter<'a> {
        match self.source {
            EntryViewSource::Image {
                dictionary, key_id, ..
            } => dictionary.key_syllables(key_id),
            EntryViewSource::Owned { entry, .. } => SyllableIter {
                source: SyllableIterSource::Owned(entry.syllables.iter()),
                next: 0,
                end: entry.syllables.len(),
            },
        }
    }

    pub fn weight(self) -> i32 {
        match self.source {
            EntryViewSource::Image {
                dictionary, row_id, ..
            } => dictionary.row_weight(row_id as usize),
            EntryViewSource::Owned { entry, .. } => entry.weight,
        }
    }

    pub fn reading_is_authoritative(self) -> bool {
        match self.source {
            EntryViewSource::Image {
                dictionary, key_id, ..
            } => dictionary.key_is_authoritative(key_id),
            EntryViewSource::Owned { entry, .. } => entry.reading_is_authoritative,
        }
    }

    pub fn to_owned(self) -> DictionaryEntry {
        let syllables: Vec<String> = self.syllables().map(str::to_owned).collect();
        DictionaryEntry {
            text: self.text().to_owned(),
            code: self.code().to_owned(),
            syllables,
            reading_is_authoritative: self.reading_is_authoritative(),
            weight: self.weight(),
        }
    }
}

pub struct SyllableIter<'a> {
    pub(crate) source: SyllableIterSource<'a>,
    pub(crate) next: usize,
    pub(crate) end: usize,
}

pub(crate) enum SyllableIterSource<'a> {
    Image(&'a MemoryDictionary),
    Owned(std::slice::Iter<'a, String>),
}

impl<'a> Iterator for SyllableIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        match self.source {
            SyllableIterSource::Image(dictionary) => {
                let syllable_id = dictionary.key_syllable_id(self.next);
                self.next += 1;
                Some(dictionary.syllable_text(syllable_id as usize))
            }
            SyllableIterSource::Owned(ref mut iterator) => {
                let syllable = iterator.next()?;
                self.next += 1;
                Some(syllable.as_str())
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for SyllableIter<'_> {}
