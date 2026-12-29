macro_rules! yivacy_tests {
    (dictionary) => {
        use super::*;
        use crate::image::{
            align_to_eight, section, table, DATA_START, EMPTY_ID, HEADER_SIZE,
            SECTION_ENTRY_SIZE,
        };
        use crate::DictionaryEntry;
        use yivacy_pinyin::{is_erased_spelling, is_pinyin_syllable, strip_code_separators};
        use yivacy_types::{ErrorCode, MAX_ENTRY_CHARS};

        fn sample_dictionary() -> MemoryDictionary {
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 20),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10).with_annotation("问候"),
                DictionaryEntry::from_literal_code("快捷", "@shortcut", 2),
            ])
        }

        fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
            bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }

        fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }

        fn write_u24(bytes: &mut [u8], offset: usize, value: u32) {
            bytes[offset..offset + 3].copy_from_slice(&value.to_le_bytes()[..3]);
        }

        fn read_u32(bytes: &[u8], offset: usize) -> u32 {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
        }

        fn section_range(bytes: &[u8], section_index: usize) -> (usize, usize) {
            let length = |i: usize| read_u32(bytes, HEADER_SIZE + i * SECTION_ENTRY_SIZE) as usize;
            let offset = (0..section_index).fold(DATA_START, |off, i| align_to_eight(off + length(i)));
            (offset, length(section_index))
        }

        #[test]
        fn compilation_deduplicates_canonicalizes_and_validates_scalar_limits() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("词", ["ci"], 1),
                DictionaryEntry::from_syllables("字", ["ci"], 3),
                DictionaryEntry::from_syllables("词", ["ci"], 9),
                DictionaryEntry::from_literal_code("呣", "m", 100),
                DictionaryEntry::from_literal_code("嗯", "ng", 100),
                DictionaryEntry::from_syllables("女", ["nue"], 10),
                DictionaryEntry::from_syllables("卢尔", ["lu", "er"], 10),
            ]);
            assert_eq!(dict.lookup("ci", 8).next().unwrap().text(), "词");
            assert_eq!(dict.lookup("ci", 8).next().unwrap().weight(), 9);
            assert!(dict.lookup("m", 8).next().is_none());
            assert!(dict.lookup("ng", 8).next().is_none());
            assert_eq!(dict.lookup("nve", 8).next().unwrap().text(), "女");
            assert_eq!(dict.lookup("luer", 8).next().unwrap().text(), "卢尔");

            assert!(MemoryDictionary::try_new([DictionaryEntry::from_literal_code("😀".repeat(MAX_ENTRY_CHARS), "ci", 1)]).is_ok());
            assert_eq!(
                MemoryDictionary::try_new([DictionaryEntry::from_literal_code(
                    "a".repeat(MAX_ENTRY_CHARS + 1),
                    "ci",
                    1
                )])
                .err()
                .map(|e| e.code()),
                Some(ErrorCode::Parse)
            );
        }

        #[test]
        fn compiler_preserves_table_and_trie_invariants() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("先", ["xian"], 20),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 900),
                DictionaryEntry::from_literal_code("鲜", "xian", 500),
                DictionaryEntry::from_literal_code("字", "ci", 10),
                DictionaryEntry::from_literal_code("词", "ci", 10),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 50),
                DictionaryEntry::from_syllables("Bluetooth耳机", ["bluetooth", "er", "ji"], 40),
                DictionaryEntry::from_syllables("B站", ["b", "zhan"], 30),
                DictionaryEntry::from_syllables("三无Marblue", ["san", "wu", "marblue"], 20),
                DictionaryEntry::from_literal_code("blue", "blue", 10),
                DictionaryEntry::from_literal_code("bluetooth", "bluetooth", 10),
            ]);
            dict.validate().unwrap();
            let layout = dict.layout;

            let mut prev_syl: Option<&str> = None;
            for idx in 0..layout.syllable_count {
                let syl = dict.syllable_text(idx);
                assert!(!syl.is_empty() && syl.bytes().all(|b| b.is_ascii_lowercase()), "invalid syllable {syl}");
                if let Some(prev) = prev_syl {
                    assert!(prev < syl, "unsorted syllables: {prev} >= {syl}");
                }
                prev_syl = Some(syl);
            }

            let mut reading_keys = Vec::new();
            let mut max_reading_weight = 0i32;
            for key_id in 0..dict.key_count() {
                let key = key_id as u32;
                let code = dict.key_code(key);
                assert_eq!(strip_code_separators(code), code);
                assert!(!is_erased_spelling(code));
                let syls: Vec<_> = dict.key_syllables(key).collect();
                if dict.key_is_authoritative(key) {
                    assert_eq!(syls.concat(), code);
                    assert!(syls.iter().any(|s| is_pinyin_syllable(s)), "authoritative key {code} missing pinyin syllable: {syls:?}");
                    reading_keys.push(key_id);
                    max_reading_weight = max_reading_weight.max(dict.key_max_weight(key));
                } else {
                    assert!(syls.is_empty());
                }
            }

            // Literal "xian" is kept distinct from authoritative reading "xian".
            let edge_key = dict
                .resolve_edge_key_id("xian", Some(&["xi".into(), "an".into()]))
                .unwrap();
            assert_eq!(dict.lookup_key(edge_key, 8).map(|e| e.text()).collect::<Vec<_>>(), vec!["西安"]);
            assert_eq!(layout.item_count(table::KEY_CODES.offsets, 4) - 1, dict.key_count());

            assert_eq!(dict.node(0).max_weight, max_reading_weight);
            let mut seen_readings = vec![false; dict.key_count()];
            for node_idx in 0..layout.spelling_node_count {
                let node = dict.node(node_idx);
                if node.terminal_id != EMPTY_ID {
                    let tid = node.terminal_id as usize;
                    assert!(dict.key_is_authoritative(node.terminal_id));
                    assert!(!seen_readings[tid]);
                    seen_readings[tid] = true;
                    assert!(node.max_weight >= dict.key_max_weight(node.terminal_id));
                }
                for child_idx in node.child_start..node.child_start + node.child_count {
                    let child = dict.node(child_idx);
                    assert!(node.max_weight >= child.max_weight);
                }
            }
            for key_id in reading_keys {
                assert!(seen_readings[key_id]);
            }
        }

        #[test]
        fn lexical_prefix_index_partitions_blocks_and_summarizes_bounds() {
            let dict = MemoryDictionary::new(
                [
                    DictionaryEntry::from_syllables("先", ["xian"], 100),
                    DictionaryEntry::from_syllables("西安", ["xi", "an"], 90),
                    DictionaryEntry::from_literal_code("前界", "xb", 120),
                    DictionaryEntry::from_literal_code("后界", "xo", 130),
                    DictionaryEntry::from_literal_code("零权", "xianx", 0),
                ]
                .into_iter()
                .chain((0..133).map(|i| DictionaryEntry::from_literal_code(format!("零{i}"), "xian", 10))),
            );
            let root = dict.prefix_index_root().unwrap();
            let mut stack = vec![root];
            let mut leaves = Vec::new();
            while let Some(node) = stack.pop() {
                if let Some([left, right]) = node.children() {
                    stack.extend([right, left]);
                } else {
                    assert!(node.rows(node.key_range()).count() <= 64);
                    leaves.push(node);
                }
            }
            assert_eq!(leaves.len(), 3);

            for (prefix, exact) in [("xi", false), ("xian", true), ("xo", true), ("xz", false)] {
                assert_eq!(!dict.prefix_code_range(prefix).is_empty(), prefix != "xz");
                let range = if exact {
                    dict.exact_code_range(prefix)
                } else {
                    dict.prefix_code_range(prefix)
                };
                let actual: Vec<_> = leaves
                    .iter()
                    .flat_map(|leaf| leaf.rows(range.clone()).map(|r| r.row_id))
                    .collect();
                let expected: Vec<_> = if exact {
                    dict.lookup(prefix, usize::MAX).map(|r| r.row_id).collect()
                } else {
                    (0..dict.key_count())
                        .filter(|&k| dict.key_code(k as u32).starts_with(prefix))
                        .flat_map(|k| dict.lookup_key(k as u32, usize::MAX).map(|r| r.row_id))
                        .collect()
                };
                assert_eq!(actual, expected, "prefix={prefix}");
            }

            let summary = root.summary();
            assert!(summary.contains_single);
            let words = summary.words.unwrap();
            assert!(words.has_zero_weight);
            assert_eq!(words.max_weight, 130);
            assert_eq!(words.min_code_len, 2);
        }

        #[test]
        fn image_round_trips_shares_backing_on_clone_and_rejects_corruption() {
            let dict = sample_dictionary();
            dict.validate().unwrap();
            let clone = dict.clone();
            assert_eq!(dict.backing_strong_count(), 2);
            assert_eq!(dict.owner_id(), clone.owner_id());

            let bytes = dict.to_image_bytes().to_vec();
            assert_eq!(&bytes[..4], b"YVDI");
            assert_eq!(DATA_START % 8, 0);

            // Empty annotation section collapses to 0 bytes when no rows carry annotations.
            let unannotated = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 20),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
            ]);
            unannotated.validate().unwrap();
            let unannotated_bytes = unannotated.to_image_bytes();
            assert_eq!(section_range(unannotated_bytes, section::ANNOTATION_ROW_IDS).1, 0);
            assert_eq!(section_range(unannotated_bytes, section::ANNOTATION_OFFSETS).1, 0);
            assert_eq!(section_range(unannotated_bytes, section::ANNOTATION_POOL).1, 0);

            let parsed = MemoryDictionary::from_bytes(bytes.clone()).unwrap();
            parsed.validate().unwrap();
            assert_eq!(parsed, dict);
            assert_ne!(parsed.owner_id(), dict.owner_id());
            assert_eq!(parsed.lookup("ni", 8).next().unwrap().annotation(), None);
            assert_eq!(parsed.lookup("nihao", 8).next().unwrap().annotation(), Some("问候"));

            let shared = MemoryDictionary::from_shared(Arc::new(bytes.clone())).unwrap();
            shared.validate().unwrap();
            assert_eq!(shared, dict);

            drop(dict);
            assert_eq!(clone.backing_strong_count(), 1);

            let mut header_mutations: Vec<Vec<u8>> = vec![
                bytes[..HEADER_SIZE].to_vec(),
                bytes[..DATA_START - 1].to_vec(),
            ];
            let mut bad_magic = bytes.clone();
            bad_magic[..4].copy_from_slice(b"YDI1");
            header_mutations.push(bad_magic);

            for sec in [
                section::KEY_ROW_OFFSETS,
                section::KEY_SYLLABLE_OFFSETS,
                section::SYLLABLE_OFFSETS,
                section::KEY_CODE_OFFSETS,
                section::ROW_TEXT_OFFSETS,
                section::ANNOTATION_OFFSETS,
            ] {
                let mut m = bytes.clone();
                let (start, _) = section_range(&bytes, sec);
                write_u32(&mut m, start, u32::MAX);
                header_mutations.push(m);
            }

            let (nodes, _) = section_range(&bytes, section::SPELLING_NODES);
            let mut bad_child = bytes.clone();
            write_u24(&mut bad_child, nodes, 0x00ff_ffff);
            header_mutations.push(bad_child);

            let mut disconnected = bytes.clone();
            write_u16(&mut disconnected, nodes + 3, 0);
            header_mutations.push(disconnected);

            for (i, mutated) in header_mutations.into_iter().enumerate() {
                let err = MemoryDictionary::from_bytes(mutated).err().unwrap();
                assert_eq!(err.code(), ErrorCode::CorruptPack, "header corruption case {i}");
                assert!(
                    matches!(err.detail(), yivacy_types::ErrorDetail::DictImage(_)),
                    "header corruption case {i} missing DictImage detail: {err}"
                );
            }

            let mut trailing = bytes.clone();
            trailing.extend_from_slice(&[0u8; 8]);
            let trailing_err = MemoryDictionary::from_bytes(trailing).err().unwrap();
            assert_eq!(
                trailing_err.detail(),
                yivacy_types::ErrorDetail::DictImage(yivacy_types::DictImageError::TrailingBytes)
            );

            // Truncating inside inter-section alignment padding reports Truncated, not NonZeroPadding.
            let padded_end = (0..crate::image::SECTION_COUNT - 1)
                .map(|sec| {
                    let (start, len) = section_range(&bytes, sec);
                    start + len
                })
                .find(|&end| end % 8 != 0);
            if let Some(end) = padded_end {
                let trunc_err = MemoryDictionary::from_bytes(bytes[..end].to_vec()).err().unwrap();
                assert_eq!(
                    trunc_err.detail(),
                    yivacy_types::ErrorDetail::DictImage(yivacy_types::DictImageError::Truncated)
                );
            }
        }

        #[test]
        fn mixed_syllables_and_literal_aliases_preserve_casing_and_metrics() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_literal_code("blue", "blue", 50),
                DictionaryEntry::from_literal_code("bluetooth", "bluetooth", 40),
                DictionaryEntry::from_literal_code("A", "a", 30),
                DictionaryEntry::from_syllables("AD钙奶", ["AD", "gai", "nai"], 20),
                DictionaryEntry::from_syllables(
                    "Bluetooth耳机",
                    ["Bluetooth", "er", "ji"],
                    15,
                ),
                DictionaryEntry::from_syllables("三无Marblue", ["san", "wu", "Marblue"], 10),
                DictionaryEntry::from_syllables("A股", ["a", "gu"], 5),
                // Pure non-pinyin multi-token authoritative input is skipped at compile time.
                DictionaryEntry::from_syllables("Model S", ["model", "s"], 100),
            ]);

            assert_eq!(dict.lookup("blue", 8).next().unwrap().text(), "blue");
            assert_eq!(dict.lookup("blve", 8).count(), 0);
            assert_eq!(dict.lookup("sanwumarblue", 8).next().unwrap().text(), "三无Marblue");
            assert_eq!(dict.lookup("models", 8).count(), 0);

            // `single_syllable_codes_for_initial` returns pinyin syllables only.
            let m_codes: Vec<_> = dict.single_syllable_codes_for_initial('m').collect();
            assert!(!m_codes.contains(&"marblue"));

            // Prefix index treats ASCII 'A' as a word (not SingleChar) and uses unit lengths.
            let a_range = dict.exact_code_range("a");
            assert_eq!(a_range.len(), 1);
            let root = dict.prefix_index_root().unwrap();
            assert!(!root.summary().contains_single);
            assert_eq!(root.summary().words.unwrap().min_text_len, 1);
            assert_eq!(root.summary().words.unwrap().max_text_len, 3);
        }
    };
    (search) => {
        use crate::DictionaryEntry;
        use std::sync::Arc;
        use yivacy_pinyin::{PinyinGraph, SpellingRules, scoring_penalties};
        use yivacy_rules::{AbbreviationConfig, EngineParameters};

        #[test]
        fn spelling_search_supports_mixed_abbreviations_budgets_and_ambiguous_splits() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
                DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
                DictionaryEntry::from_syllables("吃饭", ["chi", "fan"], 40),
                DictionaryEntry::from_syllables("城市", ["cheng", "shi"], 50),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 15),
                DictionaryEntry::from_syllables("庄", ["zhuang"], 12),
            ]);
            let rules = SpellingRules::default();

            let mixed = dict.codes_matching_spelling("jtchishenme", &rules, 4_096, 64, None).unwrap();
            let jt = mixed
                .iter()
                .find(|m| dict.key_code(m.key_id) == "jintianchishenme")
                .unwrap();
            assert_eq!(jt.omitted_letters, 5);
            assert_eq!(jt.match_penalty, 2 * scoring_penalties::SPELLING_ABBREVIATION_PENALTY_Q16);

            // Retroflex digraphs match both single-letter and digraph initials without cross-bleeding.
            let digraph = dict.codes_matching_spelling("zhh", &rules, 4_096, 64, None).unwrap();
            assert!(digraph.iter().any(|m| dict.key_code(m.key_id) == "zhihui"));
            assert!(digraph.iter().all(|m| dict.key_code(m.key_id) != "chifan"));
            // Ambiguous full codes index alternate splits ("xian" -> "xa", "xan").
            for abbr in ["xa", "xan"] {
                assert!(dict
                    .codes_matching_spelling(abbr, &rules, 4_096, 64, None)
                    .unwrap()
                    .iter()
                    .any(|m| dict.key_code(m.key_id) == "xian"));
            }

            // State budget caps abort deep spelling paths cleanly.
            assert!(dict.codes_matching_spelling("jtchishenme", &rules, 0, 64, None).unwrap().is_empty());
            assert!(dict.codes_matching_spelling("jtchishenme", &rules, 1, 64, None).unwrap().is_empty());
        }

        #[test]
        fn spelling_rules_configuration_controls_both_index_and_graph_matches() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("招商", ["zhao", "shang"], 10),
            ]);
            for (first_letter, retroflex) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut params = EngineParameters::default();
                params.pinyin.abbreviations.clear();
                if first_letter {
                    params.pinyin.abbreviations.push(AbbreviationConfig::FirstLetter);
                }
                if retroflex {
                    params.pinyin.abbreviations.push(AbbreviationConfig::InitialPrefixes {
                        prefixes: vec!["zh".into(), "ch".into(), "sh".into()],
                    });
                }
                let rules = Arc::new(SpellingRules::new(&params));
                for (input, code, enabled) in [
                    ("nh", "nihao", first_letter),
                    ("zhsh", "zhaoshang", retroflex),
                ] {
                    let index_hit = dict
                        .codes_matching_spelling(input, &rules, 4_096, 64, None)
                        .unwrap()
                        .iter()
                        .any(|m| dict.key_code(m.key_id) == code);
                    let graph = PinyinGraph::new_incremental_with_rules(input, 0, None, Arc::clone(&rules));
                    let (graph_matches, _) =
                        dict.codes_matching_pinyin_graph(&graph, 0, 512, 64, None, None).unwrap();
                    let graph_hit = graph_matches
                        .iter()
                        .any(|m| dict.key_code(m.key_id) == code && m.end == input.len());
                    assert_eq!(index_hit, enabled, "index {input} fl={first_letter} r={retroflex}");
                    assert_eq!(graph_hit, enabled, "graph {input} fl={first_letter} r={retroflex}");
                }
            }
        }

        #[test]
        fn high_weight_deep_spelling_survives_state_and_result_limits() {
            let firsts = ["ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "ju", "juan"];
            let seconds = ["na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "ni", "nian"];
            let thirds = ["ha", "hai", "han", "hang", "hao", "he", "hen", "heng", "hong", "hu"];
            let mut entries = Vec::with_capacity(1000);
            for f in firsts {
                for s in seconds {
                    for t in thirds {
                        let weight = if (f, s, t) == ("ji", "na", "ha") { 1_000_000 } else { 10 };
                        entries.push(DictionaryEntry::from_syllables(format!("{f}{s}{t}"), [f, s, t, "shi"], weight));
                    }
                }
            }
            let dict = MemoryDictionary::new(entries);
            let rules = SpellingRules::default();
            let matches = dict.codes_matching_spelling("jnhs", &rules, 4_096, 8, None).unwrap();
            assert_eq!(matches.len(), 8);
            assert_eq!(dict.key_code(matches[0].key_id), "jinahashi");
        }

        #[test]
        fn pinyin_graph_search_honors_boundaries_corrections_weights_and_incremental_cache() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("先", ["xian"], 10),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 900),
                DictionaryEntry::from_syllables("是", ["shi"], 20),
                DictionaryEntry::from_syllables("你", ["ni"], 10),
                DictionaryEntry::from_syllables("好", ["hao"], 10_000),
            ]);

            // Best reading wins by weight when unseparated.
            let xian = dict
                .codes_matching_pinyin_graph(&PinyinGraph::new("xian", 0), 0, 128, 16, None, None)
                .unwrap()
                .0;
            assert!(dict.key_syllables(xian[0].key_id).eq(["xi", "an"]));

            // Apostrophe rejects single-syllable "xian".
            let sep = dict
                .codes_matching_pinyin_graph(&PinyinGraph::new("xi'an", 0), 0, 128, 32, None, None)
                .unwrap()
                .0;
            assert!(sep.iter().any(|m| m.end == 5 && dict.key_syllables(m.key_id).eq(["xi", "an"])));
            assert!(!sep.iter().any(|m| m.end == 5 && dict.key_syllables(m.key_id).eq(["xian"])));

            // Corrections require matching max_edits budget.
            let sji = PinyinGraph::new("sji", 1);
            assert!(dict
                .codes_matching_pinyin_graph(&sji, 1, 128, 16, None, None)
                .unwrap()
                .0
                .iter()
                .any(|m| dict.key_code(m.key_id) == "shi" && m.correction_edits == 1));
            assert!(dict
                .codes_matching_pinyin_graph(&sji, 0, 128, 16, None, None)
                .unwrap()
                .0
                .iter()
                .all(|m| !(m.end == 3 && dict.key_code(m.key_id) == "shi")));

            // Incremental graph cache shares closed start positions and matches cold build.
            let before = "ni".repeat(12);
            let after = format!("{before}hao");
            let old_graph = PinyinGraph::new(&before, 0);
            let (old_matches, old_cache) = dict
                .codes_matching_pinyin_graph(&old_graph, 0, 128, 1, None, None)
                .unwrap();
            let new_graph = PinyinGraph::new_incremental(&after, 0, Some(&old_graph));
            let (inc, new_cache) = dict
                .codes_matching_pinyin_graph(&new_graph, 0, 128, 1, Some(&old_cache), None)
                .unwrap();
            let cold = dict
                .codes_matching_pinyin_graph(&PinyinGraph::new(&after, 0), 0, 128, 1, None, None)
                .unwrap()
                .0;
            assert_eq!(inc, cold);
            assert_eq!(dict.key_code(old_matches[0].key_id), "ni");
            assert_eq!(dict.key_code(inc[0].key_id), "hao");
            assert!(old_cache.shares_start_with(&new_cache, 0));
        }

        #[test]
        fn broad_spelling_branches_keep_initial_boundaries_and_separators() {
            let syllables = [
                "ba", "bei", "chi", "da", "fa", "gao", "hu", "ji", "ke", "li",
                "mi", "ni", "pu", "qi", "ren", "shi", "tian", "xi", "yi", "zi", "zuo",
            ];
            let dict = MemoryDictionary::new(syllables.map(|syllable| {
                DictionaryEntry::from_syllables(syllable, [syllable, "hao"], 10)
            }));
            let rules = SpellingRules::default();
            for (input, expected) in [
                ("b'h", vec!["bahao", "beihao"]),
                ("shh", vec!["shihao"]),
                ("zh", vec!["zihao", "zuohao"]),
                ("oh", vec![]),
            ] {
                let mut codes: Vec<_> = dict.codes_matching_spelling(input, &rules, 128, 32, None)
                    .unwrap().into_iter().map(|item| dict.key_code(item.key_id)).collect();
                codes.sort_unstable();
                assert_eq!(codes, expected, "{input}");
            }
        }

        #[test]
        fn smaller_graph_limit_also_bounds_leading_matches() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("先", ["xian"], 10),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 20),
            ]);
            let graph = PinyinGraph::new("xian", 0);
            let search = |limit, cache| {
                dict.codes_matching_pinyin_graph(&graph, 0, 128, limit, cache, None).unwrap()
            };
            let (_, wide) = search(8, None);
            assert!(wide.leading_matches().len() > 1);
            let (matches, narrow) = search(1, Some(&wide));
            assert_eq!(narrow.leading_matches(), matches);
            assert_eq!((matches, narrow), search(1, None));
        }

        #[test]
        fn graph_cache_reuses_closed_starts_and_invalidates_changed_outgoing_edges() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 20),
                DictionaryEntry::from_syllables("西", ["xi"], 30),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 40),
                DictionaryEntry::from_syllables("先", ["xian"], 50),
                DictionaryEntry::from_syllables("蓝牙", ["bluetooth"], 60),
            ]);
            for edits in [0, 1] {
                let mut previous = None;
                for input in ["nini'xi", "nini'xia", "nini'xian", "ni'xi'an", "ni'xi", "ni", "ni'", "xi'an"] {
                    let graph = PinyinGraph::new(input, edits);
                    let search = |cache| dict.codes_matching_pinyin_graph(&graph, edits, 128, 32, cache, None).unwrap();
                    let (matches, cache) = search(previous.as_ref());
                    let (cold, cold_cache) = search(None);
                    assert_eq!(matches, cold, "{input}");
                    assert_eq!(cache, cold_cache, "{input}");
                    if edits == 0 && input == "nini'xia" {
                        assert!(cache.shares_start_with(previous.as_ref().unwrap(), 0));
                    }
                    previous = Some(cache);
                }
            }
        }

        #[test]
        fn mixed_entry_search_supports_abbreviations_partials_and_long_token_cache() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 500),
                DictionaryEntry::from_syllables("B站", ["b", "zhan"], 400),
                DictionaryEntry::from_syllables("Bluetooth耳机", ["bluetooth", "er", "ji"], 300),
                DictionaryEntry::from_syllables("三无Marblue", ["san", "wu", "marblue"], 200),
            ]);
            let rules = SpellingRules::default();

            let adgn = dict.codes_matching_spelling("adgn", &rules, 4_096, 64, None).unwrap();
            assert!(adgn.iter().any(|m| dict.key_code(m.key_id) == "adgainai"));
            let agn = dict.codes_matching_spelling("agn", &rules, 4_096, 64, None).unwrap();
            assert!(!agn.iter().any(|m| dict.key_code(m.key_id) == "adgainai"));

            let partial = dict
                .codes_matching_pinyin_graph(&PinyinGraph::new("sanwumarb", 0), 0, 128, 16, None, None)
                .unwrap()
                .0;
            assert!(partial.iter().any(|m| dict.key_code(m.key_id) == "sanwumarblue" && m.is_partial && m.end == 9));

            // Incremental cache must invalidate back past 9-char non-pinyin token `bluetooth`.
            let before = "bluetoot";
            let after = "bluetootherji";
            let old_graph = PinyinGraph::new(before, 0);
            let (_, old_cache) = dict
                .codes_matching_pinyin_graph(&old_graph, 0, 128, 16, None, None)
                .unwrap();
            let mut inc_graph = old_graph;
            let mut inc_cache = old_cache;
            for suffix in ["h", "e", "r", "j", "i"] {
                let next_input = format!("{}{suffix}", inc_graph.input());
                let next_graph = PinyinGraph::new_incremental(&next_input, 0, Some(&inc_graph));
                let (matches, cache) = dict
                    .codes_matching_pinyin_graph(&next_graph, 0, 128, 16, Some(&inc_cache), None)
                    .unwrap();
                inc_graph = next_graph;
                inc_cache = cache;
                if inc_graph.input() == after {
                    let cold = dict
                        .codes_matching_pinyin_graph(&PinyinGraph::new(after, 0), 0, 128, 16, None, None)
                        .unwrap()
                        .0;
                    assert_eq!(matches, cold);
                    assert!(matches.iter().any(|m| dict.key_code(m.key_id) == "bluetootherji" && !m.is_partial));
                }
            }
        }

        #[test]
        fn graph_search_deduplicates_end_key_and_enables_non_pinyin_corrections() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("宵夜", ["xiao", "ye"], 2_000),
                DictionaryEntry::from_syllables("效应", ["xiao", "ying"], 20_000),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 5_000),
            ]);
            let graph = PinyinGraph::new("xiaoy", 0);
            let (matches, _) = dict
                .codes_matching_pinyin_graph(&graph, 0, 128, 32, None, None)
                .unwrap();
            let xiaoye_edges: Vec<_> = matches
                .iter()
                .filter(|m| dict.key_code(m.key_id) == "xiaoye" && m.start == 0 && m.end == 5)
                .collect();
            assert_eq!(xiaoye_edges.len(), 1, "expected deduplicated edge, got {xiaoye_edges:?}");
            assert!(xiaoye_edges[0].is_abbreviation);
            assert!(!xiaoye_edges[0].is_partial);

            let corr_graph = PinyinGraph::new("adgianai", 1);
            let (corr_matches, _) = dict
                .correction_codes_matching_pinyin_graph(&corr_graph, 1, 128, 32, None, None)
                .unwrap();
            assert!(
                corr_matches
                    .iter()
                    .any(|m| dict.key_code(m.key_id) == "adgainai" && m.correction_edits == 1),
                "mixed entry should participate in correction graph search: {corr_matches:?}"
            );

            // Cross-row neighbor and omission corrections must not be tagged as abbreviations.
            let dict_corr = MemoryDictionary::new([
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 5_000),
            ]);
            for (typed, len) in [("beijng", 6)] {
                let g = PinyinGraph::new(typed, 1);
                let (m, _) = dict_corr
                    .correction_codes_matching_pinyin_graph(&g, 1, 128, 32, None, None)
                    .unwrap();
                let hit = m
                    .iter()
                    .find(|item| dict_corr.key_code(item.key_id) == "beijing" && item.end == len)
                    .expect("correction match should exist");
                assert!(!hit.is_abbreviation, "typed={typed} hit={hit:?}");
            }
        }
    };
}
