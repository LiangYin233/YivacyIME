//! Compiles normalized dictionary rows into the key-centred image layout.

use super::*;

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let (readings, literals) = canonicalize(entries);
    let reading_count = readings.len();
    let key_count = reading_count + literals.len();
    if key_count > U24_MAX {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let syllables: Vec<String> = readings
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
                .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))
        })
        .collect::<Result<_, _>>()?;

    let mut key_row_offsets = vec![0u32];
    let mut key_max_weights = Vec::with_capacity(key_count);
    let mut key_syllable_offsets = vec![0u32];
    let mut key_syllable_ids = Vec::new();
    let mut key_code_offsets = vec![0u32];
    let mut code_pool = Vec::new();
    let mut row_text_offsets = vec![0u32];
    let mut text_pool = Vec::new();
    let mut row_weights = Vec::new();
    let mut total_weight = 0u64;
    let mut minimum_positive_weight = i32::MAX;
    let mut zero_weight_count = 0usize;
    let mut row_count = 0usize;
    let mut spelling_builder = SyllableTrieBuilder::new();
    let mut codes_with_ids = Vec::<(String, u32)>::with_capacity(key_count);

    let keys = readings.iter().chain(literals.iter()).enumerate();
    for (key_id, key) in keys {
        let key_id = checked_u24(key_id)?;
        key_max_weights.push(key.rows.first().map_or(0, |(_, weight)| *weight));
        codes_with_ids.push((key.code.clone(), key_id));

        if key_id < reading_count as u32 {
            let ids: Vec<u16> = key
                .syllables
                .iter()
                .map(|syllable| syllable_ids[syllable.as_str()])
                .collect();
            for &id in &ids {
                key_syllable_ids.push(id);
            }
            key_syllable_offsets.push(
                u32::try_from(key_syllable_ids.len())
                    .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            spelling_builder.insert(
                &ids,
                key_id,
                *key_max_weights.last().expect("key weight exists"),
            )?;
        }

        let code_end = code_pool
            .len()
            .checked_add(key.code.len())
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        code_pool.extend_from_slice(key.code.as_bytes());
        key_code_offsets
            .push(u32::try_from(code_end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);

        for (text, weight) in &key.rows {
            let text_end = text_pool
                .len()
                .checked_add(text.len())
                .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
            text_pool.extend_from_slice(text.as_bytes());
            row_text_offsets.push(
                u32::try_from(text_end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            row_weights.push(*weight);
            if *weight > 0 {
                total_weight = total_weight.saturating_add(*weight as u64);
                minimum_positive_weight = minimum_positive_weight.min(*weight);
            } else {
                zero_weight_count += 1;
            }
            row_count += 1;
        }
        key_row_offsets
            .push(u32::try_from(row_count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);
    }

    codes_with_ids.sort_by(|(left_code, left_id), (right_code, right_id)| {
        left_code
            .cmp(right_code)
            .then_with(|| left_id.cmp(right_id))
    });
    let key_ids_by_code: Vec<u32> = codes_with_ids.into_iter().map(|(_, id)| id).collect();

    let mut syllable_offsets = vec![0u32];
    let mut syllable_pool = Vec::new();
    for syllable in &syllables {
        let end = syllable_pool
            .len()
            .checked_add(syllable.len())
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        syllable_pool.extend_from_slice(syllable.as_bytes());
        syllable_offsets
            .push(u32::try_from(end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);
    }

    let spelling_trie = spelling_builder.finish()?;
    let sections = vec![
        fixed_u32_section(&key_row_offsets),
        fixed_i32_section(&key_max_weights),
        fixed_u32_section(&key_syllable_offsets),
        fixed_u16_section(&key_syllable_ids),
        fixed_u32_section(&syllable_offsets),
        byte_section(syllable_pool),
        fixed_u32_section(&key_code_offsets),
        byte_section(code_pool),
        fixed_u32_section(&key_ids_by_code),
        fixed_u32_section(&row_text_offsets),
        byte_section(text_pool),
        fixed_i32_section(&row_weights),
        node_section(&spelling_trie.nodes),
        fixed_u16_section(&spelling_trie.labels),
        u24_section(&spelling_trie.logical_ids)?,
    ];
    let mut output = vec![0u8; align_to_eight(HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE)];
    let mut section_records = Vec::with_capacity(SECTION_COUNT);
    for (index, (data, count)) in sections.into_iter().enumerate() {
        pad_to_eight(&mut output);
        let offset = output.len();
        let end = offset
            .checked_add(data.len())
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        if end > u32::MAX as usize {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        let checksum = hash(&data);
        output.extend_from_slice(&data);
        section_records.push((offset, data.len(), count, checksum));
        if index + 1 != SECTION_COUNT {
            pad_to_eight(&mut output);
        }
    }
    if output.len() > u32::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let image_length = output.len();
    write_header(
        &mut output,
        row_count,
        key_count,
        reading_count,
        syllables.len(),
        spelling_trie.nodes.len(),
        image_length,
        total_weight,
        if total_weight == 0 {
            0
        } else {
            minimum_positive_weight
        },
        zero_weight_count,
        &section_records,
    )?;
    Ok(output)
}

fn canonicalize(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> (Vec<CompiledKey>, Vec<CompiledKey>) {
    let mut readings = BTreeMap::<Vec<String>, BTreeMap<String, i32>>::new();
    let mut literals = BTreeMap::<String, BTreeMap<String, i32>>::new();
    for mut entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        entry.weight = entry.weight.max(0);
        if entry.reading_is_authoritative {
            entry.syllables = entry
                .syllables
                .iter()
                .map(|syllable| flatten_code(syllable))
                .collect();
            if entry.syllables.is_empty()
                || entry.syllables.iter().any(String::is_empty)
                || entry
                    .syllables
                    .iter()
                    .any(|syllable| !is_pinyin_syllable(syllable))
            {
                continue;
            }
            let code = entry.syllables.concat();
            if code.is_empty() || is_erased_spelling(&code) || entry.code != code {
                continue;
            }
            readings
                .entry(entry.syllables)
                .or_default()
                .entry(entry.text)
                .and_modify(|weight| *weight = (*weight).max(entry.weight))
                .or_insert(entry.weight);
        } else {
            let code = flatten_code(&entry.code);
            if code.is_empty() || is_erased_spelling(&code) {
                continue;
            }
            literals
                .entry(code)
                .or_default()
                .entry(entry.text)
                .and_modify(|weight| *weight = (*weight).max(entry.weight))
                .or_insert(entry.weight);
        }
    }

    let mut reading_keys: Vec<_> = readings
        .into_iter()
        .map(|(syllables, rows)| {
            let code = syllables.concat();
            let mut rows: Vec<_> = rows.into_iter().collect();
            sort_rows(&mut rows);
            CompiledKey {
                syllables,
                code,
                rows,
            }
        })
        .collect();
    reading_keys.sort_by(|left, right| {
        left.code
            .cmp(&right.code)
            .then_with(|| left.syllables.cmp(&right.syllables))
    });

    let mut literal_keys: Vec<_> = literals
        .into_iter()
        .map(|(code, rows)| {
            let mut rows: Vec<_> = rows.into_iter().collect();
            sort_rows(&mut rows);
            CompiledKey {
                syllables: Vec::new(),
                code,
                rows,
            }
        })
        .collect();
    literal_keys.sort_by(|left, right| left.code.cmp(&right.code));
    (reading_keys, literal_keys)
}

fn sort_rows(rows: &mut [(String, i32)]) {
    rows.sort_by(|(left_text, left_weight), (right_text, right_weight)| {
        right_weight
            .cmp(left_weight)
            .then_with(|| left_text.cmp(right_text))
    });
}

struct CompiledKey {
    syllables: Vec<String>,
    code: String,
    rows: Vec<(String, i32)>,
}

struct RawNode {
    child_count: usize,
    terminal_id: Option<u32>,
    max_weight: i32,
}

struct RawTrie {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
}

struct BuiltTrie {
    nodes: Vec<[u8; NODE_SIZE]>,
    labels: Vec<u16>,
    logical_ids: Vec<u32>,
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
                let child = u32::try_from(self.nodes.len())
                    .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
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
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        self.nodes[node_id as usize].terminal_id = Some(key_id);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie, YivacyError> {
        compress_trie(RawTrie {
            nodes: self.nodes,
            parent_symbols: self.parent_symbols,
        })
    }
}

fn compress_trie(raw: RawTrie) -> Result<BuiltTrie, YivacyError> {
    let raw_count = raw.nodes.len();
    let mut child_offsets = Vec::with_capacity(raw_count + 1);
    child_offsets.push(0usize);
    for node in &raw.nodes {
        let next = child_offsets
            .last()
            .copied()
            .unwrap_or(0)
            .checked_add(node.child_count)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        child_offsets.push(next);
    }
    if child_offsets.last().copied() != Some(raw_count.saturating_sub(1)) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let mut child_cursors = child_offsets[..raw_count].to_vec();
    let mut children = vec![(0u16, 0u32); raw_count.saturating_sub(1)];
    for (index, &(parent, symbol)) in raw.parent_symbols.iter().enumerate() {
        let slot = child_cursors[parent as usize];
        children[slot] = (
            symbol,
            u32::try_from(index + 1).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
        );
        child_cursors[parent as usize] += 1;
    }
    for parent in 0..raw_count {
        let start = child_offsets[parent];
        let end = child_offsets[parent + 1];
        children[start..end].sort_unstable_by_key(|(symbol, _)| *symbol);
    }

    let mut raw_to_compact = vec![u32::MAX; raw_count];
    raw_to_compact[0] = 0;
    let mut queue = vec![0usize];
    let mut node_labels = vec![Vec::<u16>::new()];
    let mut logical_ids = vec![0u32];
    let mut compact_nodes = vec![[0u8; NODE_SIZE]];
    let mut parent_cursor = 0usize;
    while parent_cursor < queue.len() {
        let raw_parent = queue[parent_cursor];
        let compact_parent = raw_to_compact[raw_parent] as usize;
        let children_start = queue.len();
        let mut direct = Vec::new();
        for slot in child_offsets[raw_parent]..child_offsets[raw_parent + 1] {
            let first_child = children[slot].1 as usize;
            let mut run = vec![first_child];
            let mut endpoint = first_child;
            while run.len() < u8::MAX as usize
                && raw.nodes[endpoint].terminal_id.is_none()
                && raw.nodes[endpoint].child_count == 1
            {
                let next_slot = child_offsets[endpoint];
                endpoint = children[next_slot].1 as usize;
                run.push(endpoint);
            }
            direct.push((endpoint, run));
        }
        for (endpoint, run) in direct {
            let compact_child =
                u32::try_from(queue.len()).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            raw_to_compact[endpoint] = compact_child;
            queue.push(endpoint);
            let mut label = Vec::with_capacity(run.len());
            for raw_node in &run {
                let symbol = if *raw_node == run[0] {
                    children[child_offsets[raw_parent]..child_offsets[raw_parent + 1]]
                        .iter()
                        .find_map(|&(symbol, child)| {
                            (child as usize == *raw_node).then_some(symbol)
                        })
                        .expect("raw child edge exists")
                } else {
                    let previous = run[label.len() - 1];
                    children[child_offsets[previous]].0
                };
                label.push(symbol);
            }
            node_labels.push(label);
            logical_ids.push(
                u32::try_from(endpoint).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            compact_nodes.push(encode_node_header(
                0,
                0,
                EMPTY_ID,
                raw.nodes[endpoint].max_weight,
            )?);
        }
        let children_count = queue.len() - children_start;
        encode_child_range(
            &mut compact_nodes[compact_parent],
            children_start,
            children_count,
        )?;
        parent_cursor += 1;
    }
    let mut labels = Vec::new();
    for (index, label) in node_labels.into_iter().enumerate() {
        let label_start = labels.len();
        let label_len = label.len();
        labels.extend(label);
        set_node_label(&mut compact_nodes[index], label_start, label_len)?;
        let terminal = raw.nodes[queue[index]].terminal_id.unwrap_or(EMPTY_ID);
        set_node_terminal(&mut compact_nodes[index], terminal)?;
        set_node_weight(
            &mut compact_nodes[index],
            raw.nodes[queue[index]].max_weight,
        );
    }
    Ok(BuiltTrie {
        nodes: compact_nodes,
        labels,
        logical_ids,
    })
}

fn encode_node_header(
    child_start: usize,
    child_count: usize,
    terminal: u32,
    max_weight: i32,
) -> Result<[u8; NODE_SIZE], YivacyError> {
    let mut node = [0u8; NODE_SIZE];
    encode_child_range(&mut node, child_start, child_count)?;
    set_node_terminal(&mut node, terminal)?;
    set_node_weight(&mut node, max_weight);
    Ok(node)
}

fn encode_child_range(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    count: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || count > u16::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 0, start as u32);
    node[3..5].copy_from_slice(&(count as u16).to_le_bytes());
    Ok(())
}

fn set_node_label(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    length: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || length > u8::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 5, start as u32);
    node[8] = length as u8;
    Ok(())
}

fn set_node_terminal(node: &mut [u8; NODE_SIZE], terminal: u32) -> Result<(), YivacyError> {
    if terminal != EMPTY_ID && terminal as usize > U24_MAX {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 9, terminal);
    Ok(())
}

fn set_node_weight(node: &mut [u8; NODE_SIZE], weight: i32) {
    node[12..16].copy_from_slice(&weight.to_le_bytes());
}

fn canonical_header_number(count: usize) -> Result<u32, YivacyError> {
    u32::try_from(count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))
}

fn write_header(
    output: &mut [u8],
    row_count: usize,
    key_count: usize,
    reading_count: usize,
    syllable_count: usize,
    spelling_node_count: usize,
    image_length: usize,
    total_weight: u64,
    minimum_positive_weight: i32,
    zero_weight_count: usize,
    records: &[(usize, usize, usize, u32)],
) -> Result<(), YivacyError> {
    let code_pool_len = records[section::CODE_POOL].1;
    output[0..4].copy_from_slice(MAGIC);
    output[4..6].copy_from_slice(&VERSION.to_le_bytes());
    output[6..8].copy_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output[8..10].copy_from_slice(&(SECTION_COUNT as u16).to_le_bytes());
    output[10..12].copy_from_slice(&0u16.to_le_bytes());
    write_header_u32(output, 12, row_count)?;
    write_header_u32(output, 16, key_count)?;
    write_header_u32(output, 20, reading_count)?;
    write_header_u32(output, 24, syllable_count)?;
    write_header_u32(output, 28, spelling_node_count)?;
    write_header_u32(output, 32, code_pool_len)?;
    write_header_u32(output, 36, 0)?;
    output[40..48].copy_from_slice(&total_weight.to_le_bytes());
    output[48..52].copy_from_slice(&minimum_positive_weight.to_le_bytes());
    write_header_u32(output, 52, zero_weight_count)?;
    write_header_u32(output, 56, image_length)?;
    output[60..64].fill(0);
    let directory_offset = HEADER_SIZE;
    for (index, &(offset, length, count, checksum)) in records.iter().enumerate() {
        let at = directory_offset + index * SECTION_ENTRY_SIZE;
        output[at..at + 2].copy_from_slice(&((index + 1) as u16).to_le_bytes());
        output[at + 2..at + 4].copy_from_slice(&0u16.to_le_bytes());
        write_u32(output, at + 4, canonical_header_number(offset)?);
        write_u32(output, at + 8, canonical_header_number(length)?);
        write_u32(output, at + 12, canonical_header_number(count)?);
        write_u32(output, at + 16, checksum);
    }
    Ok(())
}

fn write_header_u32(output: &mut [u8], offset: usize, value: usize) -> Result<(), YivacyError> {
    write_u32(output, offset, canonical_header_number(value)?);
    Ok(())
}

pub(crate) fn write_u24(output: &mut [u8], offset: usize, value: u32) {
    output[offset] = value as u8;
    output[offset + 1] = (value >> 8) as u8;
    output[offset + 2] = (value >> 16) as u8;
}

pub(crate) fn write_u32(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn fixed_u32_section(values: &[u32]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 4);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn fixed_i32_section(values: &[i32]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 4);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn fixed_u16_section(values: &[u16]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 2);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn u24_section(values: &[u32]) -> Result<(Vec<u8>, usize), YivacyError> {
    let mut output = Vec::with_capacity(values.len() * 3);
    for &value in values {
        if value as usize > U24_MAX {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        output.push(value as u8);
        output.push((value >> 8) as u8);
        output.push((value >> 16) as u8);
    }
    Ok((output, values.len()))
}

fn node_section(values: &[[u8; NODE_SIZE]]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * NODE_SIZE);
    for node in values {
        output.extend_from_slice(node);
    }
    (output, values.len())
}

fn byte_section(values: Vec<u8>) -> (Vec<u8>, usize) {
    let count = values.len();
    (values, count)
}

fn checked_u24(value: usize) -> Result<u32, YivacyError> {
    if value >= U24_MAX {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(value as u32)
}

fn pad_to_eight(output: &mut Vec<u8>) {
    output.resize(align_to_eight(output.len()), 0);
}
