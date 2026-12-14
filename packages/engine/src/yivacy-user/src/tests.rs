macro_rules! yivacy_tests {
    (support) => {
        use yivacy_types::{CandidateSource, LearningEvent, LearningToken, PhraseLearningMode};

        fn path_event(code: &str, text: &str, tokens: &[(&str, &str, &[&str])]) -> LearningEvent {
            LearningEvent {
                code: code.to_owned(),
                text: text.to_owned(),
                source: CandidateSource::Dictionary,
                token_path: tokens
                    .iter()
                    .map(|(c, t, r)| LearningToken {
                        code: (*c).to_owned(),
                        text: (*t).to_owned(),
                        reading: r.iter().map(|s| (*s).to_owned()).collect(),
                    })
                    .collect(),
                selection_signals: Vec::new(),
                phrase_mode: PhraseLearningMode::FrequencyOnly,
                previous_word: None,
            }
        }
    };
    (overlay) => {
        yivacy_tests!(support);
        use super::*;
        use crate::policy::{preference_q16, Counters};
        use yivacy_rules::{learning_defaults, CandidateOverrideKind};
        use yivacy_types::{ContextScoreSnapshot, LearningSelectionSignal};

        #[test]
        fn predictions_use_longest_suffix_and_rank_active_transitions() {
            let mut overlay = UserOverlay::default();
            for (previous, next, effective_frequency) in [
                ("开", "车", 100.0), ("打开", "设置", 8.0), ("打开", "文件", 2.0),
                ("打开", "应用", 2.0), ("打开", "窗口", 0.0),
            ] {
                overlay.insert_loaded_bigram(previous.into(), next.into(), Counters {
                    frequency: 100, effective_frequency,
                });
            }
            let results = overlay.predict_context_bigrams("我想打开", 10);
            assert_eq!(results.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
                ["设置", "应用", "文件"]);
            assert_eq!(results[0].1, overlay.score_q16("打开", "设置"));
            assert_eq!(overlay.predict_context_bigrams("打开", 2), results[..2]);
            assert_eq!(overlay.predict_context_bigrams("刚开", 1)[0].0, "车");
            assert!(overlay.predict_context_bigrams("打开", 0).is_empty());
            assert!(overlay.predict_context_bigrams("", 1).is_empty());

            // Equal conditional-to-unigram ratios leave frequency as the tie-breaker.
            overlay.word_unigrams.insert("设置".into(), 8.0);
            overlay.word_unigrams.insert("应用".into(), 2.0);
            overlay.word_unigrams.insert("文件".into(), 2.0);
            overlay.total_unigrams = 12.0;
            assert_eq!(overlay.predict_context_bigrams("打开", 2),
                [("设置".to_owned(), 0), ("应用".to_owned(), 0)]);
        }

        fn reference_score_q16(
            overlay: &UserOverlay,
            previous: &str,
            next: &str,
        ) -> i32 {
            if previous.is_empty() {
                return 0;
            }
            let Some(outgoing_entry) = overlay.outgoing.get(previous) else {
                return 0;
            };
            let outgoing: f64 = outgoing_entry
                .transitions
                .values()
                .map(|c| c.effective_frequency)
                .sum();
            let vocab = overlay.word_unigrams.len().max(1) as f64;
            let transition = outgoing_entry
                .transitions
                .get(next)
                .map_or(0.0, |c| c.effective_frequency);
            let unigram = overlay
                .word_unigrams
                .get(next)
                .copied().unwrap_or_default();
            let p_cond = (transition + 1.0) / (outgoing + vocab);
            let p_uni = (unigram + 1.0) / (overlay.total_unigrams + vocab);
            let score = (p_cond / p_uni).log2() * learning_defaults::CONTEXT_Q16_PER_LOG2_POINT;
            if !score.is_finite() {
                return 0;
            }
            score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
        }

        #[test]
        fn selection_weights_and_permanent_layer_frequency_accumulate_without_decay() {
            let mut overlay = UserOverlay::default();
            let ev = path_event("shu", "数", &[]);
            overlay.increment(&ev);
            overlay.increment(&ev);
            assert!((overlay.ranked_frequency("shu", "数") - 2.0).abs() < 1e-12);

            let mut changed = path_event("shu", "数", &[("a", "甲", &[]), ("b", "乙", &[])]);
            changed.selection_signals.push(LearningSelectionSignal {
                rank: 2,
                changed_default: true,
            });
            overlay.increment(&changed);
            assert_eq!(overlay.frequency("shu", "数"), 3);
            assert!((overlay.ranked_frequency("shu", "数") - 4.0).abs() < 1e-12);

            // Short OOV phrases (<= 4 chars) enter probation on first PromoteWhenMature
            // commit and promote to permanent on the second occurrence.
            let mut perm = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            perm.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            overlay.increment(&perm);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 1);
            assert!(overlay.has_learned_phrase("jiayi", "甲乙"));
            assert!(!overlay.is_permanent_phrase("jiayi", "甲乙"));
            assert!(overlay.phrases["jiayi"]["甲乙"].frequency.is_none());
            assert!(overlay.phrases["jiayi"]["甲乙"].permanent.is_some());
            assert_eq!(overlay.phrase_bonus_q16("jiayi", "甲乙"), 0);
            assert!(!overlay.word_unigrams.contains_key("甲乙"));

            overlay.increment(&perm);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 2);
            assert!(overlay.is_permanent_phrase("jiayi", "甲乙"));
            assert!(overlay.phrases["jiayi"]["甲乙"].frequency.is_none());
            assert!(overlay.phrases["jiayi"]["甲乙"].permanent.is_some());

            // Longer phrases (> 4 chars) require 3 occurrences to promote to permanent.
            let mut long_perm = path_event("cjm", "七个字以上长句", &[]);
            long_perm.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            overlay.increment(&long_perm);
            overlay.increment(&long_perm);
            assert_eq!(overlay.frequency("cjm", "七个字以上长句"), 2);
            assert!(!overlay.is_permanent_phrase("cjm", "七个字以上长句"));
            overlay.increment(&long_perm);
            assert_eq!(overlay.frequency("cjm", "七个字以上长句"), 3);
            let long_state = &overlay.phrases["cjm"]["七个字以上长句"];
            assert!(long_state.frequency.is_none());
            assert!(long_state.permanent.is_some());

            let mut context_only = path_event(
                "zjb",
                "追加词",
                &[("z", "追", &["zhui"]), ("jb", "加词", &["jia", "ci"])],
            );
            context_only.phrase_mode = PhraseLearningMode::ContextOnly;
            context_only.previous_word = Some("甲".to_owned());
            overlay.increment(&context_only);
            assert!(!overlay.has_learned_phrase("zhuijiaci", "追加词"));
            assert!(!overlay.has_learned_phrase("zjb", "追加词"));
            assert_eq!(overlay.phrase_bonus_q16("zhuijiaci", "追加词"), 0);
            assert_eq!(overlay.phrase_bonus_q16("zhui", "追"), preference_q16(1.0));
            assert_eq!(overlay.phrase_bonus_q16("z", "追"), 0);
            assert!(overlay.score_q16("甲", "追") > 0);
            assert!(overlay.score_q16("追", "加词") > 0);

            let mut follow_up = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            follow_up.phrase_mode = PhraseLearningMode::FrequencyOnly;
            overlay.increment(&follow_up);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 3);
            assert!(overlay.phrases["jiayi"]["甲乙"].frequency.is_none());
            assert!(overlay.phrases["jiayi"]["甲乙"].permanent.is_some());

            // Zero-effective permanent entries still honor permanent_preference_q16 floor.
            overlay.insert_loaded_phrase(
                "baodi".into(),
                "保底".into(),
                None,
                Some(LayerEntry {
                    counters: Counters {
                        frequency: 2,
                        effective_frequency: 0.0,
                    },
                    reading: vec!["bao".into(), "di".into()],
                }),
            );
            overlay.rebuild_phrase_indexes();

            let snapshot = overlay.context_score_snapshot();
            assert!(snapshot.has_ranking_data());
            assert!(snapshot.score_q16("甲", "乙") > 0);
            assert_eq!(
                snapshot.phrase_bonus_q16("jiayi", "甲乙"),
                preference_q16(3.0)
            );
            assert!(
                snapshot.phrase_bonus_q16("jiayi", "甲乙")
                    > learning_defaults::PERMANENT_PREFERENCE_Q16
            );
            assert_eq!(
                snapshot.phrase_bonus_q16("baodi", "保底"),
                learning_defaults::PERMANENT_PREFERENCE_Q16
            );

            overlay.clear();
            assert!(!overlay.context_score_snapshot().has_ranking_data());
            assert!(snapshot.has_ranking_data());
        }

        #[test]
        fn published_event_batch_mutates_in_place_when_unshared_and_clones_when_held() {
            use crate::overlay::PublishedIndex;
            use crate::writer::publish_event_batch;
            use std::sync::RwLock;

            let mut overlay = UserOverlay::default();
            let ev1 = path_event("ni", "你", &[("ni", "你", &["ni"])]);
            overlay.increment(&ev1);
            let published: PublishedIndex = Arc::new(RwLock::new(Arc::new(overlay)));

            // When no reader holds a snapshot Arc, publish_event_batch mutates in place.
            let initial_ptr = Arc::as_ptr(&published.read().unwrap());
            let ev2 = path_event("hao", "好", &[("hao", "好", &["hao"])]);
            publish_event_batch(&published, &[ev2]);
            let after_unshared_ptr = Arc::as_ptr(&published.read().unwrap());
            assert_eq!(initial_ptr, after_unshared_ptr);

            // When a reader holds a snapshot Arc, CoW clones and leaves the held snapshot untouched.
            let held = Arc::clone(&published.read().unwrap());
            let ev3 = path_event("ma", "吗", &[("ma", "吗", &["ma"])]);
            publish_event_batch(&published, &[ev3]);
            let after_shared = Arc::clone(&published.read().unwrap());
            assert!(!Arc::ptr_eq(&held, &after_shared));
            assert!(!held.word_unigrams.contains_key("吗"));
            assert_eq!(after_shared.word_unigrams["吗"], 1.0);
        }

        #[test]
        fn learned_word_index_groups_sorts_validates_limits_and_propagates_priorities() {
            use super::super::learned_index::LearnedWordIndex;
            use yivacy_types::{LearnedWord, LearnedWordLayer, MAX_ENTRY_CHARS};

            let word = |code: &str, text: &str, reading: &[&str], preference_q16: i32, permanent: bool| {
                LearnedWord {
                    code: code.to_owned(),
                    text: text.to_owned(),
                    reading: reading.iter().map(|s| (*s).to_owned()).collect(),
                    preference_q16,
                    permanent,
                }
            };
            let max_text = "😀".repeat(MAX_ENTRY_CHARS);
            let oversized_text = "😀".repeat(MAX_ENTRY_CHARS + 1);
            let mut index = LearnedWordIndex::new(vec![
                word("ni", "你", &["ni"], 10, false),
                word("ni", "妮", &["ni"], 20, false),
                word("ni", "泥", &["ni"], 20, false),
                word("nihao", "你好", &["ni", "hao"], 5, true),
                word("legacy", "旧词", &[], 50, true),
                word("", "空码", &["kong"], 100, true),
                word("ci", "", &["ci"], 100, true),
                word("ci", &max_text, &["ci"], 1, true),
                word("ci", &oversized_text, &["ci"], 999, true),
            ]);

            let trie = index.reading_trie();
            let ni_node = trie.child(trie.root(), "ni").unwrap();
            let ni_group_idx = trie.group_index(ni_node).unwrap();
            let ni_bucket = index.group(ni_group_idx).unwrap();
            let ni_texts: Vec<_> = ni_bucket.words.iter().map(|w| w.text.as_str()).collect();
            assert_eq!(ni_texts, ["妮", "泥", "你"]);
            assert_eq!(trie.subtree_max_priority(ni_node), 20);
            assert!(index.group(999).is_none());

            index.upsert(word("nihao", "您好", &["ni", "hao"], 45, true));
            assert_eq!(index.reading_trie().subtree_max_priority(ni_node), 45);

            // The permanent bit is read from the overlay phrase layers, so it is
            // observed through the overlay rather than a derived index.
            let permanent_layer = || {
                Some(LayerEntry {
                    counters: Counters {
                        frequency: 3,
                        effective_frequency: 1.0,
                    },
                    reading: Vec::new(),
                })
            };
            let mut overlay = UserOverlay::default();
            overlay.insert_loaded_phrase("nihao".into(), "你好".into(), None, permanent_layer());
            overlay.insert_loaded_phrase("legacy".into(), "旧词".into(), None, permanent_layer());
            overlay.insert_loaded_phrase("ci".into(), max_text.clone(), None, permanent_layer());
            overlay.insert_loaded_phrase("ci".into(), "词".into(), Some(LayerEntry::default()), None);
            assert!(overlay.is_permanent_phrase("nihao", "你好"));
            assert!(overlay.is_permanent_phrase("legacy", "旧词"));
            assert!(overlay.is_permanent_phrase("ci", &max_text));
            assert!(!overlay.is_permanent_phrase("ci", "词"));

            // Invalid phrases are rejected as they enter the overlay, so they can
            // never acquire a permanent bit.
            for (code, text) in [("", "空码"), ("ci", oversized_text.as_str())] {
                let mut event = path_event(code, text, &[]);
                event.phrase_mode = PhraseLearningMode::PromoteWhenMature;
                overlay.increment(&event);
                assert!(!overlay.is_permanent_phrase(code, text));
            }
        }

        #[test]
        fn precomputed_context_scores_and_prefix_upper_bounds_remain_exact() {
            let mut overlay = UserOverlay::default();
            for ((prev, next), count) in [
                (("甲", "乙"), 7),
                (("甲", "丙"), 3),
                (("乙", "甲"), 4),
            ] {
                overlay.insert_loaded_bigram(
                    prev.into(),
                    next.into(),
                    Counters {
                        frequency: count,
                        effective_frequency: count as f64,
                    },
                );
            }
            for (code, word, count) in [("jia", "甲", 4), ("j", "甲", 2), ("yz", "已知", 3)] {
                overlay.insert_loaded_phrase(code.into(), word.into(), Some(LayerEntry {
                    counters: Counters { frequency: count, effective_frequency: count as f64 },
                    reading: Vec::new(),
                }), None);
            }
            overlay.rebuild_phrase_indexes();
            assert_eq!(overlay.word_unigrams["甲"], 6.0);
            assert_eq!(overlay.total_unigrams, 9.0);
            for (prev, next) in [
                ("甲", "乙"),
                ("甲", "丙"),
                ("甲", "已知"),
                ("甲", "未见"),
                ("乙", "未见"),
                ("陌生", "甲"),
                ("", "已知"),
            ] {
                assert_eq!(
                    overlay.score_q16(prev, next),
                    reference_score_q16(&overlay, prev, next),
                    "({prev}, {next})"
                );
            }
            assert_eq!(
                overlay.score_q16("甲", "未见"),
                context_score_q16_from_counts(
                    0.0,
                    overlay.outgoing["甲"].count,
                    0.0,
                    overlay.word_unigrams.len().max(1) as f64,
                    overlay.total_unigrams,
                )
            );

            let mut phrase_overlay = UserOverlay::default();
            let phrase = path_event("zhongguo", "中国", &[("zhong", "中", &[]), ("guo", "国", &[])]);
            for _ in 0..8 {
                phrase_overlay.increment(&phrase);
            }
            phrase_overlay.increment(&path_event("shuzi", "数字", &[("shu", "数", &[]), ("zi", "字", &[])]));
            for history in [vec![], vec!["中".into()], vec!["陌生".into()]] {
                for prefix in ["zh", "gu", "sh", "x"] {
                    for weight in [0, 20, 50] {
                        let bound = phrase_overlay
                            .prefix_user_score_upper_bound_q16(&history, prefix, weight)
                            .unwrap();
                        for (code, text) in [
                            ("zhongguo", "中国"),
                            ("zhong", "中"),
                            ("guo", "国"),
                            ("shu", "数"),
                            ("x", "未见"),
                        ] {
                            if code.starts_with(prefix) {
                                let ctx = phrase_overlay
                                    .score_context_q16(&history, text)
                                    .saturating_mul(i32::from(weight))
                                    / 100;
                                let pref = phrase_overlay.phrase_bonus_q16(code, text);
                                assert!(ctx.saturating_add(pref) <= bound);
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn candidate_overrides_round_trip_through_the_overlay() {
            let mut overlay = UserOverlay::default();
            assert!(!overlay.has_ranking_data());
            assert_eq!(overlay.candidate_override("nihao", "你好"), None);
            assert_eq!(
                overlay
                    .prefix_user_score_upper_bound_q16(&[], "nihao", 100)
                    .unwrap(),
                0
            );

            overlay.insert_loaded_override(
                "nihao".to_owned(),
                "你好".to_owned(),
                CandidateOverride::new(CandidateOverrideKind::Pinned),
            );
            overlay.insert_loaded_override(
                "nihaoshijie".to_owned(),
                "你好世界".to_owned(),
                CandidateOverride::new(CandidateOverrideKind::Blocked),
            );

            assert!(overlay.has_ranking_data());
            assert_eq!(
                overlay.candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Pinned))
            );
            assert_eq!(
                overlay.candidate_override("nihaoshijie", "你好世界"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );
            assert_eq!(
                overlay
                    .prefix_user_score_upper_bound_q16(&[], "nihao", 100)
                    .unwrap(),
                0
            );

            overlay.clear();
            assert!(!overlay.has_ranking_data());
            assert_eq!(overlay.candidate_override("nihao", "你好"), None);
        }
    };
    (merge) => {
        yivacy_tests!(support);
        use super::*;
        use crate::data::UserDataExport;
        use crate::policy::StoreLimits;
        use crate::storage::{export_json, open_connection, parse_user_export};
        use crate::writer::publish_event_batch;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempMergeDb(std::path::PathBuf);

        impl TempMergeDb {
            fn new() -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                Self(std::env::temp_dir().join(format!(
                    "yivacy-user-merge-{}-{}.db",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                )))
            }
        }

        impl Drop for TempMergeDb {
            fn drop(&mut self) {
                for ext in ["db", "db-wal", "db-shm"] {
                    let _ = std::fs::remove_file(self.0.with_extension(ext));
                }
            }
        }

        #[test]
        fn merge_export_merges_both_layers_and_detects_reading_conflicts() {
            let db = TempMergeDb::new();
            let limits = StoreLimits {
                max_context_entries: 3,
                ..StoreLimits::DEFAULT
            };
            let mut conn = open_connection(&limits, &db.0).unwrap();
            let published = crate::overlay::PublishedIndex::default();
            let mut perm = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            perm.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            let mutations = publish_event_batch(
                &published,
                &[
                    path_event("shu", "数", &[("shu", "数", &["shu"])]),
                    perm.clone(),
                    perm,
                ],
            );
            crate::storage::write_mutations(&mut conn, &limits, &mutations).unwrap();

            let bytes = export_json(&conn, &limits).unwrap();
            let mut backup: UserDataExport = parse_user_export(&bytes).unwrap();
            backup.context_bigrams.clear();

            let freq_entry = backup
                .entries
                .iter_mut()
                .find(|e| e.layer == UserDictionaryLayer::Frequency && e.text == "数")
                .unwrap();
            freq_entry.frequency = 10;
            freq_entry.effective_frequency = 5.0;
            freq_entry.reading = vec!["zi".into()]; // conflicts with local ["shu"]

            let perm_entry = backup
                .entries
                .iter_mut()
                .find(|e| e.layer == UserDictionaryLayer::Permanent)
                .unwrap();
            perm_entry.frequency = 7;
            perm_entry.effective_frequency = 9.0;

            let (report, _) = merge_export(&mut conn, backup.clone(), &limits).unwrap();
            assert_eq!(report.frequency.updated, 1);
            assert_eq!(report.permanent.updated, 1);
            assert_eq!(report.reading_conflicts, 1);

            let reloaded = crate::storage::load_overlay(&conn, limits).unwrap();
            assert_eq!(
                reloaded.phrases["shu"]["数"].frequency.as_ref().unwrap().reading,
                ["shu"]
            );
            assert_eq!(
                reloaded.phrases["jiayi"]["甲乙"]
                    .permanent
                    .as_ref()
                    .unwrap()
                    .counters
                    .frequency,
                7
            );

            // Idempotent re-merge reports unchanged.
            let current_export = parse_user_export(&export_json(&conn, &limits).unwrap()).unwrap();
            let (second, _) = merge_export(&mut conn, current_export, &limits).unwrap();
            assert_eq!(second.frequency.unchanged, 3);
            assert_eq!(second.frequency.updated, 0);
            assert_eq!(second.permanent.unchanged, 1);
            assert_eq!(second.permanent.updated, 0);

        }

        #[test]
        fn merge_export_keeps_local_overrides_and_adds_missing_rows() {
            use crate::storage::{load_overlay, upsert_override};
            use yivacy_rules::{CandidateOverride, CandidateOverrideKind, CandidateOverrideRow};
            use yivacy_types::ContextScoreSnapshot;

            let db = TempMergeDb::new();
            let limits = StoreLimits::DEFAULT;
            let mut conn = open_connection(&limits, &db.0).unwrap();
            upsert_override(
                &mut conn,
                limits,
                "nihao",
                "你好",
                CandidateOverride::new(CandidateOverrideKind::Blocked),
            )
            .unwrap();

            let backup = UserDataExport {
                entries: Vec::new(),
                context_bigrams: Vec::new(),
                overrides: vec![
                    // A stale backup must never unblock or repin a local decision.
                    CandidateOverrideRow {
                        code: "nihao".into(),
                        text: "你好".into(),
                        kind: CandidateOverrideKind::Pinned,
                        weight: 0,
                    },
                    CandidateOverrideRow {
                        code: "shijie".into(),
                        text: "世界".into(),
                        kind: CandidateOverrideKind::Blocked,
                        weight: 0,
                    },
                ],
            };

            let (report, _) = merge_export(&mut conn, backup, &limits).unwrap();
            assert_eq!(report.overrides.added, 1);
            assert_eq!(report.overrides.unchanged, 1);

            let reloaded = load_overlay(&conn, limits).unwrap();
            assert_eq!(
                reloaded.candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );
            assert_eq!(
                reloaded.candidate_override("shijie", "世界"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );
        }
    };
    (storage) => {
        use super::*;
        use crate::data::UserDataExport;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempStorageDb(std::path::PathBuf);

        impl TempStorageDb {
            fn new() -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                Self(std::env::temp_dir().join(format!(
                    "yivacy-user-storage-{}-{}.db",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                )))
            }
        }

        impl Drop for TempStorageDb {
            fn drop(&mut self) {
                for ext in ["db", "db-wal", "db-shm"] {
                    let _ = std::fs::remove_file(self.0.with_extension(ext));
                }
            }
        }

        /// The export-document path: an overlay built from `read_export_data` rows.
        fn overlay_from_export(export: UserDataExport, limits: StoreLimits) -> UserOverlay {
            let mut overlay = UserOverlay {
                limits,
                ..UserOverlay::default()
            };
            for entry in export.entries {
                let layer = LayerEntry {
                    counters: Counters {
                        frequency: entry.frequency,
                        effective_frequency: entry.effective_frequency,
                    },
                    reading: entry.reading,
                };
                match entry.layer {
                    UserDictionaryLayer::Frequency => {
                        overlay.insert_loaded_phrase(entry.code, entry.text, Some(layer), None);
                    }
                    UserDictionaryLayer::Permanent => {
                        overlay.insert_loaded_phrase(entry.code, entry.text, None, Some(layer));
                    }
                }
            }
            for row in export.context_bigrams {
                overlay.insert_loaded_bigram(
                    row.previous_word,
                    row.next_word,
                    Counters {
                        frequency: row.frequency,
                        effective_frequency: row.effective_frequency,
                    },
                );
            }
            overlay.rebuild_phrase_indexes();
            overlay
        }

        #[test]
        fn load_overlay_matches_the_export_derived_overlay_across_clamping_and_limits() {
            let db = TempStorageDb::new();
            let limits = StoreLimits {
                max_context_entries: 2,
                ..StoreLimits::DEFAULT
            };
            let over = limits.count_limit + 25;
            let conn = open_connection(&limits, &db.0).unwrap();
            for (code, text, frequency, effective_frequency, source, reading) in [
                ("shu", "数", 3i64, 2.5f64, 1i64, "shu"),
                ("bao", "保底", over, limits.count_limit as f64 + 0.5, 3, ""),
                ("bad", "", 5, 1.0, 2, ""),
            ] {
                conn.execute(
                    "INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![code, text, frequency, effective_frequency, source, reading],
                )
                .unwrap();
            }
            for (code, text, frequency, effective_frequency, reading) in [
                ("jy", "甲乙", 7i64, 9.0f64, "jia yi"),
                ("gao", "高", over, limits.count_limit as f64 + 3.0, ""),
            ] {
                conn.execute(
                    "INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![code, text, frequency, effective_frequency, reading],
                )
                .unwrap();
            }
            for (previous_word, next_word, frequency, effective_frequency) in [
                ("甲", "丙", 7i64, 6.0f64),
                ("乙", "甲", 2, 1.5),
                ("丙", "乙", 3, 2.5),
            ] {
                conn.execute(
                    "INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![previous_word, next_word, frequency, effective_frequency],
                )
                .unwrap();
            }

            let actual = load_overlay(&conn, limits).unwrap();
            let export = parse_user_export(&export_json(&conn, &limits).unwrap()).unwrap();
            let expected = overlay_from_export(export, limits);

            assert_eq!(actual.phrases, expected.phrases);
            assert_eq!(actual.word_unigrams, expected.word_unigrams);
            assert_eq!(actual.total_unigrams, expected.total_unigrams);
            assert_eq!(actual.outgoing, expected.outgoing);
            assert_eq!(actual.bigram_count, expected.bigram_count);
            assert_eq!(actual.learned_word_index, expected.learned_word_index);

            // Readings decode, invalid text is filtered, and counters clamp at the limit.
            assert_eq!(
                actual.phrases["shu"]["数"]
                    .frequency
                    .as_ref()
                    .unwrap()
                    .reading,
                ["shu"]
            );
            assert_eq!(
                actual.phrases["jy"]["甲乙"]
                    .permanent
                    .as_ref()
                    .unwrap()
                    .reading,
                ["jia", "yi"]
            );
            assert!(!actual.phrases.contains_key("bad"));
            let over_frequency = actual.phrases["bao"]["保底"].frequency.as_ref().unwrap();
            assert_eq!(over_frequency.counters.frequency, limits.count_limit);
            assert_eq!(
                over_frequency.counters.effective_frequency,
                limits.count_limit as f64
            );
            assert_eq!(
                actual.phrases["gao"]["高"]
                    .permanent
                    .as_ref()
                    .unwrap()
                    .counters
                    .frequency,
                limits.count_limit
            );

            // Context rows honour the same LIMIT truncation as the export path.
            assert_eq!(actual.frequency_count, limits.max_context_entries);
            assert_eq!(actual.bigram_count, limits.max_context_entries);
            assert!(!actual.word_unigrams.contains_key("甲"));
            assert!(!actual.outgoing.contains_key("乙"));
        }

        #[test]
        fn load_overlay_and_export_reject_unknown_frequency_sources() {
            let db = TempStorageDb::new();
            let limits = StoreLimits::DEFAULT;
            let conn = open_connection(&limits, &db.0).unwrap();
            conn.execute(
                "INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading) \
                 VALUES ('x', '某', 1, 1.0, 9, '')",
                [],
            )
            .unwrap();

            assert_eq!(load_overlay(&conn, limits).unwrap_err().code(), ErrorCode::Io);
            assert_eq!(export_json(&conn, &limits).unwrap_err().code(), ErrorCode::Io);
        }

        #[test]
        fn reopening_drops_overrides_stored_under_a_retired_kind() {
            let db = TempStorageDb::new();
            let limits = StoreLimits::DEFAULT;
            let conn = open_connection(&limits, &db.0).unwrap();
            conn.execute(
                "INSERT INTO user_candidate_override(code, text, kind, weight)                  VALUES ('nihao', '你好', 3, 32768)",
                [],
            )
            .unwrap();

            let reopened = open_connection(&limits, &db.0).unwrap();
            assert_eq!(read_override_page(&reopened, 0, 8).unwrap().total_count, 0);
        }

        #[test]
        fn override_rows_round_trip_through_pages_overlay_export_and_clear() {
            use yivacy_types::ContextScoreSnapshot;

            let db = TempStorageDb::new();
            let limits = StoreLimits::DEFAULT;
            let mut conn = open_connection(&limits, &db.0).unwrap();

            upsert_override(
                &mut conn,
                limits,
                "nihao",
                "你好",
                CandidateOverride::new(CandidateOverrideKind::Pinned),
            )
            .unwrap();
            upsert_override(
                &mut conn,
                limits,
                "nihao",
                "你号",
                CandidateOverride::new(CandidateOverrideKind::Blocked),
            )
            .unwrap();

            let page = read_override_page(&conn, 0, 8).unwrap();
            assert_eq!(page.total_count, 2);
            assert_eq!(page.entries.len(), 2);
            let row = |text: &str| {
                page.entries
                    .iter()
                    .find(|entry| entry.text == text)
                    .unwrap()
                    .clone()
            };
            assert_eq!(row("你好").code, "nihao");
            assert_eq!(row("你好").kind, CandidateOverrideKind::Pinned);
            assert_eq!(row("你好").weight, 0);
            assert_eq!(row("你号").kind, CandidateOverrideKind::Blocked);
            assert_eq!(row("你号").weight, 0);

            // One row per key: re-upserting replaces the stored kind and weight.
            upsert_override(
                &mut conn,
                limits,
                "nihao",
                "你好",
                CandidateOverride::new(CandidateOverrideKind::Blocked),
            )
            .unwrap();
            let replaced = read_override_page(&conn, 0, 8).unwrap();
            assert_eq!(replaced.total_count, 2);
            assert_eq!(replaced.entries.len(), 2);
            let replaced_row = replaced
                .entries
                .iter()
                .find(|entry| entry.text == "你好")
                .unwrap();
            assert_eq!(replaced_row.kind, CandidateOverrideKind::Blocked);
            assert_eq!(replaced_row.weight, 0);

            // A malformed key never reaches the table.
            assert_eq!(
                upsert_override(
                    &mut conn,
                    limits,
                    "",
                    "你好",
                    CandidateOverride::new(CandidateOverrideKind::Blocked)
                )
                .unwrap_err()
                .code(),
                ErrorCode::InvalidInput
            );

            // Export carries the rows and a fresh overlay republishes them.
            let export = parse_user_export(&export_json(&conn, &limits).unwrap()).unwrap();
            assert_eq!(export.overrides.len(), 2);
            let reloaded = load_overlay(&conn, limits).unwrap();
            assert_eq!(
                reloaded.candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );
            assert_eq!(
                reloaded.candidate_override("nihao", "你号"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );

            delete_override(&mut conn, limits, "nihao", "你号").unwrap();
            assert_eq!(read_override_page(&conn, 0, 8).unwrap().total_count, 1);

            clear_user_rows(&mut conn, limits, UserDictionaryClearScope::All).unwrap();
            let cleared = read_override_page(&conn, 0, 8).unwrap();
            assert_eq!(cleared.total_count, 0);
            assert!(cleared.entries.is_empty());
            assert_eq!(load_overlay(&conn, limits).unwrap().candidate_override("nihao", "你好"), None);
        }
    };
    (learning_store) => {
        use yivacy_rules::CandidateOverrideKind;
        yivacy_tests!(support);
        use super::*;
        use crate::data::{
            UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionarySort,
        };
        use crate::policy::StoreLimits;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};
        use yivacy_rules::learning_defaults;
        use yivacy_types::{ErrorCode, LearningSink};

        struct TempDb(std::path::PathBuf);

        impl TempDb {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-user-{label}-{}-{}.db",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                Self(path)
            }

            fn path(&self) -> &std::path::Path {
                &self.0
            }
        }

        impl Drop for TempDb {
            fn drop(&mut self) {
                for ext in ["db", "db-wal", "db-shm"] {
                    let _ = std::fs::remove_file(self.0.with_extension(ext));
                }
            }
        }

        fn plain_event(code: &str, text: &str) -> LearningEvent {
            path_event(code, text, &[])
        }

        #[test]
        fn probation_survives_reload_and_matures_on_frequency_only_commit() {
            let db = TempDb::new("probation");
            let store = LearningStore::open(db.path()).unwrap();
            let mut event = path_event("ci", "词", &[("ci", "词", &["ci"])]);
            event.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(store.record(event));
            store.flush().unwrap();
            drop(store);

            let store = LearningStore::open(db.path()).unwrap();
            let page = |layer| store.dictionary_page(
                layer, 0, 10, UserDictionarySort::Frequency, String::new()
            ).unwrap();
            assert_eq!(page(UserDictionaryLayer::Frequency).total_count, 0);
            assert!(page(UserDictionaryLayer::Permanent).entries[0].probation);
            let before = store.context_score_snapshot().unwrap();
            assert!(before.has_learned_phrase("ci", "词"));
            assert!(!before.is_permanent_phrase("ci", "词"));
            assert_eq!(before.phrase_bonus_q16("ci", "词"), 0);
            assert!(before.learned_word_layer().is_none());
            assert!(store.overlay().word_unigrams.is_empty());

            assert!(store.record(plain_event("ci", "词")));
            store.flush().unwrap();
            let row = &page(UserDictionaryLayer::Permanent).entries[0];
            assert_eq!(row.frequency, Some(2));
            assert!(!row.probation);
            assert_eq!(page(UserDictionaryLayer::Frequency).total_count, 0);
            let after = store.context_score_snapshot().unwrap();
            assert!(after.is_permanent_phrase("ci", "词"));
            assert!(after.phrase_bonus_q16("ci", "词") >= learning_defaults::PERMANENT_PREFERENCE_Q16);
            assert!(after.learned_word_layer().is_some());
            assert_eq!(store.overlay().word_unigrams["词"], 2.0);
        }

        #[test]
        fn decay_deletes_only_cold_probation_rows() {
            let db = TempDb::new("probation-decay");
            let limits = StoreLimits {
                decay_interval_events: 4,
                decay_factor: 0.0001,
                ..StoreLimits::DEFAULT
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();
            for (code, text) in [("a", "甲"), ("b", "乙"), ("b", "乙")] {
                let mut event = plain_event(code, text);
                event.phrase_mode = PhraseLearningMode::PromoteWhenMature;
                assert!(store.record(event));
            }
            assert!(store.record(plain_event("c", "丙")));
            store.flush().unwrap();
            let check = |store: &LearningStore| {
                let snapshot = store.context_score_snapshot().unwrap();
                assert!(!snapshot.has_learned_phrase("a", "甲"));
                assert!(snapshot.is_permanent_phrase("b", "乙"));
                assert_eq!(snapshot.phrase_bonus_q16("b", "乙"), learning_defaults::PERMANENT_PREFERENCE_Q16);
                assert_eq!(store.overlay().word_unigrams["乙"], 0.0);
            };
            check(&store);
            drop(store);
            check(&LearningStore::open(db.path()).unwrap());
        }

        #[test]
        fn full_frequency_table_evicts_one_batch_in_key_order() {
            let db = TempDb::new("frequency-cap");
            let conn = crate::storage::open_connection(&StoreLimits::DEFAULT, db.path()).unwrap();
            conn.execute_batch(
                "WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<65536)
                 INSERT INTO user_entry(code,text,frequency,effective_frequency,source)
                 SELECT printf('%05d', i), '词', 1, 1.0, 1 FROM seq;"
            ).unwrap();
            let store = LearningStore::open(db.path()).unwrap();
            assert!(store.record(plain_event("00001", "词")));
            assert!(store.record(plain_event("new", "新")));
            store.flush().unwrap();
            let overlay = store.overlay();
            assert_eq!(overlay.frequency_count, 65_536 - 3_276 + 1);
            assert_eq!(overlay.frequency("00001", "词"), 2);
            assert_eq!(overlay.frequency("03277", "词"), 0);
            assert_eq!(overlay.frequency("03278", "词"), 1);
            assert_eq!(overlay.word_unigrams["词"], 62_261.0);
            assert_eq!(overlay.total_unigrams, 62_262.0);
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM user_entry", [], |r| r.get(0)).unwrap();
            assert_eq!(count, 62_261);
        }

        #[test]
        fn manual_frequency_insert_evicts_only_on_new_keys() {
            let db = TempDb::new("manual-cap");
            let limits = StoreLimits {
                max_context_entries: 4,
                context_eviction_batch_percent: 50,
                ..StoreLimits::DEFAULT
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();
            let adjust = |code: &str| {
                store.adjust_dictionary_frequency(
                    UserDictionaryLayer::Frequency, code.into(), "词".into(), 1,
                ).unwrap();
            };
            for code in ["a", "b", "c", "d", "a"] {
                adjust(code);
            }
            assert_eq!(store.overlay().frequency_count, 4);
            adjust("e");
            let page = store.dictionary_page(
                UserDictionaryLayer::Frequency, 0, 8, UserDictionarySort::Alphabetical, String::new(),
            ).unwrap();
            assert_eq!(page.total_count, 3);
            assert_eq!(page.entries.iter().map(|row| row.code.as_str()).collect::<Vec<_>>(), ["a", "d", "e"]);
            assert_eq!(store.overlay().word_unigrams["词"], 4.0);
        }

        #[test]
        fn merge_trims_both_tables_before_publishing() {
            let db = TempDb::new("merge-trim");
            let limits = StoreLimits { max_context_entries: 2, ..StoreLimits::DEFAULT };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();
            let mut export = UserDataExport {
                entries: Vec::new(), context_bigrams: Vec::new(), overrides: Vec::new(),
            };
            for (word, frequency, effective_frequency) in [
                ("a", 2, 1.0), ("b", 2, 1.0), ("c", 1, 2.0), ("d", 1, 1.0)
            ] {
                export.entries.push(crate::UserDataEntry {
                    layer: UserDictionaryLayer::Frequency, code: word.into(), text: word.into(),
                    reading: Vec::new(), frequency, effective_frequency, source: Some(CandidateSource::Dictionary),
                });
                export.context_bigrams.push(crate::UserContextBigram {
                    previous_word: word.into(), next_word: "x".into(), frequency, effective_frequency,
                });
            }
            store.merge_json(&serde_json::to_vec(&export).unwrap()).unwrap();
            let overlay = store.overlay();
            assert_eq!(overlay.frequency_count, 2);
            assert_eq!(overlay.bigram_count, 2);
            for word in ["b", "c"] {
                assert!(overlay.word_unigrams.contains_key(word));
                assert!(overlay.outgoing.contains_key(word));
            }
            let conn = rusqlite::Connection::open(db.path()).unwrap();
            for table in ["user_entry", "user_context_bigram"] {
                let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
                assert_eq!(count, 2);
            }
        }

        #[test]
        fn bigram_pages_deletion_and_clear_scopes_are_independent() {
            use UserDictionaryClearScope::{All, ContextBigram, Frequency, Permanent};
            use UserDictionarySort::{Alphabetical, Frequency as ByCount, Insertion};
            let db = TempDb::new("bigram-pages");
            let store = LearningStore::open(db.path()).unwrap();
            for (prev, next) in [("Zoo", "One"), ("Alpha", "Two"), ("Beta", "One"), ("Beta", "One")] {
                let mut event = path_event("x", next, &[("x", next, &[])]);
                event.previous_word = Some(prev.into());
                assert!(store.record(event));
            }
            let mut event = plain_event("p", "永久");
            event.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(store.record(event));
            store.set_override("x".into(), "One".into(), CandidateOverride {
                kind: crate::CandidateOverrideKind::Pinned, weight: 0,
            }).unwrap();
            let page = |sort, search: &str| store.bigram_page(0, 1, sort, search.into()).unwrap();
            assert_eq!(page(Insertion, "").entries[0].previous_word, "Zoo");
            assert_eq!(page(Alphabetical, "").entries[0].previous_word, "Alpha");
            assert_eq!(page(ByCount, "").entries[0].frequency, 2);
            assert_eq!(page(ByCount, "ONE").total_count, 2);
            assert_eq!(page(ByCount, "aLP").total_count, 1);
            assert_eq!(store.bigram_page(1, 1, Alphabetical, String::new()).unwrap().entries[0].previous_word, "Beta");
            assert_eq!(store.delete_bigram("Zoo".into(), "One".into()).unwrap(), 1);
            assert_eq!(store.delete_bigram("Zoo".into(), "One".into()).unwrap(), 0);
            assert!(!store.overlay().outgoing.contains_key("Zoo"));
            let backup = store.export_json().unwrap();
            for (scope, expected) in [
                (Frequency, (0, 1, 2, 1)), (Permanent, (2, 0, 2, 1)),
                (ContextBigram, (2, 1, 0, 1)), (All, (0, 0, 0, 0)),
            ] {
                store.merge_json(&backup).unwrap();
                store.clear_dictionary(scope).unwrap();
                let overlay = store.overlay();
                assert_eq!((overlay.frequency_count, overlay.frequency("p", "永久"),
                    overlay.bigram_count, overlay.overrides.len()), expected);
            }
        }

        #[test]
        fn dictionary_page_orders_by_frequency_insertion_and_code_and_filters_by_search() {
            let db = TempDb::new("page-order");
            let store = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();

            // Inserted out of code order with distinct counts, so all three orderings
            // stay distinguishable.
            for (code, text, times) in [("zhi", "值", 3), ("a", "啊", 1), ("mu", "木", 2)] {
                for _ in 0..times {
                    assert!(store.record(plain_event(code, text)));
                }
            }
            store.flush().unwrap();

            let texts = |sort: UserDictionarySort, search: &str| {
                store
                    .dictionary_page(
                        UserDictionaryLayer::Frequency,
                        0,
                        8,
                        sort,
                        search.to_owned(),
                    )
                    .unwrap()
                    .entries
                    .iter()
                    .map(|row| row.text.clone())
                    .collect::<Vec<_>>()
            };

            assert_eq!(
                texts(UserDictionarySort::Alphabetical, ""),
                ["啊", "木", "值"]
            );
            assert_eq!(texts(UserDictionarySort::Frequency, ""), ["值", "木", "啊"]);
            assert_eq!(texts(UserDictionarySort::Insertion, ""), ["值", "啊", "木"]);

            // Search matches text and code, case-insensitively, and trims the needle.
            let filtered = store
                .dictionary_page(
                    UserDictionaryLayer::Frequency,
                    0,
                    8,
                    UserDictionarySort::Alphabetical,
                    "木".to_owned(),
                )
                .unwrap();
            assert_eq!(filtered.total_count, 1);
            assert_eq!(filtered.entries[0].text, "木");
            assert_eq!(texts(UserDictionarySort::Alphabetical, "ZHI"), ["值"]);
            assert_eq!(texts(UserDictionarySort::Alphabetical, "  mu  "), ["木"]);

            let empty = store
                .dictionary_page(
                    UserDictionaryLayer::Frequency,
                    0,
                    8,
                    UserDictionarySort::Alphabetical,
                    "没有这个词".to_owned(),
                )
                .unwrap();
            assert_eq!(empty.total_count, 0);
            assert!(empty.entries.is_empty());
        }

        #[test]
        fn dictionary_import_rolls_back_rows_and_snapshot_on_database_failure() {
            use yivacy_rules::{UserDictionaryImportBatch, UserDictionaryTransferRow};

            let db = TempDb::new("import-rollback");
            let store = LearningStore::open(db.path()).unwrap();
            let connection = crate::storage::open_connection(&StoreLimits::DEFAULT, db.path()).unwrap();
            connection.execute_batch(
                "CREATE TRIGGER reject_phrase BEFORE INSERT ON user_permanent_entry \
                 WHEN NEW.text = '失败' BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            ).unwrap();
            let row = |text: &str, code: &str, reading: &[&str]| UserDictionaryTransferRow {
                text: text.into(),
                code: code.into(),
                reading: reading.iter().map(|token| (*token).into()).collect(),
                weight: 5,
            };
            let batch = UserDictionaryImportBatch {
                entries: vec![
                    row("已有词", "yiyouci", &["yi", "you", "ci"]),
                    row("成功", "chenggong", &["cheng", "gong"]),
                    row("失败", "shibai", &["shi", "bai"]),
                ],
                unsupported: 0,
            };
            let bytes = serde_json::to_vec(&batch).unwrap();
            let in_dictionary = |code: &str, text: &str| (code, text) == ("yiyouci", "已有词");
            assert!(store.import_permanent_dictionary(&bytes, in_dictionary).is_err());
            assert_eq!(store.export_permanent_dictionary().unwrap(), b"[]");
            assert_eq!(store.dictionary_page(UserDictionaryLayer::Frequency, 0, 1, UserDictionarySort::Alphabetical, String::new()).unwrap().total_count, 0);
            assert!(!store.context_score_snapshot().unwrap().is_permanent_phrase("chenggong", "成功"));

            connection.execute_batch("DROP TRIGGER reject_phrase;").unwrap();
            let report = store.import_permanent_dictionary(&bytes, in_dictionary).unwrap();
            assert_eq!(report.added, 2);
            assert_eq!(report.frequency_updates, 1);
            let frequency = store.dictionary_page(UserDictionaryLayer::Frequency, 0, 1, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(frequency.entries[0].frequency, Some(5));
            assert!(store.context_score_snapshot().unwrap().phrase_bonus_q16("yiyouci", "已有词") > 0);
            assert!(store.context_score_snapshot().unwrap().is_permanent_phrase("chenggong", "成功"));
        }

        fn fast_retry_limits() -> StoreLimits {
            StoreLimits {
                retry_initial_ms: 5,
                retry_max_ms: 15,
                max_pending_events: 16,
                event_publication_batch: 4,
                ..StoreLimits::DEFAULT
            }
        }

        #[test]
        fn persisted_entries_authoritative_readings_and_limits_survive_restart() {
            let db = TempDb::new("persist");
            let limits = StoreLimits {
                count_limit: 3,
                ..fast_retry_limits()
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();

            // Oversized text is rejected without affecting stats.
            assert!(!store.record(plain_event("ci", &"字".repeat(257))));

            let mut phrase = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            phrase.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            phrase.source = CandidateSource::Generated;
            for _ in 0..5 {
                assert!(store.record(phrase.clone()));
            }
            store.flush().unwrap();

            let snap = store.context_score_snapshot().unwrap();
            assert!(snap.is_permanent_phrase("jiayi", "甲乙"));
            assert!(
                snap.phrase_bonus_q16("jiayi", "甲乙")
                    > learning_defaults::PERMANENT_PREFERENCE_Q16
            );
            assert_eq!(store.overlay().frequency("jiayi", "甲乙"), 3);
            let freq_page = store.dictionary_page(UserDictionaryLayer::Frequency, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            // Each token of the multi-token phrase also keeps its own frequency row.
            assert_eq!(freq_page.total_count, 2);
            assert!(freq_page.entries.iter().any(|entry| entry.text == "甲" && entry.frequency == Some(3)));
            assert!(freq_page.entries.iter().any(|entry| entry.text == "乙" && entry.frequency == Some(3)));
            let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
            let permanent_export = export
                .entries
                .iter()
                .find(|entry| entry.layer == UserDictionaryLayer::Permanent && entry.text == "甲乙")
                .expect("the promoted phrase keeps its permanent row");
            assert_eq!(permanent_export.reading, ["jia", "yi"]);
            assert_eq!(permanent_export.frequency, 3);
            drop(store);

            // Reopening with tighter count_limit clamps loaded overlay and preserves data.
            let tighter = StoreLimits {
                count_limit: 1,
                ..fast_retry_limits()
            };
            let reopened = LearningStore::open_with_limits(db.path(), tighter).unwrap();
            assert_eq!(reopened.overlay().frequency("jiayi", "甲乙"), 1);
            let page = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(page.total_count, 1);
            assert_eq!(page.entries[0].frequency, Some(3));
            let count_only = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 0, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(count_only.total_count, 1);
            assert!(count_only.entries.is_empty());
            drop(reopened);

            // Follow-up FrequencyOnly commit increments permanent frequency, keeps the
            // phrase out of user_entry, and only bumps the token rows,
            // and clearing Frequency preserves permanent frequency.
            let reopened = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            let mut follow_up = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            follow_up.phrase_mode = PhraseLearningMode::FrequencyOnly;
            assert!(reopened.record(follow_up));
            assert!(reopened.record(plain_event("shu", "数")));
            reopened.flush().unwrap();
            let page = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(page.entries[0].frequency, Some(4));
            assert_eq!(reopened.dictionary_page(UserDictionaryLayer::Frequency, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap().total_count, 3);
            reopened.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert_eq!(reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap().entries[0].frequency, Some(4));
        }

        #[test]
        fn candidate_overrides_persist_and_publish_through_the_store() {
            let db = TempDb::new("override");
            let store = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            assert!(!store.context_score_snapshot().unwrap().has_ranking_data());

            store
                .set_override(
                    "nihao".into(),
                    "你好".into(),
                    CandidateOverride::new(CandidateOverrideKind::Pinned),
                )
                .unwrap();
            store
                .set_override(
                    "shijie".into(),
                    "世界".into(),
                    CandidateOverride::new(CandidateOverrideKind::Blocked),
                )
                .unwrap();

            let snapshot = store.context_score_snapshot().unwrap();
            assert!(snapshot.has_ranking_data());
            assert_eq!(
                snapshot.candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Pinned))
            );
            assert_eq!(
                snapshot.candidate_override("shijie", "世界"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );

            let page = store.override_page(0, 8).unwrap();
            assert_eq!(page.total_count, 2);
            assert_eq!(
                page.entries.iter().map(|row| row.code.as_str()).collect::<Vec<_>>(),
                ["nihao", "shijie"]
            );
            let count_only = store.override_page(0, 0).unwrap();
            assert_eq!(count_only.total_count, 2);
            assert!(count_only.entries.is_empty());

            // Re-writing a key keeps one row and republishes the new kind.
            store
                .set_override(
                    "nihao".into(),
                    "你好".into(),
                    CandidateOverride::new(CandidateOverrideKind::Blocked),
                )
                .unwrap();
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 2);
            assert_eq!(
                store
                    .context_score_snapshot()
                    .unwrap()
                    .candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Blocked))
            );

            // The sink writes the same rows with the fixed tier of its kind.
            store
                .set_candidate_override(
                    "nihao",
                    "你好",
                    CandidateOverride::new(CandidateOverrideKind::Pinned),
                )
                .unwrap();
            assert_eq!(
                store
                    .context_score_snapshot()
                    .unwrap()
                    .candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Pinned))
            );

            // A malformed key is rejected without mutating state.
            assert_eq!(
                store
                    .set_override(
                        String::new(),
                        "你好".into(),
                        CandidateOverride::new(CandidateOverrideKind::Pinned)
                    )
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );

            store.clear_override("nihao".into(), "你好".into()).unwrap();
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 1);
            store.clear_all_overrides().unwrap();
            assert!(store.override_page(0, 8).unwrap().entries.is_empty());
            assert!(!store.context_score_snapshot().unwrap().has_ranking_data());

            let mut permanent = plain_event("perm", "永久");
            permanent.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(store.record(permanent.clone()));
            assert!(store.record(permanent));
            store.flush().unwrap();
            assert_eq!(store.delete_user_entry("perm", "永久").unwrap(), 1);
            assert_eq!(store.delete_user_entry("perm", "永久").unwrap(), 0);
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("perm", "永久"));
        }

        #[test]
        fn dictionary_deletion_preserves_the_other_layer_and_persists() {
            for layer in [UserDictionaryLayer::Permanent, UserDictionaryLayer::Frequency] {
                let db = TempDb::new("layer-delete");
                let store = LearningStore::open(db.path()).unwrap();
                let bytes = r#"{"entries":[{"code":"nihao","text":"你好","reading":["ni","hao"],"weight":3}],"unsupported":0}"#.as_bytes();
                store.import_permanent_dictionary(bytes, |_, _| false).unwrap();
                store.import_permanent_dictionary(bytes, |_, _| true).unwrap();
                let before: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
                assert_eq!(before.entries.len(), 2);
                let remaining: Vec<_> = before.entries.into_iter().filter(|entry| entry.layer != layer).collect();

                assert_eq!(store.delete_dictionary_entry(layer, "nihao".into(), "你好".into()).unwrap(), 1);
                assert_eq!(store.delete_dictionary_entry(layer, "nihao".into(), "你好".into()).unwrap(), 0);
                let after: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
                assert_eq!(after.entries, remaining);
                let snapshot = store.context_score_snapshot().unwrap();
                assert!(snapshot.has_learned_phrase("nihao", "你好"));
                assert_eq!(snapshot.is_permanent_phrase("nihao", "你好"), layer == UserDictionaryLayer::Frequency);
                drop(store);

                let reopened = LearningStore::open(db.path()).unwrap();
                let persisted: UserDataExport = serde_json::from_slice(&reopened.export_json().unwrap()).unwrap();
                assert_eq!(persisted.entries, remaining);
            }
        }

        #[test]
        fn dictionary_management_and_snapshots_stay_consistent_and_reject_bad_imports() {
            let db = TempDb::new("mgmt");
            let store = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            let initial_snap = store.context_score_snapshot().unwrap();
            assert!(!initial_snap.has_ranking_data());
            assert!(Arc::ptr_eq(&initial_snap, &store.context_score_snapshot().unwrap()));

            let mut perm = plain_event("perm", "永久");
            perm.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(store.record(plain_event("shu", "数")));
            assert!(store.record(perm.clone()));
            assert!(store.record(perm));
            store.flush().unwrap();

            let after_record = store.context_score_snapshot().unwrap();
            assert!(!Arc::ptr_eq(&initial_snap, &after_record));
            assert!(after_record.is_permanent_phrase("perm", "永久"));

            let mut ctx_only = path_event(
                "cw",
                "词尾",
                &[("c", "词", &["ci"]), ("w", "尾", &["wei"])],
            );
            ctx_only.phrase_mode = PhraseLearningMode::ContextOnly;
            ctx_only.previous_word = Some("数".to_owned());
            assert!(store.record(ctx_only));
            store.flush().unwrap();
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("ciwei", "词尾"));
            assert!(store
                .context_score_snapshot()
                .unwrap()
                .score_q16("数", "词")
                > 0);

            // Malformed merge JSON (unknown field) fails cleanly without mutating state.
            let bad_json = r#"{"entries":[{"layer":"frequency","code":"ci","text":"词","reading":[],"frequency":1,"effective_frequency":1.0,"source":"dictionary","extra":1}],"context_bigrams":[],"overrides":[]}"#.as_bytes();
            assert_eq!(store.merge_json(bad_json).unwrap_err().code(), ErrorCode::Parse);
            assert_eq!(store.overlay().frequency("shu", "数"), 1);

            assert_eq!(store.delete_dictionary_entry(UserDictionaryLayer::Permanent, "perm".into(), "永久".into()).unwrap(), 1);
            assert_eq!(store.delete_dictionary_entry(UserDictionaryLayer::Permanent, "perm".into(), "永久".into()).unwrap(), 0);
            assert!(!store.context_score_snapshot().unwrap().is_permanent_phrase("perm", "永久"));
            assert_eq!(store.overlay().frequency("shu", "数"), 1);

            store.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert_eq!(store.overlay().frequency("shu", "数"), 0);

            store.clear_dictionary(UserDictionaryClearScope::All).unwrap();
            assert!(!store.context_score_snapshot().unwrap().has_ranking_data());
        }

        #[test]
        fn transient_sqlite_write_failure_retries_in_fifo_order_and_respects_queue_bound() {
            let db = TempDb::new("retry");
            let limits = fast_retry_limits();
            let store = Arc::new(LearningStore::open_with_limits(db.path(), limits).unwrap());
            let conn = rusqlite::Connection::open(db.path()).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER reject_writes BEFORE INSERT ON user_entry \
                 BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
            )
            .unwrap();

            let texts = ["甲", "乙", "丙"];
            for t in texts {
                assert!(store.record(plain_event("shu", t)));
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while store.is_available() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!store.is_available());
            assert_eq!(store.stats().pending, texts.len() as u64);

            // Control commands immediately surface Io while events remain blocked.
            let (tx, rx) = mpsc::channel();
            let s = Arc::clone(&store);
            std::thread::spawn(move || tx.send(s.flush()).unwrap());
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(200)).unwrap().unwrap_err().code(),
                ErrorCode::Io
            );

            // Admission stays strictly bounded at max_pending_events.
            for _ in texts.len()..limits.max_pending_events - 1 {
                assert!(store.record(plain_event("shu", "丁")));
            }
            let mut last_jia = plain_event("shu", "甲");
            last_jia.source = CandidateSource::Fallback;
            assert!(store.record(last_jia));
            assert!(!store.record(plain_event("shu", "溢出")));

            // Dropping the blocker drains queued retries in FIFO order.
            conn.execute_batch("DROP TRIGGER reject_writes;").unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while store.stats().pending != 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            store.flush().unwrap();
            assert!(store.is_available());
            assert_eq!(store.stats().persisted, limits.max_pending_events as u64);

            let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
            let jia = export.entries.iter().find(|e| e.text == "甲").unwrap();
            assert_eq!(jia.frequency, 2);
            assert_eq!(jia.source, Some(CandidateSource::Fallback));
        }

        #[test]
        fn failed_merge_transaction_rolls_back_both_database_and_overlay() {
            let db = TempDb::new("merge-rollback");
            let store = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            assert!(store.record(plain_event("shu", "数")));
            store.flush().unwrap();
            let before = store.export_json().unwrap();

            let conn = rusqlite::Connection::open(db.path()).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER reject_merge BEFORE INSERT ON user_entry \
                 BEGIN SELECT RAISE(ABORT, 'abort merge'); END;",
            )
            .unwrap();
            let mut incoming: UserDataExport = serde_json::from_slice(&before).unwrap();
            incoming.entries[0].frequency = 99;
            assert!(store.merge_json(&serde_json::to_vec(&incoming).unwrap()).is_err());
            assert_eq!(store.export_json().unwrap(), before);
            conn.execute_batch("DROP TRIGGER reject_merge;").unwrap();
        }

        #[test]
        fn exported_backups_merge_back_into_an_empty_store() {
            let source_db = TempDb::new("roundtrip-source");
            let source =
                LearningStore::open_with_limits(source_db.path(), fast_retry_limits()).unwrap();
            assert!(source.record(plain_event("nihao", "你好")));
            let mut permanent = plain_event("perm", "永久");
            permanent.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(source.record(permanent.clone()));
            assert!(source.record(permanent));
            source
                .set_override(
                    "nihao".into(),
                    "你好".into(),
                    CandidateOverride::new(CandidateOverrideKind::Pinned),
                )
                .unwrap();
            source.flush().unwrap();
            let backup = source.export_json().unwrap();

            let target_db = TempDb::new("roundtrip-target");
            let target =
                LearningStore::open_with_limits(target_db.path(), fast_retry_limits()).unwrap();
            target.merge_json(&backup).unwrap();
            target.flush().unwrap();

            let snapshot = target.context_score_snapshot().unwrap();
            assert!(snapshot.has_learned_phrase("nihao", "你好"));
            assert!(snapshot.is_permanent_phrase("perm", "永久"));
            assert_eq!(
                snapshot.candidate_override("nihao", "你好"),
                Some(CandidateOverride::new(CandidateOverrideKind::Pinned))
            );
        }

        #[test]
        fn space_separated_readings_batched_commits_and_context_limits_remain_consistent() {
            let db = TempDb::new("batch-context");
            let limits = StoreLimits {
                max_context_entries: 2,
                event_publication_batch: 4,
                ..fast_retry_limits()
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();

            // Non-empty authoritative reading persists space-separated and survives empty-reading upserts.
            let mut with_reading = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            with_reading.phrase_mode = PhraseLearningMode::PromoteWhenMature;
            assert!(store.record(with_reading));
            let mut empty_reading = plain_event("jiayi", "甲乙");
            empty_reading.token_path = vec![
                LearningToken { code: "p".into(), text: "丙".into(), reading: Vec::new() },
                LearningToken { code: "d".into(), text: "丁".into(), reading: Vec::new() },
            ];
            assert!(store.record(empty_reading));
            assert!(store.record(path_event("ab", "戊己", &[("a", "戊", &["a"]), ("b", "己", &["b"])])));
            store.flush().unwrap();

            let conn = rusqlite::Connection::open(db.path()).unwrap();
            let stored_reading: String = conn
                .query_row(
                    "SELECT reading FROM user_permanent_entry WHERE code = 'jiayi' AND text = '甲乙'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(stored_reading, "jia yi");

            let entry_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_entry", [], |row| row.get(0))
                .unwrap();
            let bigram_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_context_bigram", [], |row| row.get(0))
                .unwrap();
            assert_eq!(entry_count, 2);
            assert_eq!(bigram_count, 2);

            // Frequency rows can be admitted again after clearing the layer.
            store.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert!(store.record(path_event("xy", "新词", &[("x", "新", &["xin"]), ("y", "词", &["ci"])])));
            store.flush().unwrap();
            let post_clear_entries: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_entry", [], |row| row.get(0))
                .unwrap();
            assert_eq!(post_clear_entries, 2);
        }

        #[test]
        fn periodic_decay_reduces_stale_entries_and_persists_across_reload() {
            let db = TempDb::new("decay");
            let limits = StoreLimits {
                decay_interval_events: 4,
                decay_factor: 0.25,
                min_effective_frequency: 0.2,
                ..fast_retry_limits()
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();

            let old_ev = path_event("lao", "老词", &[("l", "老", &["lao"]), ("c", "词", &["ci"])]);
            let new_ev = path_event("xin", "新词", &[("x", "新", &["xin"]), ("c", "语", &["yu"])]);

            // 3 events for "老词" (events_since_decay = 3), then 1st event for "新词" triggers
            // decay BEFORE recording "新词": "老词" decays 3.0 -> 0.75, "新词" gets 1.0.
            for _ in 0..3 {
                assert!(store.record(old_ev.clone()));
            }
            assert!(store.record(new_ev.clone()));
            store.flush().unwrap();

            {
                let overlay = store.overlay();
                assert_eq!(overlay.frequency("laoci", "老词"), 3);
                assert!((overlay.ranked_frequency("laoci", "老词") - 0.75).abs() < 1e-12);
                assert_eq!(overlay.frequency("xinyu", "新词"), 1);
                assert!((overlay.ranked_frequency("xinyu", "新词") - 1.0).abs() < 1e-12);
                let snap = store.context_score_snapshot().unwrap();
                assert!(snap.phrase_bonus_q16("xinyu", "新词") > snap.phrase_bonus_q16("laoci", "老词"));
                assert!(snap.phrase_bonus_q16("xin", "新") > snap.phrase_bonus_q16("lao", "老"));
            }

            // 4 more events for "新词" trigger a second decay: "老词" decays 0.75 * 0.25 = 0.1875 < 0.2 -> 0.0.
            for _ in 0..4 {
                assert!(store.record(new_ev.clone()));
            }
            store.flush().unwrap();

            let expected_new_eff = 4.0 * 0.25 + 1.0;
            {
                let overlay = store.overlay();
                assert!((overlay.ranked_frequency("laoci", "老词") - 0.0).abs() < 1e-12);
                assert!((overlay.ranked_frequency("xinyu", "新词") - expected_new_eff).abs() < 1e-12);
                assert_eq!(overlay.context_score_snapshot().phrase_bonus_q16("lao", "老"), 0);
                assert!((overlay.outgoing["老"].count - 0.0).abs() < 1e-12);
                assert!(
                    (overlay.outgoing["老"].transitions["词"].effective_frequency - 0.0).abs()
                        < 1e-12
                );
                assert!(overlay.score_q16("新", "语") > 0);
            }
            drop(store);

            let reopened = LearningStore::open_with_limits(db.path(), limits).unwrap();
            let overlay = reopened.overlay();
            assert_eq!(overlay.frequency("laoci", "老词"), 3);
            assert!((overlay.ranked_frequency("laoci", "老词") - 0.0).abs() < 1e-12);
            assert_eq!(overlay.frequency("xinyu", "新词"), 5);
            assert!((overlay.ranked_frequency("xinyu", "新词") - expected_new_eff).abs() < 1e-12);
            assert_eq!(overlay.word_unigrams["老"], 0.0);
            assert_eq!(overlay.word_unigrams["新"], expected_new_eff);
            assert!(overlay.score_q16("新", "语") > 0);
        }

        #[test]
        fn context_capacity_eviction_removes_coldest_entries_and_persists_across_reload() {
            let db = TempDb::new("eviction");
            let limits = StoreLimits {
                max_context_entries: 4,
                context_eviction_batch_percent: 50,
                decay_interval_events: 0,
                ..fast_retry_limits()
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();

            let mut ab = path_event("ab", "甲乙", &[("a", "甲", &["jia"]), ("b", "乙", &["yi"])]);
            ab.phrase_mode = PhraseLearningMode::ContextOnly;
            for _ in 0..3 {
                assert!(store.record(ab.clone()));
            }
            let mut cd = path_event("cd", "丙丁", &[("c", "丙", &["bing"]), ("d", "丁", &["ding"])]);
            cd.phrase_mode = PhraseLearningMode::ContextOnly;
            assert!(store.record(cd));

            let mut ac = path_event("c", "丙", &[("c", "丙", &["bing"])]);
            ac.phrase_mode = PhraseLearningMode::ContextOnly;
            ac.previous_word = Some("甲".to_owned());
            for _ in 0..2 {
                assert!(store.record(ac.clone()));
            }

            let mut bd = path_event("d", "丁", &[("d", "丁", &["ding"])]);
            bd.phrase_mode = PhraseLearningMode::ContextOnly;
            bd.previous_word = Some("乙".to_owned());
            assert!(store.record(bd));

            let mut ef = path_event("ef", "戊己", &[("e", "戊", &["wu"]), ("f", "己", &["ji"])]);
            ef.phrase_mode = PhraseLearningMode::ContextOnly;
            assert!(store.record(ef));
            store.flush().unwrap();

            let assert_state = |overlay: &UserOverlay| {
                assert_eq!(overlay.word_unigrams.len(), 4);
                assert!(overlay.word_unigrams.contains_key("甲"));
                assert!(overlay.word_unigrams.contains_key("乙"));
                assert!(overlay.word_unigrams.contains_key("戊"));
                assert!(overlay.word_unigrams.contains_key("己"));
                assert!(!overlay.word_unigrams.contains_key("丙"));
                assert!(!overlay.word_unigrams.contains_key("丁"));
                assert!((overlay.total_unigrams - 8.0).abs() < 1e-12);

                assert_eq!(overlay.bigram_count, 3);
                assert!(overlay.outgoing["甲"].transitions.contains_key("乙"));
                assert!(overlay.outgoing["甲"].transitions.contains_key("丙"));
                assert!((overlay.outgoing["甲"].count - 5.0).abs() < 1e-12);
                assert!(overlay.outgoing["戊"].transitions.contains_key("己"));
                assert!((overlay.outgoing["戊"].count - 1.0).abs() < 1e-12);
                assert!(!overlay.outgoing.contains_key("丙"));
                assert!(!overlay.outgoing.contains_key("乙"));
            };

            assert_state(&store.overlay());
            drop(store);

            let reopened = LearningStore::open_with_limits(db.path(), limits).unwrap();
            assert_state(&reopened.overlay());
        }
    };
}
