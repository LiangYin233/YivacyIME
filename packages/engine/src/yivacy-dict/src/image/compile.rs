//! Compiles normalized dictionary rows into the key-centred image layout.

use super::*;

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let (readings, literals) = canonicalize(entries)?;
    let reading_count = readings.len();
    let key_count = reading_count + literals.len();
    if key_count > U24_MAX {
        return Err(corrupt());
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
    let mut row_weights = Vec::new();
    let mut weights = WeightStats::new();
    let mut row_count = 0usize;
    let mut spelling_builder = SyllableTrieBuilder::new();
    let mut codes_with_ids = Vec::<(String, u32)>::with_capacity(key_count);

    let keys = readings.iter().chain(literals.iter()).enumerate();
    for (key_id, key) in keys {
        let key_id = checked_u24(key_id)?;
        let key_max_weight = key.rows[0].1;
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
            key_syllable_offsets
                .push(u32::try_from(key_syllable_ids.len()).map_err(|_| corrupt())?);
            spelling_builder.insert(&ids, key_id, key_max_weight)?;
        }

        let code_end = code_pool
            .len()
            .checked_add(key.code.len())
            .ok_or_else(corrupt)?;
        code_pool.extend_from_slice(key.code.as_bytes());
        key_code_offsets.push(u32::try_from(code_end).map_err(|_| corrupt())?);

        for (text, weight) in &key.rows {
            let text_end = text_pool
                .len()
                .checked_add(text.len())
                .ok_or_else(corrupt)?;
            text_pool.extend_from_slice(text.as_bytes());
            row_text_offsets.push(u32::try_from(text_end).map_err(|_| corrupt())?);
            row_weights.push(*weight);
            weights.add(*weight);
            row_count += 1;
        }
        key_row_offsets.push(u32::try_from(row_count).map_err(|_| corrupt())?);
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
            .ok_or_else(corrupt)?;
        syllable_pool.extend_from_slice(syllable.as_bytes());
        syllable_offsets.push(u32::try_from(end).map_err(|_| corrupt())?);
    }

    let spelling_trie = spelling_builder.finish()?;
    let sections = vec![
        le_section(&key_row_offsets, u32::to_le_bytes),
        le_section(&key_syllable_offsets, u32::to_le_bytes),
        le_section(&key_syllable_ids, u16::to_le_bytes),
        le_section(&syllable_offsets, u32::to_le_bytes),
        byte_section(syllable_pool),
        le_section(&key_code_offsets, u32::to_le_bytes),
        byte_section(code_pool),
        le_section(&key_ids_by_code, u32::to_le_bytes),
        le_section(&row_text_offsets, u32::to_le_bytes),
        byte_section(text_pool),
        le_section(&row_weights, i32::to_le_bytes),
        node_section(&spelling_trie.nodes),
        le_section(&spelling_trie.labels, u16::to_le_bytes),
        u24_section(&spelling_trie.logical_ids)?,
    ];
    let mut output = vec![0u8; DATA_START];
    let mut section_records = [Section::default(); SECTION_COUNT];
    for (index, (data, count)) in sections.into_iter().enumerate() {
        pad_to_eight(&mut output);
        let offset = output.len();
        let end = offset.checked_add(data.len()).ok_or_else(corrupt)?;
        if end > u32::MAX as usize {
            return Err(corrupt());
        }
        output.extend_from_slice(&data);
        section_records[index] = Section {
            offset,
            length: data.len(),
            count,
        };
    }
    ImageLayout {
        candidate_count: row_count,
        key_count,
        reading_count,
        syllable_count: syllables.len(),
        spelling_node_count: spelling_trie.nodes.len(),
        total_weight: weights.total(),
        minimum_positive_weight: weights.minimum_positive(),
        zero_weight_count: weights.zero_count(),
        sections: section_records,
    }
    .write_header(&mut output)?;
    Ok(output)
}

fn canonicalize(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<(Vec<CompiledKey>, Vec<CompiledKey>), YivacyError> {
    let mut readings = BTreeMap::<Vec<String>, BTreeMap<String, i32>>::new();
    let mut literals = BTreeMap::<String, BTreeMap<String, i32>>::new();
    for mut entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        if !yivacy_types::is_valid_entry_text(&entry.text) {
            return Err(YivacyError::new(ErrorCode::Parse));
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
            record_row_max(
                readings.entry(entry.syllables).or_default(),
                entry.text,
                entry.weight,
            );
        } else {
            let code = flatten_code(&entry.code);
            if code.is_empty() || is_erased_spelling(&code) {
                continue;
            }
            record_row_max(literals.entry(code).or_default(), entry.text, entry.weight);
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
    Ok((reading_keys, literal_keys))
}

fn record_row_max(rows: &mut BTreeMap<String, i32>, text: String, weight: i32) {
    rows.entry(text)
        .and_modify(|current| *current = (*current).max(weight))
        .or_insert(weight);
}

fn sort_rows(rows: &mut [(String, i32)]) {
    rows.sort_by(|(left_text, left_weight), (right_text, right_weight)| {
        row_order(
            (*left_weight, left_text.as_bytes()),
            (*right_weight, right_text.as_bytes()),
        )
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
            .ok_or_else(corrupt)?;
        child_offsets.push(next);
    }
    if child_offsets.last().copied() != Some(raw_count.saturating_sub(1)) {
        return Err(corrupt());
    }
    let mut child_cursors = child_offsets[..raw_count].to_vec();
    let mut children = vec![(0u16, 0u32); raw_count.saturating_sub(1)];
    for (index, &(parent, symbol)) in raw.parent_symbols.iter().enumerate() {
        let slot = child_cursors[parent as usize];
        children[slot] = (symbol, u32::try_from(index + 1).map_err(|_| corrupt())?);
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
            let compact_child = u32::try_from(queue.len()).map_err(|_| corrupt())?;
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
            logical_ids.push(u32::try_from(endpoint).map_err(|_| corrupt())?);
            compact_nodes.push([0u8; NODE_SIZE]);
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

fn encode_child_range(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    count: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || count > u16::MAX as usize {
        return Err(corrupt());
    }
    write_u24(node, NODE_CHILD_START_OFFSET, start as u32);
    node[NODE_CHILD_COUNT_OFFSET..NODE_LABEL_OFFSET].copy_from_slice(&(count as u16).to_le_bytes());
    Ok(())
}

fn set_node_label(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    length: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || length > u8::MAX as usize {
        return Err(corrupt());
    }
    write_u24(node, NODE_LABEL_OFFSET, start as u32);
    node[NODE_LABEL_LENGTH_OFFSET] = length as u8;
    Ok(())
}

fn set_node_terminal(node: &mut [u8; NODE_SIZE], terminal: u32) -> Result<(), YivacyError> {
    if terminal != EMPTY_ID && terminal as usize > U24_MAX {
        return Err(corrupt());
    }
    write_u24(node, NODE_TERMINAL_OFFSET, terminal);
    Ok(())
}

fn set_node_weight(node: &mut [u8; NODE_SIZE], weight: i32) {
    node[NODE_MAX_WEIGHT_OFFSET..NODE_SIZE].copy_from_slice(&weight.to_le_bytes());
}

impl ImageLayout {
    fn write_header(&self, output: &mut [u8]) -> Result<(), YivacyError> {
        output[0..4].copy_from_slice(MAGIC);
        write_u16(output, header::VERSION_OFFSET, VERSION);
        write_u16(output, header::SIZE_OFFSET, HEADER_SIZE as u16);
        write_u32(output, header::SECTION_COUNT_OFFSET, SECTION_COUNT as u32);
        write_header_u32(output, header::CANDIDATE_COUNT_OFFSET, self.candidate_count)?;
        write_header_u32(output, header::KEY_COUNT_OFFSET, self.key_count)?;
        write_header_u32(output, header::READING_COUNT_OFFSET, self.reading_count)?;
        write_header_u32(output, header::SYLLABLE_COUNT_OFFSET, self.syllable_count)?;
        write_header_u32(
            output,
            header::SPELLING_NODE_COUNT_OFFSET,
            self.spelling_node_count,
        )?;
        write_u64(output, header::TOTAL_WEIGHT_OFFSET, self.total_weight);
        write_i32(
            output,
            header::MINIMUM_POSITIVE_WEIGHT_OFFSET,
            self.minimum_positive_weight,
        );
        write_header_u32(
            output,
            header::ZERO_WEIGHT_COUNT_OFFSET,
            self.zero_weight_count,
        )?;
        let directory_offset = HEADER_SIZE;
        for (index, section) in self.sections.iter().enumerate() {
            let at = directory_offset + index * SECTION_ENTRY_SIZE;
            write_u16(output, at + section_entry::ID, (index + 1) as u16);
            write_u16(output, at + section_entry::FLAGS, 0);
            write_u32(
                output,
                at + section_entry::OFFSET,
                u32::try_from(section.offset).map_err(|_| corrupt())?,
            );
            write_u32(
                output,
                at + section_entry::LENGTH,
                u32::try_from(section.length).map_err(|_| corrupt())?,
            );
            write_u32(
                output,
                at + section_entry::COUNT,
                u32::try_from(section.count).map_err(|_| corrupt())?,
            );
        }
        Ok(())
    }
}

fn write_header_u32(output: &mut [u8], offset: usize, value: usize) -> Result<(), YivacyError> {
    let value = u32::try_from(value).map_err(|_| corrupt())?;
    write_u32(output, offset, value);
    Ok(())
}

pub(crate) fn write_u16(output: &mut [u8], offset: usize, value: u16) {
    output[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_u64(output: &mut [u8], offset: usize, value: u64) {
    output[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_i32(output: &mut [u8], offset: usize, value: i32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn write_u24(output: &mut [u8], offset: usize, value: u32) {
    output[offset] = value as u8;
    output[offset + 1] = (value >> 8) as u8;
    output[offset + 2] = (value >> 16) as u8;
}

pub(crate) fn write_u32(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn le_section<T: Copy, const N: usize>(
    values: &[T],
    encode: impl Fn(T) -> [u8; N],
) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * N);
    for &value in values {
        output.extend_from_slice(&encode(value));
    }
    (output, values.len())
}

fn u24_section(values: &[u32]) -> Result<(Vec<u8>, usize), YivacyError> {
    let mut output = Vec::with_capacity(values.len() * 3);
    for &value in values {
        if value as usize > U24_MAX {
            return Err(corrupt());
        }
        output.extend_from_slice(&value.to_le_bytes()[..3]);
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
        return Err(corrupt());
    }
    Ok(value as u32)
}

fn pad_to_eight(output: &mut Vec<u8>) {
    output.resize(align_to_eight(output.len()), 0);
}
