use std::{collections::BTreeMap, sync::Arc};

use crate::refresh::CandidateInput;
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_pinyin::{ReadingTrie, SyllableTrie};
use yivacy_rules::{CandidateOverrideKind, EngineParameters};
use yivacy_types::{
    ContextScoreSnapshot, LearnedWord, LearnedWordGroup, LearnedWordLayer, LearningToken,
};

#[derive(Clone, Default)]
pub(crate) struct TestLearnedLayer {
    groups: Vec<LearnedWordGroup>,
    trie: SyllableTrie,
}

impl TestLearnedLayer {
    pub(crate) fn new(words: Vec<(Vec<String>, LearnedWord)>) -> Self {
        let mut grouped = BTreeMap::<Vec<String>, Vec<LearnedWord>>::new();
        for (reading, word) in words {
            if !reading.is_empty() {
                grouped.entry(reading).or_default().push(word);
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
    pub(crate) overrides: BTreeMap<(String, String), CandidateOverrideKind>,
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

    fn has_scoring_data(&self) -> bool {
        self.active
            && (!self.bigrams.is_empty()
                || !self.history_scores.is_empty()
                || !self.phrase_bonuses.is_empty()
                || !self.permanent.is_empty()
                || self.learned_words.is_some())
    }

    fn context_score_bounds_q16(&self, history: &[String]) -> Option<(i32, i32)> {
        if !self.active {
            return Some((0, 0));
        }
        if !self.history_scores.is_empty() {
            return None;
        }
        let Some(prev) = history.last().filter(|word| !word.is_empty()) else {
            return Some((0, 0));
        };
        let mut lo = 0i32;
        let mut hi = 0i32;
        for ((p, _), &score) in &self.bigrams {
            if p == prev {
                lo = lo.min(score);
                hi = hi.max(score);
            }
        }
        Some((lo, hi))
    }

    fn code_phrase_bonus_bounds_q16(&self, code: &str) -> Option<(i32, i32)> {
        let mut lo = 0i32;
        let mut hi = 0i32;
        for ((c, _), &score) in &self.phrase_bonuses {
            if c == code {
                lo = lo.min(score);
                hi = hi.max(score);
            }
        }
        Some((lo, hi))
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

    fn candidate_override(&self, code: &str, text: &str) -> Option<CandidateOverrideKind> {
        self.overrides
            .get(&(code.to_owned(), text.to_owned()))
            .copied()
    }
}

mod octagram_darts {
    include!("../../../../tests/fixtures/octagram_darts.rs");
}
pub(crate) use octagram_darts::build_gram_bytes;

pub(crate) fn candidate_input<'a>(
    code: &'a str,
    parameters: &'a Arc<EngineParameters>,
) -> CandidateInput<'a> {
    CandidateInput {
        code,
        context: &[],
        octagram_context: "",
        user_context_word: None,
        reranker_context: "".into(),
        char_logits_cache: None,
        prior_utf16_len: 0,
        parameters,
        previous_cache: None,
        cancellation: None,
    }
}

pub(crate) fn refresh_with(
    dictionary: &MemoryDictionary,
    octagram: Option<&yivacy_lm::OctagramModel>,
    reranker: Option<&yivacy_lm::NeuralReranker>,
    user_context: Option<&dyn ContextScoreSnapshot>,
    code: &str,
    parameters: &Arc<EngineParameters>,
) -> crate::refresh::CandidateOutput {
    let reranker =
        reranker.map(|r| crate::DictionaryReranker::new(Arc::new(r.clone()), dictionary));
    crate::refresh::refresh(
        dictionary,
        octagram,
        reranker.as_ref(),
        user_context,
        &candidate_input(code, parameters),
        None,
    )
    .expect("refresh should succeed")
    .expect("uncancelled refresh should return candidates")
}

pub(crate) fn refresh_with_context(
    dictionary: &MemoryDictionary,
    reranker: Option<&yivacy_lm::NeuralReranker>,
    user_context: Option<&dyn ContextScoreSnapshot>,
    code: &str,
    reranker_context: &str,
    parameters: &Arc<EngineParameters>,
) -> crate::refresh::CandidateOutput {
    let reranker =
        reranker.map(|r| crate::DictionaryReranker::new(Arc::new(r.clone()), dictionary));
    crate::refresh::refresh(
        dictionary,
        None,
        reranker.as_ref(),
        user_context,
        &CandidateInput {
            reranker_context: reranker_context.into(),
            ..candidate_input(code, parameters)
        },
        None,
    )
    .expect("refresh should succeed")
    .expect("uncancelled refresh should return candidates")
}

pub(crate) struct TestSnapshot(pub(crate) Arc<dyn ContextScoreSnapshot>);

impl TestSnapshot {
    pub(crate) fn snapshot(&self) -> &dyn ContextScoreSnapshot {
        self.0.as_ref()
    }
}

macro_rules! yivacy_tests {
    (prediction) => {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use yivacy_types::Q16_SCORE_UNIT;

        struct FakeSnapshot {
            scores: Vec<(String, i32)>,
            requested_limit: AtomicUsize,
        }

        impl ContextScoreSnapshot for FakeSnapshot {
            fn owner_id(&self) -> u64 {
                0
            }

            fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                0
            }

            fn predict_context_bigrams(
                &self,
                _left_context: &str,
                max_candidates: usize,
            ) -> Vec<(String, i32)> {
                self.requested_limit.store(max_candidates, Ordering::SeqCst);
                self.scores.iter().take(max_candidates).cloned().collect()
            }
        }

        #[test]
        fn learned_predictions_use_the_requested_limit_and_log_scores() {
            let snapshot = FakeSnapshot {
                scores: vec![
                    ("很".to_owned(), Q16_SCORE_UNIT * 2),
                    ("很好".to_owned(), Q16_SCORE_UNIT),
                ],
                requested_limit: AtomicUsize::new(0),
            };
            let predictions = predict_next(None, Some(&snapshot), "今天天气", 2).unwrap();
            assert_eq!(snapshot.requested_limit.load(Ordering::SeqCst), 2);
            assert_eq!(predictions, vec![
                NextPrediction { text: "很".to_owned(), logit: 2.0 * std::f32::consts::LN_2 },
                NextPrediction { text: "很好".to_owned(), logit: std::f32::consts::LN_2 },
            ]);
        }

        #[test]
        fn predictions_sort_fuse_bigrams_and_truncate() {
            let p = |text: &str, logit: f32| NextPrediction {
                text: text.to_owned(),
                logit,
            };
            let predictions = vec![
                CharPrediction { ch: '乙', logit: 1.0 },
                CharPrediction { ch: '甲', logit: 1.0 },
                CharPrediction { ch: '丙', logit: 0.5 },
            ];
            assert_eq!(char_predictions(predictions.clone(), 2), vec![p("乙", 1.0), p("甲", 1.0)]);
            assert!(char_predictions(predictions, 0).is_empty());

            let predictions = vec![
                CharPrediction { ch: '你', logit: 3.0 },
                CharPrediction { ch: '我', logit: 1.0 },
            ];
            let bonus = PREDICTION_USER_BIGRAM_ALPHA * bigram_log_score(Q16_SCORE_UNIT);
            assert_eq!(
                fuse_predictions(
                    predictions,
                    vec![
                        ("你好".to_string(), Q16_SCORE_UNIT),
                        ("很".to_string(), Q16_SCORE_UNIT),
                    ],
                    8,
                ),
                vec![
                    p("你好", 3.0 + bonus),
                    p("你", 3.0),
                    p("很", 1.0 + bonus),
                    p("我", 1.0),
                ]
            );

            // With an empty character pool, learned bigrams use the zero floor.
            assert_eq!(
                fuse_predictions(Vec::new(), vec![("龘好".to_string(), Q16_SCORE_UNIT)], 4),
                vec![p(
                    "龘好",
                    PREDICTION_USER_BIGRAM_ALPHA * bigram_log_score(Q16_SCORE_UNIT)
                )]
            );

            // A learned single character keeps its bigram bonus, and ties sort by text.
            assert_eq!(
                fuse_predictions(
                    vec![CharPrediction { ch: '好', logit: 1.0 }],
                    vec![("好".to_string(), Q16_SCORE_UNIT)],
                    8,
                ),
                vec![p("好", 1.0 + bonus)]
            );
            let tied = fuse_predictions(
                vec![
                    CharPrediction { ch: '甲', logit: 1.0 },
                    CharPrediction { ch: '乙', logit: 1.0 },
                ],
                vec![("乙".to_string(), 0)],
                8,
            );
            assert_eq!(tied.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["乙", "甲"]);
            assert_eq!(
                fuse_predictions(
                    vec![
                        CharPrediction { ch: '甲', logit: 1.0 },
                        CharPrediction { ch: '乙', logit: 1.0 },
                    ],
                    vec![("乙".to_string(), 0)],
                    1,
                )
                .len(),
                1
            );
        }
    };
    (policy) => {
        use super::*;

        #[test]
        fn separators_affect_segmentation_but_not_rerank_length() {
            let query = Query::new("xi'an");
            assert_eq!(query.shape, QueryShape::MultiUnit);
            assert_eq!(Query::new("xian").shape, QueryShape::SingleSyllable);
            assert_eq!(Query::new("x").shape, QueryShape::SingleInitial);
            assert_eq!(Query::new("jv").shape, QueryShape::SingleFinal);
            let params = RerankerParameters { min_code_len: 5, ..Default::default() };
            let channel = |s| RerankChannel::select(s, query.flat_len, params, true);
            assert_eq!(channel(Spelling::Confident), Some(RerankChannel::Contextual));
            assert_eq!(channel(Spelling::Weak), Some(RerankChannel::Variant));
        }

        #[test]
        fn long_full_spelling_restricts_edits_to_fragile_tokens() {
            let budget = |len, fragile| Spelling::Confident.correction_budget(len, 1, &[fragile]);
            assert_eq!(budget(10, false), (1, false));
            assert_eq!(budget(11, false), (0, false));
            assert_eq!(budget(16, true), (1, true));
            assert_eq!(budget(17, true), (0, false));
            assert_eq!(Spelling::Weak.correction_budget(17, 1, &[true]), (1, true));
            assert_eq!(Spelling::Incomplete.correction_budget(17, 0, &[]), (0, false));
        }
    };
    (refresh) => {
        use super::*;
        use crate::beam::{beam_candidates_with_analysis, BeamSearchSettings};
        use crate::tests::{
            build_gram_bytes, candidate_input, make_dict, TestLearnedLayer, TestSnapshot,
            TestUserContext, refresh_with,
        };
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_dict::DictionaryEntry;
        use yivacy_lm::{encode_unicode, OctagramModel};
        use yivacy_rules::EngineParameters;
        use yivacy_types::LearnedWord;

        #[test]
        fn refresh_combines_sources_filters_noise_prefixes_and_handles_cancellation() {
            let dict = make_dict(&[
                ("ni", "你", 900, &["ni"]),
                ("hao", "好", 900, &["hao"]),
                ("nihao", "拟好", 100, &["ni", "hao"]),
                ("nihaoma", "你好吗", 800, &["ni", "hao", "ma"]),
            ]);
            let params = Arc::new(EngineParameters::default());
            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["ni".into(), "hao".into()],
                    LearnedWord {
                        code: "nihao".into(),
                        text: "泥嚎".into(),
                        preference_q16: 12_000,
                    },
                )])),
                ..Default::default()
            };
            let sink = TestSnapshot(Arc::new(ctx));
            let out = refresh_with(&dict, None, None, Some(sink.snapshot()), "nihao", &params);

            assert!(out.candidates.iter().any(|c| c.0.text == "你好" && !c.1.token_path.is_empty()));
            assert!(out.candidates.iter().any(|c| c.0.text == "泥嚎"));
            assert!(!out.candidates.iter().any(|c| c.0.text == "你好吗"));

            let incomplete_out = refresh_with(&dict, None, None, Some(sink.snapshot()), "nihaom", &params);
            assert!(incomplete_out.candidates.iter().any(|c| c.0.text == "你好吗"));
            assert!(incomplete_out.candidates.iter().any(|c| c.0.text == "拟好"));

            let fallback = refresh(
                &dict,
                None,
                None,
                None,
                &CandidateInput {
                    previous_cache: Some(&out.cache),
                    ..candidate_input("zzz", &params)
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
                    cancellation: Some(&cancelled),
                    ..candidate_input("nihao", &params)
                },
                None,
            )
            .unwrap()
            .is_none());

            // Noise prefixes and broken partial words are skipped for `suibao`.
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

            let full = refresh_with(&dict, None, None, None, "suibao", &params);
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

            let incomplete = refresh_with(&dict, None, None, None, "suib", &params);
            let incomplete_texts: Vec<_> = incomplete
                .candidates
                .iter()
                .map(|c| c.0.text.as_str())
                .collect();
            assert!(incomplete_texts.contains(&"随报"), "got {incomplete_texts:?}");
            assert!(incomplete_texts.contains(&"随便"), "got {incomplete_texts:?}");
        }

        #[test]
        fn refresh_separates_sentence_partial_single_and_exact_word_quotas() {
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

            let out = refresh_with(&dict, None, None, None, "nihaoma", &params);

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
                crate::defaults::display::SHORT_SENTENCES.slots
            );
            assert_eq!(partial_count, crate::defaults::decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES);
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
            let single_syllable = refresh_with(&dict, None, None, None, "ni", &params);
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
            let exact_out = refresh_with(&exact_dict, None, None, None, "nihaoma", &params);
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

            // Exact words are not limited by the sentence caps, while long full-spelling
            // sentences use the long cap (the short cap is exercised above).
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
                refresh_with(&dict, None, None, None, code, &params)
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

            let long_out = run("nihaomawomenlai");
            let long_sentence_count = long_out
                .candidates
                .iter()
                .filter(|c| c.0.consumed_code_len == 15 && c.1.token_path.len() > 1)
                .count();
            assert_eq!(
                long_sentence_count,
                crate::defaults::display::LONG_SENTENCES.slots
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

            let run = |code: &str, sink: Option<&dyn ContextScoreSnapshot>| {
                refresh_with(&dict, None, None, sink, code, &params)
            };
            let contains = |code: &str, sink: Option<&dyn ContextScoreSnapshot>, text: &str| {
                run(code, sink).candidates.iter().any(|c| c.0.text == text)
            };

            // Abbreviated and apostrophe-separated mixed recall; the plain exact spelling is
            // covered by the engine mixed-input session test.
            for (code, text) in [
                ("ad'gai'nai", "AD钙奶"),
                ("adgn", "AD钙奶"),
                ("bzhan", "B站"),
                ("bzh", "B站"),
                ("wug", "5G"),
                ("wu'g", "5G"),
                ("wugshouji", "5G手机"),
                ("wu'g'shou'ji", "5G手机"),
                ("bluetootherji", "Bluetooth耳机"),
                ("models", "Model S"),
                ("model's", "Model S"),
            ] {
                assert!(contains(code, None, text), "code={code}");
            }
            assert_eq!(run("blue", None).candidates[0].0.text, "blue");

            // Free composition of Chinese words + mixed/literal dictionary words.
            for (code, text) in [("woxiangmake", "我想make"), ("ad'bug", "ADbug")] {
                assert!(contains(code, None, text), "code={code}");
            }

            // Chinese stays #1 while exact ASCII/mixed words survive >32 word caps onto page 1.
            let make_out = run("make", None);
            assert_eq!(make_out.candidates[0].0.text, "中文码00");
            assert!(make_out.candidates.iter().take(5).any(|c| c.0.text == "make"));

            let ai_out = run("ai", None);
            assert_eq!(ai_out.candidates[0].0.text, "爱");
            assert!(ai_out.candidates.iter().take(5).any(|c| c.0.text == "AI"));

            // Literal entries emit non-empty reading tokens and recall from LearnedWordIndex.
            let make_item = make_out
                .candidates
                .iter()
                .find(|c| c.0.text == "make")
                .unwrap();
            assert_eq!(make_item.1.token_path.len(), 1);
            assert_eq!(make_item.1.token_path[0].reading, ["make"]);

            let learned = |code: &str, text: &str, reading: &[&str]| {
                (
                    reading.iter().map(|s| (*s).to_owned()).collect(),
                    LearnedWord {
                        code: code.into(),
                        text: text.into(),
                        preference_q16: 12_000,
                    },
                )
            };
            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![
                    learned(
                        "adgainaizhenhaohe",
                        "AD钙奶真好喝",
                        &["ad", "gai", "nai", "zhen", "hao", "he"],
                    ),
                    learned("makexiangmu", "make项目", &["make", "xiang", "mu"]),
                    learned("woyaowug", "我要5G", &["wo", "yao", "wug"]),
                ])),
                ..Default::default()
            };
            let sink = TestSnapshot(Arc::new(ctx));
            for (code, text) in [
                ("adgainaizhenhaohe", "AD钙奶真好喝"),
                ("makexiangmu", "make项目"),
                ("woyaowug", "我要5G"),
            ] {
                assert!(contains(code, Some(sink.snapshot()), text), "code={code}");
            }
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
                let output = refresh_with(&dict, None, None, None, code, &params);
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
            let output = refresh_with(&dict, None, None, None, "zehhsigejuicuo", &disabled);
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
                refresh_with(&dict, None, None, None, code, custom_params)
            };

            // Chinese wins in full-pinyin sentences where high-weight ASCII words overlap pinyin.
            assert_eq!(run("basale", &params).candidates[0].0.text, "吧萨了");
            assert_eq!(run("kepai", &params).candidates[0].0.text, "可拍");
            assert_eq!(run("manlin", &params).candidates[0].0.text, "慢林");

            // The embedded literal edge ("sale") is flagged for embedded ASCII penalty.
            let basale = run("basale", &params);
            assert!(basale
                .cache
                .analysis()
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
                .cache
                .analysis()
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
            let full_basale = refresh_with(&cap_dict, None, None, None, "basale", &cap_params);
            assert_eq!(full_basale.candidates[0].0.text, "吧萨了");
            assert!(!full_basale.candidates.iter().any(|c| c.0.text == "吧萨了哦"));

            // Incomplete multi-syllable spelling (`basalem`) keeps prefix completion below the full-pinyin sentence
            // even when a penalized embedded-literal path scores higher.
            let capped = refresh_with(&cap_dict, None, None, None, "basalem", &cap_params);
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
        fn octagram_boundary_penalty_and_sentence_start_diversity_rerank_splits() {
            let dict = make_dict(&[
                ("mingling", "命令", 5_000, &["ming", "ling"]),
                ("xing", "行", 5_000, &["xing"]),
                ("minglingxing", "命令性", 5_000, &["ming", "ling", "xing"]),
            ]);
            let mut key = encode_unicode("命令");
            key.extend_from_slice(&encode_unicode("行"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 250_000)])).unwrap();

            let run = |octagram: Option<&OctagramModel>, params: &Arc<EngineParameters>| {
                refresh_with(&dict, octagram, None, None, "minglingxing", params)
            };

            let defaults = Arc::new(EngineParameters::default());
            assert_eq!(run(None, &defaults).candidates[0].0.text, "命令性");
            assert_eq!(run(Some(&model), &defaults).candidates[0].0.text, "命令行");

            let high_boundary = beam_candidates_with_analysis(
                &dict,
                run(Some(&model), &defaults).cache.analysis(),
                BeamSearchSettings::new(
                    crate::defaults::decoder_defaults::BEAM_WIDTH,
                    crate::defaults::decoder_defaults::MAX_BEAM_CANDIDATES,
                ),
                &crate::scoring::BeamModelSettings::for_dictionary(
                    &dict,
                    crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    crate::defaults::ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS,
                ),
                Some(&model),
                &[],
                None,
                None,
            )
            .unwrap();
            assert_eq!(high_boundary[0].candidate.text, "命令性");

            // Sentence-start diversity retains a low-prior first word for a step-two collocation.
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
            let non_start_out = refresh_with(&dict, Some(&model), None, None, "wobaxide", &params);
            assert_ne!(non_start_out.candidates[0].0.text, "我巴西的");

            // At sentence start, octagram_start_edge_entries (24) retains the 21st entry ("巴西").
            let start_out = refresh_with(&dict, Some(&model), None, None, "baxide", &params);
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
            let run = |code: &str, sink: Option<&dyn ContextScoreSnapshot>| {
                refresh_with(&dict, None, None, sink, code, &params)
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
            let learned = TestSnapshot(Arc::new(TestUserContext {
                active: true,
                phrase_bonuses: BTreeMap::from([(("woshuo".into(), "我说".into()), 24_000)]),
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["wo".into(), "shuo".into()],
                    LearnedWord {
                        code: "woshuo".into(),
                        text: "我说".into(),
                        preference_q16: 24_000,
                    },
                )])),
                ..Default::default()
            }));
            let wo = run("wo", Some(learned.snapshot()));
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
            let preferred = TestSnapshot(Arc::new(TestUserContext {
                active: true,
                phrase_bonuses: [(("bengangtai".into(), "本港台".into()), 1)].into(),
                ..Default::default()
            }));
            assert_eq!(
                run("bengtai", Some(preferred.snapshot())).candidates[0].0.text,
                "本港台"
            );
        }

        #[test]
        fn alias_prefixes_keep_raw_shortcuts_and_canonical_learning_readings() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("学习", ["xue", "xi"], 1000),
                DictionaryEntry::from_syllables("决定", ["jue", "ding"], 1000),
                DictionaryEntry::from_syllables("略微", ["lve", "wei"], 1000),
                DictionaryEntry::from_syllables("虐待", ["nve", "dai"], 1000),
                DictionaryEntry::from_literal_code("RAW", "xveabc", 100),
                DictionaryEntry::from_literal_code("OTHER", "xueabc", 100),
                DictionaryEntry::from_syllables("绿萼梅", ["lv", "e", "mei"], 100),
            ]);
            let params = Arc::new(EngineParameters::default());
            let run = |code| refresh_with(&dict, None, None, None, code, &params);
            for (code, expected, reading) in [
                ("xve", "学习", "xuexi"), ("xvex", "学习", "xuexi"),
                ("xve'x", "学习", "xuexi"), ("jve", "决定", "jueding"),
                ("lue", "略微", "lvewei"), ("luew", "略微", "lvewei"),
                ("nue", "虐待", "nvedai"),
            ] {
                let result = run(code);
                let mut matches = result.candidates.iter().filter(|(c, _)| c.text == expected);
                let (candidate, metadata) = matches.next().unwrap_or_else(|| panic!("{code}"));
                assert_eq!(usize::from(candidate.consumed_code_len), code.len());
                assert_eq!(metadata.token_path[0].reading.concat(), reading);
                assert!(matches.next().is_none());
            }
            assert!(!run("lue").candidates.iter().any(|(c, _)| c.text == "绿萼梅"));
            let result = run("xve");
            assert!(result.candidates.iter().any(|(c, _)| c.text == "RAW"));
            assert!(!result.candidates.iter().any(|(c, _)| c.text == "OTHER"));
            assert!(!run("lu'e").candidates.iter().any(|(c, _)| c.text == "略微"));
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
            let luer = refresh_with(&dict, None, None, None, "luer", &params);
            assert_eq!(luer.candidates[0].0.text, "卢尔");
            assert_eq!(luer.candidates[0].0.code, "luer");

            let lueshi = refresh_with(&dict, None, None, None, "lueshi", &params);
            assert_eq!(lueshi.candidates[0].0.text, "略施");
            assert_eq!(lueshi.candidates[0].0.code, "lueshi");

            // Cross-boundary transposition remains reachable even under accidental full_spelling_coverage.
            let bejiing = refresh_with(&dict, None, None, None, "bejiing", &params);
            assert!(bejiing
                .candidates
                .iter()
                .any(|c| c.0.text == "背景" && c.0.is_correction()));

            // Fuzzy pinyin disabled: `zidao` keeps `自导` only; enabled (`zh_z`): `知道` surfaces as FullSpelling.
            let mut fuzzy_raw = EngineParameters::default();
            fuzzy_raw.pinyin.fuzzy.zh_z = true;
            let fuzzy_params = Arc::new(fuzzy_raw);
            let fuzzy = refresh_with(&dict, None, None, None, "zidao", &fuzzy_params);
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
            let wozidao = refresh_with(&multi_dict, None, None, None, "wozidao", &fuzzy_params);
            assert!(
                wozidao.candidates.iter().any(|c| c.0.text == "我知道"),
                "multi-word fuzzy candidate 我知道 should be decoded under full-spelling coverage: {:?}",
                wozidao.candidates
            );
            let woxihuanzongguo = refresh_with(&multi_dict, None, None, None, "woxihuanzongguo", &fuzzy_params);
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
        fn tail_dedup_correction_user_boost_and_function_word_protection_apply() {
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

            let sent = refresh_with(&dict, None, None, None, "nihaomawomen", &params);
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

            // Correction edges must not receive positive user preference boost.
            let mut user_ctx = TestUserContext {
                active: true,
                history_window: Some(2),
                ..Default::default()
            };
            user_ctx.phrase_bonuses.insert(("mingtian".into(), "明天".into()), 200_000);
            user_ctx
                .permanent
                .insert(("mingtian".into(), "明天".into()), true);
            let sink = TestSnapshot(Arc::new(user_ctx));
            let user_dict = make_dict(&[
                ("mi", "米", 20_000, &["mi"]),
                ("g", "g", 1, &["g"]),
                ("tian", "天", 20_000, &["tian"]),
                ("mingtian", "明天", 30_000, &["ming", "tian"]),
            ]);
            let typo_only = refresh_with(&user_dict, None, None, Some(sink.snapshot()), "migntian", &params);
            let typo_no_user = refresh_with(&user_dict, None, None, None, "migntian", &params);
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

            // A rejected correction must not hide the same-text full-spelling candidate.
            let dict = make_dict(&[
                ("wo", "我", 100_000, &["wo"]),
                ("xianxie", "现写", 1, &["xian", "xie"]),
                ("xianxie", "献血", 2, &["xian", "xie"]),
                ("xianxue", "鲜血", 5_500_000, &["xian", "xue"]),
                ("xianxue", "显学", 5_416_666, &["xian", "xue"]),
                ("xianxue", "献血", 5_000_000, &["xian", "xue"]),
            ]);
            let result = refresh_with(
                &dict,
                None,
                None,
                None,
                "woxianxie",
                &Arc::new(EngineParameters::default()),
            );
            let candidate = result
                .candidates
                .iter()
                .find(|(candidate, _)| candidate.text == "我献血")
                .expect("the full-spelling path should survive the correction quota");
            assert!(!candidate.0.is_correction());

            // Function-word protection applies only in multi-word sentences.
            let dict = make_dict(&[
                ("bai", "摆", 80_000, &["bai"]),
                ("zhe", "这", 120_000, &["zhe"]),
                ("zhe", "着", 90_000, &["zhe"]),
                ("zhe", "哲", 10_000, &["zhe"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Single syllable `zhe` preserves static frequency order ("这" > "着").
            let single = refresh_with(&dict, None, None, None, "zhe", &params);
            assert_eq!(single.candidates[0].0.text, "这");

            // Multi-word transition `bai + zhe` rebates particle "着" against boundary penalty.
            let sentence = refresh_with(&dict, None, None, None, "baizhe", &params);
            assert_eq!(sentence.candidates[0].0.text, "摆着");
        }

        #[test]
        fn mixed_beam_reserve_and_embedded_rules_work() {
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
                refresh_with(&dict, gram, None, None, code, &params)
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

            // 3. Octagram boundary penalty does not doubly penalize explicit Chinese->ASCII
            // transition (ASCII miss pays 32 units, not 56), and weak non-ASCII hits do not invert.
            let mut key = encode_unicode("我");
            key.extend_from_slice(&encode_unicode("马科"));
            let gram = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 80_000)])).unwrap();
            let dict_gram = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 800_000),
                DictionaryEntry::from_syllables("马科", ["ma", "ke"], 100_000),
                DictionaryEntry::from_literal_code("make", "make", 250_000),
            ]);
            let wo_make = refresh_with(&dict_gram, Some(&gram), None, None, "wo'make", &params);
            assert_eq!(wo_make.candidates[0].0.text, "我make");
            let make_score = wo_make.candidates[0].0.score_q16;
            let make_zh_score = wo_make
                .candidates
                .iter()
                .find(|c| c.0.text == "我马科")
                .expect("weak-hit non-ASCII candidate should be recalled")
                .0
                .score_q16;
            let gap = make_score.saturating_sub(make_zh_score);
            assert!(
                gap > 0 && gap < 4_096,
                "expected 我make to beat weak-hit 我马科 by ~1,319 Q16, got gap={gap} ({make_score} vs {make_zh_score})"
            );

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

            // Explicit ASCII reserve, partial-word, punctuation and typo rules for mixed input.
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
                refresh_with(&dict, None, None, None, code, &params)
            };

            let pure_zh = run("wozhendetebieaini");
            assert_eq!(pure_zh.candidates[0].0.text, "我真的特别爱你");
            assert!(!pure_zh.candidates.iter().any(|c| c.0.text.contains("Ni")));
            assert!(pure_zh
                .cache
                .analysis()
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "ni" && e.penalize_embedded_ascii && !e.reserve_embedded_ascii));

            let explicit = run("wozhendetebieai'ni");
            let explicit_sentences = explicit
                .candidates
                .iter()
                .filter(|c| {
                    usize::from(c.0.consumed_code_len) == "wozhendetebieai'ni".chars().count()
                        && c.1.token_path.len() > 1
                })
                .count();
            assert!(
                explicit_sentences <= crate::defaults::display::LONG_SENTENCES.slots,
                "explicit mixed sentence input must obey the hard long-sentence cap, got {explicit_sentences}"
            );
            assert!(explicit
                .cache
                .analysis()
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "ni" && !e.penalize_embedded_ascii && e.reserve_embedded_ascii));

            let partial = run("tafeichang");
            assert!(!partial.candidates.iter().any(|c| c.0.text == "Ta"));

            let bug_mixed = run("jintianbughenduo");
            let bug_sentences = bug_mixed
                .candidates
                .iter()
                .filter(|c| {
                    usize::from(c.0.consumed_code_len) == "jintianbughenduo".chars().count()
                        && c.1.token_path.len() > 1
                })
                .count();
            assert!(
                bug_sentences <= crate::defaults::display::SHORT_SENTENCES.slots,
                "mixed sentence input must obey the hard short-sentence cap, got {bug_sentences}"
            );

            let women_zh = run("womendouhenxihuanta");
            assert!(!women_zh
                .candidates
                .iter()
                .any(|c| c.0.text.contains("women")));

            let typo_in = run("indutongzhi");
            assert_eq!(typo_in.candidates[0].0.text, "进度通知");

            let typo_jinf = run("jinfyingfanwei");
            assert!(!typo_jinf.cache.analysis().spelling.is_full());
            assert_eq!(typo_jinf.candidates[0].0.text, "经营范围");
        }
    };
}

pub(crate) use yivacy_tests;
