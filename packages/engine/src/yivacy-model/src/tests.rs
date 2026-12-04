macro_rules! yivacy_tests {
    (support) => {
        use std::collections::BTreeMap;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_pinyin::{ReadingTrie, SyllableTrie};
        use yivacy_types::{
            ContextScoreSnapshot, LearnedWord, LearnedWordGroup, LearnedWordLayer, LearningToken,
        };

        #[derive(Clone, Default)]
        #[allow(dead_code)]
        struct TestLearnedLayer {
            groups: Vec<LearnedWordGroup>,
            trie: SyllableTrie,
        }

        impl TestLearnedLayer {
            #[allow(dead_code)]
            fn new(words: Vec<LearnedWord>) -> Self {
                let mut grouped = BTreeMap::<Vec<String>, Vec<LearnedWord>>::new();
                for word in words {
                    if !word.reading.is_empty() {
                        grouped.entry(word.reading.clone()).or_default().push(word);
                    }
                }
                let mut groups = Vec::with_capacity(grouped.len());
                let mut trie = SyllableTrie::default();
                for (reading, mut group_words) in grouped {
                    group_words.sort_by(LearnedWord::preference_order);
                    let max_priority = group_words[0].preference_q16;
                    let group_index = groups.len();
                    trie.insert(&reading, group_index, max_priority);
                    groups.push(LearnedWordGroup {
                        reading,
                        words: group_words,
                    });
                }
                Self { groups, trie }
            }
        }

        impl LearnedWordLayer for TestLearnedLayer {
            fn is_empty(&self) -> bool {
                self.groups.is_empty()
            }

            fn root(&self) -> usize {
                self.trie.root()
            }

            fn child(&self, node: usize, syllable: &str) -> Option<usize> {
                self.trie.child(node, syllable)
            }

            fn non_pinyin_children(&self, node: usize) -> &[(String, usize)] {
                self.trie.non_pinyin_children(node)
            }

            fn group_index(&self, node: usize) -> Option<usize> {
                self.trie.group_index(node)
            }

            fn subtree_max_preference_q16(&self, node: usize) -> i32 {
                self.trie.subtree_max_priority(node)
            }

            fn group(&self, group_index: usize) -> Option<&LearnedWordGroup> {
                self.groups.get(group_index)
            }
        }

        #[allow(dead_code)]
        fn make_dict(rows: &[(&str, &str, i32, &[&str])]) -> MemoryDictionary {
            MemoryDictionary::new(rows.iter().map(|(code, text, weight, reading)| {
                DictionaryEntry {
                    text: (*text).to_owned(),
                    code: (*code).to_owned(),
                    syllables: reading.iter().map(|s| (*s).to_owned()).collect(),
                    reading_is_authoritative: !reading.is_empty(),
                    weight: *weight,
                    annotation: None,
                }
            }))
        }

        #[allow(dead_code)]
        fn tok(code: &str, text: &str, reading: &[&str]) -> LearningToken {
            LearningToken {
                code: code.to_owned(),
                text: text.to_owned(),
                reading: reading.iter().map(|s| (*s).to_owned()).collect(),
            }
        }

        #[derive(Default)]
        #[allow(dead_code)]
        struct TestUserContext {
            bigrams: BTreeMap<(String, String), i32>,
            history_scores: BTreeMap<(Vec<String>, String), i32>,
            history_window: Option<usize>,
            word_prefs: BTreeMap<String, i32>,
            phrase_bonuses: BTreeMap<(String, String), i32>,
            permanent: BTreeMap<(String, String), bool>,
            learned_words: Option<TestLearnedLayer>,
            active: bool,
        }

        impl ContextScoreSnapshot for TestUserContext {
            fn has_ranking_data(&self) -> bool {
                self.active
            }

            fn context_history_window(&self, _history: &[String]) -> Option<usize> {
                self.history_window
            }

            fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
                self.bigrams
                    .get(&(previous_word.to_owned(), next_word.to_owned()))
                    .copied()
                    .unwrap_or(0)
            }

            fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
                let effective = match self.history_window {
                    Some(window) => {
                        let start = history.len().saturating_sub(window);
                        history[start..].to_vec()
                    }
                    None => history.to_vec(),
                };
                if let Some(&score) = self
                    .history_scores
                    .get(&(effective, next_word.to_owned()))
                {
                    return score;
                }
                history
                    .last()
                    .map_or(0, |prev| self.score_q16(prev, next_word))
            }

            fn word_preference_q16(&self, word: &str) -> i32 {
                self.word_prefs.get(word).copied().unwrap_or(0)
            }

            fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                self.phrase_bonuses
                    .get(&(code.to_owned(), text.to_owned()))
                    .copied()
                    .unwrap_or(0)
            }

            fn prefix_user_score_upper_bound_q16(
                &self,
                history: &[String],
                code_prefix: &str,
                weight_percent: u8,
            ) -> Option<i32> {
                if !self.active {
                    return Some(0);
                }
                let max_ctx = history
                    .last()
                    .and_then(|prev| {
                        self.bigrams
                            .iter()
                            .filter(|((p, _), _)| p == prev)
                            .map(|(_, s)| *s)
                            .max()
                    })
                    .unwrap_or(0)
                    .max(0);
                let scaled_ctx = i32::try_from(
                    i64::from(max_ctx).saturating_mul(i64::from(weight_percent)) / 100,
                )
                .unwrap_or(i32::MAX);
                let max_word = self.word_prefs.values().copied().max().unwrap_or(0).max(0);
                let max_phrase = self
                    .phrase_bonuses
                    .iter()
                    .filter(|((c, _), _)| c.starts_with(code_prefix))
                    .map(|(_, s)| *s)
                    .max()
                    .unwrap_or(0)
                    .max(0);
                Some(scaled_ctx.saturating_add(max_word.max(max_phrase)))
            }

            fn learned_word_layer(&self) -> Option<&dyn LearnedWordLayer> {
                self.learned_words
                    .as_ref()
                    .map(|layer| layer as &dyn LearnedWordLayer)
            }

            fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
                self.permanent
                    .get(&(code.to_owned(), text.to_owned()))
                    .copied()
                    .unwrap_or(false)
            }
        }
    };
    (gram_support) => {
        struct TempGram(std::path::PathBuf);
        impl TempGram {
            fn write(bytes: &[u8]) -> Self {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let module = module_path!().replace("::", "_");
                let path = std::env::temp_dir().join(format!(
                    "yivacy-gram-{module}-{}-{}.gram",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                std::fs::write(&path, bytes).unwrap();
                Self(path)
            }
            fn path(&self) -> &std::path::Path { &self.0 }
        }
        impl Drop for TempGram {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }

        #[derive(Default)]
        struct Trie {
            value: Option<u32>,
            children: std::collections::BTreeMap<u8, Trie>,
        }
        impl Trie {
            fn insert(&mut self, key: &[u8], value: u32) {
                let mut cur = self;
                for &b in key {
                    cur = cur.children.entry(b).or_default();
                }
                cur.value = Some(value);
            }
        }

        fn build_gram_bytes(entries: &[(&[u8], u32)]) -> Vec<u8> {
            let mut root = Trie::default();
            for (k, v) in entries {
                root.insert(k, *v);
            }
            let mut array = vec![0u32; 512];
            let mut used = std::collections::HashSet::<u32>::from([0u32]);
            let mut used_bases = std::collections::HashSet::<u32>::new();

            fn place(
                node: &Trie,
                node_idx: u32,
                label_bits: u32,
                array: &mut Vec<u32>,
                used: &mut std::collections::HashSet<u32>,
                used_bases: &mut std::collections::HashSet<u32>,
            ) {
                let has_leaf = node.value.is_some();
                let mut base = 1u32;
                loop {
                    let off = node_idx ^ base;
                    let off_ok = off < 512 || (off & 0xff) == 0;
                    let leaf_ok = !has_leaf || !used.contains(&base);
                    let base_ok = !used_bases.contains(&base);
                    let children_ok = node.children.keys().all(|&b| {
                        let target = base ^ u32::from(b);
                        target != 0 && !used.contains(&target) && !(has_leaf && target == base)
                    });
                    if off_ok && leaf_ok && base_ok && children_ok {
                        break;
                    }
                    base += 1;
                }
                used_bases.insert(base);
                if let Some(val) = node.value {
                    used.insert(base);
                    let needed_leaf = base as usize + 1;
                    if array.len() < needed_leaf {
                        array.resize(needed_leaf, 0);
                    }
                    array[base as usize] = val | (1 << 31);
                }
                for &b in node.children.keys() {
                    used.insert(base ^ u32::from(b));
                }
                let needed = used.iter().copied().max().unwrap_or(0).max(node_idx) as usize + 1;
                if array.len() < needed {
                    array.resize(needed, 0);
                }
                let off = node_idx ^ base;
                let off_bits = if off < 512 { off << 10 } else { ((off >> 8) << 10) | (1 << 9) };
                let leaf_flag = if has_leaf { 1 << 8 } else { 0 };
                array[node_idx as usize] = off_bits | leaf_flag | label_bits;
                for (&b, child) in &node.children {
                    place(
                        child,
                        base ^ u32::from(b),
                        u32::from(b),
                        array,
                        used,
                        used_bases,
                    );
                }
            }

            let mut root_base = 1u32;
            loop {
                let off_ok = root_base < 512 || (root_base & 0xff) == 0;
                if off_ok && root.children.keys().all(|&b| (root_base ^ u32::from(b)) != 0) {
                    break;
                }
                root_base += 1;
            }
            used_bases.insert(root_base);
            for &b in root.children.keys() {
                used.insert(root_base ^ u32::from(b));
            }
            let off_bits = if root_base < 512 { root_base << 10 } else { ((root_base >> 8) << 10) | (1 << 9) };
            array[0] = off_bits;
            for (&b, child) in &root.children {
                place(
                    child,
                    root_base ^ u32::from(b),
                    u32::from(b),
                    &mut array,
                    &mut used,
                    &mut used_bases,
                );
            }
            let len = (used.iter().copied().max().unwrap_or(1) as usize + 1).max(2);
            array.truncate(len);

            let mut out = vec![0u8; 44];
            let format = b"Rime::Grammar/1.0";
            out[..format.len()].copy_from_slice(format);
            out[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
            out[40..44].copy_from_slice(&4i32.to_le_bytes());
            for unit in array {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
    };
    (scoring) => {
        yivacy_tests!(support);
        use super::*;
        use crate::weights::DictionaryWeightScale;

        #[test]
        fn corpus_scale_invariance_and_zero_frequency_priors_hold() {
            let base_dict = make_dict(&[
                ("yi", "一", 1_000, &["yi"]),
                ("yi", "乙", 10, &["yi"]),
                ("yi", "〇", 0, &["yi"]),
            ]);
            let scaled_dict = make_dict(&[
                ("yi", "一", 10_000, &["yi"]),
                ("yi", "乙", 100, &["yi"]),
                ("yi", "〇", 0, &["yi"]),
            ]);
            let base_scale = DictionaryWeightScale::new(&base_dict);
            let scaled_scale = DictionaryWeightScale::new(&scaled_dict);

            assert_eq!(base_scale.score_q16(1_000), scaled_scale.score_q16(10_000));
            assert_eq!(base_scale.score_q16(10), scaled_scale.score_q16(100));
            assert!(base_scale.score_q16(10) > base_scale.score_q16(0));
            assert!(base_scale.score_q16(0) < 0);

            let zero_entry = base_dict
                .lookup("yi", usize::MAX)
                .into_iter()
                .find(|e| e.text() == "〇")
                .unwrap();
            let zero_meta = PreparedEntryMetadata::new(
                BeamEntry::Image(zero_entry),
                &BeamModelSettings::default_test(),
                None,
            );
            assert!(zero_meta.score_q16 < 0);
        }

        #[test]
        fn user_history_window_caches_windowed_scores_and_respects_penalties() {
            let mut ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            ctx.bigrams.insert(("前".into(), "后".into()), 10_000);
            ctx.history_scores.insert((vec!["前".into()], "后".into()), 12_000);

            let dict = make_dict(&[("hou", "后", 100, &["hou"])]);
            let entry = dict.lookup("hou", 1).into_iter().next().unwrap();
            let settings = BeamModelSettings::new(100, 3);
            let meta = PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None);

            struct StubPath {
                prev: &'static str,
                last: &'static str,
                edges: u16,
                history: HistorySnapshot,
            }
            impl ScoredPathContext for StubPath {
                fn score_q16(&self) -> i64 { 0 }
                fn octagram_score_q16(&self) -> i64 { 0 }
                fn user_score_q16(&self) -> i64 { 0 }
                fn edge_count(&self) -> u16 { self.edges }
                fn previous_word(&self) -> &str { self.prev }
                fn last_word(&self) -> &str { self.last }
                fn history_snapshot(&self, _initial: &[LearningToken]) -> &HistorySnapshot {
                    &self.history
                }
            }

            let mut cache = BeamScoreCache::default();
            let path_a = StubPath {
                prev: "远A",
                last: "前",
                edges: 0,
                history: HistorySnapshot::new(vec!["远A".into(), "前".into()]),
            };
            let path_b = StubPath {
                prev: "远B",
                last: "前",
                edges: 1,
                history: HistorySnapshot::new(vec!["远B".into(), "前".into()]),
            };

            let windowed = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&ctx),
            };
            let score_a = windowed.extension_score_parts_q16(
                &path_a,
                &ExtensionScoreInput {
                    entry: BeamEntry::Image(entry),
                    ends_input: true,
                    has_prior_edge: false,
                    is_correction_edge: false,
                    settings: &settings,
                    edge_penalty_q16: 0,
                    embedded_literal_penalty_q16: 0,
                    prepared_context: None,
                    prepared_entry: &meta,
                    prepared_user_score: None,
                    prepared_octagram_score: None,
                },
                Some(&mut cache),
            );
            assert_eq!(score_a.user, 6_000);
            assert_eq!(score_a.boundary_penalty, 0);
            assert_eq!(cache.user_scores.len(), 1);

            let score_b = windowed.extension_score_parts_q16(
                &path_b,
                &ExtensionScoreInput {
                    entry: BeamEntry::Image(entry),
                    ends_input: true,
                    has_prior_edge: false,
                    is_correction_edge: false,
                    settings: &settings,
                    edge_penalty_q16: 500,
                    embedded_literal_penalty_q16: 0,
                    prepared_context: None,
                    prepared_entry: &meta,
                    prepared_user_score: None,
                    prepared_octagram_score: None,
                },
                Some(&mut cache),
            );
            // Shares cached window entry despite different earlier token "远B".
            assert_eq!(cache.user_scores.len(), 1);
            assert_eq!(score_b.user, score_a.user);
            assert!(score_b.boundary_penalty > 0);
            assert!(score_b.scores(&path_b).0 < score_a.scores(&path_a).0);

            // Non-windowed scoring with distinct history preserves separate cache keys.
            let mut unwindowed_ctx = TestUserContext {
                active: true,
                history_window: None,
                ..Default::default()
            };
            unwindowed_ctx.bigrams.insert(("前".into(), "后".into()), 10_000);
            let unwindowed = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&unwindowed_ctx),
            };
            let path_a2 = StubPath {
                prev: "远A",
                last: "前",
                edges: 0,
                history: HistorySnapshot::new(vec!["远A".into(), "前".into()]),
            };
            let path_b2 = StubPath {
                prev: "远B",
                last: "前",
                edges: 1,
                history: HistorySnapshot::new(vec!["远B".into(), "前".into()]),
            };
            let _ = unwindowed.extension_score_parts_q16(
                &path_a2,
                &ExtensionScoreInput {
                    entry: BeamEntry::Image(entry),
                    ends_input: true,
                    has_prior_edge: false,
                    is_correction_edge: false,
                    settings: &settings,
                    edge_penalty_q16: 0,
                    embedded_literal_penalty_q16: 0,
                    prepared_context: None,
                    prepared_entry: &meta,
                    prepared_user_score: None,
                    prepared_octagram_score: None,
                },
                Some(&mut cache),
            );
            let _ = unwindowed.extension_score_parts_q16(
                &path_b2,
                &ExtensionScoreInput {
                    entry: BeamEntry::Image(entry),
                    ends_input: true,
                    has_prior_edge: false,
                    is_correction_edge: false,
                    settings: &settings,
                    edge_penalty_q16: 0,
                    embedded_literal_penalty_q16: 0,
                    prepared_context: None,
                    prepared_entry: &meta,
                    prepared_user_score: None,
                    prepared_octagram_score: None,
                },
                Some(&mut cache),
            );
            assert_eq!(cache.user_scores.len(), 3);
        }

        #[test]
        fn octagram_context_merges_into_root_words_without_entering_user_history() {
            let one = [yivacy_types::LearningToken {
                code: "chi".into(),
                text: "吃".into(),
                reading: vec!["chi".into()],
            }];
            let two_short = [
                yivacy_types::LearningToken {
                    code: "zhen".into(),
                    text: "真".into(),
                    reading: vec!["zhen".into()],
                },
                yivacy_types::LearningToken {
                    code: "hao".into(),
                    text: "好".into(),
                    reading: vec!["hao".into()],
                },
            ];
            let two_long = [
                yivacy_types::LearningToken {
                    code: "jintian".into(),
                    text: "今天".into(),
                    reading: vec!["jin".into(), "tian".into()],
                },
                yivacy_types::LearningToken {
                    code: "tianqi".into(),
                    text: "天气".into(),
                    reading: vec!["tian".into(), "qi".into()],
                },
            ];

            assert_eq!(resolve_initial_octagram_words(&[], "喜欢"), ("".into(), "喜欢".into()));
            assert_eq!(resolve_initial_octagram_words(&one, "喜欢"), ("喜欢".into(), "吃".into()));
            assert_eq!(resolve_initial_octagram_words(&two_short, "今天"), ("今天真".into(), "好".into()));
            assert_eq!(resolve_initial_octagram_words(&two_long, "前文"), ("前文今天".into(), "天气".into()));

            let five_plus = [
                yivacy_types::LearningToken {
                    code: "jintiantianqi".into(),
                    text: "今天天气".into(),
                    reading: vec!["jin".into(), "tian".into(), "tian".into(), "qi".into()],
                },
                yivacy_types::LearningToken {
                    code: "zhenhao".into(),
                    text: "真好".into(),
                    reading: vec!["zhen".into(), "hao".into()],
                },
            ];
            assert_eq!(
                resolve_initial_octagram_words(&five_plus, "前文"),
                ("今天天气".into(), "真好".into())
            );

            let root = RootScoringPath::new(&[], "喜欢");
            assert_eq!(root.previous_word(), "");
            assert_eq!(root.last_word(), "喜欢");
            assert!(root.history_snapshot(&[]).tokens.is_empty());
        }
    };
    (recall) => {
        yivacy_tests!(support);
        use super::*;
        use std::sync::atomic::AtomicBool;

        #[test]
        fn exact_recall_honors_hard_boundaries_and_returns_all_matches() {
            let dict = make_dict(&[
                ("xian", "西安", 100, &["xian"]),
                ("xian", "先贤", 50, &["xian"]),
                ("xian", "闲仙", 20, &["xian"]),
                ("xi", "西", 80, &["xi"]),
                ("an", "安", 90, &["an"]),
            ]);
            let boundary_analysis = SegmentationAnalysis::new(&dict, "xi'an", 0);
            let boundary_hits =
                exact_candidates_with_analysis(&dict, &boundary_analysis, |_| {}, None).unwrap();
            assert!(boundary_hits.is_empty());

            let full_analysis = SegmentationAnalysis::new(&dict, "xian", 0);
            let all_hits =
                exact_candidates_with_analysis(&dict, &full_analysis, |_| {}, None).unwrap();
            assert_eq!(all_hits.len(), 3);
            assert_eq!(all_hits[0].candidate.text, "西安");
            assert_eq!(all_hits[1].candidate.text, "先贤");
            assert_eq!(all_hits[2].candidate.text, "闲仙");
        }

        #[test]
        fn prefix_trie_pruning_avoids_exhaustive_scan_and_stops_on_cancellation() {
            let mut entries: Vec<_> = (0..80usize)
                .map(|i| DictionaryEntry {
                    text: format!("词{i:02}"),
                    code: format!("ni{}", char::from(b'a' + (i % 26) as u8)),
                    syllables: Vec::new(),
                    reading_is_authoritative: false,
                    weight: (1 + (i % 10)) as i32,
                    annotation: None,
                })
                .collect();
            entries.push(DictionaryEntry {
                text: "你好".into(),
                code: "nihao".into(),
                syllables: vec!["ni".into(), "hao".into()],
                reading_is_authoritative: true,
                weight: 10_000,
                annotation: None,
            });
            let dict = MemoryDictionary::new(entries);

            let keys = dict.prefix_code_range("ni");
            let mut recall = PrefixRecall::new(&dict, 2, 1, None, |_| {}, None);
            recall
                .collect(dict.prefix_index_root().unwrap(), &keys, PrefixRowClass::Any)
                .unwrap();
            assert!(
                recall.visited_word_rows < 81,
                "expected block pruning to scan fewer than 81 rows, visited {}",
                recall.visited_word_rows
            );
            let winners = recall.selection.finish();
            assert_eq!(winners.len(), 1);
            assert_eq!(winners[0].candidate.text, "你好");

            let cancelled = AtomicBool::new(true);
            assert!(prefix_candidates(
                &dict,
                "ni",
                RecallOptions {
                    limit: 4,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: Some(&cancelled),
                },
                None,
                |_| {},
            )
            .is_none());
        }

        #[test]
        fn prefix_recall_honors_apostrophe_boundaries_and_literal_ascii_words() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 1_000),
                DictionaryEntry::from_syllables("现代", ["xian", "dai"], 2_000),
                DictionaryEntry::from_syllables("5G手机", ["wu", "g", "shou", "ji"], 0),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 0),
                DictionaryEntry::from_literal_code("A", "a", 500),
                DictionaryEntry::from_literal_code("AI", "ai", 1_000),
            ]);
            let opts = |limit| RecallOptions {
                limit,
                excluded_texts: None,
                has_context: false,
                cancellation: None,
            };

            let xian_sep = prefix_candidates(&dict, "xi'an", opts(8), None, |_| {}).unwrap();
            assert!(xian_sep.iter().any(|c| c.candidate.text == "西安"));
            assert!(!xian_sep.iter().any(|c| c.candidate.text == "现代"));

            let wug_prefix = prefix_candidates(&dict, "wu'g", opts(8), None, |_| {}).unwrap();
            assert!(wug_prefix.iter().any(|c| c.candidate.text == "5G手机"));

            let ad_prefix = prefix_candidates(&dict, "ad'ga", opts(8), None, |_| {}).unwrap();
            assert!(ad_prefix.iter().any(|c| c.candidate.text == "AD钙奶"));

            // Literal single-letter ASCII "A" is retained via word budget rather than SingleChar.
            let a_hits = prefix_candidates(&dict, "ai", opts(8), None, |_| {}).unwrap();
            assert!(a_hits.iter().any(|c| c.candidate.text == "AI"));
        }

        #[test]
        fn stratified_abbreviation_recall_preserves_multi_syllable_words() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("正适合", ["zheng", "shi", "hao"], 500),
                DictionaryEntry::from_syllables("招商会", ["zhao", "shang", "hui"], 450),
                DictionaryEntry::from_syllables("这时候", ["zhe", "shi", "hou"], 400),
                DictionaryEntry::from_syllables("知识", ["zhi", "shi"], 50_000),
                DictionaryEntry::from_syllables("这是", ["zhe", "shi"], 45_000),
                DictionaryEntry::from_syllables("真实", ["zhen", "shi"], 40_000),
                DictionaryEntry::from_syllables("注释", ["zhu", "shi"], 35_000),
            ]);
            let rules = SpellingRules::default();
            let abbr = abbreviation_candidates(
                &dict,
                "zhsh",
                &rules,
                RecallOptions {
                    limit: 4,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: None,
                },
                |_| {},
            )
            .unwrap();
            let texts: Vec<_> = abbr.iter().map(|c| c.candidate.text.as_str()).collect();
            assert!(
                texts.iter().any(|text| *text == "正适合" || *text == "招商会"),
                "stratified recall must reserve slots for 3-syllable words even when 2-syllable words score higher: {texts:?}"
            );
            assert!(
                texts.iter().any(|text| *text == "知识"),
                "top 2-syllable abbreviation should remain retained: {texts:?}"
            );
        }
    };
    (ranking) => {
        yivacy_tests!(support);
        yivacy_tests!(gram_support);
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::octagram::{encode_unicode, OctagramModel};
        use crate::recall::candidate_order;
        use yivacy_types::{CandidateAttribute, CandidateSource};

        #[test]
        fn rank_final_candidates_deduplicates_sorts_and_limits_corrections() {
            let candidates = vec![
                Candidate {
                    id: 0,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 500,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Generated,
                    score_q16: 900,
                    attributes: vec![CandidateAttribute::User],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "泥好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 850,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "尼好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 820,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "倪好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 790,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "呢好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 760,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "腻好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 750,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "拟好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 700,
                    attributes: vec![],
                    annotation: None,
                },
            ];
            let ranked = rank_final_candidates(candidates, "nihao");
            let nihao = ranked.iter().find(|c| c.text == "你好").unwrap();
            assert_eq!(ranked.iter().filter(|c| c.text == "你好").count(), 1);
            assert_eq!(nihao.score_q16, 900);
            assert_eq!(
                ranked
                    .iter()
                    .filter(|c| c.attributes.contains(&CandidateAttribute::Correction))
                    .count(),
                yivacy_rules::decoder_defaults::MAX_CORRECTION_CANDIDATES
            );
            assert!(ranked.iter().any(|c| c.text == "泥好"));
            assert!(!ranked.iter().any(|c| c.text == "腻好"));
            assert!(candidate_order(&ranked[0], &ranked[1]).is_le());
        }

        #[test]
        fn rank_final_candidates_caps_corrections_below_best_full_spelling_candidate_only_when_present() {
            let with_exact = vec![
                Candidate {
                    id: 0,
                    text: "平替".into(),
                    consumed_code_len: 6,
                    code: "pingti".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -105_000,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "平日".into(),
                    consumed_code_len: 6,
                    code: "pingri".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -90_000,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
            ];
            let ranked_exact = rank_final_candidates(with_exact, "pingti");
            assert_eq!(ranked_exact[0].text, "平替");
            assert_eq!(ranked_exact[1].text, "平日");
            assert!(ranked_exact[1].score_q16 < ranked_exact[0].score_q16);

            let typo_only = vec![
                Candidate {
                    id: 0,
                    text: "明天".into(),
                    consumed_code_len: 8,
                    code: "mingtian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -50_000,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "米天".into(),
                    consumed_code_len: 8,
                    code: "migntian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -120_000,
                    attributes: vec![CandidateAttribute::Abbreviation],
                    annotation: None,
                },
            ];
            let ranked_typo = rank_final_candidates(typo_only, "migntian");
            assert_eq!(ranked_typo[0].text, "明天");
            assert_eq!(ranked_typo[0].score_q16, -50_000);
        }

        #[test]
        fn exact_ascii_reservation_keeps_chinese_first_and_promotes_english_onto_page_one() {
            let mut arranged: Vec<(Candidate, CandidateRole)> = (0..8)
                .map(|i| {
                    (
                        Candidate {
                            id: 0,
                            text: format!("中文词{i}"),
                            consumed_code_len: 4,
                            code: "make".into(),
                            source: CandidateSource::Dictionary,
                            score_q16: 5_000 - i as i32 * 100,
                            attributes: vec![],
                            annotation: None,
                        },
                        CandidateRole::ExactWord,
                    )
                })
                .collect();
            arranged.push((
                Candidate {
                    id: 0,
                    text: "make".into(),
                    consumed_code_len: 4,
                    code: "make".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100,
                    attributes: vec![],
                    annotation: None,
                },
                CandidateRole::ExactWord,
            ));
            arranged.push((
                Candidate {
                    id: 0,
                    text: "Make".into(),
                    consumed_code_len: 4,
                    code: "make".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 50,
                    attributes: vec![],
                    annotation: None,
                },
                CandidateRole::ExactWord,
            ));

            promote_exact_ascii_words(&mut arranged, 5, 4, |candidate| candidate);
            let front: Vec<_> = arranged[..5].iter().map(|(c, _)| c.text.as_str()).collect();
            assert_eq!(front, vec!["中文词0", "中文词1", "中文词2", "make", "Make"]);
            let tail: Vec<_> = arranged[5..].iter().map(|(c, _)| c.text.as_str()).collect();
            assert_eq!(
                tail,
                vec!["中文词3", "中文词4", "中文词5", "中文词6", "中文词7"]
            );
        }

        #[test]
        fn rank_final_candidates_normalizes_separated_exact_word_and_uses_it_for_correction_gating() {
            let candidates = vec![
                Candidate {
                    id: 0,
                    text: "西安".into(),
                    consumed_code_len: 5,
                    code: "xian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100_000,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "希安".into(),
                    consumed_code_len: 5,
                    code: "xi'an".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 200,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "西安错".into(),
                    consumed_code_len: 5,
                    code: "xi'na".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 400,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
            ];
            let ranked = rank_final_candidates(candidates, "xi'an");
            let xian = ranked.iter().find(|c| c.text == "西安").unwrap();
            assert_eq!(xian.code, "xi'an");
            assert!(
                !ranked.iter().any(|c| c.text == "西安错"),
                "exact single-token candidate must participate in ordinary_best and gate weak correction: {ranked:?}"
            );
        }

        #[test]
        fn prefix_score_bounds_stays_active_with_initial_octagram_context() {
            let mut key = encode_unicode("中国");
            key.extend_from_slice(&encode_unicode("人"));
            let gram = TempGram::write(&build_gram_bytes(&[(&key, 80_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();
            let dict = make_dict(&[("ren", "人", 5_000, &["ren"])]);
            let analysis = SegmentationAnalysis::new(&dict, "re", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let scoring = BeamScoringContext {
                octagram: Some(&model),
                initial_context: &[],
                octagram_context: "中国",
                user_context: None,
            };
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                "re",
                false,
            );
            let bounds = ranker
                .prefix_score_bounds()
                .expect("initial Octagram context must keep prefix_score_bounds active");
            assert!(bounds.context_adjustment_upper_q16 > 0);
        }
    };
    (beam) => {
        yivacy_tests!(support);
        yivacy_tests!(gram_support);
        use super::*;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use crate::analysis::SegmentationAnalysis;
        use crate::learned::BeamEdgeView;
        use crate::octagram::encode_unicode;
        use crate::scoring::{BeamModelSettings, BeamScoreCache, BeamScoringContext, PreparedEntryCache};
        use yivacy_rules::EngineParameters;

        fn test_path(
            arena: &mut TestPathArena,
            tokens: &[&str],
            prev_word: &str,
            last_word: &str,
            score_q16: i64,
        ) -> TestPartialPath {
            let mut node = u32::MAX;
            let mut text_hash = 0xcbf29ce484222325_u64;
            let mut text_len = 0usize;
            for word in tokens {
                for byte in word.bytes() {
                    text_hash ^= u64::from(byte);
                    text_hash = text_hash.wrapping_mul(0x100000001b3);
                }
                text_len += word.len();
                let word_id = arena.intern_word(word);
                node = arena.extend(
                    node,
                    word_id,
                    None,
                    Some(TestEdgeTokenRef {
                        position: 0,
                        edge_index: 0,
                    }),
                );
            }
            let last_word_id = arena.intern_word(last_word);
            let previous_word_id = arena.intern_word(prev_word);
            TestPartialPath {
                node,
                token_count: tokens.len(),
                text_hash,
                text_len,
                score_q16,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 1,
                correction_edits: 0,
                abbreviation_used: false,
                ends_with_partial: false,
                uses_penalized_embedded_literal: false,
                has_reservable_embedded_ascii: false,
                last_word_id,
                previous_word_id,
            }
        }

        #[test]
        fn beam_path_pruning_enforces_per_context_cap_and_text_deduplication() {
            let mut arena = TestPathArena::default();
            let mut paths = vec![
                test_path(&mut arena, &["同文"], "前", "词A", 1000),
                test_path(&mut arena, &["同文"], "前", "词A", 900),
                test_path(&mut arena, &["异文"], "前", "词A", 800),
                test_path(&mut arena, &["别文"], "前", "词B", 700),
            ];
            let mut scratch = TestPruneScratch::default();
            test_prune_paths(&mut arena, &mut paths, 4, 1, TestBeamPathReserve::None, false, &mut scratch);
            assert_eq!(paths.len(), 2);
            assert_eq!(arena.full_text(paths[0].node), "同文");
            assert_eq!(arena.full_text(paths[1].node), "别文");
        }

        #[test]
        fn beam_path_pruning_reserves_exact_paths_against_higher_scoring_corrections() {
            let mut arena = TestPathArena::default();
            let mut corr_a = test_path(&mut arena, &["纠1"], "前", "纠1", 4_000);
            corr_a.correction_edits = 1;
            let mut corr_b = test_path(&mut arena, &["纠2"], "前", "纠2", 3_900);
            corr_b.correction_edits = 1;
            let mut corr_c = test_path(&mut arena, &["纠3"], "前", "纠3", 3_800);
            corr_c.correction_edits = 1;
            let mut corr_d = test_path(&mut arena, &["纠4"], "前", "纠4", 3_700);
            corr_d.correction_edits = 1;
            let exact_a = test_path(&mut arena, &["精1"], "前", "精1", 200);
            let exact_b = test_path(&mut arena, &["精2"], "前", "精2", 100);

            let mut paths = vec![
                corr_a.clone(),
                corr_b.clone(),
                corr_c.clone(),
                corr_d.clone(),
                exact_a.clone(),
                exact_b,
            ];
            let mut scratch = TestPruneScratch::default();
            test_prune_paths(&mut arena, &mut paths, 4, 1, TestBeamPathReserve::Exact(2), false, &mut scratch);
            assert_eq!(paths.len(), 4);
            let texts: Vec<_> = paths.iter().map(|path| arena.full_text(path.node)).collect();
            assert_eq!(texts, vec!["纠1", "纠2", "精1", "精2"]);

            // When fewer exact paths exist than the reserve, deferred corrections fill remaining slots.
            let mut sparse = vec![corr_a, corr_b, corr_c, corr_d, exact_a];
            test_prune_paths(&mut arena, &mut sparse, 4, 1, TestBeamPathReserve::Exact(2), false, &mut scratch);
            assert_eq!(sparse.len(), 4);
            let sparse_texts: Vec<_> = sparse.iter().map(|path| arena.full_text(path.node)).collect();
            assert_eq!(sparse_texts, vec!["纠1", "纠2", "纠3", "精1"]);
        }

        #[test]
        fn full_spelling_sentence_retains_exact_path_when_correction_scores_higher() {
            struct IdentityProjection;
            impl crate::refresh::CandidateTextProjection for IdentityProjection {
                fn project(&self, text: &str) -> String {
                    text.to_owned()
                }
            }

            let mut dict_rows: Vec<(&str, String, i32, &[&str])> = vec![
                ("tangzhuang", "唐装".into(), 10, &["tang", "zhuang"]),
                ("yangzhuang", "洋装".into(), 1_000_000, &["yang", "zhuang"]),
                ("ma", "吗".into(), 10_000, &["ma"]),
            ];
            for i in 1..50 {
                dict_rows.push((
                    "yangzhuang",
                    format!("装{i:02}"),
                    1_000_000 - i * 1_000,
                    &["yang", "zhuang"],
                ));
            }
            let dict_refs: Vec<_> = dict_rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let dict = make_dict(&dict_refs);
            let params = Arc::new(EngineParameters::default());
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "tangzhuangma",
                1,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            assert!(analysis.full_spelling_coverage);

            let decoded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                BeamSearchSettings::new(4, 16),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(decoded.iter().any(|item| {
                item.candidate.text == "唐装吗"
                    && !item
                        .candidate
                        .attributes
                        .contains(&yivacy_types::CandidateAttribute::Correction)
            }));

            let refreshed = crate::refresh::refresh(
                &dict,
                None,
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "tangzhuangma",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(refreshed.candidates[0].candidate.text, "唐装吗");
            assert_eq!(
                usize::from(refreshed.candidates[0].candidate.consumed_code_len),
                "tangzhuangma".len()
            );
            assert!(!refreshed.candidates[0]
                .candidate
                .attributes
                .contains(&yivacy_types::CandidateAttribute::Correction));

            // Even with a huge Octagram collocation bonus on the corrected path ("洋装" + "吗"),
            // valid full-spelling "唐装吗" remains the default top-1 candidate and any
            // supplemental correction keeps clean attributes.
            let mut yang_ma = encode_unicode("洋装");
            yang_ma.extend_from_slice(&encode_unicode("吗"));
            let gram = TempGram::write(&build_gram_bytes(&[(&yang_ma, 250_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();
            let refreshed_gram = crate::refresh::refresh(
                &dict,
                Some(&model),
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "tangzhuangma",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(refreshed_gram.candidates[0].candidate.text, "唐装吗");
            assert!(!refreshed_gram.candidates[0]
                .candidate
                .attributes
                .contains(&yivacy_types::CandidateAttribute::Correction));
            for item in &refreshed_gram.candidates {
                if item
                    .candidate
                    .attributes
                    .contains(&yivacy_types::CandidateAttribute::Correction)
                {
                    assert!(!item
                        .candidate
                        .attributes
                        .contains(&yivacy_types::CandidateAttribute::Abbreviation));
                }
            }
        }

        #[test]
        fn octagram_bucket_preparation_applies_stratified_limits_including_non_uniform_buckets() {
            let dict = make_dict(&[
                ("yi", "一", 1_000, &["yi"]),
                ("yi", "以", 900, &["yi"]),
                ("yi", "意", 800, &["yi"]),
                ("yi", "议", 700, &["yi"]),
                ("yi", "已", 600, &["yi"]),
                ("yi", "艺", 500, &["yi"]),
                ("yi", "易", 400, &["yi"]),
                ("yishi", "一时", 1_000, &["yi", "shi"]),
                ("yishi", "意识", 900, &["yi", "shi"]),
                ("yishi", "仪式", 800, &["yi", "shi"]),
                ("yishi", "医师", 700, &["yi", "shi"]),
                ("yishi", "遗失", 600, &["yi", "shi"]),
                // Non-uniform unit length bucket ("xian") keeps top entries by static weight.
                ("xian", "先", 1_000, &[]),
                ("xian", "现", 900, &[]),
                ("xian", "线", 800, &[]),
                ("xian", "县", 700, &[]),
                ("xian", "鲜", 600, &[]),
                ("xian", "西安", 1_850, &[]),
            ]);
            let mut settings = BeamModelSettings::for_dictionary(
                &dict,
                yivacy_rules::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                yivacy_rules::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            settings.max_edge_entries = 2;
            settings.max_octagram_single_syllable_entries = 4;
            settings.max_octagram_multi_syllable_entries = 3;
            let mut gram_key = encode_unicode("前");
            gram_key.extend_from_slice(&encode_unicode("一"));
            let gram = TempGram::write(&build_gram_bytes(&[(&gram_key, 50_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();

            let mut cache_gram = PreparedEntryCache::default();
            let yi_edge = SegmentEdge {
                start: 0,
                end: 2,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id("yi", Some(&["yi".into()])).unwrap(),
                    authoritative: true,
                    syllable_len: 1,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                correction_syllables: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
            };
            let yi_bucket =
                cache_gram.get_or_prepare_bucket(&dict, &yi_edge, &settings, Some(&model), false);
            assert_eq!(yi_bucket.entries.len(), 4);
            assert!(yi_bucket.sorted_by_static_score);
            assert_eq!(
                yi_bucket
                    .entries
                    .iter()
                    .map(|r| dict.entry_view(r.key_id, r.row_id).text())
                    .collect::<Vec<_>>(),
                vec!["一", "以", "意", "议"]
            );

            let yishi_edge = SegmentEdge {
                start: 0,
                end: 5,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict
                        .resolve_edge_key_id("yishi", Some(&["yi".into(), "shi".into()]))
                        .unwrap(),
                    authoritative: true,
                    syllable_len: 2,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                correction_syllables: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
            };
            let yishi_bucket =
                cache_gram.get_or_prepare_bucket(&dict, &yishi_edge, &settings, Some(&model), true);
            assert_eq!(yishi_bucket.entries.len(), 3);
            assert!(yishi_bucket.sorted_by_static_score);
            assert_eq!(
                yishi_bucket
                    .entries
                    .iter()
                    .map(|r| dict.entry_view(r.key_id, r.row_id).text())
                    .collect::<Vec<_>>(),
                vec!["一时", "意识", "仪式"]
            );

            // Non-uniform bucket with octagram keeps top 4 by static score (including "西安").
            let xian_edge = SegmentEdge {
                start: 0,
                end: 4,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id("xian", None).unwrap(),
                    authoritative: false,
                    syllable_len: 0,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                correction_syllables: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
            };
            let xian_bucket =
                cache_gram.get_or_prepare_bucket(&dict, &xian_edge, &settings, Some(&model), false);
            assert_eq!(xian_bucket.entries.len(), 4);
            assert!(xian_bucket.sorted_by_static_score);
            assert_eq!(
                dict.entry_view(xian_bucket.entries[0].key_id, xian_bucket.entries[0].row_id)
                    .text(),
                "西安"
            );

            // Non-uniform bucket without octagram/user context truncates to max_edge_entries by static score.
            let mut cache_plain = PreparedEntryCache::default();
            let xian_plain =
                cache_plain.get_or_prepare_bucket(&dict, &xian_edge, &settings, None, false);
            assert_eq!(xian_plain.entries.len(), 2);
            assert!(xian_plain.sorted_by_static_score);
            assert_eq!(
                xian_plain
                    .entries
                    .iter()
                    .map(|r| dict.entry_view(r.key_id, r.row_id).text())
                    .collect::<Vec<_>>(),
                vec!["西安", "先"]
            );
        }

        #[test]
        fn rank_edge_entries_early_stops_on_constant_octagram_context_with_exact_i64_cache() {
            let dict = make_dict(&[
                ("yi", "一", 1_000, &["yi"]),
                ("yi", "以", 900, &["yi"]),
                ("yi", "意", 800, &["yi"]),
                ("yi", "议", 700, &["yi"]),
                ("yi", "后", 600, &["yi"]),
                ("yi", "尾字", 500, &["yi"]),
                ("yi", "益", 400, &["yi"]),
                ("yi", "抑", 300, &["yi"]),
            ]);
            let mut settings = BeamModelSettings::for_dictionary(
                &dict,
                yivacy_rules::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                yivacy_rules::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            settings.max_edge_entries = 3;
            settings.max_octagram_single_syllable_entries = 6;
            settings.octagram_start_edge_entries = 4;

            let mut ab_key = encode_unicode("前");
            ab_key.extend_from_slice(&encode_unicode("后"));
            let mut rear_key = encode_unicode("尾字");
            rear_key.push(b'$');
            let gram = TempGram::write(&build_gram_bytes(&[
                (&ab_key, 200_000),
                (&rear_key, 100_000),
            ]));
            let model = OctagramModel::open(gram.path()).unwrap();

            let seg_edge = SegmentEdge {
                start: 0,
                end: 2,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id("yi", Some(&["yi".into()])).unwrap(),
                    authoritative: true,
                    syllable_len: 1,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                correction_syllables: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
            };
            let beam_edge = crate::learned::BeamEdge {
                edge: seg_edge.clone(),
                learned_bucket: None,
            };
            let mut prepared_cache = PreparedEntryCache::default();
            let dict_bucket =
                prepared_cache.get_or_prepare_bucket(&dict, &seg_edge, &settings, Some(&model), false);
            assert_eq!(dict_bucket.entries.len(), 6);
            let edge_view = BeamEdgeView {
                beam_edge: &beam_edge,
                dictionary: &dict,
                dictionary_entries: &dict_bucket,
                learned_metadata: &[],
            };

            let scoring = BeamScoringContext {
                octagram: Some(&model),
                initial_context: &[],
                octagram_context: "",
                user_context: None,
            };
            let mut score_cache = BeamScoreCache::default();
            let mut rank_cache = TestBeamRankCache::default();
            let mut scratch = TestRankEdgeScratch::new();

            let mut arena = TestPathArena::default();
            let mut root_path = test_path(&mut arena, &[], "", "", 0);
            root_path.edge_count = 0;
            let miss_path = test_path(&mut arena, &["无匹配"], "", "无匹配", 1_000);
            let extreme_path = test_path(&mut arena, &["无匹配"], "", "无匹配", i64::from(i32::MIN) + 10);
            let hit_path = test_path(&mut arena, &["前"], "", "前", 1_000);

            // 1. Root path without initial octagram context stops early at octagram_start_edge_entries (4).
            let root_ctx = TestPathScoringContext {
                arena: &arena,
                path: &root_path,
                history: None,
            };
            let root_status = test_rank_edge_entries(
                &TestEdgeRankRequest {
                    scoring: &scoring,
                    path: &root_ctx,
                    edge: edge_view,
                    ends_input: false,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert_eq!(root_status.scanned_rows, 4);
            assert_eq!(
                scratch
                    .ranked_entries()
                    .iter()
                    .map(|e| e.entry.text())
                    .collect::<Vec<_>>(),
                vec!["一", "以", "意", "议"]
            );

            // 2. Path with non-matching context and !ends_input stops early at max_edge_entries (3).
            let miss_path_ctx = TestPathScoringContext {
                arena: &arena,
                path: &miss_path,
                history: None,
            };
            let miss_ctx = model.prepare_context_parts("", "无匹配");
            let miss_status = test_rank_edge_entries(
                &TestEdgeRankRequest {
                    scoring: &scoring,
                    path: &miss_path_ctx,
                    edge: edge_view,
                    ends_input: false,
                    settings: &settings,
                    prepared_context: Some(&miss_ctx),
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert_eq!(miss_status.scanned_rows, 3);
            assert!(!miss_status.cache_hit);

            // 2b. Extreme i64 path scores still reuse the cached relative ranking without rescan.
            let extreme_path_ctx = TestPathScoringContext {
                arena: &arena,
                path: &extreme_path,
                history: None,
            };
            let extreme_status = test_rank_edge_entries(
                &TestEdgeRankRequest {
                    scoring: &scoring,
                    path: &extreme_path_ctx,
                    edge: edge_view,
                    ends_input: false,
                    settings: &settings,
                    prepared_context: Some(&miss_ctx),
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert!(extreme_status.cache_hit);
            assert_eq!(extreme_status.scanned_rows, 0);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "一");

            // 3. Matching context node scans all 6 prepared entries and promotes collocation "后".
            let hit_path_ctx = TestPathScoringContext {
                arena: &arena,
                path: &hit_path,
                history: None,
            };
            let hit_ctx = model.prepare_context_parts("", "前");
            let hit_status = test_rank_edge_entries(
                &TestEdgeRankRequest {
                    scoring: &scoring,
                    path: &hit_path_ctx,
                    edge: edge_view,
                    ends_input: false,
                    settings: &settings,
                    prepared_context: Some(&hit_ctx),
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert_eq!(hit_status.scanned_rows, 6);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "后");

            // 4. Terminal edge (ends_input == true) scans all 6 rows even on unmatched context so rear triggers.
            let rear_status = test_rank_edge_entries(
                &TestEdgeRankRequest {
                    scoring: &scoring,
                    path: &miss_path_ctx,
                    edge: edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: Some(&miss_ctx),
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert_eq!(rear_status.scanned_rows, 6);
            assert!(scratch
                .ranked_entries()
                .iter()
                .any(|e| e.entry.text() == "尾字"));
        }

        #[test]
        fn beam_edge_rank_cache_reuses_buckets_under_extreme_i64_scores() {
            let dict = make_dict(&[
                ("yi", "一", 5_000, &["yi"]),
                ("yi", "乙", 100, &["yi"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "yi", 0);
            let seg_edge = analysis.edges[0].clone();
            let beam_edge = crate::learned::BeamEdge {
                edge: seg_edge.clone(),
                learned_bucket: None,
            };
            let settings = BeamModelSettings::default_test();
            let mut prepared_cache = PreparedEntryCache::default();
            let dict_bucket =
                prepared_cache.get_or_prepare_bucket(&dict, &seg_edge, &settings, None, true);
            let edge_view = BeamEdgeView {
                beam_edge: &beam_edge,
                dictionary: &dict,
                dictionary_entries: &dict_bucket,
                learned_metadata: &[],
            };

            let mut ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            ctx.history_scores.insert((vec!["前".into()], "一".into()), 2_000);
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&ctx),
            };
            let mut score_cache = BeamScoreCache::default();
            let mut rank_cache = TestBeamRankCache::default();
            let mut scratch = TestRankEdgeScratch::new();

            let mut arena = TestPathArena::default();
            let normal_a = test_path(&mut arena, &["远A", "前"], "远A", "前", 1_000);
            let normal_b = test_path(&mut arena, &["远B", "前"], "远B", "前", 2_000);
            let extreme = test_path(&mut arena, &["远A", "前"], "远A", "前", i64::from(i32::MIN) + 10);
            let hist_a = arena.history_snapshot(normal_a.node, normal_a.token_count, &[]);
            let hist_b = arena.history_snapshot(normal_b.node, normal_b.token_count, &[]);
            let hist_extreme = arena.history_snapshot(extreme.node, extreme.token_count, &[]);
            let ctx_a = TestPathScoringContext {
                arena: &arena,
                path: &normal_a,
                history: Some(&hist_a),
            };
            let ctx_b = TestPathScoringContext {
                arena: &arena,
                path: &normal_b,
                history: Some(&hist_b),
            };
            let req_a = TestEdgeRankRequest {
                scoring: &scoring,
                path: &ctx_a,
                edge: edge_view,
                ends_input: true,
                settings: &settings,
                prepared_context: None,
            };
            assert!(beam_rank_cache_key(&scoring, &ctx_a, edge_view, true, None).is_some());
            let first = test_rank_edge_entries(&req_a, &mut score_cache, &mut rank_cache, &mut scratch, None).unwrap();
            assert!(first.cache_eligible);
            assert!(!first.cache_hit);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "一");

            let req_b = TestEdgeRankRequest {
                path: &ctx_b,
                ..req_a
            };
            let second = test_rank_edge_entries(&req_b, &mut score_cache, &mut rank_cache, &mut scratch, None).unwrap();
            assert!(second.cache_eligible);
            assert!(second.cache_hit);

            let ctx_extreme = TestPathScoringContext {
                arena: &arena,
                path: &extreme,
                history: Some(&hist_extreme),
            };
            let req_extreme = TestEdgeRankRequest {
                path: &ctx_extreme,
                ..req_a
            };
            let extreme_status = test_rank_edge_entries(
                &req_extreme,
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .unwrap();
            assert!(extreme_status.cache_hit);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "一");
            assert!(
                scratch.ranked_entries()[0].scores.0 > scratch.ranked_entries()[1].scores.0
            );
        }

        #[test]
        fn incremental_analysis_and_beam_decode_fuse_learned_words_and_honor_cancellation() {
            let dict = make_dict(&[
                ("ni", "你", 800, &["ni"]),
                ("hao", "好", 800, &["hao"]),
            ]);
            let cold = SegmentationAnalysis::new(&dict, "nihao", 0);
            let prefix = SegmentationAnalysis::new(&dict, "ni", 0);
            let inc = SegmentationAnalysis::new_incremental(
                &dict,
                "nihao",
                0,
                Some(&prefix),
                Arc::new(EngineParameters::default()),
                None,
            )
            .expect("analysis without cancellation should complete");
            assert_eq!(cold.edges.len(), inc.edges.len());

            let cancelled = AtomicBool::new(true);
            assert!(SegmentationAnalysis::new_incremental(
                &dict,
                "nihao",
                0,
                None,
                Arc::new(EngineParameters::default()),
                Some(&cancelled),
            )
            .is_none());

            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![LearnedWord {
                    code: "nihao".into(),
                    text: "尼豪".into(),
                    reading: vec!["ni".into(), "hao".into()],
                    preference_q16: 20_000,
                    permanent: true,
                }])),
                ..Default::default()
            };
            let settings = BeamSearchSettings::new(8, 8).with_context_settings(50, 1, 2);
            let decoded = beam_candidates_with_analysis(
                &dict,
                &cold,
                settings,
                None,
                &[tok("q", "前", &["qian"])],
                Some(&ctx),
                None,
            )
            .unwrap();
            assert!(decoded.iter().any(|d| d.candidate.text == "你好" && d.token_path.len() == 2));
            assert!(decoded.iter().any(|d| d.candidate.text == "尼豪"));
            assert!(beam_candidates_with_analysis(&dict, &cold, settings, None, &[], None, Some(&cancelled)).is_none());
        }

        #[test]
        #[should_panic(expected = "mismatched MemoryDictionary")]
        fn analysis_used_with_mismatched_dictionary_panics() {
            let dict_a = make_dict(&[("ni", "你", 800, &["ni"])]);
            let dict_b = make_dict(&[("ni", "你", 800, &["ni"])]);
            let analysis = SegmentationAnalysis::new(&dict_a, "ni", 0);
            let _ = beam_candidates_with_analysis(
                &dict_b,
                &analysis,
                BeamSearchSettings::new(4, 4),
                None,
                &[],
                None,
                None,
            );
        }

        #[test]
        fn beam_candidates_record_uses_penalized_embedded_literal_only_for_penalized_ascii_edges() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("吧", ["ba"], 1_000),
                DictionaryEntry::from_syllables("萨", ["sa"], 1_000),
                DictionaryEntry::from_syllables("了", ["le"], 500),
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_syllables("想", ["xiang"], 1_000),
                DictionaryEntry::from_syllables("马", ["ma"], 1_000),
                DictionaryEntry::from_syllables("科", ["ke"], 1_000),
                DictionaryEntry::from_literal_code("sale", "sale", 50_000),
                DictionaryEntry::from_literal_code("blue", "blue", 10),
                DictionaryEntry::from_literal_code("make", "make", 10),
                DictionaryEntry::from_literal_code("麻科", "make", 50_000),
            ]);
            let settings = BeamSearchSettings::new(8, 16);

            let basale = beam_candidates_with_analysis(
                &dict,
                &SegmentationAnalysis::new(&dict, "basale", 0),
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(
                basale
                    .iter()
                    .find(|d| d.candidate.text == "吧sale")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );
            assert!(
                !basale
                    .iter()
                    .find(|d| d.candidate.text == "吧萨了")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );

            let whole_literal = beam_candidates_with_analysis(
                &dict,
                &SegmentationAnalysis::new(&dict, "sale", 0),
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(
                !whole_literal
                    .iter()
                    .find(|d| d.candidate.text == "sale")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );

            let apostrophe_literal = beam_candidates_with_analysis(
                &dict,
                &SegmentationAnalysis::new(&dict, "ba'sale", 0),
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(
                !apostrophe_literal
                    .iter()
                    .find(|d| d.candidate.text == "吧sale")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );

            let non_pinyin_literal = beam_candidates_with_analysis(
                &dict,
                &SegmentationAnalysis::new(&dict, "woxiangblue", 0),
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(
                !non_pinyin_literal
                    .iter()
                    .find(|d| d.candidate.text == "我想blue")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );

            let make_mixed = beam_candidates_with_analysis(
                &dict,
                &SegmentationAnalysis::new(&dict, "woxiangmake", 0),
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert!(
                !make_mixed
                    .iter()
                    .find(|d| d.candidate.text == "我想麻科")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );
            assert!(
                make_mixed
                    .iter()
                    .find(|d| d.candidate.text == "我想make")
                    .unwrap()
                    .uses_penalized_embedded_literal
            );
        }

        #[test]
        fn learned_word_merges_into_matching_dictionary_beam_edge() {
            let dict = make_dict(&[("ni", "你", 1_000, &["ni"])]);
            let params = Arc::new(EngineParameters::default());
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "ni",
                0,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            let user_context = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![LearnedWord {
                    code: "ni".into(),
                    text: "拟".into(),
                    reading: vec!["ni".into()],
                    preference_q16: 12_000,
                    permanent: false,
                }])),
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&user_context),
            };
            let edges_by_start = build_beam_edges(&dict, &analysis, 2, 0, &scoring, None).unwrap();
            let ni_edges: Vec<_> = edges_by_start[0]
                .iter()
                .filter(|edge| edge.edge.code_str(&dict) == "ni" && edge.edge.end == 2)
                .collect();
            assert_eq!(ni_edges.len(), 1);
            assert!(ni_edges[0].edge.key_id().is_some());
            assert_eq!(
                ni_edges[0].learned_bucket.as_ref().map(|b| b.len()),
                Some(1)
            );
        }

        #[test]
        fn high_preference_learned_phrase_survives_crowded_prefix_trie() {
            let dict = make_dict(&[("ni", "你", 1_000, &["ni"])]);
            let params = Arc::new(EngineParameters::default());
            let input = "ni".repeat(6);
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                &input,
                0,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            let mut words = Vec::new();
            let base_syllables = ["ni", "hao", "shi", "jie", "ma", "ne", "ba", "a", "de", "le"];
            for i in 0..300 {
                let s1 = base_syllables[i % 10];
                let s2 = base_syllables[(i / 10) % 10];
                let s3 = base_syllables[(i / 100) % 10];
                words.push(LearnedWord {
                    code: format!("ni{s1}{s2}{s3}hao"),
                    text: format!("低优词{i}"),
                    reading: vec!["ni".into(), s1.into(), s2.into(), s3.into(), "hao".into()],
                    preference_q16: 100 + i as i32,
                    permanent: false,
                });
            }
            words.push(LearnedWord {
                code: input.clone(),
                text: "高优短语".into(),
                reading: vec!["ni".into(); 6],
                preference_q16: 50_000,
                permanent: true,
            });
            let user_context = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(words)),
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&user_context),
            };
            let edges_by_start =
                build_beam_edges(&dict, &analysis, input.len(), 0, &scoring, None).unwrap();
            assert!(edges_by_start[0].iter().any(|edge| {
                edge.learned_bucket
                    .as_ref()
                    .is_some_and(|bucket| bucket.words().iter().any(|w| w.text == "高优短语"))
            }));
        }

        #[test]
        fn beam_path_pruning_enforces_beam_width_and_recombined_cap_with_reserve() {
            let mut arena = TestPathArena::default();
            let mut paths = Vec::new();
            for i in 0..8 {
                let text = format!("纠{i}");
                let mut path = test_path(&mut arena, &[&text], "前", &text, 5_000 - (i as i64) * 10);
                path.correction_edits = 1;
                paths.push(path);
            }
            for i in 0..8 {
                let text = format!("精{i}");
                let path = test_path(&mut arena, &[&text], "前", &text, 4_000 - (i as i64) * 10);
                paths.push(path);
            }
            let mut scratch = TestPruneScratch::default();
            test_prune_paths(
                &mut arena,
                &mut paths,
                6,
                1,
                TestBeamPathReserve::Correction(2),
                true,
                &mut scratch,
            );
            assert_eq!(paths.len(), 6, "recombination with reserve must not exceed beam_width");
            assert_eq!(
                paths.iter().filter(|p| p.correction_edits > 0).count(),
                6.min(8).min(paths.len()),
                "protected higher-scoring corrections keep up to their available slots"
            );

            // Repeated batch pruning on the same winner must cap total recombined arcs at 4.
            let mut batch_arena = TestPathArena::default();
            let winner = test_path(&mut batch_arena, &["头", "中", "国"], "中", "国", 10_000);
            let mut batch1 = vec![winner.clone()];
            for i in 0..5 {
                let prefix = format!("异{i}");
                batch1.push(test_path(
                    &mut batch_arena,
                    &[&prefix, "中", "国"],
                    "中",
                    "国",
                    9_900 - (i as i64) * 10,
                ));
            }
            test_prune_paths(
                &mut batch_arena,
                &mut batch1,
                4,
                1,
                TestBeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(batch_arena.recombined(winner.node).len(), 4);

            let mut batch2 = vec![batch1[0].clone()];
            for i in 5..8 {
                let prefix = format!("异{i}");
                batch2.push(test_path(
                    &mut batch_arena,
                    &[&prefix, "中", "国"],
                    "中",
                    "国",
                    9_800 - (i as i64) * 10,
                ));
            }
            test_prune_paths(
                &mut batch_arena,
                &mut batch2,
                4,
                1,
                TestBeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(
                batch_arena.recombined(winner.node).len(),
                4,
                "total recombined arcs across batches must remain capped at 4"
            );
        }

        #[test]
        fn markov_recombination_kbest_recovers_pruned_prefix_ambiguities() {
            let dict = make_dict(&[
                ("ta", "他", 50_000, &["ta"]),
                ("ta", "她", 49_500, &["ta"]),
                ("ta", "它", 49_000, &["ta"]),
                ("zai", "在", 50_000, &["zai"]),
                ("kan", "看", 50_000, &["kan"]),
                ("shu", "书", 50_000, &["shu"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "tazaikanshu", 0);
            // paths_per_context = 1 collapses 他在看书 / 她在看书 / 它在看书 at intermediate positions,
            // so only Markov recombination K-best can recover 她在看书 and 它在看书 at the end.
            let settings = BeamSearchSettings::new(4, 8).with_context_settings(0, 16, 1);
            let decoded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let texts: Vec<_> = decoded.iter().map(|d| d.candidate.text.as_str()).collect();
            assert!(texts.contains(&"他在看书"), "{texts:?}");
            assert!(texts.contains(&"她在看书"), "{texts:?}");
            assert!(texts.contains(&"它在看书"), "{texts:?}");
        }
    };
    (refresh) => {
        yivacy_tests!(support);
        yivacy_tests!(gram_support);
        use super::*;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use crate::octagram::{encode_unicode, OctagramModel};
        use crate::beam::{beam_candidates_with_analysis, BeamSearchSettings};
        use crate::ranking::CandidateTextProjection;
        use yivacy_rules::EngineParameters;
        use yivacy_types::{LearningEvent, LearningSink};

        struct IdentityProjection;
        impl CandidateTextProjection for IdentityProjection {
            fn project(&self, text: &str) -> String {
                text.to_owned()
            }
        }

        struct TestLearningSink(Arc<dyn ContextScoreSnapshot>);
        impl LearningSink for TestLearningSink {
            fn record(&self, _event: LearningEvent) -> bool { false }
            fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
                Some(Arc::clone(&self.0))
            }
        }

        #[test]
        fn refresh_combines_exact_beam_learned_and_prefixes_and_handles_cancellation() {
            let dict = make_dict(&[
                ("ni", "你", 900, &["ni"]),
                ("hao", "好", 900, &["hao"]),
                ("nihao", "拟好", 100, &["ni", "hao"]),
                ("nihaoma", "你好吗", 800, &["ni", "hao", "ma"]),
            ]);
            let params = Arc::new(EngineParameters::default());
            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![LearnedWord {
                    code: "nihao".into(),
                    text: "泥嚎".into(),
                    reading: vec!["ni".into(), "hao".into()],
                    preference_q16: 12_000,
                    permanent: false,
                }])),
                ..Default::default()
            };
            let sink = TestLearningSink(Arc::new(ctx));
            let out = refresh(
                &dict,
                None,
                None,
                Some(&sink),
                &CandidateInput {
                    code: "nihao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();

            assert!(out.candidates.iter().any(|c| c.candidate.text == "你好" && !c.token_path.is_empty()));
            assert!(out.candidates.iter().any(|c| c.candidate.text == "泥嚎"));
            assert!(!out.candidates.iter().any(|c| c.candidate.text == "你好吗"));

            let incomplete_out = refresh(
                &dict,
                None,
                None,
                Some(&sink),
                &CandidateInput {
                    code: "nihaom",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert!(incomplete_out.candidates.iter().any(|c| c.candidate.text == "你好吗"));
            assert!(incomplete_out.candidates.iter().any(|c| c.candidate.text == "拟好"));

            let fallback = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "zzz",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: Some(&out.analysis),
                    previous_beam_cache: out.beam_cache.as_ref(),
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(fallback.candidates.len(), 1);
            assert_eq!(fallback.candidates[0].candidate.source, yivacy_types::CandidateSource::Fallback);

            let cancelled = AtomicBool::new(true);
            assert!(refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "nihao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: Some(&cancelled),
                },
                &IdentityProjection,
            )
            .unwrap()
            .is_none());
        }

        #[test]
        fn refresh_skips_noise_prefixes_and_broken_partial_words_for_suibao() {
            let dict = make_dict(&[
                ("sui", "随", 9_000, &["sui"]),
                ("bao", "报", 9_000, &["bao"]),
                ("suibao", "随报", 15_000, &["sui", "bao"]),
                ("suibaosuixue", "随报随学", 20_000, &["sui", "bao", "sui", "xue"]),
                ("suiba", "隧巴", 12_000, &["sui", "ba"]),
                ("suibian", "随便", 25_000, &["sui", "bian"]),
                ("suibiana", "随便啊", 18_000, &["sui", "bian", "a"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            let full = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "suibao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let full_texts: Vec<_> = full
                .candidates
                .iter()
                .map(|c| c.candidate.text.as_str())
                .collect();
            assert!(full_texts.contains(&"随报"), "got {full_texts:?}");
            assert!(full_texts.contains(&"随"), "clean boundary partial char kept: {full_texts:?}");
            assert!(!full_texts.contains(&"随报随学"), "no prefix completion on full multi-syllable spelling: {full_texts:?}");
            assert!(!full_texts.contains(&"隧巴"), "no broken ambiguous-seam partial word: {full_texts:?}");
            assert!(!full_texts.contains(&"随便"), "no abbreviation partial word: {full_texts:?}");
            assert!(!full_texts.contains(&"随便啊"), "no abbreviation partial word: {full_texts:?}");

            let incomplete = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "suib",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let incomplete_texts: Vec<_> = incomplete
                .candidates
                .iter()
                .map(|c| c.candidate.text.as_str())
                .collect();
            assert!(incomplete_texts.contains(&"随报"), "got {incomplete_texts:?}");
            assert!(incomplete_texts.contains(&"随便"), "got {incomplete_texts:?}");
        }

        #[test]
        fn refresh_separates_sentence_partial_and_single_char_quotas_for_first_page_visibility() {
            let dict = make_dict(&[
                ("ni", "你", 9_000, &["ni"]),
                ("ni", "泥", 8_000, &["ni"]),
                ("ni", "拟", 7_000, &["ni"]),
                ("ni", "逆", 6_000, &["ni"]),
                ("ni", "妮", 5_000, &["ni"]),
                ("ni", "尼", 4_000, &["ni"]),
                ("ni", "霓", 3_000, &["ni"]),
                ("hao", "好", 9_000, &["hao"]),
                ("hao", "号", 8_000, &["hao"]),
                ("hao", "毫", 7_000, &["hao"]),
                ("ma", "吗", 9_000, &["ma"]),
                ("ma", "马", 8_000, &["ma"]),
                ("ma", "妈", 7_000, &["ma"]),
                ("nihao", "你好", 10_000, &["ni", "hao"]),
                ("nihao", "泥好", 9_500, &["ni", "hao"]),
                ("nihao", "拟好", 9_000, &["ni", "hao"]),
                ("nihao", "尼好", 8_500, &["ni", "hao"]),
                ("nihao", "逆好", 8_000, &["ni", "hao"]),
                ("nihao", "妮好", 7_500, &["ni", "hao"]),
                ("nihao", "霓好", 7_000, &["ni", "hao"]),
                ("nihao", "呢好", 6_500, &["ni", "hao"]),
                ("nihao", "倪好", 6_000, &["ni", "hao"]),
                ("nihao", "腻好", 5_500, &["ni", "hao"]),
                ("nihao", "匿好", 5_000, &["ni", "hao"]),
                ("nihao", "溺好", 4_500, &["ni", "hao"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            let out = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "nihaoma",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();

            let texts: Vec<_> = out.candidates.iter().map(|c| c.candidate.text.as_str()).collect();
            let sentence_count = out
                .candidates
                .iter()
                .filter(|c| c.candidate.consumed_code_len == 7 && c.candidate.text.chars().count() == 3)
                .count();
            let partial_count = out
                .candidates
                .iter()
                .filter(|c| c.candidate.consumed_code_len < 7 && c.candidate.text.chars().count() > 1)
                .count();
            let single_count = out
                .candidates
                .iter()
                .filter(|c| c.candidate.text.chars().count() == 1 && c.candidate.consumed_code_len == 2)
                .count();

            assert_eq!(
                sentence_count,
                yivacy_rules::decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
            );
            assert_eq!(partial_count, yivacy_rules::decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES);
            assert_eq!(single_count, 7);
            let multi_count = sentence_count + partial_count;
            // Non-single words and sentences come first; single characters are placed last.
            assert!(texts[..multi_count].iter().all(|t| t.chars().count() > 1));
            assert!(
                texts[multi_count..].iter().all(|t| t.chars().count() == 1),
                "got {texts:?}"
            );
            assert_eq!(texts.len(), multi_count + 7);

            // Single-syllable queries keep exact single characters leading in score order.
            let single_syllable = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "ni",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(single_syllable.candidates[0].candidate.text, "你");
            assert!(single_syllable.candidates[..7]
                .iter()
                .all(|c| c.candidate.text.chars().count() == 1));

            // An exact full-input word leading at rank 0 limits front composed sentences to 1.
            let exact_dict = make_dict(&[
                ("ni", "你", 9_000, &["ni"]),
                ("ni", "泥", 8_000, &["ni"]),
                ("hao", "好", 9_000, &["hao"]),
                ("hao", "号", 8_000, &["hao"]),
                ("ma", "吗", 9_000, &["ma"]),
                ("ma", "马", 8_000, &["ma"]),
                ("nihao", "你好", 10_000, &["ni", "hao"]),
                ("nihaoma", "你好吗", 50_000, &["ni", "hao", "ma"]),
            ]);
            let exact_out = refresh(
                &exact_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "nihaoma",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let exact_texts: Vec<_> = exact_out
                .candidates
                .iter()
                .map(|c| c.candidate.text.as_str())
                .collect();
            assert_eq!(exact_texts[0], "你好吗");
            assert!(exact_texts.iter().any(|t| *t == "你好"));
            let first_single = exact_texts.iter().position(|t| t.chars().count() == 1).unwrap();
            assert!(exact_texts[..first_single].iter().all(|t| t.chars().count() > 1));
            assert!(exact_texts[first_single..].iter().all(|t| t.chars().count() == 1), "got {exact_texts:?}");
        }

        #[test]
        fn sentence_caps_distinguish_short_and_long_sentences_while_exact_words_are_unlimited() {
            let mut entries = vec![
                ("ni", "你", 9_000, &["ni"][..]),
                ("ni", "泥", 8_000, &["ni"][..]),
                ("hao", "好", 9_000, &["hao"][..]),
                ("hao", "号", 8_000, &["hao"][..]),
                ("ma", "吗", 9_000, &["ma"][..]),
                ("ma", "马", 8_000, &["ma"][..]),
                ("wo", "我", 9_000, &["wo"][..]),
                ("wo", "握", 8_000, &["wo"][..]),
                ("men", "们", 9_000, &["men"][..]),
                ("men", "门", 8_500, &["men"][..]),
                ("men", "闷", 8_000, &["men"][..]),
                ("men", "焖", 7_500, &["men"][..]),
                ("lai", "来", 9_000, &["lai"][..]),
                ("lai", "赖", 8_000, &["lai"][..]),
            ];
            let owned_exact: Vec<String> = (0..40).map(|i| format!("词组{i:02}")).collect();
            for (i, text) in owned_exact.iter().enumerate() {
                entries.push(("nihao", text.as_str(), 20_000 - (i as i32) * 100, &["ni", "hao"]));
            }
            let dict = make_dict(&entries);
            let params = Arc::new(EngineParameters::default());

            let run = |code: &str| {
                refresh(
                    &dict,
                    None,
                None,
                    None,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };

            let exact_out = run("nihao");
            let exact_word_count = exact_out
                .candidates
                .iter()
                .filter(|c| {
                    c.candidate.consumed_code_len == 5 && c.candidate.text.starts_with("词组")
                })
                .count();
            assert_eq!(exact_word_count, 40);

            let short_out = run("nihaomawomen");
            let short_sentence_count = short_out
                .candidates
                .iter()
                .filter(|c| c.candidate.consumed_code_len == 12 && c.token_path.len() > 1)
                .count();
            assert_eq!(
                short_sentence_count,
                yivacy_rules::decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
            );

            let long_out = run("nihaomawomenlai");
            let long_sentence_count = long_out
                .candidates
                .iter()
                .filter(|c| c.candidate.consumed_code_len == 15 && c.token_path.len() > 1)
                .count();
            assert_eq!(
                long_sentence_count,
                yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES
            );
        }

        #[test]
        fn refresh_supports_mixed_chinese_english_recall_composition_ranking_and_learning() {
            let mut entries = vec![
                DictionaryEntry::from_syllables("我", ["wo"], 2_000),
                DictionaryEntry::from_syllables("要", ["yao"], 2_000),
                DictionaryEntry::from_syllables("喝", ["he"], 2_000),
                DictionaryEntry::from_syllables("想", ["xiang"], 2_000),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 0),
                DictionaryEntry::from_syllables("B站", ["b", "zhan"], 0),
                DictionaryEntry::from_syllables("5G手机", ["wu", "g", "shou", "ji"], 0),
                DictionaryEntry::from_syllables("5G", ["wu", "g"], 0),
                DictionaryEntry::from_literal_code("5G", "wug", 0),
                DictionaryEntry::from_syllables("Bluetooth耳机", ["bluetooth", "er", "ji"], 0),
                DictionaryEntry::from_literal_code("Model S", "models", 0),
                DictionaryEntry::from_literal_code("AD", "ad", 10),
                DictionaryEntry::from_literal_code("bug", "bug", 10),
                DictionaryEntry::from_literal_code("make", "make", 0),
                DictionaryEntry::from_literal_code("blue", "blue", 100),
                DictionaryEntry::from_syllables("A股", ["a", "gu"], 0),
                DictionaryEntry::from_syllables("啊鼓", ["a", "gu"], 5_000),
                DictionaryEntry::from_literal_code("AI", "ai", 0),
                DictionaryEntry::from_syllables("爱", ["ai"], 9_000),
                DictionaryEntry::from_syllables("哀", ["ai"], 8_000),
                DictionaryEntry::from_syllables("癌", ["ai"], 7_000),
                DictionaryEntry::from_syllables("矮", ["ai"], 6_000),
                DictionaryEntry::from_syllables("艾", ["ai"], 5_000),
                DictionaryEntry::from_syllables("哎", ["ai"], 4_000),
            ];
            for i in 0..36 {
                entries.push(DictionaryEntry::from_syllables(
                    format!("中文码{i:02}"),
                    ["ma", "ke"],
                    10_000 - i * 100,
                ));
            }
            let dict = MemoryDictionary::new(entries);
            let params = Arc::new(EngineParameters::default());

            let run = |code: &str, sink: Option<&dyn LearningSink>| {
                refresh(
                    &dict,
                    None,
                None,
                    sink,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };

            // Exact & abbreviated mixed recall + literal apostrophe matches.
            for code in ["adgainai", "ad'gai'nai", "adgn"] {
                assert!(run(code, None).candidates.iter().any(|c| c.candidate.text == "AD钙奶"), "code={code}");
            }
            for code in ["bzhan", "bzh"] {
                assert!(run(code, None).candidates.iter().any(|c| c.candidate.text == "B站"), "code={code}");
            }
            for code in ["wug", "wu'g"] {
                assert!(run(code, None).candidates.iter().any(|c| c.candidate.text == "5G"), "code={code}");
            }
            for code in ["wugshouji", "wu'g'shou'ji"] {
                assert!(run(code, None).candidates.iter().any(|c| c.candidate.text == "5G手机"), "code={code}");
            }
            assert!(run("bluetootherji", None)
                .candidates
                .iter()
                .any(|c| c.candidate.text == "Bluetooth耳机"));
            for code in ["models", "model's"] {
                assert!(run(code, None).candidates.iter().any(|c| c.candidate.text == "Model S"), "code={code}");
            }
            assert_eq!(run("blue", None).candidates[0].candidate.text, "blue");

            // Free composition of Chinese words + mixed/literal dictionary words.
            assert!(run("woyaoheadgainai", None)
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我要喝AD钙奶"));
            assert!(run("woxiangmake", None)
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我想make"));
            assert!(run("ad'bug", None)
                .candidates
                .iter()
                .any(|c| c.candidate.text == "ADbug"));

            // Chinese stays #1 while exact ASCII/mixed words survive >32 word caps onto page 1.
            let make_out = run("make", None);
            assert_eq!(make_out.candidates[0].candidate.text, "中文码00");
            assert!(make_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.candidate.text == "make"));

            let agu_out = run("agu", None);
            assert_eq!(agu_out.candidates[0].candidate.text, "啊鼓");
            assert!(agu_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.candidate.text == "A股"));

            let ai_out = run("ai", None);
            assert_eq!(ai_out.candidates[0].candidate.text, "爱");
            assert!(ai_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.candidate.text == "AI"));

            // Literal entries emit non-empty reading tokens and recall from LearnedWordIndex.
            let make_item = make_out
                .candidates
                .iter()
                .find(|c| c.candidate.text == "make")
                .unwrap();
            assert_eq!(make_item.token_path.len(), 1);
            assert_eq!(make_item.token_path[0].reading, ["make"]);

            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![
                    LearnedWord {
                        code: "adgainaizhenhaohe".into(),
                        text: "AD钙奶真好喝".into(),
                        reading: vec!["ad".into(), "gai".into(), "nai".into(), "zhen".into(), "hao".into(), "he".into()],
                        preference_q16: 12_000,
                        permanent: false,
                    },
                    LearnedWord {
                        code: "makexiangmu".into(),
                        text: "make项目".into(),
                        reading: vec!["make".into(), "xiang".into(), "mu".into()],
                        preference_q16: 12_000,
                        permanent: true,
                    },
                    LearnedWord {
                        code: "woyaowug".into(),
                        text: "我要5G".into(),
                        reading: vec!["wo".into(), "yao".into(), "wug".into()],
                        preference_q16: 12_000,
                        permanent: false,
                    },
                ])),
                ..Default::default()
            };
            let sink = TestLearningSink(Arc::new(ctx));
            assert!(run("adgainaizhenhaohe", Some(&sink))
                .candidates
                .iter()
                .any(|c| c.candidate.text == "AD钙奶真好喝"));
            assert!(run("makexiangmu", Some(&sink))
                .candidates
                .iter()
                .any(|c| c.candidate.text == "make项目"));
            assert!(run("woyaowug", Some(&sink))
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我要5G"));
        }

        #[test]
        fn multi_typo_sentence_and_cross_boundary_corrections_rank_naturally() {
            let dict = make_dict(&[
                ("zhe", "这", 800, &["zhe"]),
                ("shi", "是", 900, &["shi"]),
                ("zheshi", "这是", 1_500, &["zhe", "shi"]),
                ("ge", "个", 900, &["ge"]),
                ("jiucuo", "纠错", 800, &["jiu", "cuo"]),
                ("jucuo", "举措", 8_600, &["ju", "cuo"]),
                ("jiu", "就", 800, &["jiu"]),
                ("cuo", "错", 600, &["cuo"]),
                ("ze", "则", 500, &["ze"]),
                ("he", "和", 900, &["he"]),
                ("hao", "好", 900, &["hao"]),
                ("si", "四", 700, &["si"]),
                ("sige", "四个", 20_000, &["si", "ge"]),
                ("mingtian", "明天", 1_400, &["ming", "tian"]),
                ("keyi", "可以", 1_500, &["ke", "yi"]),
                ("wenti", "问题", 1_400, &["wen", "ti"]),
                ("beijing", "北京", 1_600, &["bei", "jing"]),
                ("gejing", "个经", 35, &["ge", "jing"]),
                ("nihao", "你好", 1_600, &["ni", "hao"]),
                ("qing", "请", 1_200_000, &["qing"]),
                ("ba", "把", 900_000, &["ba"]),
                ("qingbao", "情报", 40_000, &["qing", "bao"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            for (code, expected, expect_correction) in [
                ("zehhsigejuicuo", "这是个纠错", true),
                ("zeh'hsi'ge'jui'cuo", "这是个纠错", true),
                ("migntian", "明天", true),
                ("keyyi", "可以", true),
                ("weti", "问题", true),
                ("bejiing", "北京", true),
                ("qingba", "请把", false),
            ] {
                let output = refresh(
                    &dict,
                    None,
                None,
                    None,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    output.candidates.first().map(|c| c.candidate.text.as_str()),
                    Some(expected),
                    "code={code}, got={:?}",
                    output
                        .candidates
                        .iter()
                        .take(5)
                        .map(|c| (&c.candidate.text, c.candidate.score_q16))
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    output.candidates[0]
                        .candidate
                        .attributes
                        .contains(&yivacy_types::CandidateAttribute::Correction),
                    expect_correction
                );
            }

            // Disabling max_correction_edits suppresses all sentence corrections.
            let mut disabled = EngineParameters::default();
            disabled.pinyin.max_correction_edits = 0;
            let disabled = Arc::new(disabled);
            let output = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "zehhsigejuicuo",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &disabled,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert!(!output
                .candidates
                .iter()
                .any(|c| c.candidate.text == "这是个纠错"));
        }

        #[test]
        fn embedded_literal_ascii_penalty_protects_pinyin_sentences_without_blocking_explicit_or_mixed_inputs() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("巴", ["ba"], 500),
                DictionaryEntry::from_syllables("萨", ["sa"], 500),
                DictionaryEntry::from_syllables("了", ["le"], 500),
                DictionaryEntry::from_syllables("吧", ["ba"], 1_000),
                DictionaryEntry::from_syllables("可", ["ke"], 1_000),
                DictionaryEntry::from_syllables("拍", ["pai"], 1_000),
                DictionaryEntry::from_syllables("怕", ["pa"], 1_000),
                DictionaryEntry::from_syllables("慢", ["man"], 800),
                DictionaryEntry::from_syllables("林", ["lin"], 1_200),
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_syllables("想", ["xiang"], 1_000),
                DictionaryEntry::from_syllables("马", ["ma"], 1_000),
                DictionaryEntry::from_syllables("科", ["ke"], 1_000),
                DictionaryEntry::from_literal_code("sale", "sale", 50_000),
                DictionaryEntry::from_literal_code("I", "i", 50_000),
                DictionaryEntry::from_literal_code("man", "man", 50_000),
                DictionaryEntry::from_literal_code("blue", "blue", 10),
                DictionaryEntry::from_literal_code("ad", "ad", 10),
                DictionaryEntry::from_literal_code("bug", "bug", 10),
                DictionaryEntry::from_literal_code("make", "make", 10),
                DictionaryEntry::from_literal_code("麻科", "make", 50_000),
            ]);
            let params = Arc::new(EngineParameters::default());
            let run = |code: &str, custom_params: &Arc<EngineParameters>| {
                refresh(
                    &dict,
                    None,
                None,
                    None,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: custom_params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };

            // Chinese wins in full-pinyin sentences where high-weight ASCII words overlap pinyin.
            assert_eq!(run("basale", &params).candidates[0].candidate.text, "吧萨了");
            assert_eq!(run("kepai", &params).candidates[0].candidate.text, "可拍");
            assert_eq!(run("manlin", &params).candidates[0].candidate.text, "慢林");

            // The embedded literal edge ("sale") is flagged for embedded ASCII penalty.
            let basale = run("basale", &params);
            assert!(basale
                .analysis
                .edges
                .iter()
                .any(|edge| edge.code_str(&dict) == "sale" && edge.penalize_embedded_ascii));

            // Whole-input literal, apostrophe-delimited literal, non-pinyin embedded literal, and
            // non-ASCII literal entries remain unpenalized.
            assert_eq!(run("sale", &params).candidates[0].candidate.text, "sale");
            assert_eq!(run("ba'sale", &params).candidates[0].candidate.text, "吧sale");
            assert_eq!(run("ad'bug", &params).candidates[0].candidate.text, "adbug");

            let mixed_blue = run("woxiangblue", &params);
            assert_eq!(mixed_blue.candidates[0].candidate.text, "我想blue");
            assert!(mixed_blue
                .analysis
                .edges
                .iter()
                .any(|edge| edge.code_str(&dict) == "blue" && !edge.penalize_embedded_ascii));

            let mixed_make = run("woxiangmake", &params);
            assert_eq!(mixed_make.candidates[0].candidate.text, "我想麻科");
            assert!(mixed_make
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我想make"));

            // Penalized embedded-literal sentences must be excluded from best_complete_score /
            // best_full_pinyin_score so they cannot inflate the cap for prefix completions.
            let cap_dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("吧", ["ba"], 1),
                DictionaryEntry::from_syllables("萨", ["sa"], 1),
                DictionaryEntry::from_syllables("了", ["le"], 1),
                DictionaryEntry::from_syllables("吗", ["ma"], 1),
                DictionaryEntry::from_literal_code("sale", "sale", 1_000_000_000),
                DictionaryEntry::from_syllables("吧萨了哦", ["ba", "sa", "le", "o"], 500_000_000),
                DictionaryEntry::from_syllables("吧萨了吗哦", ["ba", "sa", "le", "ma", "o"], 500_000_000),
            ]);
            let cap_params = Arc::new(EngineParameters::default());
            // Multi-syllable full spelling (`basale`) skips whole-word prefix completion ("吧萨了哦").
            let full_basale = refresh(
                &cap_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "basale",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &cap_params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(full_basale.candidates[0].candidate.text, "吧萨了");
            assert!(!full_basale.candidates.iter().any(|c| c.candidate.text == "吧萨了哦"));

            // Incomplete multi-syllable spelling (`basalem`) keeps prefix completion below the full-pinyin sentence
            // even when a penalized embedded-literal path scores higher.
            let capped = refresh(
                &cap_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "basalem",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &cap_params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let pos_exact = capped
                .candidates
                .iter()
                .position(|c| c.candidate.text == "吧萨了吗")
                .unwrap();
            let pos_prefix = capped
                .candidates
                .iter()
                .position(|c| c.candidate.text == "吧萨了吗哦")
                .unwrap();
            assert!(
                pos_exact < pos_prefix,
                "prefix completion must stay below full-pinyin sentence even when penalized literal path scores higher: {:?}",
                capped.candidates.iter().map(|c| (&c.candidate.text, c.candidate.score_q16)).collect::<Vec<_>>()
            );
        }

        #[test]
        fn octagram_boundary_penalty_switch_enables_collocated_split_over_merged_word() {
            let dict = make_dict(&[
                ("mingling", "命令", 5_000, &["ming", "ling"]),
                ("xing", "行", 5_000, &["xing"]),
                ("minglingxing", "命令性", 5_000, &["ming", "ling", "xing"]),
            ]);
            let mut key = encode_unicode("命令");
            key.extend_from_slice(&encode_unicode("行"));
            let gram = TempGram::write(&build_gram_bytes(&[(&key, 250_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();

            let run = |octagram: Option<&OctagramModel>, params: &Arc<EngineParameters>| {
                refresh(
                    &dict,
                    octagram,
                None,
                    None,
                    &CandidateInput {
                        code: "minglingxing",
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };

            let defaults = Arc::new(EngineParameters::default());
            assert_eq!(run(None, &defaults).candidates[0].candidate.text, "命令性");
            assert_eq!(run(Some(&model), &defaults).candidates[0].candidate.text, "命令行");

            let high_boundary = beam_candidates_with_analysis(
                &dict,
                &run(Some(&model), &defaults).analysis,
                BeamSearchSettings::new(
                    yivacy_rules::decoder_defaults::BEAM_WIDTH,
                    yivacy_rules::decoder_defaults::MAX_BEAM_CANDIDATES,
                )
                .with_context_settings(
                    yivacy_rules::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    yivacy_rules::ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS,
                    yivacy_rules::decoder_defaults::PATHS_PER_CONTEXT,
                ),
                Some(&model),
                &[],
                None,
                None,
            )
            .unwrap();
            assert_eq!(high_boundary[0].candidate.text, "命令性");
        }

        #[test]
        fn octagram_sentence_start_diversity_retains_low_prior_first_word_for_step_two_collocation() {
            let mut entries: Vec<(&str, String, i32, &[&str])> = (0..20)
                .map(|i| ("baxi", format!("把戏{i:02}"), 10_000 - i * 100, &["ba", "xi"][..]))
                .collect();
            entries.push(("baxi", "巴西".into(), 7_000, &["ba", "xi"]));
            entries.push(("wo", "我".into(), 10_000, &["wo"]));
            entries.push(("de", "的".into(), 10_000, &["de"]));
            let entry_refs: Vec<_> = entries
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let dict = make_dict(&entry_refs);
            let mut key = encode_unicode("巴西");
            key.extend_from_slice(&encode_unicode("的"));
            let gram = TempGram::write(&build_gram_bytes(&[(&key, 300_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();
            let params = Arc::new(EngineParameters::default());

            // Past sentence start, max_edge_entries (16) truncates the 21st entry ("巴西").
            let non_start_out = refresh(
                &dict,
                Some(&model),
                None,
                None,
                &CandidateInput {
                    code: "wobaxide",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_ne!(non_start_out.candidates[0].candidate.text, "我巴西的");

            // At sentence start, octagram_start_edge_entries (24) retains the 21st entry ("巴西").
            let start_out = refresh(
                &dict,
                Some(&model),
                None,
                None,
                &CandidateInput {
                    code: "baxide",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(start_out.candidates[0].candidate.text, "巴西的");
        }

        #[test]
        fn single_syllable_and_short_queries_prioritize_exact_matches_and_preserve_phrases() {
            let entries = vec![
                DictionaryEntry::from_syllables("谁", ["shui"], 88_787),
                DictionaryEntry::from_syllables("水", ["shui"], 13_316),
                DictionaryEntry::from_syllables("睡", ["shui"], 3_514),
                DictionaryEntry::from_syllables("书", ["shu"], 50_000),
                DictionaryEntry::from_literal_code("I", "i", 50_000),
                DictionaryEntry::from_syllables("社会", ["she", "hui"], 115_420),
                DictionaryEntry::from_syllables("收回", ["shou", "hui"], 8_484),
                DictionaryEntry::from_syllables("似乎", ["si", "hu"], 80_000),
                DictionaryEntry::from_syllables("水平", ["shui", "ping"], 236_181),
                DictionaryEntry::from_syllables(
                    "谁怕一蓑烟雨任平生",
                    ["shui", "pa", "yi", "suo", "yan", "yu", "ren", "ping", "sheng"],
                    10,
                ),
                DictionaryEntry::from_syllables("比", ["bi"], 527_712),
                DictionaryEntry::from_syllables("必", ["bi"], 67_330),
                DictionaryEntry::from_syllables("毕", ["bi"], 6_245),
                DictionaryEntry::from_syllables("避", ["bi"], 6_120),
                DictionaryEntry::from_syllables("币", ["bi"], 5_997),
                DictionaryEntry::from_literal_code("Bi", "bi", 91),
                DictionaryEntry::from_syllables("从", ["cong"], 120_000),
                DictionaryEntry::from_syllables("才", ["cai"], 80_000),
                DictionaryEntry::from_syllables("吃", ["chi"], 60_000),
                DictionaryEntry::from_syllables("出", ["chu"], 50_000),
                DictionaryEntry::from_syllables("次", ["ci"], 40_000),
                DictionaryEntry::from_syllables("村", ["cun"], 30_000),
                DictionaryEntry::from_literal_code("C", "c", 10),
                DictionaryEntry::from_syllables("我", ["wo"], 2_791_614),
                DictionaryEntry::from_syllables("握", ["wo"], 348_952),
                DictionaryEntry::from_syllables("我说", ["wo", "shuo"], 85_270),
                DictionaryEntry::from_syllables("播", ["bo"], 50_000),
                DictionaryEntry::from_syllables("博", ["bo"], 30_000),
                DictionaryEntry::from_literal_code("不OK", "buok", 10_000),
                DictionaryEntry::from_syllables("你", ["ni"], 1_547_364),
                DictionaryEntry::from_syllables("拟", ["ni"], 4_070),
                DictionaryEntry::from_syllables("年", ["nian"], 500_000),
                DictionaryEntry::from_syllables("现", ["xian"], 200_000),
                DictionaryEntry::from_syllables("先", ["xian"], 150_000),
                DictionaryEntry::from_syllables("线", ["xian"], 50_000),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 120_000),
                DictionaryEntry::from_syllables("好", ["hao"], 400_000),
                DictionaryEntry::from_syllables("吗", ["ma"], 601_332),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 500_000),
                DictionaryEntry::from_syllables("你好吗", ["ni", "hao", "ma"], 120_000),
                DictionaryEntry::from_syllables("是", ["shi"], 5_651_523),
                DictionaryEntry::from_syllables("生活", ["sheng", "huo"], 100_000),
                DictionaryEntry::from_syllables("适合", ["shi", "he"], 80_000),
                DictionaryEntry::from_literal_code("she", "she", 500_000),
                DictionaryEntry::from_syllables("设", ["she"], 50_000),
                DictionaryEntry::from_syllables("社", ["she"], 40_000),
                DictionaryEntry::from_syllables("本港台", ["ben", "gang", "tai"], 50_000),
                DictionaryEntry::from_syllables("崩台", ["beng", "tai"], 100),
            ];
            let dict = MemoryDictionary::new(entries);
            let params = Arc::new(EngineParameters::default());
            let run = |code: &str, sink: Option<&dyn LearningSink>| {
                refresh(
                    &dict,
                    None,
                None,
                    sink,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                    previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };
            fn texts(out: &CandidateOutput) -> Vec<&str> {
                out.candidates
                    .iter()
                    .map(|c| c.candidate.text.as_str())
                    .collect()
            }

            // Complete single syllable `shui`: exact chars lead, partial `s+hu` omitted,
            // abbreviations stay recalled after exact chars, and shorter prefixes beat long lines.
            let shui = run("shui", None);
            let shui_texts = texts(&shui);
            assert_eq!(&shui_texts[..3], &["谁", "水", "睡"]);
            assert!(!shui_texts.contains(&"似乎"));
            let shehui_pos = shui_texts.iter().position(|t| *t == "社会").unwrap();
            let shuiping_pos = shui_texts.iter().position(|t| *t == "水平").unwrap();
            let poem_pos = shui_texts
                .iter()
                .position(|t| *t == "谁怕一蓑烟雨任平生")
                .unwrap();
            assert!(shehui_pos > 2);
            assert!(shuiping_pos < poem_pos, "got {shui_texts:?}");

            // 2-letter syllable `bi`: Chinese wins #1 and exact ASCII stays on page 1;
            // 1-letter `c`: Chinese keeps score order and low-weight `C` stays off page 1.
            let bi = run("bi", None);
            let bi_texts = texts(&bi);
            assert_eq!(bi_texts[0], "比");
            assert!(bi_texts[..5].contains(&"Bi"));

            let c_out = run("c", None);
            let c_texts = texts(&c_out);
            assert_eq!(c_texts[0], "从");
            assert!(!c_texts[..5].contains(&"C"), "got {c_texts:?}");

            // Single-vowel `wo` with learned `woshuo -> 我说` still keeps `我` at #1.
            let learned = TestLearningSink(Arc::new(TestUserContext {
                active: true,
                word_prefs: BTreeMap::from([("我说".into(), 24_000)]),
                phrase_bonuses: BTreeMap::from([(("woshuo".into(), "我说".into()), 24_000)]),
                learned_words: Some(TestLearnedLayer::new(vec![LearnedWord {
                    code: "woshuo".into(),
                    text: "我说".into(),
                    reading: vec!["wo".into(), "shuo".into()],
                    preference_q16: 24_000,
                    permanent: false,
                }])),
                ..Default::default()
            }));
            let wo = run("wo", Some(&learned));
            let wo_texts = texts(&wo);
            assert_eq!(wo_texts[0], "我");
            assert!(wo_texts.contains(&"我说"), "got {wo_texts:?}");

            // Single-token prefix edges (`buok -> 不OK`, `nian -> 年`) do not leak ahead of exact chars.
            let bo = run("bo", None);
            let bo_texts = texts(&bo);
            assert_eq!(bo_texts[0], "播");
            assert!(!bo_texts.contains(&"不OK"), "got {bo_texts:?}");

            let ni = run("ni", None);
            let ni_texts = texts(&ni);
            assert_eq!(&ni_texts[..2], &["你", "拟"]);

            // Ambiguous `xian` ranks `西安` alongside single chars by score; `xi'an` places single chars last.
            let xian = run("xian", None);
            let xian_texts = texts(&xian);
            assert_eq!(xian_texts[0], "现");
            assert_eq!(xian_texts[2], "西安");

            let xian_split = run("xi'an", None);
            let xian_split_texts = texts(&xian_split);
            assert_eq!(xian_split_texts[0], "西安");

            // Multi-letter abbreviations and multi-syllable queries retain non-single-first, single-last.
            for code in ["nh", "sh", "nihaoma"] {
                let out = run(code, None);
                let out_texts = texts(&out);
                let first_single = out_texts
                    .iter()
                    .position(|t| t.chars().count() == 1)
                    .unwrap();
                assert!(
                    out_texts[..first_single].iter().all(|t| t.chars().count() > 1),
                    "code={code} got {out_texts:?}"
                );
                assert!(
                    out_texts[first_single..].iter().all(|t| t.chars().count() == 1),
                    "code={code} got {out_texts:?}"
                );
            }

            // Single-syllable English words stay behind exact Chinese single characters
            // while remaining on page 1; multi-syllable abbreviations keep higher-weight words #1.
            let she = run("she", None);
            let she_texts = texts(&she);
            assert_eq!(she_texts[0], "设", "got {she_texts:?}");
            assert!(
                she_texts.iter().take(5).any(|&text| text == "she"),
                "got {she_texts:?}"
            );

            let bengtai = run("bengtai", None);
            assert_eq!(bengtai.candidates[0].candidate.text, "本港台");
        }

        #[test]
        fn unified_caps_preserve_cross_source_order_and_decode_luv_and_fuzzy() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("卢尔", ["lu", "er"], 500),
                DictionaryEntry::from_syllables("略施", ["lve", "shi"], 500),
                DictionaryEntry::from_syllables("知道", ["zhi", "dao"], 2_000),
                DictionaryEntry::from_syllables("自导", ["zi", "dao"], 10),
                DictionaryEntry::from_syllables("背景", ["bei", "jing"], 5_000),
                DictionaryEntry::from_syllables("备", ["be"], 5),
                DictionaryEntry::from_literal_code("ij", "ij", 5),
                DictionaryEntry::from_literal_code("ing", "ing", 5),
            ]);
            let params = Arc::new(EngineParameters::default());

            // `luer` stays `lu + er` (`卢尔`), while `lueshi` resolves `lve + shi` (`略施`).
            let luer = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "luer",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(luer.candidates[0].candidate.text, "卢尔");
            assert_eq!(luer.candidates[0].candidate.code, "luer");

            let lueshi = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "lueshi",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(lueshi.candidates[0].candidate.text, "略施");
            assert_eq!(lueshi.candidates[0].candidate.code, "lueshi");

            // Cross-boundary transposition remains reachable even under accidental full_spelling_coverage.
            let bejiing = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "bejiing",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert!(bejiing
                .candidates
                .iter()
                .any(|c| c.candidate.text == "背景" && c.candidate.is_correction()));

            // Fuzzy pinyin disabled: `zidao` keeps `自导` only; enabled (`zh_z`): `知道` surfaces as FullSpelling.
            let mut fuzzy_raw = EngineParameters::default();
            fuzzy_raw.pinyin.fuzzy.zh_z = true;
            let fuzzy_params = Arc::new(fuzzy_raw);
            let fuzzy = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "zidao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &fuzzy_params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let zhidao = fuzzy
                .candidates
                .iter()
                .find(|c| c.candidate.text == "知道")
                .expect("fuzzy zh_z should surface 知道 for zidao");
            assert!(!zhidao.candidate.is_abbreviation());
            assert!(!zhidao.candidate.is_correction());
        }

        #[test]
        fn tail_duplicate_sentences_junk_margin_and_correction_ordering_apply() {
            let dict = make_dict(&[
                ("ni", "你", 9_000, &["ni"]),
                ("hao", "好", 9_000, &["hao"]),
                ("ma", "吗", 9_000, &["ma"]),
                ("wo", "我", 9_000, &["wo"]),
                ("wo", "握", 8_000, &["wo"]),
                ("men", "们", 9_000, &["men"]),
                ("men", "门", 8_500, &["men"]),
                ("men", "闷", 8_000, &["men"]),
                ("men", "焖", 7_500, &["men"]),
                ("men", "瞒", 5_000, &["men"]),
                ("zhe", "着", 9_000, &["zhe"]),
                ("zhe", "这", 8_000, &["zhe"]),
                ("jiao", "叫", 5_000, &["jiao"]),
                ("jiao", "交", 4_000, &["jiao"]),
                ("tian", "天", 100_000, &["tian"]),
                ("tian", "甜", 80_000, &["tian"]),
                ("tian", "添", 70_000, &["tian"]),
                ("tian", "田", 60_000, &["tian"]),
                ("tian", "填", 50_000, &["tian"]),
                ("ming", "明", 100_000, &["ming"]),
                ("ming", "名", 90_000, &["ming"]),
                ("mingtian", "明天", 100_000, &["ming", "tian"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // 1. Tail-only duplicates on >=4-char sentences are filtered out so distinct stems survive.
            let sent = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "nihaomawomen",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let full_texts: Vec<_> = sent
                .candidates
                .iter()
                .filter(|c| c.candidate.consumed_code_len == 12)
                .map(|c| c.candidate.text.as_str())
                .collect();
            assert!(full_texts.contains(&"你好吗我们"));
            assert!(!full_texts.contains(&"你好吗我门"));
            assert!(full_texts.contains(&"你好吗握们"));

            // 2. Full-spelling sentences/words rank ahead of correction hits even if correction scores higher,
            // while typo-only queries keep corrections first.
            let corr_dict = make_dict(&[
                ("bao", "保", 80_000, &["bao"]),
                ("xiu", "修", 80_000, &["xiu"]),
                ("huan", "换", 10_000, &["huan"]),
                ("huan", "缓", 60_000, &["huan"]),
                ("guan", "关", 500_000, &["guan"]),
                ("xin", "新", 80_000, &["xin"]),
                ("xin", "心", 90_000, &["xin"]),
                ("baoxiu", "保修", 90_000, &["bao", "xiu"]),
                ("guanxin", "关心", 500_000, &["guan", "xin"]),
                ("huanxin", "换新", 5_000, &["huan", "xin"]),
            ]);
            let full_vs_corr = refresh(
                &corr_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "baoxiuhuanxin",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let first_corr = full_vs_corr
                .candidates
                .iter()
                .position(|c| c.candidate.is_correction());
            let last_full = full_vs_corr
                .candidates
                .iter()
                .rposition(|c| {
                    c.candidate.consumed_code_len == 13
                        && !c.candidate.is_correction()
                        && !c.candidate.is_abbreviation()
                });
            if let (Some(corr_idx), Some(full_idx)) = (first_corr, last_full) {
                assert!(full_idx < corr_idx, "got {:?}", full_vs_corr.candidates);
            }

            // 3. Correction edges must not receive positive user preference boost.
            let mut user_ctx = TestUserContext {
                active: true,
                history_window: Some(2),
                ..Default::default()
            };
            user_ctx.word_prefs.insert("明天".into(), 200_000);
            user_ctx
                .permanent
                .insert(("mingtian".into(), "明天".into()), true);
            let sink = TestLearningSink(Arc::new(user_ctx));
            let user_dict = make_dict(&[
                ("mi", "米", 20_000, &["mi"]),
                ("g", "g", 1, &["g"]),
                ("tian", "天", 20_000, &["tian"]),
                ("mingtian", "明天", 30_000, &["ming", "tian"]),
            ]);
            let typo_only = refresh(
                &user_dict,
                None,
                None,
                Some(&sink),
                &CandidateInput {
                    code: "migntian",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let typo_no_user = refresh(
                &user_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "migntian",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            let mingtian = typo_only
                .candidates
                .iter()
                .find(|c| c.candidate.text == "明天")
                .unwrap();
            let mingtian_no_user = typo_no_user
                .candidates
                .iter()
                .find(|c| c.candidate.text == "明天")
                .unwrap();
            assert!(mingtian.candidate.is_correction());
            assert_eq!(mingtian.candidate.score_q16, mingtian_no_user.candidate.score_q16);
            assert!(!mingtian
                .candidate
                .attributes
                .contains(&yivacy_types::CandidateAttribute::User));
        }

        #[test]
        fn function_word_protection_applies_only_in_multi_word_sentences() {
            let dict = make_dict(&[
                ("bai", "摆", 80_000, &["bai"]),
                ("zhe", "这", 120_000, &["zhe"]),
                ("zhe", "着", 90_000, &["zhe"]),
                ("zhe", "哲", 10_000, &["zhe"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Single syllable `zhe` preserves static frequency order ("这" > "着").
            let single = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "zhe",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(single.candidates[0].candidate.text, "这");

            // Multi-word transition `bai + zhe` rebates particle "着" against boundary penalty.
            let sentence = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "baizhe",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(sentence.candidates[0].candidate.text, "摆着");
        }

        #[test]
        fn beam_prefix_cache_reuses_horizon_with_learned_words_and_matches_fresh_refresh() {
            let dict = make_dict(&[
                ("wo", "我", 80_000, &["wo"]),
                ("men", "们", 80_000, &["men"]),
                ("women", "我们", 90_000, &["wo", "men"]),
                ("xia", "下", 40_000, &["xia"]),
                ("wu", "午", 40_000, &["wu"]),
                ("xiawu", "下午", 85_000, &["xia", "wu"]),
                ("qu", "去", 75_000, &["qu"]),
            ]);
            let params = Arc::new(EngineParameters::default());
            let learned_ctx = Arc::new(TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![LearnedWord {
                    code: "women".into(),
                    text: "我门".into(),
                    reading: vec!["wo".into(), "men".into()],
                    preference_q16: 60_000,
                    permanent: false,
                }])),
                ..Default::default()
            });
            let sink = TestLearningSink(learned_ctx);

            let mut prev_analysis = None;
            let mut prev_beam = None;
            let full_input = "womenxiawuqu";
            for end in 1..=full_input.len() {
                let prefix = &full_input[..end];
                let inc = refresh(
                    &dict,
                    None,
                None,
                    Some(&sink),
                    &CandidateInput {
                        code: prefix,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: prev_analysis.as_ref(),
                        previous_beam_cache: prev_beam.as_ref(),
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap();
                let fresh = refresh(
                    &dict,
                    None,
                None,
                    Some(&sink),
                    &CandidateInput {
                        code: prefix,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                        previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    inc.candidates, fresh.candidates,
                    "learned-edge incremental refresh must match fresh on prefix={prefix}"
                );
                prev_analysis = Some(inc.analysis);
                prev_beam = inc.beam_cache;
            }
        }

        #[test]
        fn mixed_beam_reserve_octagram_relief_homophone_dedup_and_terminal_abbr_work() {
            let mut entries = vec![
                DictionaryEntry::from_syllables("我", ["wo"], 800_000),
                DictionaryEntry::from_syllables("握", ["wo"], 200_000),
                DictionaryEntry::from_syllables("沃", ["wo"], 180_000),
                DictionaryEntry::from_syllables("卧", ["wo"], 170_000),
                DictionaryEntry::from_syllables("喜", ["xi"], 100_000),
                DictionaryEntry::from_syllables("欢", ["huan"], 100_000),
                DictionaryEntry::from_syllables("喜欢", ["xi", "huan"], 600_000),
                DictionaryEntry::from_syllables("看", ["kan"], 150_000),
                DictionaryEntry::from_syllables("一下", ["yi", "xia"], 150_000),
                DictionaryEntry::from_syllables("你", ["ni"], 150_000),
                DictionaryEntry::from_syllables("好", ["hao"], 150_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 500_000),
                DictionaryEntry::from_syllables("哦", ["o"], 10_000),
                DictionaryEntry::from_syllables("买", ["mai"], 100_000),
                DictionaryEntry::from_syllables("A股", ["a", "gu"], 0),
                DictionaryEntry::from_syllables("爱国", ["ai", "guo"], 300_000),
                DictionaryEntry::from_syllables("马", ["ma"], 50_000),
                DictionaryEntry::from_syllables("科", ["ke"], 50_000),
                DictionaryEntry::from_syllables("萌", ["meng"], 1_000),
                DictionaryEntry::from_literal_code("make", "make", 100_000),
                DictionaryEntry::from_literal_code("rust", "rust", 200_000),
                DictionaryEntry::from_literal_code("Rust", "rust", 150_000),
                DictionaryEntry::from_literal_code("word", "word", 200_000),
                DictionaryEntry::from_literal_code("rd", "rd", 50_000),
                DictionaryEntry::from_literal_code("hello", "hello", 200_000),
                DictionaryEntry::from_literal_code("hell", "hell", 50_000),
                DictionaryEntry::from_literal_code("go", "go", 100_000),
            ];
            for i in 0..32 {
                entries.push(DictionaryEntry::from_syllables(
                    format!("词{i:02}"),
                    ["ma", "ke"],
                    200_000 - i * 1_000,
                ));
            }
            let dict = MemoryDictionary::new(entries);
            let params = Arc::new(EngineParameters::default());

            let run = |code: &str, gram: Option<&OctagramModel>| {
                refresh(
                    &dict,
                    gram,
                None,
                    None,
                    &CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                        previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProjection,
                )
                .unwrap()
                .unwrap()
            };

            // 1. Embedded ASCII word survives >32 Chinese competitors in beam while Chinese stays #1.
            let woxihuanmake = run("woxihuanmake", None);
            assert!(woxihuanmake.candidates[0].candidate.text.starts_with("我喜欢"));
            assert!(woxihuanmake
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我喜欢make"));

            // 2. Non-pinyin cross-boundary English word ("go" after "-eng") is rescued via reserve.
            let woxihuango = run("woxihuango", None);
            assert!(woxihuango
                .candidates
                .iter()
                .any(|c| c.candidate.text == "我喜欢go"));

            // 3. Octagram boundary penalty does not doubly penalize explicit Chinese->ASCII transition.
            let mut key = crate::octagram::encode_unicode("我");
            key.extend_from_slice(&crate::octagram::encode_unicode("马科"));
            let gram_file = TempGram::write(&build_gram_bytes(&[(&key, 80_000)]));
            let gram = OctagramModel::open(gram_file.path()).unwrap();
            let dict_gram = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 800_000),
                DictionaryEntry::from_syllables("马科", ["ma", "ke"], 100_000),
                DictionaryEntry::from_literal_code("make", "make", 100_000),
            ]);
            let wo_make = refresh(
                &dict_gram,
                Some(&gram),
                None,
                None,
                &CandidateInput {
                    code: "wo'make",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(wo_make.candidates[0].candidate.text, "我make");

            // 4. Mixed-sentence homophone flooding ("握喜欢rust" etc.) is capped.
            let rust_out = run("woxihuanrust", None);
            let rust_texts: Vec<_> = rust_out
                .candidates
                .iter()
                .filter(|c| c.candidate.text.to_ascii_lowercase().ends_with("rust"))
                .map(|c| c.candidate.text.as_str())
                .collect();
            assert!(rust_texts.contains(&"我喜欢rust"));
            assert!(
                !rust_texts.contains(&"卧喜欢rust") && !rust_texts.contains(&"沃喜欢rust"),
                "low-scoring Chinese homophones should not flood mixed candidates: {rust_texts:?}"
            );

            // 5. Sub-word fragments lose to whole English words.
            assert_eq!(run("kanyixiaword", None).candidates[0].candidate.text, "看一下word");
            assert_eq!(run("nihaohello", None).candidates[0].candidate.text, "你好hello");

            // 6. Full-spelling "womaiagu" keeps "我买A股" ahead of terminal-partial abbreviation "爱国".
            let agu_out = run("womaiagu", None);
            assert!(agu_out.candidates.iter().any(|c| c.candidate.text == "我买A股"));
            assert!(!agu_out.candidates.iter().any(|c| c.candidate.text == "我买爱国"));
        }
    };
    (octagram) => {
        yivacy_tests!(support);
        yivacy_tests!(gram_support);
        use super::*;
        use std::sync::Arc;
        use yivacy_rules::EngineParameters;
        use yivacy_types::{CandidateAttribute, ErrorCode};

        #[test]
        fn open_and_validate_reject_bad_headers_and_invalid_darts_bounds() {
            let mut minimal = vec![0u8; 52];
            minimal[..FORMAT.len()].copy_from_slice(FORMAT);
            minimal[36..52].copy_from_slice(&[2u32.to_le_bytes(), 4i32.to_le_bytes(), 0u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
            let valid = TempGram::write(&minimal);
            assert!(validate_octagram_file(valid.path()).is_ok());

            let mut bad_magic = minimal.clone();
            bad_magic[0] = b'X';
            assert_eq!(OctagramModel::open(TempGram::write(&bad_magic).path()).unwrap_err().code(), ErrorCode::UnsupportedPack);

            for mutate in [
                |b: &mut Vec<u8>| b.truncate(40),
                |b: &mut Vec<u8>| b[FORMAT.len() + 2] = 1,
                |b: &mut Vec<u8>| b[36..40].copy_from_slice(&0u32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&0i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&6i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[44..48].copy_from_slice(&(1u32 << 8).to_le_bytes()),
                |b: &mut Vec<u8>| b[48..52].copy_from_slice(&0u32.to_le_bytes()),
            ] {
                let mut corrupted = minimal.clone();
                mutate(&mut corrupted);
                assert_eq!(
                    validate_octagram_file(TempGram::write(&corrupted).path()).unwrap_err().code(),
                    ErrorCode::CorruptPack
                );
            }
        }

        #[test]
        fn collocation_weak_collocation_and_rear_penalties_match_darts_trie() {
            let mut ab_key = encode_unicode("一二");
            ab_key.extend_from_slice(&encode_unicode("三四"));
            let mut weak_key = encode_unicode("甲");
            weak_key.extend_from_slice(&encode_unicode("乙"));
            let mut rear_key = encode_unicode("尾词");
            rear_key.push(b'$');

            assert_ne!(encode_unicode("\u{4E00}"), encode_unicode("\u{4E01}"));
            assert!(!encode_unicode("A\u{4E00}🚀").contains(&0));

            let bytes = build_gram_bytes(&[
                (&ab_key, 20_000),
                (&weak_key, 150_000),
                (&rear_key, 100_000),
            ]);
            let gram = TempGram::write(&bytes);
            let model = OctagramModel::open(gram.path()).unwrap();

            let strong_ctx = model.prepare_context_parts("一二", "");
            let strong_word = model.prepare_word("三四");
            let strong_score = model.score_prepared_word(&strong_ctx, &strong_word, false);
            assert!(
                (strong_score - (2.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            let weak_ctx = model.prepare_context_parts("", "甲");
            let weak_word = model.prepare_word("乙丙");
            let weak_score = model.score_prepared_word(&weak_ctx, &weak_word, false);
            assert!(
                (weak_score
                    - (15.0 + yivacy_rules::octagram_defaults::WEAK_COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            let rear_ctx = model.prepare_context_parts("", "无关");
            let rear_word = model.prepare_word("尾词");
            let rear_score = model.score_prepared_word(&rear_ctx, &rear_word, true);
            assert!(
                (rear_score - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY)).abs() < 1e-9
            );
            assert!(
                (model.score_prepared_word(&rear_ctx, &rear_word, false)
                    - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY)
                    .abs()
                    < 1e-9
            );

            // Empty context with is_rear=true still evaluates `$` rear penalty,
            // and up to 5-char context matches long collocations.
            let empty_ctx = model.prepare_context_parts("", "");
            assert!(empty_ctx.constant_score(false).is_some());
            assert!(empty_ctx.constant_score(true).is_none());
            assert!(
                (model.score_prepared_word(&empty_ctx, &rear_word, true)
                    - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );

            let mut long_key = encode_unicode("一二三四五");
            long_key.extend_from_slice(&encode_unicode("六"));
            let mut four_rear = encode_unicode("四字成语");
            four_rear.push(b'$');
            let long_gram = TempGram::write(&build_gram_bytes(&[
                (&long_key, 40_000),
                (&four_rear, 120_000),
            ]));
            let long_model = OctagramModel::open(long_gram.path()).unwrap();
            let long_ctx = long_model.prepare_context_parts("零一二", "三四五");
            let long_word = long_model.prepare_word("六");
            assert!(
                (long_model.score_prepared_word(&long_ctx, &long_word, false)
                    - (4.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );
            let idiom_word = long_model.prepare_word("四字成语");
            assert!(
                (long_model.score_prepared_word(&empty_ctx, &idiom_word, true)
                    - (12.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );
        }

        #[test]
        fn octagram_context_reranks_without_triggering_user_context_scores() {
            struct IdentityProjection;
            impl crate::refresh::CandidateTextProjection for IdentityProjection {
                fn project(&self, text: &str) -> String {
                    text.to_owned()
                }
            }
            struct Sink(Arc<dyn ContextScoreSnapshot>);
            impl yivacy_types::LearningSink for Sink {
                fn record(&self, _event: yivacy_types::LearningEvent) -> bool { false }
                fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
                    Some(Arc::clone(&self.0))
                }
            }

            let mut ab_key = encode_unicode("今天");
            ab_key.extend_from_slice(&encode_unicode("天气"));
            let gram = TempGram::write(&build_gram_bytes(&[(&ab_key, 200_000)]));
            let model = OctagramModel::open(gram.path()).unwrap();

            let dict = make_dict(&[
                ("tianqi", "添气", 10_000, &["tian", "qi"]),
                ("tianqi", "天气", 1_000, &["tian", "qi"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Give "添气" a huge user bigram bonus if "今天" were treated as user history.
            let mut user = TestUserContext {
                active: true,
                ..Default::default()
            };
            user.bigrams.insert(("今天".into(), "添气".into()), 200_000);
            let sink = Sink(Arc::new(user));

            let baseline = crate::refresh::refresh(
                &dict,
                Some(&model),
                None,
                Some(&sink),
                &crate::refresh::CandidateInput {
                    code: "tianqi",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(baseline.candidates[0].candidate.text, "添气");

            let reranked = crate::refresh::refresh(
                &dict,
                Some(&model),
                None,
                Some(&sink),
                &crate::refresh::CandidateInput {
                    code: "tianqi",
                    context: &[],
                    octagram_context: "今天",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProjection,
            )
            .unwrap()
            .unwrap();
            assert_eq!(reranked.candidates[0].candidate.text, "天气");
            assert!(reranked.candidates[0]
                .candidate
                .attributes
                .contains(&CandidateAttribute::Gram));
        }

        #[test]
        fn incremental_beam_prefix_cache_matches_fresh_refresh_across_keystrokes() {
            struct LocalIdentityProjection;
            impl crate::refresh::CandidateTextProjection for LocalIdentityProjection {
                fn project(&self, text: &str) -> String {
                    text.to_owned()
                }
                fn is_identity(&self) -> bool {
                    true
                }
            }
            let dict = make_dict(&[
                ("wo", "我", 80_000, &["wo"]),
                ("men", "们", 80_000, &["men"]),
                ("women", "我们", 90_000, &["wo", "men"]),
                ("xia", "下", 40_000, &["xia"]),
                ("wu", "午", 40_000, &["wu"]),
                ("xiawu", "下午", 85_000, &["xia", "wu"]),
                ("qu", "去", 75_000, &["qu"]),
                ("qu", "区", 76_000, &["qu"]),
                ("tu", "图", 30_000, &["tu"]),
                ("shu", "书", 30_000, &["shu"]),
                ("guan", "馆", 30_000, &["guan"]),
                ("tushuguan", "图书馆", 95_000, &["tu", "shu", "guan"]),
                ("jin", "今", 50_000, &["jin"]),
                ("tian", "天", 50_000, &["tian"]),
                ("jintian", "今天", 92_000, &["jin", "tian"]),
            ]);
            let mut xiawu_qu = encode_unicode("下午");
            xiawu_qu.extend_from_slice(&encode_unicode("去"));
            let mut qu_tu = encode_unicode("去图");
            qu_tu.extend_from_slice(&encode_unicode("书"));
            let gram = TempGram::write(&build_gram_bytes(&[
                (&xiawu_qu, 200_000),
                (&qu_tu, 180_000),
            ]));
            let model = OctagramModel::open(gram.path()).unwrap();
            let params = Arc::new(EngineParameters::default());

            for use_gram in [false, true] {
                let octagram = use_gram.then_some(&model);
                let mut prev_analysis = None;
                let mut prev_beam = None;
                let full_input = "womenxiawuqutushuguan";
                for end in 1..=full_input.len() {
                    let prefix = &full_input[..end];
                    let inc = crate::refresh::refresh(
                        &dict,
                        octagram,
                None,
                        None,
                        &crate::refresh::CandidateInput {
                            code: prefix,
                            context: &[],
                            octagram_context: "",
                            reranker_context: "",
                            prior_utf16_len: 0,
                            parameters: &params,
                            previous_analysis: prev_analysis.as_ref(),
                            previous_beam_cache: prev_beam.as_ref(),
                            cancellation: None,
                        },
                        &LocalIdentityProjection,
                    )
                    .unwrap()
                    .unwrap();
                    let fresh = crate::refresh::refresh(
                        &dict,
                        octagram,
                None,
                        None,
                        &crate::refresh::CandidateInput {
                            code: prefix,
                            context: &[],
                            octagram_context: "",
                            reranker_context: "",
                            prior_utf16_len: 0,
                            parameters: &params,
                            previous_analysis: None,
                            previous_beam_cache: None,
                            cancellation: None,
                        },
                        &LocalIdentityProjection,
                    )
                    .unwrap()
                    .unwrap();
                    assert_eq!(
                        inc.candidates, fresh.candidates,
                        "mismatch on prefix={prefix} use_gram={use_gram}"
                    );
                    prev_analysis = Some(inc.analysis);
                    prev_beam = inc.beam_cache;
                }

                // Also verify backspace transition matches fresh decode.
                let backspaced = crate::refresh::refresh(
                    &dict,
                    octagram,
                None,
                    None,
                    &crate::refresh::CandidateInput {
                        code: "womenxiawuqutushugua",
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: prev_analysis.as_ref(),
                        previous_beam_cache: prev_beam.as_ref(),
                        cancellation: None,
                    },
                    &LocalIdentityProjection,
                )
                .unwrap()
                .unwrap();
                let fresh_back = crate::refresh::refresh(
                    &dict,
                    octagram,
                None,
                    None,
                    &crate::refresh::CandidateInput {
                        code: "womenxiawuqutushugua",
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                        previous_beam_cache: None,
                        cancellation: None,
                    },
                    &LocalIdentityProjection,
                )
                .unwrap()
                .unwrap();
                assert_eq!(backspaced.candidates, fresh_back.candidates);
            }
        }

        #[test]
        fn canonical_live_suffix_key_and_full_cache_hits_remain_exact() {
            let mut zhong_guo = encode_unicode("中");
            zhong_guo.extend_from_slice(&encode_unicode("国"));
            let mut guo_rear = encode_unicode("国");
            guo_rear.push(b'$');
            let gram = TempGram::write(&build_gram_bytes(&[
                (&zhong_guo, 100_000),
                (&guo_rear, 50_000),
            ]));
            let model = OctagramModel::open(gram.path()).expect("gram fixture should open");
            let word = model.prepare_word("国");

            let dead_a = model.prepare_context_parts("", "丙中");
            let dead_b = model.prepare_context_parts("", "丁中");
            assert_eq!(dead_a.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(
                model.score_prepared_word(&dead_a, &word, false),
                model.score_prepared_word(&dead_b, &word, false)
            );

            // Entire context `"中"` is live (`first_live_is_full_context = true`), whereas `"丙中"`
            // trims dead leading `'丙'` (`first_live_is_full_context = false`). Keep their keys distinct.
            let full_live = model.prepare_context_parts("", "中");
            assert_ne!(full_live.scoring_suffix_key(), dead_a.scoring_suffix_key());

            let mut cache = OctagramContextCache::new(4);
            let cached_z = cache.prepare_parts_cached(&model, "", "中");
            assert_eq!(cache.contexts.len(), 1);
            let cached_a = cache.prepare_parts_cached(&model, "", "丙中");
            let cached_b = cache.prepare_parts_cached(&model, "", "丁中");
            let cached_c = cache.prepare_parts_cached(&model, "", "甲中");
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(cached_a.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cached_b.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(cached_c.scoring_suffix_key(), cached_a.scoring_suffix_key());

            // At max_entries, further misses still compute exact results without overflowing
            // while existing cached entries keep serving identical keys.
            let uncached_d = cache.prepare_parts_cached(&model, "", "乙中");
            assert_eq!(uncached_d.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(
                cache.prepare_parts_cached(&model, "", "中").scoring_suffix_key(),
                cached_z.scoring_suffix_key()
            );

            // Over 3/4 capacity (4 * 3 / 4 = 3), trim_between_refreshes clears contexts.
            cache.trim_between_refreshes();
            assert!(cache.contexts.is_empty());
        }

        #[test]
        fn multi_char_context_ignores_single_char_prefix_on_multi_char_word() {
            let mut key_single = encode_unicode("我们");
            key_single.extend_from_slice(&encode_unicode("小"));
            let mut key_two_prefix = encode_unicode("长城");
            key_two_prefix.extend_from_slice(&encode_unicode("文物"));
            let mut key_one_ctx_word = encode_unicode("吃");
            key_one_ctx_word.extend_from_slice(&encode_unicode("宵夜"));
            let mut key_one_char_word = encode_unicode("去吃");
            key_one_char_word.extend_from_slice(&encode_unicode("饭"));

            let bytes = build_gram_bytes(&[
                (&key_single, 137_013),
                (&key_two_prefix, 150_000),
                (&key_one_ctx_word, 136_740),
                (&key_one_char_word, 158_640),
            ]);
            let gram = TempGram::write(&bytes);
            let model = OctagramModel::open(gram.path()).unwrap();

            // 2-char context + 1st char of multi-char word should NOT grant collocation bonus.
            let women_ctx = model.prepare_context_parts("", "我们");
            let xiao_yinger = model.prepare_word("小婴儿");
            let women_score = model.score_prepared_word(&women_ctx, &xiao_yinger, false);
            assert!(
                (women_score - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY).abs()
                    < 1e-9,
                "got={women_score}"
            );

            // 2-char context + 1-char whole word still scores full collocation.
            let quchi_ctx = model.prepare_context_parts("", "去吃");
            let fan_word = model.prepare_word("饭");
            assert!(
                (model.score_prepared_word(&quchi_ctx, &fan_word, false)
                    - (15.864 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 2-char context + 2-char prefix of longer word ("文物展") still scores full collocation.
            let changcheng_ctx = model.prepare_context_parts("", "长城");
            let wenwuzhan = model.prepare_word("文物展");
            assert!(
                (model.score_prepared_word(&changcheng_ctx, &wenwuzhan, false)
                    - (15.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 1-char context + 2-char word ("吃" + "宵夜") still scores full collocation.
            let chi_ctx = model.prepare_context_parts("", "吃");
            let xiaoye = model.prepare_word("宵夜");
            assert!(
                (model.score_prepared_word(&chi_ctx, &xiaoye, false)
                    - (13.674 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );
        }
    };
    (analysis) => {
        yivacy_tests!(support);
        use super::*;
        use std::sync::Arc;
        use yivacy_rules::EngineParameters;

        #[test]
        fn full_spelling_edge_budget_round_robins_by_start_and_score() {
            let dict = make_dict(&[
                ("xi", "西", 1, &["xi"]),
                ("xia", "下", 1, &["xia"]),
                ("xian", "先", 1, &["xian"]),
                ("xianan", "下难", 1, &["xia", "nan"]),
                ("xianan", "西安", 1, &["xian", "an"]),
                ("xiananai", "下难哀", 1, &["xia", "nan", "ai"]),
                ("xiananai", "西安爱", 1, &["xian", "an", "ai"]),
                ("anan", "安安", 1, &["an", "an"]),
                ("ananai", "安安哀", 1, &["an", "an", "ai"]),
                ("nan", "难", 1, &["nan"]),
                ("nanai", "难哀", 1, &["nan", "ai"]),
                ("an", "安", 1, &["an"]),
                ("anai", "安哀", 1, &["an", "ai"]),
                ("ai", "哀", 1, &["ai"]),
                ("shiyi", "试一", 1, &["shi", "yi"]),
                ("shi", "是", 50_000, &["shi"]),
                ("yi", "一", 50_000, &["yi"]),
            ]);
            let code = "xiananaishiyi";
            // Budget of 20 edges is smaller than the full exact edge set.
            let analysis = SegmentationAnalysis::new_incremental_with_max_edges(
                &dict,
                code,
                0,
                None,
                Arc::new(EngineParameters::default()),
                code.len() + 7,
                None,
            )
            .unwrap();

            assert!(analysis.full_spelling_coverage);
            assert!(has_zero_penalty_full_spelling_path(code.len(), &analysis.edges));
            assert!(
                analysis
                    .edges
                    .iter()
                    .any(|edge| edge.start == 8 && edge.end == 11 && edge.code_str(&dict) == "shi"),
                "high-weight exact edge in second half should survive budget pruning"
            );
            assert!(
                analysis
                    .edges
                    .iter()
                    .any(|edge| edge.start == 11 && edge.end == 13 && edge.code_str(&dict) == "yi"),
                "high-weight trailing exact edge should survive budget pruning"
            );
        }

        #[test]
        fn long_full_spelling_skips_correction_graph_while_short_recovers_bejiing() {
            let dict = make_dict(&[
                ("bei", "北", 50_000, &["bei"]),
                ("jing", "京", 50_000, &["jing"]),
                ("beijing", "北京", 100_000, &["bei", "jing"]),
                ("be", "波", 500, &["be"]),
                ("ji", "几", 500, &["ji"]),
                ("ing", "嗯", 100, &["ng"]),
                ("wo", "我", 80_000, &["wo"]),
                ("men", "们", 80_000, &["men"]),
                ("xia", "下", 40_000, &["xia"]),
                ("wu", "午", 40_000, &["wu"]),
                ("qu", "去", 75_000, &["qu"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // "bejiing" (len 7 <= 10) has accidental full-spelling coverage in full dicts or
            // partial coverage; even if covered by full syllables, correction_graph stays active.
            let short_analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "bejiing",
                1,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            assert!(short_analysis.correction_graph.is_some());
            assert!(!short_analysis.correction_edges.is_empty());

            // Long valid full-spelling sentence (len 12 > 10) skips correction_graph completely.
            let long_analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "womenxiawuqu",
                1,
                None,
                params,
                None,
            )
            .unwrap();
            assert!(long_analysis.full_spelling_coverage);
            assert!(long_analysis.correction_graph.is_none());
            assert!(long_analysis.correction_edges.is_empty());
        }

        #[test]
        fn literal_ascii_edges_do_not_forge_full_spelling_and_mark_subword_fragments() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("看", ["kan"], 50_000),
                DictionaryEntry::from_syllables("一下", ["yi", "xia"], 50_000),
                DictionaryEntry::from_syllables("哦", ["o"], 50_000),
                DictionaryEntry::from_syllables("中", ["zhong"], 50_000),
                DictionaryEntry::from_syllables("终端窗口", ["zhong", "duan", "chuang", "kou"], 50_000),
                DictionaryEntry::from_literal_code("dc", "dc", 1_000),
                DictionaryEntry::from_literal_code("word", "word", 5_000),
                DictionaryEntry::from_literal_code("rd", "rd", 1_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Short literal edge `dc` must not flip abbreviated Chinese query to full_spelling_coverage.
            let abbr = SegmentationAnalysis::new_incremental(&dict, "zhongdckou", 1, None, Arc::clone(&params), None).unwrap();
            assert!(!abbr.full_spelling_coverage);

            // Sub-word literal fragment `rd` inside valid covering literal `word` gets penalized.
            let subword = SegmentationAnalysis::new_incremental(&dict, "kanyixiaword", 0, None, params, None).unwrap();
            assert!(subword
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "rd" && e.penalize_embedded_ascii));
            assert!(subword
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "word" && !e.penalize_embedded_ascii));
        }
    };
    (reranker) => {
        use super::*;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_rules::EngineParameters;
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

        fn repo_root() -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../..")
                .canonicalize()
                .expect("repo root should resolve")
        }

        fn reranker_test_paths() -> NeuralRerankerPaths {
            let root = repo_root();
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            NeuralRerankerPaths::from_dir(root.join("assets/reranker"), dylib)
        }

        fn assert_close(actual: f32, expected: f32, tol: f32, label: &str) {
            assert!(
                (actual - expected).abs() <= tol,
                "{label}: actual={actual} expected={expected} diff={}",
                (actual - expected).abs()
            );
        }

        struct IdentityProj;
        impl crate::ranking::CandidateTextProjection for IdentityProj {
            fn project(&self, text: &str) -> String {
                text.to_owned()
            }
            fn is_identity(&self) -> bool {
                true
            }
        }

        #[test]
        fn encode_with_context_matches_plain_encoding_without_context() {
            let tok = BpeTokenizer::from_file(&reranker_test_paths().tokenizer_path).unwrap();
            assert_eq!(tok.encode_with_context("", "你好", 0), (Vec::new(), 0));
            assert_eq!(tok.encode_with_context("上文", "你好", 0), (Vec::new(), 0));
            for text in ["今天天气真好", "你好", ""] {
                let (ids, start) = tok.encode_with_context("", text, 128);
                let mut expected = vec![tok.bos_id];
                expected.extend(tok.encode_raw(text));
                expected.push(tok.eos_id);
                assert_eq!(ids, expected);
                assert_eq!(start, 1);
            }

            let context = "我们下午去了图书馆然后";
            let candidate = "看书";
            let (ids, start) = tok.encode_with_context(context, candidate, 128);
            assert_eq!(ids[0], tok.bos_id);
            assert_eq!(ids.last().copied(), Some(tok.eos_id));
            let candidate_ids = tok.encode_raw(candidate);
            assert_eq!(start, 1 + context.chars().count());
            assert_eq!(
                &ids[start..start + candidate_ids.len()],
                candidate_ids.as_slice()
            );

            // A tight window keeps the candidate whole and only trims the context tail.
            let (tight, tight_start) = tok.encode_with_context(context, candidate, 8);
            assert_eq!(tight.len(), 8);
            assert_eq!(tight_start, 5);
            assert_eq!(
                &tight[tight_start..tight_start + candidate_ids.len()],
                candidate_ids.as_slice()
            );
        }

        #[test]
        fn neural_reranker_conditions_scores_on_left_context() {
            let reranker = NeuralReranker::open(&reranker_test_paths())
                .expect("bundled reranker should open");
            let score = |context: &str| {
                reranker
                    .inner
                    .scorer
                    .score_texts(context, &["她"], None)
                    .expect("scoring should succeed")
            };
            let plain = score("");
            let female = score("小红对小明说");
            let male = score("小明对小红说");
            assert_ne!(plain, female, "left context must change conditional NLL");
            assert_ne!(female, male, "different left contexts must not share a cache entry");
        }

        #[test]
        fn reranker_reranks_stem_variants_before_deduplicating() {
            let reranker = NeuralReranker::open(&reranker_test_paths())
                .expect("bundled reranker should open");
            // "真豪" outweighs "真好" in the dictionary, so the engine prefers the
            // wrong tail character. Only ONNX can flip the pair, and only if the
            // stem-prefix dedup waits until after reranking.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真豪", ["zhen", "hao"], 120_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 90_000),
            ]);
            let run = |reranker: Option<&NeuralReranker>, params: &Arc<EngineParameters>| {
                crate::refresh::refresh(
                    &dict,
                    None,
                    reranker,
                    None,
                    &crate::refresh::CandidateInput {
                        code: "jintiantianqizhenhao",
                        context: &[],
                        octagram_context: "",
                        reranker_context: "",
                        prior_utf16_len: 0,
                        parameters: params,
                        previous_analysis: None,
                        previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProj,
                )
                .unwrap()
                .unwrap()
            };

            let default_params = Arc::new(EngineParameters::default());
            let baseline = run(None, &default_params);
            assert_eq!(baseline.candidates[0].candidate.text, "今天天气真豪");

            // Check both the default cap and a tight cap (max_candidates <= sentence_limit)
            // so post-rerank stem deduplication runs regardless of max_candidates.
            let mut tight = EngineParameters::default();
            tight.reranker.max_candidates = 2;
            for params in [default_params, Arc::new(tight)] {
                let reranked = run(Some(&reranker), &params);
                assert_eq!(reranked.candidates[0].candidate.text, "今天天气真好");
                assert!(reranked.candidates[0]
                    .candidate
                    .has_attribute(CandidateAttribute::Onnx));

                let sentences: Vec<&str> = reranked
                    .candidates
                    .iter()
                    .filter(|entry| {
                        entry.candidate.consumed_code_len == 20
                            && entry.candidate.text.chars().count() == 6
                    })
                    .map(|entry| entry.candidate.text.as_str())
                    .collect();
                assert!(
                    sentences.len()
                        <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                    "expected at most 3 composed sentences, got {sentences:?}"
                );
                let stems: Vec<String> = sentences
                    .iter()
                    .map(|text| text.chars().take(5).collect())
                    .collect();
                let mut unique = stems.clone();
                unique.sort();
                unique.dedup();
                assert_eq!(
                    unique.len(),
                    stems.len(),
                    "stems not deduplicated: {stems:?}"
                );
            }
        }

        #[test]
        fn short_channel_requires_left_context() {
            let reranker = NeuralReranker::open(&reranker_test_paths())
                .expect("bundled reranker should open");
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 100_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 95_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 95_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            let params = Arc::new(parameters);
            let run = |context: &str| {
                crate::refresh::refresh(
                    &dict,
                    None,
                    Some(&reranker),
                    None,
                    &crate::refresh::CandidateInput {
                        code: "jintiantianqi",
                        context: &[],
                        octagram_context: "",
                        reranker_context: context,
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_analysis: None,
                        previous_beam_cache: None,
                        cancellation: None,
                    },
                    &IdentityProj,
                )
                .unwrap()
                .unwrap()
            };

            // Without a left context the mid/short channel stays closed.
            let plain = run("");
            assert!(!plain
                .candidates
                .iter()
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));

            // With one, the ambiguous phrase is reranked.
            let conditioned = run("我们刚才在讨论");
            assert!(conditioned
                .candidates
                .iter()
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));
        }

        #[test]
        fn short_channel_skips_rerank_when_the_engine_is_confident() {
            let reranker = NeuralReranker::open(&reranker_test_paths())
                .expect("bundled reranker should open");
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 400_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 400_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 1_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 1_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            let params = Arc::new(parameters);
            let out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqi",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "我们刚才在讨论",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(out.candidates[0].candidate.text, "今田天起");
            assert!(!out
                .candidates
                .iter()
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));
        }

        #[test]
        fn left_context_changes_the_reranked_top_choice() {
            let reranker = NeuralReranker::open(&reranker_test_paths())
                .expect("bundled reranker should open");
            let candidates: Vec<Candidate> = ["事实", "实施", "试试"]
                .iter()
                .enumerate()
                .map(|(index, text)| Candidate {
                    id: index as u32 + 1,
                    text: (*text).to_owned(),
                    consumed_code_len: 6,
                    code: "shishi".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: -100_000,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect();
            let refs: Vec<&Candidate> = candidates.iter().collect();
            let top = |context: &str| {
                let order = reranker
                    .rerank_order("shishi", context, &refs, None)
                    .expect("rerank should succeed");
                candidates[order[0]].text.clone()
            };
            assert_eq!(top(""), "试试");
            assert_eq!(top("小红对小明说"), "事实");
            // Repeating a conditional query must be served consistently.
            assert_eq!(top("小红对小明说"), top("小红对小明说"));
        }

        #[test]
        fn bpe_tokenizer_matches_python_golden_ids() {
            let paths = reranker_test_paths();
            let tok = BpeTokenizer::from_file(&paths.tokenizer_path).unwrap();
            // The bundled character-level vocabulary ships without BPE merges, so
            // every segment maps one token per character.
            assert_eq!(tok.encode_raw("不好意思"), vec![7, 15, 115, 359]);
            assert_eq!(tok.encode_raw("今天天气真好"), vec![215, 40, 40, 217, 117, 15]);
            assert_eq!(
                tok.encode_raw("人工智能的发展非常迅速"),
                vec![12, 79, 752, 34, 4, 62, 282, 376, 185, 1731, 617]
            );
            assert_eq!(
                tok.encode_raw("Hello世界123!"),
                vec![7301, 7272, 7279, 7279, 7282, 310, 432, 7259, 7260, 7261, 7226]
            );
            assert_eq!(
                tok.encode_raw("女士旅行攻略"),
                vec![211, 450, 739, 63, 1081, 938]
            );
        }

        #[test]
        fn features_and_linear_weights_match_python_golden_values() {
            let paths = reranker_test_paths();
            let weights = LinearRerankerWeights::from_file(&paths.weights_path).unwrap();

            assert_eq!(
                features::resolve_syllables_for_code("nvshilvxinggonglve", "女士旅行攻略"),
                (
                    vec![
                        "nv".to_owned(),
                        "shi".to_owned(),
                        "lv".to_owned(),
                        "xing".to_owned(),
                        "gong".to_owned(),
                        "lve".to_owned(),
                    ],
                    1.0,
                    1.0,
                )
            );
            assert_eq!(
                features::resolve_syllables_for_code("jintiantianqizhenhao", "今天天气真好").1,
                1.0
            );
            assert_eq!(
                features::resolve_syllables_for_code("jttqzh", "今天天气真好"),
                (
                    vec![
                        "jin".to_owned(),
                        "tian".to_owned(),
                        "tian".to_owned(),
                        "qi".to_owned(),
                        "zhen".to_owned(),
                        "hao".to_owned(),
                    ],
                    1.0,
                    0.0,
                )
            );

            let cand_bad = Candidate {
                id: 1,
                text: "今天天气真豪".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -100_000,
                attributes: vec![CandidateAttribute::Gram],
                annotation: None,
            };
            let cand_good = Candidate {
                id: 2,
                text: "今天天气真好".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -110_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let rows = features::build_feature_rows(
                "jintiantianqizhenhao",
                &[&cand_bad, &cand_good],
                &[(5.000956, 25.004782), (3.463903, 13.855612)],
            );
            let golden0: [f32; 33] = [
                -1.0, 0.0, -1.0, 1.0, 0.0, 5.000956, 25.004782, 1.0, 1.0, 1.0, 1.0, 1.0, 6.0,
                1.9459101, 6.0, 14.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 1.0, 1.0,
            ];
            let golden1: [f32; 33] = [
                -2.0, 0.5, -1.1, -1.0, -0.1, 3.463903, 13.855612, -1.0, -1.0, 0.5, 1.0, 1.0, 6.0,
                1.9459101, 6.0, 14.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 2.0, -1.0,
            ];
            for i in 0..33 {
                assert_close(rows[0][i], golden0[i], 1e-4, &format!("feat0[{i}]"));
                assert_close(rows[1][i], golden1[i], 1e-4, &format!("feat1[{i}]"));
            }
            assert_close(weights.score(&rows[0]), 17.8902, 1e-3, "score0");
            assert_close(weights.score(&rows[1]), 24.8678, 1e-3, "score1");

            // Polyphonic characters (银行 hang, 长城 chang) must still resolve full_pinyin_match/seg_match = 1.0.
            for (code, text) in [
                ("zhongguorenminyinhang", "中国人民银行"),
                ("zhoumoxiangqukanchangchengwenwuzhan", "周末想去看长城文物展"),
            ] {
                let cand = Candidate {
                    id: 1,
                    text: text.to_owned(),
                    consumed_code_len: code.len() as u16,
                    code: code.to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: -100_000,
                    attributes: Vec::new(),
                    annotation: None,
                };
                let poly_rows = features::build_feature_rows(code, &[&cand], &[(4.0, 20.0)]);
                assert_close(poly_rows[0][17], 1.0, 1e-6, "poly full_pinyin_match");
                assert_close(poly_rows[0][22], 1.0, 1e-6, "poly seg_match");
                assert_close(poly_rows[0][23], 1.0, 1e-6, "poly seg_full_ratio");
            }
        }

        #[test]
        fn permute_selected_in_place_handles_cycles_and_identity() {
            let mut items = ["a", "b", "c", "d", "e", "f"];
            // Indices 1, 2, 4, 5 undergo: two disjoint swaps / 3-cycle + fixed.
            permute_selected_in_place(&mut items, &[1, 2, 4, 5], &[2, 0, 1, 3]);
            assert_eq!(items, ["a", "e", "b", "d", "c", "f"]);

            let mut identity = [10, 20, 30];
            permute_selected_in_place(&mut identity, &[0, 2], &[0, 1]);
            assert_eq!(identity, [10, 20, 30]);
        }

        #[test]
        fn neural_reranker_scores_and_reranks_sentences_while_keeping_short_words() {
            let paths = reranker_test_paths();
            let reranker = NeuralReranker::open(&paths).expect("bundled reranker should open");

            let cand_bad = Candidate {
                id: 1,
                text: "今天天气真豪".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -100_000,
                attributes: vec![CandidateAttribute::Gram],
                annotation: None,
            };
            let cand_good = Candidate {
                id: 2,
                text: "今天天气真好".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -110_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let order = reranker
                .rerank_order("jintiantianqizhenhao", "", &[&cand_bad, &cand_good], None)
                .unwrap();
            assert_eq!(order, vec![1, 0]);

            let ai_bad = Candidate {
                id: 3,
                text: "人工只能的发展非常迅速".to_owned(),
                consumed_code_len: 31,
                code: "rengongzhinengdefazhanfeichangxunsu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -120_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let ai_good = Candidate {
                id: 4,
                text: "人工智能的发展非常迅速".to_owned(),
                consumed_code_len: 31,
                code: "rengongzhinengdefazhanfeichangxunsu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -130_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let order_ai = reranker
                .rerank_order(
                    "rengongzhinengdefazhanfeichangxunsu",
                    "",
                    &[&ai_bad, &ai_good],
                    None,
                )
                .unwrap();
            assert_eq!(order_ai, vec![1, 0]);

            // Cancellation returns None before scoring.
            let cancelled = AtomicBool::new(true);
            assert!(reranker
                .rerank_order("jintiantianqizhenhao", "", &[&cand_bad, &cand_good], Some(&cancelled))
                .is_none());

            // End-to-end refresh test: without left context, inputs below the long
            // threshold stay in engine order while long sentences rerank.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 100_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 95_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 95_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 100_000),
                DictionaryEntry::from_syllables("拟好", ["ni", "hao"], 40_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10_000),
                DictionaryEntry::from_syllables("天其", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("今田天起", ["jin", "tian", "tian", "qi"], 120_000),
                DictionaryEntry::from_syllables("今天天气", ["jin", "tian", "tian", "qi"], 100_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            let short_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "nihao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(short_out.candidates[0].candidate.text, "拟好");
            assert!(!short_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));

            // A 4-char phrase (code_len = 14) only reranks when a left context is
            // available; without one the engine order stands.
            let phrase_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqi",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(phrase_out.candidates[0].candidate.text, "今田天起");
            assert!(!phrase_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));

            let baseline_sent = crate::refresh::refresh(
                &dict,
                None,
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(baseline_sent.candidates[0].candidate.text, "今田天起真好");
            assert!(!baseline_sent.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));

            let sent_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(sent_out.candidates[0].candidate.text, "今天天气真好");
            assert!(sent_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));
        }

        #[test]
        fn neural_reranker_gates_incomplete_spelling_promotes_beyond_cap_and_evicts_fifo() {
            let paths = reranker_test_paths();
            let reranker = NeuralReranker::open(&paths).expect("bundled reranker should open");
            // Give 今天/天气 lower weight than homophones (distinct stems so sentence_stem_prefix
            // keeps them) so beam places "今天天气真好" outside top 3 before ONNX reranking, while
            // reranking promotes it into the final top-3 cap and excludes User-tagged candidates.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 120_000),
                DictionaryEntry::from_syllables("金田", ["jin", "tian"], 115_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 120_000),
                DictionaryEntry::from_syllables("天其", ["tian", "qi"], 115_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 100_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            let full_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert_eq!(full_out.candidates[0].candidate.text, "今天天气真好");
            assert!(full_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));
            let composed_sentences: Vec<_> = full_out
                .candidates
                .iter()
                .filter(|c| {
                    c.candidate.consumed_code_len == 20 && c.candidate.text.chars().count() == 6
                })
                .collect();
            assert!(
                composed_sentences.len() <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                "expected at most 3 final composed sentences, got {composed_sentences:?}"
            );

            // User-attributed candidates must be skipped by ONNX reranking and retain their user slot.
            struct TestUserSink(Arc<dyn yivacy_types::ContextScoreSnapshot>);
            impl yivacy_types::LearningSink for TestUserSink {
                fn record(&self, _event: yivacy_types::LearningEvent) -> bool {
                    true
                }
                fn context_score_snapshot(&self) -> Option<Arc<dyn yivacy_types::ContextScoreSnapshot>> {
                    Some(Arc::clone(&self.0))
                }
            }
            struct UserPhraseContext;
            impl yivacy_types::ContextScoreSnapshot for UserPhraseContext {
                fn has_ranking_data(&self) -> bool {
                    true
                }
                fn word_preference_q16(&self, _word: &str) -> i32 {
                    0
                }
                fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                    if code == "jintiantianqizhenhao" && text == "今田天起真好" {
                        80_000
                    } else {
                        0
                    }
                }
                fn score_q16(&self, _prev_word: &str, _word: &str) -> i32 {
                    0
                }
                fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
                    code == "jintiantianqizhenhao" && text == "今田天起真好"
                }
            }
            let user_sink = TestUserSink(Arc::new(UserPhraseContext));
            let user_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                Some(&user_sink),
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            let user_entry = user_out
                .candidates
                .iter()
                .find(|c| c.candidate.text == "今田天起真好")
                .expect("user phrase should remain in output");
            assert!(user_entry.candidate.has_attribute(CandidateAttribute::User));
            assert!(!user_entry.candidate.has_attribute(CandidateAttribute::Onnx));

            // Incomplete spelling (>= 20 chars) must not trigger ONNX reranker.
            let incomplete_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhaom",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_analysis: None,
                    previous_beam_cache: None,
                    cancellation: None,
                },
                &IdentityProj,
            )
            .unwrap()
            .unwrap();
            assert!(!incomplete_out
                .candidates
                .iter()
                .any(|c| c.candidate.has_attribute(CandidateAttribute::Onnx)));

            // Bounded FIFO eviction in LmScoreCache drops only oldest entries instead of clearing all.
            let mut cache = ort_backend::LmScoreCache::default();
            for i in 0..(ort_backend::MAX_NLL_CACHE_ENTRIES + 2) {
                cache.insert((String::new(), format!("s{i}")), (i as f32, i as f32));
            }
            assert!(cache.get("", "s0").is_none());
            assert!(cache.get("", "s1").is_none());
            assert!(cache.get("", "s2").is_some());
            assert!(cache
                .get("", &format!("s{}", ort_backend::MAX_NLL_CACHE_ENTRIES + 1))
                .is_some());

            // The same candidate under different left contexts must not share a cache entry.
            cache.insert(("上文".to_owned(), "候选".to_owned()), (1.0, 2.0));
            cache.insert(("另一段".to_owned(), "候选".to_owned()), (3.0, 4.0));
            assert_eq!(cache.get("上文", "候选"), Some((1.0, 2.0)));
            assert_eq!(cache.get("另一段", "候选"), Some((3.0, 4.0)));
        }
    };
}
