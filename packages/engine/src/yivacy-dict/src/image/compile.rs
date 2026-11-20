//! Compiles normalized dictionary rows into the 14-section image layout.

use super::*;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use yivacy_pinyin::{
    canonicalize_syllable, is_erased_spelling, is_pinyin_syllable, strip_code_separators,
};
use yivacy_types::{ErrorCode, YivacyError};

use crate::DictionaryEntry;

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let keys = canonicalize(entries)?;
    if keys.len() > U24_MAX {
        return Err(corrupt());
    }

    let syllables: Vec<String> = keys
        .iter()
        .flat_map(|key| key.syllables.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let syllable_ids: HashMap<&str, u16> = syllables
        .iter()
        .enumerate()
        .map(|(index, syllable)| {
            u16::try_from(index)
                .map(|id| (syllable.as_str(), id))
                .map_err(|_| corrupt())
        })
        .collect::<Result<_, _>>()?;

    let mut key_row_offsets = vec![0u32];
    let mut key_syllable_offsets = vec![0u32];
    let mut key_syllable_ids = Vec::new();
    let mut key_code_offsets = vec![0u32];
    let mut code_pool = Vec::new();
    let mut row_text_offsets = vec![0u32];
    let mut text_pool = Vec::new();
    let mut row_annotation_offsets = vec![0u32];
    let mut annotation_pool = Vec::new();
    let mut row_weights = Vec::new();
    let mut row_count = 0usize;
    let mut spelling_builder = SyllableTrieBuilder::new();
    let mut ids_buf = Vec::new();

    for (key_index, key) in keys.iter().enumerate() {
        let key_id = checked_u24(key_index)?;
        let key_max_weight = key.rows[0].1;

        if !key.syllables.is_empty() {
            ids_buf.clear();
            ids_buf.extend(
                key.syllables
                    .iter()
                    .map(|syllable| syllable_ids[syllable.as_str()]),
            );
            key_syllable_ids.extend_from_slice(&ids_buf);
            spelling_builder.insert(&ids_buf, key_id, key_max_weight)?;
        }
        key_syllable_offsets.push(u32::try_from(key_syllable_ids.len()).map_err(|_| corrupt())?);

        let code_end = code_pool
            .len()
            .checked_add(key.code.len())
            .ok_or_else(corrupt)?;
        code_pool.extend_from_slice(key.code.as_bytes());
        key_code_offsets.push(u32::try_from(code_end).map_err(|_| corrupt())?);

        for (text, weight, annotation) in &key.rows {
            append_pool_bytes(&mut text_pool, &mut row_text_offsets, text.as_bytes())?;
            append_pool_bytes(
                &mut annotation_pool,
                &mut row_annotation_offsets,
                annotation.as_deref().unwrap_or("").as_bytes(),
            )?;
            row_weights.push(*weight);
            row_count += 1;
        }
        key_row_offsets.push(u32::try_from(row_count).map_err(|_| corrupt())?);
    }

    let mut syllable_offsets = vec![0u32];
    let mut syllable_pool = Vec::new();
    for syllable in &syllables {
        let end = syllable_pool
            .len()
            .checked_add(syllable.len())
            .ok_or_else(corrupt)?;
        syllable_pool.extend_from_slice(syllable.as_bytes());
        syllable_offsets.push(u32::try_from(end).map_err(|_| corrupt())?);
    }

    let spelling_trie = spelling_builder.finish()?;

    let mut output = vec![0u8; DATA_START];
    output[..HEADER_SIZE].copy_from_slice(MAGIC);

    write_le_section(
        &mut output,
        section::KEY_ROW_OFFSETS,
        &key_row_offsets,
        u32::to_le_bytes,
    )?;
    write_le_section(
        &mut output,
        section::KEY_SYLLABLE_OFFSETS,
        &key_syllable_offsets,
        u32::to_le_bytes,
    )?;
    write_le_section(
        &mut output,
        section::KEY_SYLLABLE_IDS,
        &key_syllable_ids,
        u16::to_le_bytes,
    )?;
    write_le_section(
        &mut output,
        section::SYLLABLE_OFFSETS,
        &syllable_offsets,
        u32::to_le_bytes,
    )?;
    write_section_bytes(&mut output, section::SYLLABLE_POOL, &syllable_pool)?;
    write_le_section(
        &mut output,
        section::KEY_CODE_OFFSETS,
        &key_code_offsets,
        u32::to_le_bytes,
    )?;
    write_section_bytes(&mut output, section::CODE_POOL, &code_pool)?;
    write_le_section(
        &mut output,
        section::ROW_TEXT_OFFSETS,
        &row_text_offsets,
        u32::to_le_bytes,
    )?;
    write_section_bytes(&mut output, section::TEXT_POOL, &text_pool)?;
    write_le_section(
        &mut output,
        section::ROW_WEIGHTS,
        &row_weights,
        i32::to_le_bytes,
    )?;
    write_section(&mut output, section::SPELLING_NODES, |buf| {
        for node in &spelling_trie.nodes {
            buf.extend_from_slice(node);
        }
    })?;
    write_le_section(
        &mut output,
        section::SPELLING_LABELS,
        &spelling_trie.labels,
        u16::to_le_bytes,
    )?;
    write_le_section(
        &mut output,
        section::ROW_ANNOTATION_OFFSETS,
        &row_annotation_offsets,
        u32::to_le_bytes,
    )?;
    write_section_bytes(&mut output, section::ANNOTATION_POOL, &annotation_pool)?;

    Ok(output)
}

struct RowAccumulator {
    total_weight: i64,
    count: u32,
    annotation: Option<String>,
}

type RowBucket = BTreeMap<String, RowAccumulator>;

fn canonicalize(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<CompiledKey>, YivacyError> {
    let mut readings = BTreeMap::<Vec<String>, RowBucket>::new();
    let mut literals = BTreeMap::<String, RowBucket>::new();
    for mut entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        if !yivacy_types::is_valid_entry_text(&entry.text) {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let annotation = entry
            .annotation
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        if let Some(annotation) = &annotation {
            if !yivacy_types::is_valid_entry_text(annotation) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        entry.weight = entry.weight.max(0);
        if entry.reading_is_authoritative {
            entry.syllables = entry
                .syllables
                .iter()
                .map(|syllable| canonicalize_syllable(syllable))
                .collect();
            if entry.syllables.is_empty()
                || entry.syllables.iter().any(|syllable| {
                    syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
                })
                || !entry
                    .syllables
                    .iter()
                    .any(|syllable| is_pinyin_syllable(syllable))
            {
                continue;
            }
            let code = entry.syllables.concat();
            if code.is_empty() || is_erased_spelling(&code) || entry.code != code {
                continue;
            }
            record_row_average(
                readings.entry(entry.syllables).or_default(),
                entry.text,
                entry.weight,
                annotation,
            );
        } else {
            let code = strip_code_separators(&entry.code);
            if code.is_empty() || is_erased_spelling(&code) {
                continue;
            }
            record_row_average(
                literals.entry(code).or_default(),
                entry.text,
                entry.weight,
                annotation,
            );
        }
    }

    let mut keys = Vec::with_capacity(readings.len() + literals.len());
    for (syllables, rows) in readings {
        let code = syllables.concat();
        keys.push(CompiledKey {
            syllables,
            code,
            rows: sorted_rows(rows),
        });
    }
    for (code, rows) in literals {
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
    Ok(keys)
}

fn append_pool_bytes(
    pool: &mut Vec<u8>,
    offsets: &mut Vec<u32>,
    bytes: &[u8],
) -> Result<(), YivacyError> {
    let end = pool.len().checked_add(bytes.len()).ok_or_else(corrupt)?;
    pool.extend_from_slice(bytes);
    offsets.push(u32::try_from(end).map_err(|_| corrupt())?);
    Ok(())
}

fn record_row_average(rows: &mut RowBucket, text: String, weight: i32, annotation: Option<String>) {
    match rows.entry(text) {
        Entry::Occupied(mut entry) => {
            let acc = entry.get_mut();
            acc.total_weight += weight as i64;
            acc.count += 1;
            if annotation.is_some() {
                acc.annotation = match (acc.annotation.take(), annotation) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (left, right) => left.or(right),
                };
            }
        }
        Entry::Vacant(entry) => {
            entry.insert(RowAccumulator {
                total_weight: weight as i64,
                count: 1,
                annotation,
            });
        }
    }
}

fn sorted_rows(rows: RowBucket) -> Vec<(String, i32, Option<String>)> {
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|(text, acc)| {
            let weight = (acc.total_weight / acc.count as i64) as i32;
            (text, weight, acc.annotation)
        })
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
    syllables: Vec<String>,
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
                let child = u32::try_from(self.nodes.len()).map_err(|_| corrupt())?;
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
            return Err(corrupt());
        }
        self.nodes[node_id as usize].terminal_id = Some(key_id);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie, YivacyError> {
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
            .ok_or_else(corrupt)?;
        child_offsets.push(next);
    }
    if child_offsets.last().copied() != Some(raw_count.saturating_sub(1)) {
        return Err(corrupt());
    }
    let mut child_cursors = child_offsets[..raw_count].to_vec();
    let mut children = vec![(0u16, 0u32); raw_count.saturating_sub(1)];
    for (index, &(parent, symbol)) in parent_symbols.iter().enumerate() {
        let slot = child_cursors[parent as usize];
        children[slot] = (symbol, u32::try_from(index + 1).map_err(|_| corrupt())?);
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
            return Err(corrupt());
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
                return Err(corrupt());
            }
            let raw_node = &raw_nodes[endpoint];
            let terminal = raw_node.terminal_id.unwrap_or(EMPTY_ID);
            if terminal != EMPTY_ID && terminal as usize > U24_MAX {
                return Err(corrupt());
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

fn write_section(
    output: &mut Vec<u8>,
    index: usize,
    fill: impl FnOnce(&mut Vec<u8>),
) -> Result<(), YivacyError> {
    output.resize(align_to_eight(output.len()), 0);
    let start = output.len();
    fill(output);
    if output.len() > u32::MAX as usize {
        return Err(corrupt());
    }
    let length = u32::try_from(output.len() - start).map_err(|_| corrupt())?;
    write_u32(output, HEADER_SIZE + index * SECTION_ENTRY_SIZE, length);
    Ok(())
}

fn write_section_bytes(output: &mut Vec<u8>, index: usize, data: &[u8]) -> Result<(), YivacyError> {
    write_section(output, index, |buf| buf.extend_from_slice(data))
}

fn write_le_section<T: Copy, const N: usize>(
    output: &mut Vec<u8>,
    index: usize,
    values: &[T],
    encode: impl Fn(T) -> [u8; N],
) -> Result<(), YivacyError> {
    write_section(output, index, |buf| {
        buf.reserve(values.len() * N);
        for &value in values {
            buf.extend_from_slice(&encode(value));
        }
    })
}

fn checked_u24(value: usize) -> Result<u32, YivacyError> {
    if value >= U24_MAX {
        return Err(corrupt());
    }
    Ok(value as u32)
}
