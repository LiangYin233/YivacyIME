//! Compiles normalized dictionary rows into the image layout.

use super::*;

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let grouped = canonicalize(entries);
    let syllables: Vec<String> = grouped
        .values()
        .flatten()
        .filter(|entry| entry.reading_is_authoritative)
        .flat_map(|entry| entry.syllables.iter().cloned())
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

    let mut row_text_offsets = vec![0u32];
    let mut text_pool = Vec::new();
    let mut row_weights = Vec::new();
    let mut row_reading_ids = Vec::new();
    let mut authority_bitmap = Vec::new();
    let mut reading_syllable_offsets = vec![0u32];
    let mut reading_syllable_ids = Vec::new();
    let mut reading_representative_rows = Vec::new();
    let mut code_bucket_offsets = vec![0u32];
    let mut literal_code_offsets = vec![0u32];
    let mut literal_code_pool = Vec::new();
    let mut literal_id_by_code = HashMap::<String, u32>::new();
    let mut reading_id_by_sequence = HashMap::<Vec<u16>, u32>::new();
    let mut single_syllable_ids = BTreeMap::<char, Vec<u32>>::new();
    let mut spelling_builder = SyllableTrieBuilder::new();
    let mut code_builder = ByteTrieBuilder::new();
    let mut total_weight = 0u64;
    let mut minimum_positive_weight = i32::MAX;
    let mut zero_weight_count = 0usize;
    let mut row_count = 0usize;
    let mut code_count = 0usize;

    for (code, rows) in &grouped {
        let code_id = checked_u24(code_count)?;
        let code_max_weight = rows.first().map_or(0, |entry| entry.weight);
        code_builder.insert(code, code_id, code_max_weight)?;
        for entry in rows {
            let row_id =
                u32::try_from(row_count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            let text_end = text_pool
                .len()
                .checked_add(entry.text.len())
                .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
            text_pool.extend_from_slice(entry.text.as_bytes());
            row_text_offsets.push(
                u32::try_from(text_end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            row_weights.push(entry.weight);
            if entry.weight > 0 {
                total_weight = total_weight.saturating_add(entry.weight as u64);
                minimum_positive_weight = minimum_positive_weight.min(entry.weight);
            } else {
                zero_weight_count += 1;
            }

            if entry.reading_is_authoritative {
                let ids: Vec<u16> = entry
                    .syllables
                    .iter()
                    .map(|syllable| syllable_ids[syllable.as_str()])
                    .collect();
                let reading_id = if let Some(&reading_id) = reading_id_by_sequence.get(&ids) {
                    reading_id
                } else {
                    let reading_id = checked_u24(reading_id_by_sequence.len())?;
                    for &id in &ids {
                        reading_syllable_ids.push(id);
                    }
                    let next = reading_syllable_ids.len();
                    reading_syllable_offsets.push(
                        u32::try_from(next)
                            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
                    );
                    reading_representative_rows.push(row_id);
                    spelling_builder.insert(&ids, reading_id, code_max_weight)?;
                    if ids.len() == 1 {
                        let initial = syllables[usize::from(ids[0])]
                            .chars()
                            .next()
                            .expect("validated pinyin syllables are nonempty");
                        single_syllable_ids
                            .entry(initial)
                            .or_default()
                            .push(code_id);
                    }
                    reading_id_by_sequence.insert(ids, reading_id);
                    reading_id
                };
                row_reading_ids.push(reading_id);
                set_bitmap(&mut authority_bitmap, row_count);
            } else {
                let literal_id = if let Some(&literal_id) = literal_id_by_code.get(&entry.code) {
                    literal_id
                } else {
                    let literal_id = u32::try_from(literal_id_by_code.len())
                        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
                    let end = literal_code_pool
                        .len()
                        .checked_add(entry.code.len())
                        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
                    literal_code_pool.extend_from_slice(entry.code.as_bytes());
                    literal_code_offsets.push(
                        u32::try_from(end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
                    );
                    literal_id_by_code.insert(entry.code.clone(), literal_id);
                    literal_id
                };
                row_reading_ids.push(literal_id);
            }
            row_count += 1;
        }
        code_bucket_offsets
            .push(u32::try_from(row_count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);
        code_count += 1;
    }

    authority_bitmap.resize(row_count.div_ceil(8), 0);

    let spelling_trie = spelling_builder.finish()?;
    let code_trie = code_builder.finish()?;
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
    let mut single_syllable_offsets = vec![0u32; 27];
    let mut single_syllable_code_ids = Vec::new();
    for (index, initial) in ('a'..='z').enumerate() {
        if let Some(ids) = single_syllable_ids.get(&initial) {
            single_syllable_code_ids.extend_from_slice(ids);
        }
        single_syllable_offsets[index + 1] = u32::try_from(single_syllable_code_ids.len())
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    }

    let sections = vec![
        fixed_u32_section(&row_text_offsets),
        byte_section(text_pool),
        fixed_i32_section(&row_weights),
        fixed_u32_section(&row_reading_ids),
        byte_section(authority_bitmap),
        fixed_u32_section(&reading_syllable_offsets),
        fixed_u16_section(&reading_syllable_ids),
        fixed_u32_section(&reading_representative_rows),
        fixed_u32_section(&syllable_offsets),
        byte_section(syllable_pool),
        fixed_u32_section(&code_bucket_offsets),
        fixed_u32_section(&literal_code_offsets),
        byte_section(literal_code_pool),
        node_section(&spelling_trie.nodes),
        fixed_u16_section(&spelling_trie.labels),
        u24_section(&spelling_trie.logical_ids)?,
        node_section(&code_trie.nodes),
        byte_section(code_trie.labels),
        u24_section(&code_trie.logical_ids)?,
        fixed_u32_section(&single_syllable_offsets),
        fixed_u32_section(&single_syllable_code_ids),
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
    write_header(
        &mut output,
        row_count,
        code_count,
        reading_syllable_offsets.len() - 1,
        syllables.len(),
        literal_code_offsets.len() - 1,
        spelling_trie.nodes.len(),
        code_trie.nodes.len(),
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
) -> BTreeMap<String, Vec<DictionaryEntry>> {
    let mut grouped = GroupedDictionaryRows::new();
    for mut entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        entry.syllables = entry
            .syllables
            .iter()
            .map(|syllable| flatten_code(syllable))
            .collect();
        if (entry.syllables.is_empty() && entry.reading_is_authoritative)
            || entry.syllables.iter().any(String::is_empty)
            || (entry.reading_is_authoritative
                && entry
                    .syllables
                    .iter()
                    .any(|syllable| !is_pinyin_syllable(syllable)))
        {
            continue;
        }
        entry.code = if entry.reading_is_authoritative {
            entry.syllables.concat()
        } else {
            flatten_code(&entry.code)
        };
        if !entry.syllables.is_empty() && entry.syllables.concat() != entry.code {
            continue;
        }
        if entry.code.is_empty() || is_erased_spelling(&entry.code) {
            continue;
        }
        let key = (entry.syllables, entry.text);
        grouped
            .entry(entry.code)
            .or_default()
            .entry(key)
            .and_modify(|(weight, authoritative)| {
                *weight = (*weight).max(entry.weight);
                *authoritative |= entry.reading_is_authoritative;
            })
            .or_insert((entry.weight.max(0), entry.reading_is_authoritative));
    }
    grouped
        .into_iter()
        .map(|(code, candidates)| {
            let mut values: Vec<_> = candidates
                .into_iter()
                .map(
                    |((syllables, text), (weight, reading_is_authoritative))| DictionaryEntry {
                        text,
                        code: code.clone(),
                        syllables,
                        reading_is_authoritative,
                        weight,
                    },
                )
                .collect();
            values.sort_by(|left, right| {
                right
                    .weight
                    .cmp(&left.weight)
                    .then_with(|| left.text.cmp(&right.text))
                    .then_with(|| left.syllables.cmp(&right.syllables))
            });
            (code, values)
        })
        .collect()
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

struct BuiltTrie<L> {
    pub(crate) nodes: Vec<[u8; NODE_SIZE]>,
    pub(crate) labels: Vec<L>,
    pub(crate) logical_ids: Vec<u32>,
}

struct ByteTrieBuilder {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
    code_path: Vec<u32>,
    previous_code: String,
}

impl ByteTrieBuilder {
    fn new() -> Self {
        Self {
            nodes: vec![RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight: 0,
            }],
            parent_symbols: Vec::new(),
            code_path: vec![0],
            previous_code: String::new(),
        }
    }

    fn insert(&mut self, code: &str, code_id: u32, max_weight: i32) -> Result<(), YivacyError> {
        let common_prefix = self
            .previous_code
            .bytes()
            .zip(code.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        self.code_path.truncate(common_prefix + 1);
        for &node_id in &self.code_path {
            self.nodes[node_id as usize].max_weight =
                self.nodes[node_id as usize].max_weight.max(max_weight);
        }
        for byte in code.bytes().skip(common_prefix) {
            let parent = *self.code_path.last().expect("trie root remains in path");
            let child = u32::try_from(self.nodes.len())
                .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            self.nodes[parent as usize].child_count += 1;
            self.nodes.push(RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight,
            });
            self.parent_symbols.push((parent, u16::from(byte)));
            self.code_path.push(child);
        }
        let terminal = *self.code_path.last().expect("trie root remains in path");
        self.nodes[terminal as usize].terminal_id = Some(code_id);
        self.previous_code.clear();
        self.previous_code.push_str(code);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie<u8>, YivacyError> {
        compress_trie(
            RawTrie {
                nodes: self.nodes,
                parent_symbols: self.parent_symbols,
            },
            |symbol| symbol as u8,
        )
    }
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
        reading_id: u32,
        code_max_weight: i32,
    ) -> Result<(), YivacyError> {
        let mut node_id = 0u32;
        self.nodes[0].max_weight = self.nodes[0].max_weight.max(code_max_weight);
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
                self.nodes[node_id as usize].max_weight.max(code_max_weight);
        }
        self.nodes[node_id as usize].terminal_id = Some(reading_id);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie<u16>, YivacyError> {
        compress_trie(
            RawTrie {
                nodes: self.nodes,
                parent_symbols: self.parent_symbols,
            },
            |symbol| symbol,
        )
    }
}

fn compress_trie<L: Copy>(
    raw: RawTrie,
    decode_symbol: impl Fn(u16) -> L,
) -> Result<BuiltTrie<L>, YivacyError> {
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
    let mut node_labels = vec![Vec::<L>::new()];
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
                label.push(decode_symbol(symbol));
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
    code_count: usize,
    reading_count: usize,
    syllable_count: usize,
    literal_code_count: usize,
    spelling_node_count: usize,
    code_node_count: usize,
    total_weight: u64,
    minimum_positive_weight: i32,
    zero_weight_count: usize,
    records: &[(usize, usize, usize, u32)],
) -> Result<(), YivacyError> {
    output[0..4].copy_from_slice(MAGIC);
    output[4..6].copy_from_slice(&VERSION.to_le_bytes());
    output[6..8].copy_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output[8..10].copy_from_slice(&(SECTION_COUNT as u16).to_le_bytes());
    output[10..12].copy_from_slice(&0u16.to_le_bytes());
    write_header_u32(output, 12, row_count)?;
    write_header_u32(output, 16, code_count)?;
    write_header_u32(output, 20, reading_count)?;
    write_header_u32(output, 24, syllable_count)?;
    write_header_u32(output, 28, literal_code_count)?;
    write_header_u32(output, 32, spelling_node_count)?;
    write_header_u32(output, 36, code_node_count)?;
    output[40..48].copy_from_slice(&total_weight.to_le_bytes());
    output[48..52].copy_from_slice(&minimum_positive_weight.to_le_bytes());
    write_header_u32(output, 52, zero_weight_count)?;
    let image_length = output.len();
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

fn set_bitmap(bitmap: &mut Vec<u8>, bit: usize) {
    let byte = bit / 8;
    if bitmap.len() <= byte {
        bitmap.resize(byte + 1, 0);
    }
    bitmap[byte] |= 1 << (bit % 8);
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
