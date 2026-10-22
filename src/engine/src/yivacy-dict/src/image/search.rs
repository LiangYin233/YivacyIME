//! Spelling and pinyin-graph searches over the compiled indexes.

use super::*;

impl MemoryDictionary {
    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<SpellingCodeMatch> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, None)
            .unwrap_or_default()
    }

    pub fn codes_matching_spelling_cancellable(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<SpellingCodeMatch>> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, Some(cancellation))
    }

    fn codes_matching_spelling_inner(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<SpellingCodeMatch>> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || self.layout.reading_count == 0
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        let mut pending = SpellingPending::new();
        pending.push(Reverse((
            Reverse(self.trie_max_weight(root)),
            0,
            0,
            self.trie_logical_id(root),
            0,
            root,
        )));
        let mut best_seen = HashMap::from([((root, 0usize), (0i32, 0usize))]);
        let mut matches = HashMap::<usize, (i32, usize)>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;
        let bytes = spelling.as_bytes();

        while let Some(Reverse((_, match_penalty, omitted_letters, _, input_offset, cursor))) =
            pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if best_seen
                .get(&(cursor, input_offset))
                .is_some_and(|best| *best < (match_penalty, omitted_letters))
            {
                continue;
            }
            if visited_states >= max_states {
                break;
            }
            visited_states += 1;

            let mut syllable_offset = input_offset;
            if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                syllable_offset += 1;
            }
            if syllable_offset == bytes.len() {
                if omitted_letters > 0 {
                    if let Some(key_id) = self.trie_terminal(cursor) {
                        matches
                            .entry(key_id)
                            .and_modify(|best| {
                                *best = (*best).min((match_penalty, omitted_letters))
                            })
                            .or_insert((match_penalty, omitted_letters));
                    }
                }
                continue;
            }

            for (syllable_id, next_cursor) in self.trie_children(cursor) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = self.syllable_text(usize::from(syllable_id));
                let syllable_bytes = syllable.as_bytes();
                let mut queue_match = |consumed: usize, is_abbreviation: bool| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let next_penalty = match_penalty.saturating_add(if is_abbreviation {
                        SPELLING_ABBREVIATION_PENALTY_Q16
                    } else {
                        0
                    });
                    let next_score = (next_penalty, next_omitted);
                    let state_key = (next_cursor, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_score)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_score);
                    pending.push(Reverse((
                        Reverse(self.trie_max_weight(next_cursor)),
                        next_penalty,
                        next_omitted,
                        self.trie_logical_id(next_cursor),
                        next_offset,
                        next_cursor,
                    )));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len(), false);
                }
                for_each_abbreviation_prefix(syllable, |consumed| {
                    if bytes[syllable_offset..].starts_with(&syllable_bytes[..consumed]) {
                        queue_match(consumed, true);
                    }
                });
            }
        }

        let mut ranked: Vec<_> = matches
            .into_iter()
            .map(|(key_id, (match_penalty, omitted_letters))| {
                (
                    SpellingCodeMatch {
                        key_id: key_id as u32,
                        code: self.key_code(key_id as u32).to_owned(),
                        syllables: self
                            .key_syllables(key_id as u32)
                            .map(str::to_owned)
                            .collect(),
                        omitted_letters,
                        match_penalty,
                    },
                    self.key_max_weight(key_id as u32),
                )
            })
            .collect();
        let order = |(left, left_weight): &(SpellingCodeMatch, i32),
                     (right, right_weight): &(SpellingCodeMatch, i32)| {
            right_weight
                .cmp(left_weight)
                .then_with(|| left.match_penalty.cmp(&right.match_penalty))
                .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                .then_with(|| left.code.cmp(&right.code))
                .then_with(|| left.syllables.cmp(&right.syllables))
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(ranked.into_iter().map(|(matched, _)| matched).collect())
    }

    pub fn codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
    ) -> Vec<PinyinCodeMatch> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            None,
            None,
        )
        .map(|(matches, _)| matches)
        .unwrap_or_default()
    }

    pub fn codes_matching_pinyin_graph_cancellable(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<PinyinCodeMatch>> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            Some(cancellation),
            None,
        )
        .map(|(matches, _)| matches)
    }

    #[doc(hidden)]
    pub fn codes_matching_pinyin_graph_incremental(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            cancellation,
            previous,
        )
    }

    fn codes_matching_pinyin_graph_incremental_inner(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        previous: Option<&PinyinGraphMatchCache>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        if self.layout.reading_count == 0
            || graph.input_len() == 0
            || max_edits > MAX_CORRECTION_EDITS
            || max_states_per_start == 0
            || limit == 0
        {
            return Some((
                Vec::new(),
                PinyinGraphMatchCache {
                    input: graph.input().to_owned(),
                    dictionary_identity: self.owner_id,
                    graph_correction_edits: graph.max_correction_edits(),
                    max_edits,
                    max_states_per_start,
                    result_limit: limit,
                    starts: Vec::new(),
                },
            ));
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let previous_is_compatible = previous.is_some_and(|cache| {
            cache.dictionary_identity == self.owner_id
                && cache.graph_correction_edits == graph.max_correction_edits()
                && cache.max_edits == max_edits
                && cache.max_states_per_start == max_states_per_start
                && cache.result_limit >= limit
        });
        let common_prefix = previous
            .filter(|_| previous_is_compatible)
            .map_or(0, |cache| {
                cache
                    .input
                    .chars()
                    .zip(graph.input().chars())
                    .take_while(|(left, right)| left == right)
                    .count()
            });
        let same_input = previous
            .filter(|_| previous_is_compatible)
            .is_some_and(|cache| cache.input == graph.input());
        let reusable_position = if same_input {
            usize::MAX
        } else {
            common_prefix.saturating_sub(yivacy_pinyin::MAX_PINYIN_SYLLABLE_LENGTH)
        };
        let mut cached_starts = Vec::with_capacity(graph.input_len());
        let mut search_scratch = PinyinGraphSearchScratch::default();
        let mut graph_edges_decoded = false;
        for start in 0..graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let reusable = previous
                .filter(|_| previous_is_compatible)
                .and_then(|cache| cache.starts.get(start))
                .filter(|cached| {
                    same_input
                        || (start < reusable_position
                            && cached.max_dependency_position < reusable_position)
                });
            if let Some(cached) = reusable {
                cached_starts.push(CachedPinyinStartMatches {
                    matches: Arc::clone(&cached.matches),
                    max_dependency_position: cached.max_dependency_position,
                });
            } else {
                if !graph_edges_decoded {
                    search_scratch.decode_graph_edges(graph, self, cancellation)?;
                    graph_edges_decoded = true;
                }
                cached_starts.push(self.search_pinyin_graph_start(
                    start,
                    max_edits,
                    max_states_per_start,
                    limit,
                    cancellation,
                    &mut search_scratch,
                )?);
            }
        }

        let mut pending = BinaryHeap::with_capacity(cached_starts.len());
        let mut available = 0usize;
        for (start_index, cached) in cached_starts.iter().enumerate() {
            if is_cancelled(cancellation) {
                return None;
            }
            available += cached.matches.len();
            if let Some(item) = cached.matches.first() {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index,
                    match_index: 0,
                });
            }
        }
        let mut result = Vec::with_capacity(limit.min(available));
        while result.len() < limit {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(head) = pending.pop() else {
                break;
            };
            let key_id = head.item.key_id;
            result.push(PinyinCodeMatch {
                start: head.start_index,
                end: head.item.end,
                key_id: key_id as u32,
                code: self.key_code(key_id as u32).to_owned(),
                syllables: self
                    .key_syllables(key_id as u32)
                    .map(str::to_owned)
                    .collect(),
                correction_edits: head.item.correction_edits,
                correction_syllables: head.item.correction_syllables,
                match_penalty: head.item.match_penalty,
                is_partial: head.item.is_partial,
            });
            let next_index = head.match_index + 1;
            if let Some(item) = cached_starts[head.start_index].matches.get(next_index) {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index: head.start_index,
                    match_index: next_index,
                });
            }
        }
        Some((
            result,
            PinyinGraphMatchCache {
                input: graph.input().to_owned(),
                dictionary_identity: self.owner_id,
                graph_correction_edits: graph.max_correction_edits(),
                max_edits,
                max_states_per_start,
                result_limit: limit,
                starts: cached_starts,
            },
        ))
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<CachedPinyinStartMatches> {
        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        scratch.pending.clear();
        scratch.pending.push(Reverse((
            Reverse(self.trie_max_weight(root)),
            0,
            0,
            0,
            start,
            self.trie_logical_id(root),
            root,
        )));
        scratch.best_seen.clear();
        scratch.best_seen.insert((start, root, 0), (0, 0));
        let mut scheduled_states = 1usize;
        let mut visited = 0usize;
        let mut max_dependency_position = start;
        scratch.matches.clear();

        while let Some(Reverse((_, penalty, edits, corrected_syllables, position, _, cursor))) =
            scratch.pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if scratch
                .best_seen
                .get(&(position, cursor, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;
            max_dependency_position = max_dependency_position.max(position);

            if let Some(key_id) = self.trie_terminal(cursor) {
                retain_graph_match(
                    &mut scratch.matches,
                    position,
                    key_id,
                    false,
                    penalty,
                    edits,
                    corrected_syllables,
                );
            }
            let edge_start = scratch.graph_edge_offsets[position];
            let edge_end = scratch.graph_edge_offsets[position + 1];
            for edge in &scratch.graph_edges[edge_start..edge_end] {
                if is_cancelled(cancellation) {
                    return None;
                }
                let next_edits = edits.saturating_add(edge.correction_edits);
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let next_cursor = match edge.syllable {
                    IndexedGraphSyllable::Boundary => {
                        if let Some(key_id) = self.trie_terminal(cursor) {
                            retain_graph_match(
                                &mut scratch.matches,
                                edge.end,
                                key_id,
                                false,
                                next_penalty,
                                next_edits,
                                next_corrected_syllables,
                            );
                        }
                        schedule_graph_state(
                            &mut scratch.pending,
                            &mut scratch.best_seen,
                            &mut scheduled_states,
                            (edge.end, cursor, next_corrected_syllables),
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            self.trie_max_weight(cursor),
                            self.trie_logical_id(cursor),
                            max_states_per_start,
                        );
                        continue;
                    }
                    IndexedGraphSyllable::Unknown => continue,
                    IndexedGraphSyllable::Id(syllable_id) => {
                        let Some(cursor) = self.trie_advance(cursor, syllable_id) else {
                            continue;
                        };
                        cursor
                    }
                };

                if edge.is_partial {
                    if let Some(key_id) = self.trie_terminal(next_cursor) {
                        retain_graph_match(
                            &mut scratch.matches,
                            edge.end,
                            key_id,
                            true,
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                        );
                    }
                    continue;
                }
                schedule_graph_state(
                    &mut scratch.pending,
                    &mut scratch.best_seen,
                    &mut scheduled_states,
                    (edge.end, next_cursor, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    next_corrected_syllables,
                    self.trie_max_weight(next_cursor),
                    self.trie_logical_id(next_cursor),
                    max_states_per_start,
                );
            }
        }

        let mut ranked: Vec<_> = scratch
            .matches
            .drain()
            .map(
                |(
                    (end, key_id, is_partial),
                    (match_penalty, correction_edits, correction_syllables),
                )| CompactPinyinMatch {
                    end,
                    key_id,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                },
            )
            .collect();
        let order = |left: &CompactPinyinMatch, right: &CompactPinyinMatch| {
            compact_pinyin_match_order(self, left, start, right, start)
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(CachedPinyinStartMatches {
            matches: Arc::from(ranked),
            max_dependency_position,
        })
    }

    pub fn ranked_codes_with_prefix(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<String> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, None)
            .unwrap_or_default()
    }

    pub fn ranked_codes_with_prefix_cancellable(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<String>> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, Some(cancellation))
    }

    fn ranked_codes_with_prefix_inner(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<String>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if prefix.is_empty() || max_states == 0 || limit == 0 || self.layout.key_count == 0 {
            return Some(Vec::new());
        }
        let mut position = self.lower_bound_code(prefix);
        let mut scanned = 0usize;
        let mut result = BinaryHeap::<Reverse<(i32, Reverse<String>)>>::new();
        let mut previous_code: Option<&str> = None;
        while position < self.layout.key_count && scanned < max_states {
            if is_cancelled(cancellation) {
                return None;
            }
            let key_id = self.layout.key_id_by_code(self.bytes(), position);
            let code = self.key_code(key_id);
            if !code.starts_with(prefix) {
                break;
            }
            scanned += 1;
            if previous_code == Some(code) {
                position += 1;
                continue;
            }
            previous_code = Some(code);
            let mut weight = self.key_max_weight(key_id);
            let mut lookahead = position + 1;
            while lookahead < self.layout.key_count && scanned < max_states {
                let next_key = self.layout.key_id_by_code(self.bytes(), lookahead);
                if self.key_code(next_key) != code {
                    break;
                }
                weight = weight.max(self.key_max_weight(next_key));
                lookahead += 1;
                scanned += 1;
            }
            position = lookahead;
            if result.len() < limit {
                result.push(Reverse((weight, Reverse(code.to_owned()))));
            } else if let Some(Reverse((worst_weight, Reverse(worst_code)))) = result.peek() {
                if weight > *worst_weight || (weight == *worst_weight && code < worst_code.as_str())
                {
                    result.pop();
                    result.push(Reverse((weight, Reverse(code.to_owned()))));
                }
            }
        }
        let mut codes = result
            .into_iter()
            .map(|Reverse((weight, Reverse(code)))| (weight, code))
            .collect::<Vec<_>>();
        codes.sort_unstable_by(|(left_weight, left_code), (right_weight, right_code)| {
            right_weight
                .cmp(left_weight)
                .then_with(|| left_code.cmp(right_code))
        });
        Some(codes.into_iter().map(|(_, code)| code).collect())
    }
}
