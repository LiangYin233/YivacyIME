use std::collections::{BTreeMap, HashSet};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_pinyin::{ReadingTrie, SyllableTrie};
use yivacy_types::{
    CandidateOverride, ContextScoreSnapshot, LearnedWord, LearnedWordGroup, LearnedWordLayer,
    LearningToken,
};

#[derive(Clone, Default)]
pub(crate) struct TestLearnedLayer {
    groups: Vec<LearnedWordGroup>,
    trie: SyllableTrie,
}

impl TestLearnedLayer {
    pub(crate) fn new(words: Vec<LearnedWord>) -> Self {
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
    fn reading_trie(&self) -> &dyn ReadingTrie {
        &self.trie
    }

    fn group(&self, group_index: usize) -> Option<&LearnedWordGroup> {
        self.groups.get(group_index)
    }
}

pub(crate) fn make_dict(rows: &[(&str, &str, i32, &[&str])]) -> MemoryDictionary {
    MemoryDictionary::new(
        rows.iter()
            .map(|(code, text, weight, reading)| DictionaryEntry {
                text: (*text).to_owned(),
                code: (*code).to_owned(),
                syllables: reading.iter().map(|s| (*s).to_owned()).collect(),
                weight: *weight,
                annotation: None,
            }),
    )
}

pub(crate) fn tok(code: &str, text: &str, reading: &[&str]) -> LearningToken {
    LearningToken {
        code: code.to_owned(),
        text: text.to_owned(),
        reading: reading.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[derive(Default)]
pub(crate) struct TestUserContext {
    pub(crate) bigrams: BTreeMap<(String, String), i32>,
    pub(crate) history_scores: BTreeMap<(Vec<String>, String), i32>,
    pub(crate) history_window: Option<usize>,
    pub(crate) phrase_bonuses: BTreeMap<(String, String), i32>,
    pub(crate) permanent: BTreeMap<(String, String), bool>,
    pub(crate) overrides: BTreeMap<(String, String), CandidateOverride>,
    pub(crate) learned_words: Option<TestLearnedLayer>,
    pub(crate) active: bool,
}

impl ContextScoreSnapshot for TestUserContext {
    fn owner_id(&self) -> u64 {
        std::ptr::from_ref(self) as u64
    }

    fn has_ranking_data(&self) -> bool {
        self.active
    }

    fn context_history_window(&self, _history: &[String]) -> Option<usize> {
        self.history_window
    }

    fn max_context_history_window(&self) -> Option<usize> {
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
        if let Some(&score) = self.history_scores.get(&(effective, next_word.to_owned())) {
            return score;
        }
        history
            .last()
            .map_or(0, |prev| self.score_q16(prev, next_word))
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
        let scaled_ctx =
            i32::try_from(i64::from(max_ctx).saturating_mul(i64::from(weight_percent)) / 100)
                .unwrap_or(i32::MAX);
        let max_phrase = self
            .phrase_bonuses
            .iter()
            .filter(|((c, _), _)| c.starts_with(code_prefix))
            .map(|(_, s)| *s)
            .max()
            .unwrap_or(0)
            .max(0);
        Some(scaled_ctx.saturating_add(max_phrase))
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

    fn candidate_override(&self, code: &str, text: &str) -> Option<CandidateOverride> {
        self.overrides
            .get(&(code.to_owned(), text.to_owned()))
            .copied()
    }
}

#[derive(Default)]
struct Trie {
    value: Option<u32>,
    children: BTreeMap<u8, Trie>,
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

pub(crate) fn build_gram_bytes(entries: &[(&[u8], u32)]) -> Vec<u8> {
    let mut root = Trie::default();
    for (k, v) in entries {
        root.insert(k, *v);
    }
    let mut array = vec![0u32; 512];
    let mut used = HashSet::<u32>::from([0u32]);
    let mut used_bases = HashSet::<u32>::new();

    fn place(
        node: &Trie,
        node_idx: u32,
        label_bits: u32,
        array: &mut Vec<u32>,
        used: &mut HashSet<u32>,
        used_bases: &mut HashSet<u32>,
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
        let off_bits = if off < 512 {
            off << 10
        } else {
            ((off >> 8) << 10) | (1 << 9)
        };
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
        if off_ok
            && root
                .children
                .keys()
                .all(|&b| (root_base ^ u32::from(b)) != 0)
        {
            break;
        }
        root_base += 1;
    }
    used_bases.insert(root_base);
    for &b in root.children.keys() {
        used.insert(root_base ^ u32::from(b));
    }
    let off_bits = if root_base < 512 {
        root_base << 10
    } else {
        ((root_base >> 8) << 10) | (1 << 9)
    };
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

macro_rules! yivacy_tests {
    (scoring) => {
        use super::*;
        use crate::tests::{make_dict, TestUserContext};

        #[test]
        fn structural_bonus_requires_the_particle_reading() {
            for (word, code) in [
                ("的", "de"), ("地", "de"), ("得", "de"),
                ("了", "le"), ("着", "zhe"), ("过", "guo"),
            ] {
                assert_eq!(function_word_bonus_q16(word, code, false), 12_288);
                assert_eq!(function_word_bonus_q16(word, code, true), 8_192);
            }
            for (word, code) in [("地", "di"), ("得", "dei"), ("德国", "deguo"), ("能", "neng")] {
                assert_eq!(function_word_bonus_q16(word, code, false), 0);
            }
        }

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
        fn learned_anchor_tracks_mean_positive_weight_and_stays_scale_invariant() {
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

            // The anchor is the mean positive weight (505 and 5050), so it moves with
            // the corpus and the normalized score stays put across weight scales.
            assert_eq!(base_scale.learned_score_q16(), scaled_scale.learned_score_q16());

            // A learned phrase starts above the zero-weight floor and below the
            // heaviest row, instead of at the very bottom of the corpus.
            assert!(base_scale.learned_score_q16() > base_scale.score_q16(0));
            assert!(base_scale.learned_score_q16() < base_scale.score_q16(1_000));

            // Equal usage on equal prior weight must rank identically: a learned phrase
            // and a dictionary row at the mean weight share one scale.
            assert_eq!(base_scale.learned_score_q16(), base_scale.score_q16(505));

            let learned = LearnedWord {
                code: "yi".into(),
                text: "一".into(),
                reading: vec!["yi".into()],
                preference_q16: 0,
                permanent: false,
            };
            let learned_meta = PreparedEntryMetadata::new(
                BeamEntry::Learned(&learned),
                &BeamModelSettings::for_dictionary(
                    &base_dict,
                    ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    ranking_defaults::BOUNDARY_PENALTY_UNITS,
                ),
                None,
            );
            assert_eq!(learned_meta.score_q16, base_scale.learned_score_q16());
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
            let settings = BeamModelSettings::new(100, 3, DictionaryWeightScale::default());
            let meta = PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None);

            let mut cache = BeamScoreCache::default();
            let history_a = HistorySnapshot::new(vec!["远A".into(), "前".into()]);
            let path_a = PathScoringContext {
                score_q16: 0,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 0,
                previous_word: "远A",
                last_word: "前",
                octagram_history: &[],
                history: Some(&history_a),
            };
            let history_b = HistorySnapshot::new(vec!["远B".into(), "前".into()]);
            let path_b = PathScoringContext {
                score_q16: 0,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 1,
                previous_word: "远B",
                last_word: "前",
                octagram_history: &[],
                history: Some(&history_b),
            };

            let windowed = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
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
                user_context_word: None,
                user_context: Some(&unwindowed_ctx),
            };
            let history_a2 = HistorySnapshot::new(vec!["远A".into(), "前".into()]);
            let path_a2 = PathScoringContext {
                score_q16: 0,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 0,
                previous_word: "远A",
                last_word: "前",
                octagram_history: &[],
                history: Some(&history_a2),
            };
            let history_b2 = HistorySnapshot::new(vec!["远B".into(), "前".into()]);
            let path_b2 = PathScoringContext {
                score_q16: 0,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 1,
                previous_word: "远B",
                last_word: "前",
                octagram_history: &[],
                history: Some(&history_b2),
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

            let (root_previous_word, root_last_word) = resolve_initial_octagram_words(&[], "喜欢");
            assert_eq!(root_previous_word, "");
            assert_eq!(root_last_word, "喜欢");
        }
    };
    (recall) => {
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::tests::make_dict;
        use std::sync::atomic::AtomicBool;
        use yivacy_dict::DictionaryEntry;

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
        fn recall_dedup_reconciles_abbreviation_attribute_with_match_kind() {
            let candidate =
                |score_q16, attributes, match_kind| RankedEntry::recalled(
                    Candidate {
                        id: 0,
                        text: "same".to_owned(),
                        consumed_code_len: 4,
                        code: "same".to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16,
                        attributes,
                        annotation: None,
                    },
                    None,
                    match_kind,
                );

            let mut abbreviation_first = vec![
                candidate(
                    2_000,
                    vec![CandidateAttribute::Abbreviation],
                    CandidateMatchKind::Abbreviation,
                ),
                candidate(1_000, Vec::new(), CandidateMatchKind::FullSpelling),
            ];
            sort_and_dedup_candidates(&mut abbreviation_first);
            assert_eq!(abbreviation_first.len(), 1);
            assert_eq!(
                abbreviation_first[0].match_kind,
                CandidateMatchKind::FullSpelling
            );
            assert!(!abbreviation_first[0]
                .candidate
                .has_attribute(CandidateAttribute::Abbreviation));

            let mut full_with_stale_attribute = vec![
                candidate(
                    2_000,
                    vec![CandidateAttribute::Abbreviation],
                    CandidateMatchKind::FullSpelling,
                ),
                candidate(
                    1_000,
                    vec![CandidateAttribute::Abbreviation],
                    CandidateMatchKind::Abbreviation,
                ),
            ];
            sort_and_dedup_candidates(&mut full_with_stale_attribute);
            assert_eq!(full_with_stale_attribute.len(), 1);
            assert_eq!(
                full_with_stale_attribute[0].match_kind,
                CandidateMatchKind::FullSpelling
            );
            assert!(!full_with_stale_attribute[0]
                .candidate
                .has_attribute(CandidateAttribute::Abbreviation));

            let mut abbreviation_without_attribute = vec![
                candidate(2_000, Vec::new(), CandidateMatchKind::Abbreviation),
                candidate(1_000, Vec::new(), CandidateMatchKind::Abbreviation),
            ];
            sort_and_dedup_candidates(&mut abbreviation_without_attribute);
            assert_eq!(abbreviation_without_attribute.len(), 1);
            assert!(abbreviation_without_attribute[0]
                .candidate
                .has_attribute(CandidateAttribute::Abbreviation));
        }

        #[test]
        fn prefix_trie_pruning_avoids_exhaustive_scan_and_stops_on_cancellation() {
            let mut entries: Vec<_> = (0..80usize)
                .map(|i| DictionaryEntry {
                    text: format!("词{i:02}"),
                    code: format!("ni{}", char::from(b'a' + (i % 26) as u8)),
                    syllables: Vec::new(),
                    weight: (1 + (i % 10)) as i32,
                    annotation: None,
                })
                .collect();
            entries.push(DictionaryEntry {
                text: "你好".into(),
                code: "nihao".into(),
                syllables: vec!["ni".into(), "hao".into()],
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

        use std::sync::atomic::Ordering::Relaxed;
        use yivacy_rules::{AbbreviationConfig, EngineParameters, PINYIN_RULES};

        fn compare_single_initial_search(
            dictionary: &MemoryDictionary,
            input: &str,
            rules: &SpellingRules,
            has_context: bool,
            single_initial_limit: usize,
        ) -> (Vec<RankedEntry>, usize, usize) {
            let excluded = HashSet::from_iter(["险".to_owned()]);
            let run = |force_general_search| {
                let mut scored = 0;
                let candidates = abbreviation_candidates_inner(
                    dictionary,
                    input,
                    rules,
                    RecallOptions {
                        limit: 8,
                        excluded_texts: Some(&excluded),
                        has_context,
                        cancellation: None,
                    },
                    |candidate| {
                        scored += 1;
                        if has_context && candidate.text == "仙" {
                            candidate.score_q16 += 45;
                            candidate.attributes.push(CandidateAttribute::User);
                        }
                    },
                    Some((single_initial_limit, force_general_search)),
                )
                .unwrap();
                (candidates, scored)
            };
            let (actual, scored) = run(false);
            let (legacy, legacy_scored) = run(true);
            assert_eq!(
                actual, legacy,
                "input {input}, context {has_context}, cap {single_initial_limit}"
            );
            (actual, scored, legacy_scored)
        }

        #[test]
        fn single_initial_recall_matches_general_search_across_alphabet() {
            let dictionary = MemoryDictionary::new(PINYIN_RULES.syllables.iter().enumerate().map(
                |(index, &syllable)| {
                    let text = char::from_u32(0x4e00 + index as u32).unwrap().to_string();
                    DictionaryEntry::from_syllables(text, [syllable], 500)
                },
            ));
            let mut params = EngineParameters::default();
            let defaults = params.pinyin.abbreviations.clone();
            for abbreviations in [
                defaults,
                vec![AbbreviationConfig::InitialPrefixes {
                    prefixes: ["zh", "ch", "sh", "x", "z"].map(str::to_owned).to_vec(),
                }],
                Vec::new(),
            ] {
                params.pinyin.abbreviations = abbreviations;
                let rules = SpellingRules::new(&params);
                for input in b'a'..=b'z' {
                    for has_context in [false, true] {
                        let (candidates, scored, legacy_scored) = compare_single_initial_search(
                            &dictionary,
                            &char::from(input).to_string(),
                            &rules,
                            has_context,
                            decoder_defaults::MAX_ABBREVIATION_CODES,
                        );
                        assert_eq!(scored, candidates.len());
                        assert_eq!(legacy_scored, 2 * scored);
                    }
                }
            }
        }

        #[test]
        fn single_initial_recall_falls_back_only_when_cap_is_exceeded() {
            let dictionary = make_dict(&[
                ("za", "杂", 10, &["za"]),
                ("zai", "在", 900, &["zai"]),
                ("zan", "赞", 500, &["zan"]),
            ]);
            let rules = SpellingRules::default();
            let (at_limit, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "z", &rules, false, 3);
            assert_eq!(scored, 3);
            assert_eq!(legacy_scored, 6);
            let (over_limit, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "z", &rules, false, 2);
            assert_eq!(scored, 5);
            assert_eq!(legacy_scored, scored);
            assert_eq!(over_limit, at_limit);
        }

        #[test]
        fn single_initial_recall_preserves_flattened_keys_and_learning_readings() {
            use crate::ranking::CandidateRanker;
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::timings::CandidateStageTimings;

            let dictionary = make_dict(&[
                ("xian", "仙", 300, &["xian"]),
                ("xian", "仙", 400, &["xi", "an"]),
                ("xian", "险", 900, &["xian"]),
                ("xian", "闲", 400, &[]),
                ("xian", "𠀀", 400, &["xian"]),
                ("xian", "鲜花", 400, &["xian"]),
                ("xian", "X", 400, &["xian"]),
                ("xian10", "线", 500, &[]),
                ("xianwin", "限", 500, &["xian", "win"]),
            ]);
            let rules = SpellingRules::default();
            let (rows, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "x", &rules, true, 64);
            assert!(legacy_scored > scored);
            assert_eq!(rows.len(), 3);
            let analysis = SegmentationAnalysis::new(&dictionary, "x", 0);
            let settings = BeamModelSettings::for_dictionary(&dictionary, 100, 0);
            let mut ranker = CandidateRanker::new(
                &dictionary,
                &analysis,
                &settings,
                BeamScoringContext {
                    octagram: None,
                    initial_context: &[],
                    octagram_context: "",
                    user_context: None,
                    user_context_word: None,
                },
                None,
                "x",
                false,
            );
            ranker.record_abbreviations(rows);
            let candidates = ranker
                .finalize(None, 0, None, &mut CandidateStageTimings::default())
                .unwrap()
                .unwrap();
            let recall = |text| {
                candidates
                    .iter()
                    .find(|(candidate, _)| candidate.text == text)
                    .unwrap()
            };
            let (candidate, metadata) = recall("仙");
            assert!(candidate.has_attribute(CandidateAttribute::Abbreviation));
            assert!(candidate.has_attribute(CandidateAttribute::User));
            assert_eq!(metadata.token_path[0].reading, ["xi", "an"]);
            assert_eq!(recall("闲").1.token_path[0].reading, ["xian"]);
            assert_eq!(recall("𠀀").1.token_path[0].reading, ["xian"]);
        }

        #[test]
        fn single_initial_recall_falls_back_for_unchecked_empty_prefixes() {
            let dictionary = make_dict(&[("xianzan", "赞", 10, &["xian", "zan"])]);
            let mut params = EngineParameters::default();
            params.pinyin.abbreviations = vec![
                AbbreviationConfig::FirstLetter,
                AbbreviationConfig::InitialPrefixes {
                    prefixes: vec![String::new()],
                },
            ];
            let rules = SpellingRules::new(&params);
            let (rows, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "z", &rules, false, 64);
            assert_eq!(rows[0].candidate.text, "赞");
            assert_eq!(scored, legacy_scored);
        }

        #[test]
        fn single_initial_recall_respects_cancellation_after_scoring() {
            let dictionary = make_dict(&[("xian", "仙", 30, &["xian"])]);
            let cancellation = AtomicBool::new(false);
            let result = abbreviation_candidates(
                &dictionary,
                "x",
                &SpellingRules::default(),
                RecallOptions {
                    limit: 8,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: Some(&cancellation),
                },
                |_| cancellation.store(true, Relaxed),
            );
            assert!(cancellation.load(Relaxed));
            assert!(result.is_none());
        }
    };
    (refresh) => {
        use super::*;
        use crate::beam::{beam_candidates_with_analysis, BeamSearchSettings};
        use crate::tests::{
            build_gram_bytes, make_dict, TestLearnedLayer, TestUserContext,
        };
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_dict::DictionaryEntry;
        use yivacy_lm::{encode_unicode, OctagramModel};
        use yivacy_rules::EngineParameters;
        use yivacy_types::{ContextScoreSnapshot, LearnedWord, LearningEvent, LearningSink};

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();

            assert!(out.candidates.iter().any(|c| c.0.text == "你好" && !c.1.token_path.is_empty()));
            assert!(out.candidates.iter().any(|c| c.0.text == "泥嚎"));
            assert!(!out.candidates.iter().any(|c| c.0.text == "你好吗"));

            let incomplete_out = refresh(
                &dict,
                None,
                None,
                Some(&sink),
                &CandidateInput {
                    code: "nihaom",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(incomplete_out.candidates.iter().any(|c| c.0.text == "你好吗"));
            assert!(incomplete_out.candidates.iter().any(|c| c.0.text == "拟好"));

            let fallback = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "zzz",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: Some(&out.cache),
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(fallback.candidates.len(), 1);
            assert_eq!(fallback.candidates[0].0.source, yivacy_types::CandidateSource::Fallback);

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: Some(&cancelled),
                },
                None,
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let full_texts: Vec<_> = full
                .candidates
                .iter()
                .map(|c| c.0.text.as_str())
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let incomplete_texts: Vec<_> = incomplete
                .candidates
                .iter()
                .map(|c| c.0.text.as_str())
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();

            let texts: Vec<_> = out.candidates.iter().map(|c| c.0.text.as_str()).collect();
            let sentence_count = out
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len == 7 && c.0.text.chars().count() == 3)
                .count();
            let partial_count = out
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len < 7 && c.0.text.chars().count() > 1)
                .count();
            let single_count = out
                .candidates
                .iter()
                .filter(|c| c.0.text.chars().count() == 1 && c.0.consumed_code_len == 2)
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(single_syllable.candidates[0].0.text, "你");
            assert!(single_syllable.candidates[..7]
                .iter()
                .all(|c| c.0.text.chars().count() == 1));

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let exact_texts: Vec<_> = exact_out
                .candidates
                .iter()
                .map(|c| c.0.text.as_str())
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let exact_out = run("nihao");
            let exact_word_count = exact_out
                .candidates
                .iter()
                .filter(|c| {
                    c.0.consumed_code_len == 5 && c.0.text.starts_with("词组")
                })
                .count();
            assert_eq!(exact_word_count, 40);

            let short_out = run("nihaomawomen");
            let short_sentence_count = short_out
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len == 12 && c.1.token_path.len() > 1)
                .count();
            assert_eq!(
                short_sentence_count,
                yivacy_rules::decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
            );

            let long_out = run("nihaomawomenlai");
            let long_sentence_count = long_out
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len == 15 && c.1.token_path.len() > 1)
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            // Exact & abbreviated mixed recall + literal apostrophe matches.
            for code in ["adgainai", "ad'gai'nai", "adgn"] {
                assert!(run(code, None).candidates.iter().any(|c| c.0.text == "AD钙奶"), "code={code}");
            }
            for code in ["bzhan", "bzh"] {
                assert!(run(code, None).candidates.iter().any(|c| c.0.text == "B站"), "code={code}");
            }
            for code in ["wug", "wu'g"] {
                assert!(run(code, None).candidates.iter().any(|c| c.0.text == "5G"), "code={code}");
            }
            for code in ["wugshouji", "wu'g'shou'ji"] {
                assert!(run(code, None).candidates.iter().any(|c| c.0.text == "5G手机"), "code={code}");
            }
            assert!(run("bluetootherji", None)
                .candidates
                .iter()
                .any(|c| c.0.text == "Bluetooth耳机"));
            for code in ["models", "model's"] {
                assert!(run(code, None).candidates.iter().any(|c| c.0.text == "Model S"), "code={code}");
            }
            assert_eq!(run("blue", None).candidates[0].0.text, "blue");

            // Free composition of Chinese words + mixed/literal dictionary words.
            assert!(run("woyaoheadgainai", None)
                .candidates
                .iter()
                .any(|c| c.0.text == "我要喝AD钙奶"));
            assert!(run("woxiangmake", None)
                .candidates
                .iter()
                .any(|c| c.0.text == "我想make"));
            assert!(run("ad'bug", None)
                .candidates
                .iter()
                .any(|c| c.0.text == "ADbug"));

            // Chinese stays #1 while exact ASCII/mixed words survive >32 word caps onto page 1.
            let make_out = run("make", None);
            assert_eq!(make_out.candidates[0].0.text, "中文码00");
            assert!(make_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.0.text == "make"));

            let agu_out = run("agu", None);
            assert_eq!(agu_out.candidates[0].0.text, "啊鼓");
            assert!(agu_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.0.text == "A股"));

            let ai_out = run("ai", None);
            assert_eq!(ai_out.candidates[0].0.text, "爱");
            assert!(ai_out
                .candidates
                .iter()
                .take(5)
                .any(|c| c.0.text == "AI"));

            // Literal entries emit non-empty reading tokens and recall from LearnedWordIndex.
            let make_item = make_out
                .candidates
                .iter()
                .find(|c| c.0.text == "make")
                .unwrap();
            assert_eq!(make_item.1.token_path.len(), 1);
            assert_eq!(make_item.1.token_path[0].reading, ["make"]);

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
                .any(|c| c.0.text == "AD钙奶真好喝"));
            assert!(run("makexiangmu", Some(&sink))
                .candidates
                .iter()
                .any(|c| c.0.text == "make项目"));
            assert!(run("woyaowug", Some(&sink))
                .candidates
                .iter()
                .any(|c| c.0.text == "我要5G"));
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    output.candidates.first().map(|c| c.0.text.as_str()),
                    Some(expected),
                    "code={code}, got={:?}",
                    output
                        .candidates
                        .iter()
                        .take(5)
                        .map(|c| (&c.0.text, c.0.score_q16))
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    output.candidates[0]
                        .0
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &disabled,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(!output
                .candidates
                .iter()
                .any(|c| c.0.text == "这是个纠错"));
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: custom_params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            // Chinese wins in full-pinyin sentences where high-weight ASCII words overlap pinyin.
            assert_eq!(run("basale", &params).candidates[0].0.text, "吧萨了");
            assert_eq!(run("kepai", &params).candidates[0].0.text, "可拍");
            assert_eq!(run("manlin", &params).candidates[0].0.text, "慢林");

            // The embedded literal edge ("sale") is flagged for embedded ASCII penalty.
            let basale = run("basale", &params);
            assert!(basale
                .cache.analysis
                .edges
                .iter()
                .any(|edge| edge.code_str(&dict) == "sale" && edge.penalize_embedded_ascii));

            // Whole-input literal, apostrophe-delimited literal, non-pinyin embedded literal, and
            // non-ASCII literal entries remain unpenalized.
            assert_eq!(run("sale", &params).candidates[0].0.text, "sale");
            assert_eq!(run("ba'sale", &params).candidates[0].0.text, "吧sale");
            assert_eq!(run("ad'bug", &params).candidates[0].0.text, "adbug");

            let mixed_blue = run("woxiangblue", &params);
            assert_eq!(mixed_blue.candidates[0].0.text, "我想blue");
            assert!(mixed_blue
                .cache.analysis
                .edges
                .iter()
                .any(|edge| edge.code_str(&dict) == "blue" && !edge.penalize_embedded_ascii));

            let mixed_make = run("woxiangmake", &params);
            assert_eq!(mixed_make.candidates[0].0.text, "我想麻科");
            assert!(mixed_make
                .candidates
                .iter()
                .any(|c| c.0.text == "我想make"));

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &cap_params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(full_basale.candidates[0].0.text, "吧萨了");
            assert!(!full_basale.candidates.iter().any(|c| c.0.text == "吧萨了哦"));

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &cap_params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let pos_exact = capped
                .candidates
                .iter()
                .position(|c| c.0.text == "吧萨了吗")
                .unwrap();
            let pos_prefix = capped
                .candidates
                .iter()
                .position(|c| c.0.text == "吧萨了吗哦")
                .unwrap();
            assert!(
                pos_exact < pos_prefix,
                "prefix completion must stay below full-pinyin sentence even when penalized literal path scores higher: {:?}",
                capped.candidates.iter().map(|c| (&c.0.text, c.0.score_q16)).collect::<Vec<_>>()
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
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 250_000)])).unwrap();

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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let defaults = Arc::new(EngineParameters::default());
            assert_eq!(run(None, &defaults).candidates[0].0.text, "命令性");
            assert_eq!(run(Some(&model), &defaults).candidates[0].0.text, "命令行");

            let high_boundary = beam_candidates_with_analysis(
                &dict,
                &run(Some(&model), &defaults).cache.analysis,
                BeamSearchSettings::new(
                    yivacy_rules::decoder_defaults::BEAM_WIDTH,
                    yivacy_rules::decoder_defaults::MAX_BEAM_CANDIDATES,
                ),
                &crate::scoring::BeamModelSettings::for_dictionary(
                    &dict,
                    yivacy_rules::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    yivacy_rules::ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS,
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
            // Far enough below rank 16 that the plain bucket extension does not
            // retain it; the sentence-start bucket limit still reaches rank 21.
            entries.push(("baxi", "巴西".into(), 1_000, &["ba", "xi"]));
            entries.push(("wo", "我".into(), 10_000, &["wo"]));
            entries.push(("de", "的".into(), 10_000, &["de"]));
            let entry_refs: Vec<_> = entries
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let dict = make_dict(&entry_refs);
            let mut key = encode_unicode("巴西");
            key.extend_from_slice(&encode_unicode("的"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 300_000)])).unwrap();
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_ne!(non_start_out.candidates[0].0.text, "我巴西的");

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(start_out.candidates[0].0.text, "巴西的");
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };
            fn texts(out: &CandidateOutput) -> Vec<&str> {
                out.candidates
                    .iter()
                    .map(|c| c.0.text.as_str())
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

            // Single characters tier with their structural role: a full-coverage single
            // char leads alongside exact words, while single chars covering only part of
            // the input stay behind every word.
            let sh = run("sh", None);
            let sh_texts = texts(&sh);
            assert_eq!(sh_texts[0], "是", "got {sh_texts:?}");
            let last_word = sh_texts
                .iter()
                .rposition(|t| t.chars().count() > 1)
                .unwrap();
            assert!(
                sh_texts[last_word + 1..].iter().all(|t| t.chars().count() == 1),
                "got {sh_texts:?}"
            );

            // Queries whose single characters only cover part of the input keep words ahead.
            for code in ["nh", "nihaoma"] {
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
            assert_eq!(bengtai.candidates[0].0.text, "崩台");
            assert!(bengtai.candidates.iter().any(|entry| entry.0.text == "本港台"));
            let preferred = TestLearningSink(Arc::new(TestUserContext {
                active: true,
                phrase_bonuses: [(("bengangtai".into(), "本港台".into()), 1)].into(),
                ..Default::default()
            }));
            assert_eq!(run("bengtai", Some(&preferred)).candidates[0].0.text, "本港台");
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(luer.candidates[0].0.text, "卢尔");
            assert_eq!(luer.candidates[0].0.code, "luer");

            let lueshi = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "lueshi",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(lueshi.candidates[0].0.text, "略施");
            assert_eq!(lueshi.candidates[0].0.code, "lueshi");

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(bejiing
                .candidates
                .iter()
                .any(|c| c.0.text == "背景" && c.0.is_correction()));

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &fuzzy_params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let zhidao = fuzzy
                .candidates
                .iter()
                .find(|c| c.0.text == "知道")
                .expect("fuzzy zh_z should surface 知道 for zidao");
            assert!(!zhidao.0.is_abbreviation());
            assert!(!zhidao.0.is_correction());

            // Multi-word fuzzy decoding under full-spelling coverage (`wozidao` -> `我知道`,
            // `woxihuanzongguo` -> `我喜欢中国`) must not be dropped by `build_beam_edges`.
            let multi_dict = make_dict(&[
                ("wo", "我", 10_000, &["wo"]),
                ("zi", "自", 1_000, &["zi"]),
                ("dao", "道", 1_000, &["dao"]),
                ("zidao", "自导", 2_000, &["zi", "dao"]),
                ("zhidao", "知道", 9_000, &["zhi", "dao"]),
                ("xihuan", "喜欢", 9_000, &["xi", "huan"]),
                ("xi", "西", 500, &["xi"]),
                ("huan", "欢", 500, &["huan"]),
                ("zong", "总", 500, &["zong"]),
                ("guo", "国", 500, &["guo"]),
                ("zhongguo", "中国", 9_000, &["zhong", "guo"]),
            ]);
            let wozidao = refresh(
                &multi_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "wozidao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &fuzzy_params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(
                wozidao.candidates.iter().any(|c| c.0.text == "我知道"),
                "multi-word fuzzy candidate 我知道 should be decoded under full-spelling coverage: {:?}",
                wozidao.candidates
            );
            let woxihuanzongguo = refresh(
                &multi_dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "woxihuanzongguo",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &fuzzy_params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(
                woxihuanzongguo.candidates.iter().any(|c| c.0.text == "我喜欢中国"),
                "multi-word fuzzy candidate 我喜欢中国 should be decoded: {:?}",
                woxihuanzongguo.candidates
            );

            // Budget pruning under tight `max_segment_edges` must retain fuzzy edges.
            let budget_analysis = crate::analysis::SegmentationAnalysis::new_incremental_with_max_edges(
                &multi_dict,
                "woxihuanzongguo",
                0,
                None,
                Arc::clone(&fuzzy_params),
                4,
                None,
            )
            .unwrap();
            assert!(
                budget_analysis
                    .edges
                    .iter()
                    .any(|edge| crate::analysis::is_exact_fuzzy_edge(edge)),
                "retain_full_spelling_budget should reserve slots for fuzzy edges"
            );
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

            let sent = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "nihaomawomen",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let full_texts: Vec<_> = sent
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len == 12)
                .map(|c| c.0.text.as_str())
                .collect();
            assert!(full_texts.contains(&"你好吗我们"));
            assert!(full_texts.contains(&"你好吗我门"));
            assert_eq!(full_texts.iter().filter(|text| text.starts_with("你好吗我")).count(), 2);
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let first_corr = full_vs_corr
                .candidates
                .iter()
                .position(|c| c.0.is_correction());
            let last_full = full_vs_corr
                .candidates
                .iter()
                .rposition(|c| {
                    c.0.consumed_code_len == 13
                        && !c.0.is_correction()
                        && !c.0.is_abbreviation()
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
            user_ctx.phrase_bonuses.insert(("mingtian".into(), "明天".into()), 200_000);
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let mingtian = typo_only
                .candidates
                .iter()
                .find(|c| c.0.text == "明天")
                .unwrap();
            let mingtian_no_user = typo_no_user
                .candidates
                .iter()
                .find(|c| c.0.text == "明天")
                .unwrap();
            assert!(mingtian.0.is_correction());
            assert_eq!(mingtian.0.score_q16, mingtian_no_user.0.score_q16);
            assert!(!mingtian
                .0
                .attributes
                .contains(&yivacy_types::CandidateAttribute::User));
        }

        #[test]
        fn rejected_correction_does_not_hide_same_text_full_spelling() {
            let dict = make_dict(&[
                ("wo", "我", 100_000, &["wo"]),
                ("xianxie", "现写", 1, &["xian", "xie"]),
                ("xianxie", "献血", 2, &["xian", "xie"]),
                ("xianxue", "鲜血", 5_500_000, &["xian", "xue"]),
                ("xianxue", "显学", 5_416_666, &["xian", "xue"]),
                ("xianxue", "献血", 5_000_000, &["xian", "xue"]),
            ]);
            let result = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    code: "woxianxie",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &Arc::new(EngineParameters::default()),
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let candidate = result
                .candidates
                .iter()
                .find(|(candidate, _)| candidate.text == "我献血")
                .expect("the full-spelling path should survive the correction quota");
            assert!(!candidate.0.is_correction());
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(single.candidates[0].0.text, "这");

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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(sentence.candidates[0].0.text, "摆着");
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

            let mut previous_cache = None;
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: previous_cache.as_ref(),
                        cancellation: None,
                    },
                    None,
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    inc.candidates, fresh.candidates,
                    "learned-edge incremental refresh must match fresh on prefix={prefix}"
                );
                previous_cache = Some(inc.cache);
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            // 1. Embedded ASCII word survives >32 Chinese competitors in beam while Chinese stays #1.
            let woxihuanmake = run("woxihuanmake", None);
            assert!(woxihuanmake.candidates[0].0.text.starts_with("我喜欢"));
            assert!(woxihuanmake
                .candidates
                .iter()
                .any(|c| c.0.text == "我喜欢make"));

            // 2. Non-pinyin cross-boundary English word ("go" after "-eng") is rescued via reserve.
            let woxihuango = run("woxihuango", None);
            assert!(woxihuango
                .candidates
                .iter()
                .any(|c| c.0.text == "我喜欢go"));

            // 3. Octagram boundary penalty does not doubly penalize explicit Chinese->ASCII transition.
            let mut key = encode_unicode("我");
            key.extend_from_slice(&encode_unicode("马科"));
            let gram = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 80_000)])).unwrap();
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
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(wo_make.candidates[0].0.text, "我make");

            // 4. Mixed-sentence homophone flooding ("握喜欢rust" etc.) is capped.
            let rust_out = run("woxihuanrust", None);
            let rust_texts: Vec<_> = rust_out
                .candidates
                .iter()
                .filter(|c| c.0.text.to_ascii_lowercase().ends_with("rust"))
                .map(|c| c.0.text.as_str())
                .collect();
            assert!(rust_texts.contains(&"我喜欢rust"));
            assert!(
                !rust_texts.contains(&"卧喜欢rust") && !rust_texts.contains(&"沃喜欢rust"),
                "low-scoring Chinese homophones should not flood mixed candidates: {rust_texts:?}"
            );

            // 5. Sub-word fragments lose to whole English words.
            assert_eq!(run("kanyixiaword", None).candidates[0].0.text, "看一下word");
            assert_eq!(run("nihaohello", None).candidates[0].0.text, "你好hello");

            // 6. Full-spelling "womaiagu" keeps "我买A股" ahead of terminal-partial abbreviation "爱国".
            let agu_out = run("womaiagu", None);
            assert!(agu_out.candidates.iter().any(|c| c.0.text == "我买A股"));
            assert!(!agu_out.candidates.iter().any(|c| c.0.text == "我买爱国"));
        }

        #[test]
        fn mixed_embedded_reserve_apostrophe_partial_and_typo_rules_work() {
            let mut entries = vec![
                DictionaryEntry::from_syllables("我", ["wo"], 2_700_000),
                DictionaryEntry::from_syllables("我真的", ["wo", "zhen", "de"], 2_000),
                DictionaryEntry::from_syllables("特别爱", ["te", "bie", "ai"], 1_200),
                DictionaryEntry::from_syllables("你", ["ni"], 1_500_000),
                DictionaryEntry::from_syllables("爱你", ["ai", "ni"], 6_000),
                DictionaryEntry::from_syllables("他", ["ta"], 1_500_000),
                DictionaryEntry::from_syllables("非", ["fei"], 200_000),
                DictionaryEntry::from_syllables("常", ["chang"], 200_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 500_000),
                DictionaryEntry::from_syllables("不", ["bu"], 500_000),
                DictionaryEntry::from_syllables("高", ["gao"], 300_000),
                DictionaryEntry::from_syllables("很多", ["hen", "duo"], 300_000),
                DictionaryEntry::from_syllables("我们都", ["wo", "men", "dou"], 2_000_000),
                DictionaryEntry::from_syllables("很", ["hen"], 500_000),
                DictionaryEntry::from_syllables("喜欢", ["xi", "huan"], 600_000),
                DictionaryEntry::from_syllables("度", ["du"], 50_000),
                DictionaryEntry::from_syllables("进度", ["jin", "du"], 1_500_000),
                DictionaryEntry::from_syllables("通知", ["tong", "zhi"], 1_500_000),
                DictionaryEntry::from_syllables("都统制", ["du", "tong", "zhi"], 10),
                DictionaryEntry::from_syllables("经营", ["jing", "ying"], 100_000),
                DictionaryEntry::from_syllables("范围", ["fan", "wei"], 100_000),
                DictionaryEntry::from_syllables("应", ["ying"], 50_000),
                DictionaryEntry::from_syllables("晋F", ["jin", "f"], 100),
                DictionaryEntry::from_literal_code("Ni", "ni", 500),
                DictionaryEntry::from_literal_code("Ta", "ta", 3_500),
                DictionaryEntry::from_literal_code("IN", "in", 1_400_000),
                DictionaryEntry::from_literal_code("bug", "bug", 300),
                DictionaryEntry::from_literal_code("women", "women", 30_000),
            ];
            for i in 0..26 {
                entries.push(DictionaryEntry::from_syllables(
                    format!("拟{i:02}"),
                    ["ni"],
                    100_000 - i * 1_000,
                ));
                entries.push(DictionaryEntry::from_syllables(
                    format!("不甘{i:02}"),
                    ["bu", "g"],
                    100_000 - i * 1_000,
                ));
            }
            let dict = MemoryDictionary::new(entries);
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
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let pure_zh = run("wozhendetebieaini");
            assert_eq!(pure_zh.candidates[0].0.text, "我真的特别爱你");
            assert!(!pure_zh.candidates.iter().any(|c| c.0.text.contains("Ni")));
            assert!(pure_zh
                .cache
                .analysis
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "ni" && e.penalize_embedded_ascii && !e.reserve_embedded_ascii));

            let explicit = run("wozhendetebieai'ni");
            assert!(explicit
                .candidates
                .iter()
                .any(|c| c.0.text == "我真的特别爱Ni"));
            assert!(explicit
                .cache
                .analysis
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "ni" && !e.penalize_embedded_ascii && e.reserve_embedded_ascii));

            let partial = run("tafeichang");
            assert!(!partial.candidates.iter().any(|c| c.0.text == "Ta"));

            let bug_mixed = run("jintianbughenduo");
            assert!(bug_mixed.candidates.iter().any(|c| c.0.text == "今天bug很多"));

            let women_zh = run("womendouhenxihuanta");
            assert!(!women_zh
                .candidates
                .iter()
                .any(|c| c.0.text.contains("women")));

            let typo_in = run("indutongzhi");
            assert_eq!(typo_in.candidates[0].0.text, "进度通知");

            let typo_jinf = run("jinfyingfanwei");
            assert!(!typo_jinf.cache.analysis.full_spelling_coverage);
            assert_eq!(typo_jinf.candidates[0].0.text, "经营范围");
        }
    };
    (analysis) => {
        use super::*;
        use crate::tests::make_dict;
        use std::sync::Arc;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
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
            assert!(has_zero_penalty_full_spelling_path(&dict, code.len(), &analysis.edges));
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
        fn mixed_segment_pruning_enforces_zero_and_complete_route_limits() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_literal_code("a", "a", 1),
                DictionaryEntry::from_literal_code("b", "b", 1),
            ]);
            let edges = vec![
                SegmentEdge::dictionary_literal(
                    0,
                    1,
                    dict.resolve_edge_key_id("a", None)
                        .expect("literal edge key should exist"),
                ),
                SegmentEdge::dictionary_literal(
                    1,
                    2,
                    dict.resolve_edge_key_id("b", None)
                        .expect("literal edge key should exist"),
                ),
            ];

            assert!(
                prune_mixed_segment_edges(&dict, edges.clone(), 2, 0, None)
                    .expect("uncancelled pruning should complete")
                    .is_empty()
            );
            let limited = prune_mixed_segment_edges(&dict, edges, 2, 1, None)
                .expect("uncancelled pruning should complete");
            assert_eq!(limited.len(), 1);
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
}

pub(crate) use yivacy_tests;
