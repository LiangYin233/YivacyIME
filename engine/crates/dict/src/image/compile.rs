//! Streaming dictionary compiler producing the 17-section image layout.

use super::*;
use crate::prefix_index::{
    PREFIX_BLOCK_ROWS, PREFIX_NODE_SIZE, PrefixIndexSummary, PrefixNodeRecord,
    build_prefix_branches,
};
use crate::{DictionaryEntry, MemoryDictionary};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use yivacy_pinyin::{
    canonicalize_syllable, is_erased_spelling, is_pinyin_syllable, strip_code_separators,
};
use yivacy_types::{DictImageError, ErrorCode, YivacyError};

fn invalid_counts() -> YivacyError {
    corrupt(DictImageError::InvalidCounts)
}

/// Outcome of feeding one [`DictionaryEntry`] into [`DictionaryBuilder::push`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DictionaryInsertOutcome {
    Inserted,
    DuplicateMerged,
    Skipped,
}

/// Streaming dictionary compiler that interns syllables and deduplicates rows incrementally.
#[derive(Debug, Default)]
pub struct DictionaryBuilder {
    syllables: Vec<String>,
    syllable_to_id: HashMap<String, u16>,
    readings: BTreeMap<Vec<u16>, RowBucket>,
    literals: BTreeMap<String, RowBucket>,
}

impl DictionaryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, entry: DictionaryEntry) -> Result<DictionaryInsertOutcome, YivacyError> {
        self.push_inner(entry, true)
    }

    #[cfg(any(feature = "compiler", test))]
    pub(crate) fn push_normalized(
        &mut self,
        entry: DictionaryEntry,
    ) -> Result<DictionaryInsertOutcome, YivacyError> {
        self.push_inner(entry, false)
    }

    fn push_inner(
        &mut self,
        mut entry: DictionaryEntry,
        normalize: bool,
    ) -> Result<DictionaryInsertOutcome, YivacyError> {
        if entry.text.is_empty() {
            return Ok(DictionaryInsertOutcome::Skipped);
        }
        if !yivacy_types::is_valid_entry_text(&entry.text) {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let annotation = if normalize {
            entry
                .annotation
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        } else {
            entry.annotation
        };
        if normalize
            && let Some(annotation) = &annotation
            && !yivacy_types::is_valid_entry_text(annotation)
        {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        entry.weight = entry.weight.max(0);
        if !entry.syllables.is_empty() {
            let canonical = if normalize {
                entry
                    .syllables
                    .iter()
                    .map(|syllable| canonicalize_syllable(syllable))
                    .collect()
            } else {
                entry.syllables
            };
            if canonical.is_empty()
                || canonical.iter().any(|syllable| {
                    syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
                })
                || !canonical
                    .iter()
                    .any(|syllable| is_pinyin_syllable(syllable))
            {
                return Ok(DictionaryInsertOutcome::Skipped);
            }
            if entry.code.is_empty()
                || is_erased_spelling(&entry.code)
                || !code_matches_syllables(&entry.code, &canonical)
            {
                return Ok(DictionaryInsertOutcome::Skipped);
            }
            let mut ids = Vec::with_capacity(canonical.len());
            for syllable in canonical {
                ids.push(self.intern_syllable(syllable)?);
            }
            Ok(record_row_max(
                self.readings.entry(ids).or_default(),
                entry.text,
                entry.weight,
                annotation,
            ))
        } else {
            let code = if normalize {
                strip_code_separators(&entry.code)
            } else {
                entry.code
            };
            if code.is_empty() || is_erased_spelling(&code) {
                return Ok(DictionaryInsertOutcome::Skipped);
            }
            if code.chars().count() > u16::MAX as usize {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            Ok(record_row_max(
                self.literals.entry(code).or_default(),
                entry.text,
                entry.weight,
                annotation,
            ))
        }
    }

    pub(crate) fn compile_bytes(self) -> Result<Vec<u8>, YivacyError> {
        let mut bytes = Vec::new();
        self.write_image(&mut bytes)?;
        Ok(bytes)
    }

    /// Writes the compiled image and returns its candidate count.
    ///
    /// On error the caller must discard any partially written output.
    pub fn write_image(self, mut writer: impl Write) -> Result<usize, YivacyError> {
        let key_count = self.readings.len() + self.literals.len();
        if key_count > U24_MAX {
            return Err(invalid_counts());
        }

        let mut sorted_pairs: Vec<(String, u16)> = self
            .syllables
            .into_iter()
            .enumerate()
            .map(|(id, s)| (s, id as u16))
            .collect();
        sorted_pairs.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let mut remap = vec![0u16; sorted_pairs.len()];
        let mut syllables = Vec::with_capacity(sorted_pairs.len());
        for (new_id, (syllable, old_id)) in sorted_pairs.into_iter().enumerate() {
            remap[usize::from(old_id)] = new_id as u16;
            syllables.push(syllable);
        }
        drop(self.syllable_to_id);

        let mut keys = Vec::with_capacity(key_count);
        for (mut ids, rows) in self.readings {
            let mut code_len = 0usize;
            for id in &mut ids {
                let remapped = remap[usize::from(*id)];
                *id = remapped;
                code_len += syllables[usize::from(remapped)].len();
            }
            let mut code = String::with_capacity(code_len);
            for &id in &ids {
                code.push_str(&syllables[usize::from(id)]);
            }
            keys.push(CompiledKey {
                syllables: ids,
                code,
                rows: sorted_rows(rows),
            });
        }
        for (code, rows) in self.literals {
            keys.push(CompiledKey {
                syllables: Vec::new(),
                code,
                rows: sorted_rows(rows),
            });
        }
        keys.sort_by(|left, right| {
            left.code
                .cmp(&right.code)
                .then_with(|| left.syllables.cmp(&right.syllables))
        });

        let mut key_row_offsets = Vec::with_capacity(key_count + 1);
        key_row_offsets.push(0u32);
        let mut key_syllable_offsets = Vec::with_capacity(key_count + 1);
        key_syllable_offsets.push(0u32);
        let mut key_syllable_ids = Vec::new();
        let mut key_code_offsets = Vec::with_capacity(key_count + 1);
        key_code_offsets.push(0u32);
        let mut code_pool = Vec::new();
        let mut row_text_offsets = vec![0u32];
        let mut text_pool = Vec::new();
        let mut annotation_row_ids = Vec::new();
        let mut annotation_offsets = Vec::new();
        let mut annotation_pool = Vec::new();
        let mut row_weights = Vec::new();
        let mut key_uniform_unit_len = vec![0u8; key_count.div_ceil(8)];
        let mut prefix_nodes = Vec::new();
        let mut row_count = 0usize;
        let mut weight_stats = WeightStats::new();
        let mut spelling_builder = SyllableTrieBuilder::new();

        let mut current_block: Option<PendingPrefixBlock> = None;
        let mut block_row_count = 0usize;

        for (key_index, key) in keys.iter().enumerate() {
            let key_id = checked_u24(key_index)?;
            let key_max_weight = key.rows[0].1;

            if !key.syllables.is_empty() {
                key_syllable_ids.extend_from_slice(&key.syllables);
                spelling_builder.insert(&key.syllables, key_id, key_max_weight)?;
            }
            key_syllable_offsets
                .push(u32::try_from(key_syllable_ids.len()).map_err(|_| invalid_counts())?);

            append_pool_bytes(&mut code_pool, &mut key_code_offsets, key.code.as_bytes())?;
            let code_len = key.code.chars().count();
            if code_len > u16::MAX as usize {
                return Err(invalid_counts());
            }

            let mut first_unit_len = None;
            let mut uniform_len = true;

            for (text, weight, annotation) in &key.rows {
                append_pool_bytes(&mut text_pool, &mut row_text_offsets, text.as_bytes())?;
                if let Some(annotation) = annotation.as_deref() {
                    if annotation_offsets.is_empty() {
                        annotation_offsets.push(0u32);
                    }
                    annotation_row_ids
                        .push(u32::try_from(row_count).map_err(|_| invalid_counts())?);
                    append_pool_bytes(
                        &mut annotation_pool,
                        &mut annotation_offsets,
                        annotation.as_bytes(),
                    )?;
                }
                row_weights.push(*weight);
                weight_stats.add(*weight);

                let unit_len = yivacy_types::text_unit_len(text);
                match first_unit_len {
                    None => first_unit_len = Some(unit_len),
                    Some(first) => uniform_len &= unit_len == first,
                }

                let block = current_block.get_or_insert_with(|| PendingPrefixBlock {
                    first_key: key_index,
                    first_row: row_count,
                    end_key: key_index + 1,
                    last_row_end: row_count + 1,
                    summary: PrefixIndexSummary::default(),
                });
                block.end_key = key_index + 1;
                block.last_row_end = row_count + 1;
                block.summary.include_row(
                    yivacy_types::is_single_candidate_char(text),
                    unit_len,
                    code_len,
                    *weight,
                );
                row_count += 1;
                block_row_count += 1;
                if block_row_count == PREFIX_BLOCK_ROWS {
                    prefix_nodes.push(
                        current_block
                            .take()
                            .expect("prefix block contains 64 rows")
                            .finish(),
                    );
                    block_row_count = 0;
                }
            }
            if uniform_len {
                key_uniform_unit_len[key_index >> 3] |= 1u8 << (key_index & 7);
            }
            key_row_offsets.push(u32::try_from(row_count).map_err(|_| invalid_counts())?);
        }
        drop(keys);

        if let Some(block) = current_block {
            prefix_nodes.push(block.finish());
        }
        if !prefix_nodes.is_empty() {
            let leaf_end = prefix_nodes.len();
            build_prefix_branches(&mut prefix_nodes, 0, leaf_end);
        }

        let mut syllable_offsets = Vec::with_capacity(syllables.len() + 1);
        syllable_offsets.push(0u32);
        let mut syllable_pool = Vec::new();
        for syllable in &syllables {
            append_pool_bytes(
                &mut syllable_pool,
                &mut syllable_offsets,
                syllable.as_bytes(),
            )?;
        }
        drop(syllables);

        let spelling_trie = spelling_builder.finish()?;

        let section_lengths = [
            key_row_offsets.len() * 4,
            key_syllable_offsets.len() * 4,
            key_syllable_ids.len() * 2,
            syllable_offsets.len() * 4,
            syllable_pool.len(),
            key_code_offsets.len() * 4,
            code_pool.len(),
            row_text_offsets.len() * 4,
            text_pool.len(),
            row_weights.len() * 4,
            spelling_trie.nodes.len() * NODE_SIZE,
            spelling_trie.labels.len() * 2,
            annotation_row_ids.len() * 4,
            annotation_offsets.len() * 4,
            annotation_pool.len(),
            key_uniform_unit_len.len(),
            prefix_nodes.len() * PREFIX_NODE_SIZE,
        ];
        let mut total_size = DATA_START;
        for (index, &len) in section_lengths.iter().enumerate() {
            total_size = total_size.checked_add(len).ok_or_else(invalid_counts)?;
            if index + 1 < SECTION_COUNT {
                total_size = align_to_eight(total_size);
            }
        }
        if total_size > u32::MAX as usize {
            return Err(invalid_counts());
        }

        let mut header = [0; DATA_START];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        header[HEADER_TOTAL_WEIGHT_OFFSET..HEADER_TOTAL_WEIGHT_OFFSET + 8]
            .copy_from_slice(&weight_stats.total().to_le_bytes());
        header[HEADER_MIN_POS_WEIGHT_OFFSET..HEADER_MIN_POS_WEIGHT_OFFSET + 4]
            .copy_from_slice(&weight_stats.minimum_positive().to_le_bytes());
        let zero_count_u32 =
            u32::try_from(weight_stats.zero_count()).map_err(|_| invalid_counts())?;
        header[HEADER_ZERO_COUNT_OFFSET..HEADER_ZERO_COUNT_OFFSET + 4]
            .copy_from_slice(&zero_count_u32.to_le_bytes());

        for (index, len) in section_lengths.into_iter().enumerate() {
            write_u32(
                &mut header,
                HEADER_SIZE + index * SECTION_ENTRY_SIZE,
                len as u32,
            );
        }

        let mut emit = || -> io::Result<()> {
            writer.write_all(&header)?;
            write_le_section(&mut writer, &key_row_offsets, u32::to_le_bytes)?;
            write_le_section(&mut writer, &key_syllable_offsets, u32::to_le_bytes)?;
            write_le_section(&mut writer, &key_syllable_ids, u16::to_le_bytes)?;
            write_le_section(&mut writer, &syllable_offsets, u32::to_le_bytes)?;
            write_section_bytes(&mut writer, &syllable_pool)?;
            write_le_section(&mut writer, &key_code_offsets, u32::to_le_bytes)?;
            write_section_bytes(&mut writer, &code_pool)?;
            write_le_section(&mut writer, &row_text_offsets, u32::to_le_bytes)?;
            write_section_bytes(&mut writer, &text_pool)?;
            write_le_section(&mut writer, &row_weights, i32::to_le_bytes)?;
            write_le_section(&mut writer, &spelling_trie.nodes, |node| node)?;
            write_le_section(&mut writer, &spelling_trie.labels, u16::to_le_bytes)?;
            write_le_section(&mut writer, &annotation_row_ids, u32::to_le_bytes)?;
            write_le_section(&mut writer, &annotation_offsets, u32::to_le_bytes)?;
            write_section_bytes(&mut writer, &annotation_pool)?;
            write_section_bytes(&mut writer, &key_uniform_unit_len)?;
            for node in &prefix_nodes {
                writer.write_all(&node.encode())?;
            }
            writer.flush()
        };
        emit().map_err(|_| YivacyError::new(ErrorCode::Io))?;
        Ok(row_count)
    }

    pub fn build(self) -> Result<MemoryDictionary, YivacyError> {
        let bytes = self.compile_bytes()?;
        MemoryDictionary::from_bytes(bytes)
    }

    fn intern_syllable(&mut self, syllable: String) -> Result<u16, YivacyError> {
        if let Some(&id) = self.syllable_to_id.get(syllable.as_str()) {
            return Ok(id);
        }
        let id = u16::try_from(self.syllables.len()).map_err(|_| invalid_counts())?;
        self.syllable_to_id.insert(syllable.clone(), id);
        self.syllables.push(syllable);
        Ok(id)
    }
}

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let mut builder = DictionaryBuilder::new();
    for entry in entries {
        builder.push(entry)?;
    }
    builder.compile_bytes()
}

fn code_matches_syllables(code: &str, syllables: &[String]) -> bool {
    let mut rest = code;
    for syllable in syllables {
        let Some(tail) = rest.strip_prefix(syllable.as_str()) else {
            return false;
        };
        rest = tail;
    }
    rest.is_empty()
}

struct PendingPrefixBlock {
    first_key: usize,
    first_row: usize,
    end_key: usize,
    last_row_end: usize,
    summary: PrefixIndexSummary,
}

impl PendingPrefixBlock {
    fn finish(self) -> PrefixNodeRecord {
        PrefixNodeRecord {
            key_start: self.first_key as u32,
            key_end: self.end_key as u32,
            payload_a: self.first_row as u32,
            payload_b: self.last_row_end as u32,
            summary: self.summary,
            is_branch: false,
        }
    }
}

#[derive(Debug)]
struct RowRecord {
    weight: i32,
    annotation: Option<String>,
}

type RowBucket = BTreeMap<String, RowRecord>;

fn append_pool_bytes(
    pool: &mut Vec<u8>,
    offsets: &mut Vec<u32>,
    bytes: &[u8],
) -> Result<(), YivacyError> {
    let end = pool
        .len()
        .checked_add(bytes.len())
        .ok_or_else(invalid_counts)?;
    pool.extend_from_slice(bytes);
    offsets.push(u32::try_from(end).map_err(|_| invalid_counts())?);
    Ok(())
}

fn record_row_max(
    rows: &mut RowBucket,
    text: String,
    weight: i32,
    annotation: Option<String>,
) -> DictionaryInsertOutcome {
    match rows.entry(text) {
        Entry::Occupied(mut entry) => {
            let record = entry.get_mut();
            record.weight = record.weight.max(weight);
            if annotation.is_some() {
                record.annotation = match (record.annotation.take(), annotation) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (left, right) => left.or(right),
                };
            }
            DictionaryInsertOutcome::DuplicateMerged
        }
        Entry::Vacant(entry) => {
            entry.insert(RowRecord { weight, annotation });
            DictionaryInsertOutcome::Inserted
        }
    }
}

fn sorted_rows(rows: RowBucket) -> Vec<(String, i32, Option<String>)> {
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|(text, record)| (text, record.weight, record.annotation))
        .collect();
    rows.sort_by(
        |(left_text, left_weight, _), (right_text, right_weight, _)| {
            row_order(
                (*left_weight, left_text.as_bytes()),
                (*right_weight, right_text.as_bytes()),
            )
        },
    );
    rows
}

struct CompiledKey {
    syllables: Vec<u16>,
    code: String,
    rows: Vec<(String, i32, Option<String>)>,
}

struct RawNode {
    child_count: usize,
    terminal_id: Option<u32>,
    max_weight: i32,
}

struct BuiltTrie {
    nodes: Vec<[u8; NODE_SIZE]>,
    labels: Vec<u16>,
}

struct SyllableTrieBuilder {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
    child_by_parent_and_symbol: HashMap<(u32, u16), u32>,
}

impl SyllableTrieBuilder {
    fn new() -> Self {
        Self {
            nodes: vec![RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight: 0,
            }],
            parent_symbols: Vec::new(),
            child_by_parent_and_symbol: HashMap::new(),
        }
    }

    fn insert(
        &mut self,
        syllables: &[u16],
        key_id: u32,
        key_max_weight: i32,
    ) -> Result<(), YivacyError> {
        let mut node_id = 0u32;
        self.nodes[0].max_weight = self.nodes[0].max_weight.max(key_max_weight);
        for &syllable_id in syllables {
            let child = if let Some(&child) =
                self.child_by_parent_and_symbol.get(&(node_id, syllable_id))
            {
                child
            } else {
                let child = u32::try_from(self.nodes.len()).map_err(|_| invalid_counts())?;
                self.nodes[node_id as usize].child_count += 1;
                self.nodes.push(RawNode {
                    child_count: 0,
                    terminal_id: None,
                    max_weight: 0,
                });
                self.parent_symbols.push((node_id, syllable_id));
                self.child_by_parent_and_symbol
                    .insert((node_id, syllable_id), child);
                child
            };
            node_id = child;
            self.nodes[node_id as usize].max_weight =
                self.nodes[node_id as usize].max_weight.max(key_max_weight);
        }
        if self.nodes[node_id as usize].terminal_id.is_some() {
            return Err(invalid_counts());
        }
        self.nodes[node_id as usize].terminal_id = Some(key_id);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie, YivacyError> {
        drop(self.child_by_parent_and_symbol);
        compress_trie(&self.nodes, &self.parent_symbols)
    }
}

fn compress_trie(
    raw_nodes: &[RawNode],
    parent_symbols: &[(u32, u16)],
) -> Result<BuiltTrie, YivacyError> {
    let raw_count = raw_nodes.len();
    let mut child_offsets = Vec::with_capacity(raw_count + 1);
    child_offsets.push(0usize);
    for node in raw_nodes {
        let next = child_offsets
            .last()
            .copied()
            .unwrap_or(0)
            .checked_add(node.child_count)
            .ok_or_else(invalid_counts)?;
        child_offsets.push(next);
    }
    if child_offsets.last().copied() != Some(raw_count.saturating_sub(1)) {
        return Err(invalid_counts());
    }
    let mut child_cursors = child_offsets[..raw_count].to_vec();
    let mut children = vec![(0u16, 0u32); raw_count.saturating_sub(1)];
    for (index, &(parent, symbol)) in parent_symbols.iter().enumerate() {
        let slot = child_cursors[parent as usize];
        children[slot] = (
            symbol,
            u32::try_from(index + 1).map_err(|_| invalid_counts())?,
        );
        child_cursors[parent as usize] += 1;
    }
    for parent in 0..raw_count {
        let start = child_offsets[parent];
        let end = child_offsets[parent + 1];
        children[start..end].sort_unstable_by_key(|(symbol, _)| *symbol);
    }

    let mut queue = vec![0usize];
    let mut labels = Vec::new();
    let mut compact_nodes = vec![[0u8; NODE_SIZE]];
    write_u24(&mut compact_nodes[0], NODE_TERMINAL_OFFSET, EMPTY_ID);
    let mut direct = Vec::new();
    let mut parent_cursor = 0usize;
    while parent_cursor < queue.len() {
        let raw_parent = queue[parent_cursor];
        let children_start = queue.len();
        direct.clear();
        for slot in child_offsets[raw_parent]..child_offsets[raw_parent + 1] {
            let (first_symbol, first_child) = children[slot];
            let mut endpoint = first_child as usize;
            let mut label = vec![first_symbol];
            while label.len() < u8::MAX as usize
                && raw_nodes[endpoint].terminal_id.is_none()
                && raw_nodes[endpoint].child_count == 1
            {
                let (next_symbol, next_child) = children[child_offsets[endpoint]];
                label.push(next_symbol);
                endpoint = next_child as usize;
            }
            direct.push((endpoint, label));
        }

        let parent_node = &mut compact_nodes[parent_cursor];
        let children_count = direct.len();
        if children_start > U24_MAX || children_count > u16::MAX as usize {
            return Err(invalid_counts());
        }
        write_u24(parent_node, NODE_CHILD_START_OFFSET, children_start as u32);
        parent_node[NODE_CHILD_COUNT_OFFSET..NODE_LABEL_OFFSET]
            .copy_from_slice(&(children_count as u16).to_le_bytes());

        for (endpoint, label) in direct.drain(..) {
            queue.push(endpoint);
            let label_start = labels.len();
            let label_len = label.len();
            labels.extend(label);
            if label_start > U24_MAX || label_len > u8::MAX as usize {
                return Err(invalid_counts());
            }
            let raw_node = &raw_nodes[endpoint];
            let terminal = raw_node.terminal_id.unwrap_or(EMPTY_ID);
            if terminal != EMPTY_ID && terminal as usize > U24_MAX {
                return Err(invalid_counts());
            }
            let mut node = [0u8; NODE_SIZE];
            write_u24(&mut node, NODE_LABEL_OFFSET, label_start as u32);
            node[NODE_LABEL_LENGTH_OFFSET] = label_len as u8;
            write_u24(&mut node, NODE_TERMINAL_OFFSET, terminal);
            node[NODE_MAX_WEIGHT_OFFSET..NODE_SIZE]
                .copy_from_slice(&raw_node.max_weight.to_le_bytes());
            compact_nodes.push(node);
        }
        parent_cursor += 1;
    }
    compact_nodes[0][NODE_MAX_WEIGHT_OFFSET..NODE_SIZE]
        .copy_from_slice(&raw_nodes[0].max_weight.to_le_bytes());

    Ok(BuiltTrie {
        nodes: compact_nodes,
        labels,
    })
}

fn write_u24(output: &mut [u8], offset: usize, value: u32) {
    output[offset] = value as u8;
    output[offset + 1] = (value >> 8) as u8;
    output[offset + 2] = (value >> 16) as u8;
}

fn write_u32(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_section_bytes(output: &mut impl Write, data: &[u8]) -> io::Result<()> {
    output.write_all(data)?;
    write_padding(output, data.len())
}

fn write_le_section<T: Copy, const N: usize>(
    output: &mut impl Write,
    values: &[T],
    encode: impl Fn(T) -> [u8; N],
) -> io::Result<()> {
    for &value in values {
        output.write_all(&encode(value))?;
    }
    write_padding(output, values.len() * N)
}

fn write_padding(output: &mut impl Write, len: usize) -> io::Result<()> {
    output.write_all(&[0; 7][..align_to_eight(len) - len])
}
fn checked_u24(value: usize) -> Result<u32, YivacyError> {
    if value >= U24_MAX {
        return Err(invalid_counts());
    }
    Ok(value as u32)
}
