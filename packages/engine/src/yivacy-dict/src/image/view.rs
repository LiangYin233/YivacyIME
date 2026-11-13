//! Borrowed entry views over a mapped dictionary image and their stable identity.

use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EntryIdentity {
    pub owner_id: u64,
    pub row_id: u32,
}

#[derive(Clone, Copy)]
pub struct DictionaryEntryView<'a> {
    dictionary: &'a MemoryDictionary,
    key_id: u32,
    row_id: u32,
}

impl<'a> DictionaryEntryView<'a> {
    pub(crate) fn from_image(dictionary: &'a MemoryDictionary, key_id: u32, row_id: u32) -> Self {
        Self {
            dictionary,
            key_id,
            row_id,
        }
    }

    pub fn identity(self) -> EntryIdentity {
        EntryIdentity {
            owner_id: self.dictionary.owner_id,
            row_id: self.row_id,
        }
    }

    pub fn text(self) -> &'a str {
        self.dictionary.row_text(self.row_id as usize)
    }

    pub fn code(self) -> &'a str {
        self.dictionary.key_code(self.key_id)
    }

    pub fn syllables(self) -> SyllableIter<'a> {
        self.dictionary.key_syllables(self.key_id)
    }

    pub fn weight(self) -> i32 {
        self.dictionary.row_weight(self.row_id as usize)
    }

    pub fn reading_is_authoritative(self) -> bool {
        self.dictionary.key_is_authoritative(self.key_id)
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
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) next: usize,
    pub(crate) end: usize,
}

impl<'a> Iterator for SyllableIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        let syllable_id = self.dictionary.key_syllable_id(self.next);
        self.next += 1;
        Some(self.dictionary.syllable_text(syllable_id as usize))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for SyllableIter<'_> {}
