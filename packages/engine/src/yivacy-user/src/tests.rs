macro_rules! yivacy_tests {
    (support) => {
        use yivacy_types::{CandidateSource, LearningEvent, LearningToken};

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
                permanent: false,
            }
        }
    };
    (overlay) => {
        yivacy_tests!(support);
        use super::*;
        use crate::policy::{preference_q16, Counters};
        use yivacy_rules::learning_defaults;
        use yivacy_types::{ContextScoreSnapshot, LearningSelectionSignal};

        fn reference_score_q16(
            overlay: &UserOverlay,
            snapshot: &UserContextSnapshot,
            previous: &str,
            next: &str,
        ) -> i32 {
            if previous.is_empty() {
                return 0;
            }
            let outgoing: f64 = overlay
                .context_bigrams
                .iter()
                .filter(|((p, _), _)| p == previous)
                .map(|(_, c)| c.effective_frequency)
                .sum();
            if !overlay
                .context_bigrams
                .keys()
                .any(|(p, _)| p == previous)
            {
                return 0;
            }
            let vocab = snapshot.vocabulary_len.max(1) as f64;
            let transition = overlay
                .context_bigrams
                .get(&(previous.to_owned(), next.to_owned()))
                .map_or(0.0, |c| c.effective_frequency);
            let unigram = snapshot.unigram_count(next).unwrap_or(0.0);
            let p_cond = (transition + 1.0) / (outgoing + vocab);
            let p_uni = (unigram + 1.0) / (snapshot.total_unigrams + vocab);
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

            // Partial-selection commits enter the frequency layer first and promote to
            // permanent_entries once frequency reaches 2 (for phrases <= 6 chars).
            let mut perm = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            perm.permanent = true;
            overlay.increment(&perm);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 1);
            assert!(overlay.counts.contains_key(&("jiayi".into(), "甲乙".into())));
            assert!(!overlay
                .permanent_entries
                .contains_key(&("jiayi".into(), "甲乙".into())));

            overlay.increment(&perm);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 2);
            assert!(!overlay.counts.contains_key(&("jiayi".into(), "甲乙".into())));
            assert!(overlay
                .permanent_entries
                .contains_key(&("jiayi".into(), "甲乙".into())));

            // Longer partial-selection phrases (> 6 chars) stay in frequency layer.
            let mut long_perm = path_event("cjm", "七个字以上长句", &[]);
            long_perm.permanent = true;
            overlay.increment(&long_perm);
            overlay.increment(&long_perm);
            assert_eq!(overlay.frequency("cjm", "七个字以上长句"), 2);
            assert!(overlay.counts.contains_key(&("cjm".into(), "七个字以上长句".into())));
            assert!(!overlay
                .permanent_entries
                .contains_key(&("cjm".into(), "七个字以上长句".into())));

            let mut follow_up = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            follow_up.permanent = false;
            overlay.increment(&follow_up);
            assert_eq!(overlay.frequency("jiayi", "甲乙"), 3);
            assert!(!overlay.counts.contains_key(&("jiayi".into(), "甲乙".into())));

            // Zero-effective permanent entries still honor permanent_preference_q16 floor.
            overlay.permanent_entries.insert(
                ("baodi".into(), "保底".into()),
                PermanentOverlayEntry {
                    counters: Counters {
                        frequency: 0,
                        effective_frequency: 0.0,
                    },
                    reading: vec!["bao".into(), "di".into()],
                },
            );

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

            // Incremental apply_events matches full context_snapshot() across mixed batches.
            let mut inc_overlay = UserOverlay::default();
            let base_snapshot = inc_overlay.context_snapshot();
            let batch1 = [
                path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]),
                path_event("shu", "数", &[]),
            ];
            for e in &batch1 {
                inc_overlay.increment(e);
            }
            let inc_snapshot = base_snapshot.apply_events(&inc_overlay, &batch1);
            assert!(Arc::ptr_eq(&inc_snapshot.base, &base_snapshot.base));
            let mut batch2 = [path_event(
                "jy",
                "甲乙",
                &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])],
            )];
            batch2[0].permanent = true;
            inc_overlay.increment(&batch2[0]);
            let mut inc_snapshot = inc_snapshot.apply_events(&inc_overlay, &batch2);
            assert!(Arc::ptr_eq(&inc_snapshot.base, &base_snapshot.base));
            let rebuilt = inc_overlay.context_snapshot();
            assert_eq!(inc_snapshot.total_unigrams, rebuilt.total_unigrams);
            assert_eq!(inc_snapshot.vocabulary_len, rebuilt.vocabulary_len);
            assert_eq!(
                inc_snapshot.max_word_preference_q16,
                rebuilt.max_word_preference_q16
            );
            assert_eq!(inc_snapshot.score_q16("甲", "乙"), rebuilt.score_q16("甲", "乙"));
            assert_eq!(inc_snapshot.word_preference_q16("甲"), rebuilt.word_preference_q16("甲"));
            assert_eq!(
                inc_snapshot.phrase_bonus_q16("jiayi", "甲乙"),
                rebuilt.phrase_bonus_q16("jiayi", "甲乙")
            );
            assert!(inc_snapshot.is_permanent_phrase("jiayi", "甲乙"));
            assert_eq!(
                inc_snapshot.prefix_user_score_upper_bound_q16(&["甲".into()], "j", 20),
                rebuilt.prefix_user_score_upper_bound_q16(&["甲".into()], "j", 20)
            );

            // Crossing DELTA_COMPACTION_THRESHOLD compacts the delta into a fresh base.
            for idx in 0..DELTA_COMPACTION_THRESHOLD {
                let code = format!("c{idx:03}");
                let text = format!("词{idx:03}");
                let ev = [path_event(&code, &text, &[])];
                inc_overlay.increment(&ev[0]);
                inc_snapshot = inc_snapshot.apply_events(&inc_overlay, &ev);
            }
            assert!(!Arc::ptr_eq(&inc_snapshot.base, &base_snapshot.base));
            assert!(inc_snapshot.delta.learned_word_index.is_empty());

            overlay.clear();
            assert!(!overlay.context_score_snapshot().has_ranking_data());
            assert!(snapshot.has_ranking_data());
        }

        #[test]
        fn published_event_batch_mutates_delta_in_place_when_unshared_and_clones_when_held() {
            use crate::overlay::PublishedContextSnapshot;
            use crate::writer::publish_event_batch;
            use std::sync::RwLock;

            let mut overlay = UserOverlay::default();
            let ev1 = path_event("ni", "你", &[("ni", "ni", &["ni"])]);
            overlay.increment(&ev1);
            let published: PublishedContextSnapshot =
                Arc::new(RwLock::new(Arc::new(overlay.context_snapshot())));

            // When no reader holds a snapshot Arc, apply_prepared_in_place reuses the delta Arc.
            let initial_delta_ptr = Arc::as_ptr(&published.read().unwrap().delta);
            let ev2 = path_event("hao", "好", &[("hao", "好", &["hao"])]);
            overlay.increment(&ev2);
            publish_event_batch(&overlay, &published, &[ev2]);
            let after_unshared_ptr = Arc::as_ptr(&published.read().unwrap().delta);
            assert_eq!(initial_delta_ptr, after_unshared_ptr);

            // When a reader holds a snapshot Arc, CoW clones delta and leaves the held snapshot untouched.
            let held = Arc::clone(&published.read().unwrap());
            let ev3 = path_event("ma", "吗", &[("ma", "吗", &["ma"])]);
            overlay.increment(&ev3);
            publish_event_batch(&overlay, &published, &[ev3]);
            let after_shared = Arc::clone(&published.read().unwrap());
            assert!(!Arc::ptr_eq(&held.delta, &after_shared.delta));
            assert!(Arc::ptr_eq(&held.base, &after_shared.base));
            assert_eq!(held.word_preference_q16("吗"), 0);
            assert!(after_shared.word_preference_q16("吗") > 0);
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

            let ni_node = index.child(index.root(), "ni").unwrap();
            let ni_group_idx = index.group_index(ni_node).unwrap();
            let ni_bucket = index.group(ni_group_idx).unwrap();
            let ni_texts: Vec<_> = ni_bucket.words.iter().map(|w| w.text.as_str()).collect();
            assert_eq!(ni_texts, ["妮", "泥", "你"]);
            assert_eq!(index.subtree_max_preference_q16(ni_node), 20);
            assert!(index.group(999).is_none());

            index.upsert(word("nihao", "您好", &["ni", "hao"], 45, true));
            assert_eq!(index.subtree_max_preference_q16(ni_node), 45);

            assert!(index.is_permanent_phrase("nihao", "你好"));
            assert!(index.is_permanent_phrase("legacy", "旧词"));
            assert!(index.is_permanent_phrase("ci", &max_text));
            assert!(!index.is_permanent_phrase("ci", &oversized_text));
            assert!(!index.is_permanent_phrase("", "空码"));
        }

        #[test]
        fn precomputed_context_scores_and_prefix_upper_bounds_remain_exact() {
            let mut overlay = UserOverlay::default();
            overlay.context_bigrams.extend([
                (("甲".into(), "乙".into()), Counters { frequency: 7, effective_frequency: 7.0 }),
                (("甲".into(), "丙".into()), Counters { frequency: 3, effective_frequency: 3.0 }),
                (("乙".into(), "甲".into()), Counters { frequency: 4, effective_frequency: 4.0 }),
            ]);
            overlay.context_unigrams.extend([
                ("甲".into(), Counters { frequency: 6, effective_frequency: 6.0 }),
                ("已知".into(), Counters { frequency: 3, effective_frequency: 3.0 }),
            ]);
            let snapshot = overlay.context_snapshot();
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
                    snapshot.score_q16(prev, next),
                    reference_score_q16(&overlay, &snapshot, prev, next),
                    "({prev}, {next})"
                );
            }
            assert_eq!(
                snapshot.score_q16("甲", "未见"),
                context_score_q16_from_counts(
                    0.0,
                    snapshot.base.outgoing["甲"].count,
                    0.0,
                    snapshot.vocabulary_len.max(1) as f64,
                    snapshot.total_unigrams,
                )
            );

            let mut phrase_overlay = UserOverlay::default();
            let phrase = path_event("zhongguo", "中国", &[("zhong", "中", &[]), ("guo", "国", &[])]);
            for _ in 0..8 {
                phrase_overlay.increment(&phrase);
            }
            phrase_overlay.increment(&path_event("shuzi", "数字", &[("shu", "数", &[]), ("zi", "字", &[])]));
            let snap = phrase_overlay.context_snapshot();
            for history in [vec![], vec!["中".into()], vec!["陌生".into()]] {
                for prefix in ["zh", "gu", "sh", "x"] {
                    for weight in [0, 20, 50] {
                        let bound = snap.prefix_user_score_upper_bound_q16(&history, prefix, weight).unwrap();
                        for (code, text) in [("zhongguo", "中国"), ("zhong", "中"), ("guo", "国"), ("shu", "数"), ("x", "未见")] {
                            if code.starts_with(prefix) {
                                let ctx = snap.score_context_q16(&history, text).saturating_mul(i32::from(weight)) / 100;
                                let pref = snap.word_preference_q16(text).max(snap.phrase_bonus_q16(code, text));
                                assert!(ctx.saturating_add(pref) <= bound);
                            }
                        }
                    }
                }
            }
        }
    };
    (merge) => {
        yivacy_tests!(support);
        use super::*;
        use crate::overlay::UserOverlay;
        use crate::policy::StoreLimits;
        use yivacy_types::ErrorCode;

        #[test]
        fn prepare_merge_merges_both_layers_detects_reading_conflicts_and_enforces_capacity() {
            let mut local = UserOverlay::default();
            local.limits = StoreLimits {
                max_context_entries: 1,
                ..StoreLimits::DEFAULT
            };
            local.increment(&path_event("shu", "数", &[("shu", "数", &["shu"])]));
            let mut perm = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            perm.permanent = true;
            local.increment(&perm);
            local.increment(&perm);

            let mut backup = UserDataExport {
                entries: local.to_entries(),
                context_unigrams: local.to_context_unigrams(),
                context_bigrams: Vec::new(),
            };
            let freq_entry = backup
                .entries
                .iter_mut()
                .find(|e| e.layer == UserDictionaryLayer::Frequency)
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

            let (merged, report) = prepare_merge(&local, backup.clone()).unwrap();
            assert_eq!(report.frequency.updated, 1);
            assert_eq!(report.permanent.updated, 1);
            assert_eq!(report.reading_conflicts, 1);
            assert_eq!(merged.counts[&("shu".into(), "数".into())].reading, ["shu"]);
            assert_eq!(
                merged.permanent_entries[&("jiayi".into(), "甲乙".into())]
                    .counters
                    .frequency,
                7
            );

            // Idempotent re-merge reports unchanged.
            let (_, second) = prepare_merge(&merged, UserDataExport {
                entries: merged.to_entries(),
                context_unigrams: merged.to_context_unigrams(),
                context_bigrams: merged.to_context_bigrams(),
            }).unwrap();
            assert_eq!(second.frequency.unchanged, 1);
            assert_eq!(second.frequency.updated, 0);
            assert_eq!(second.permanent.unchanged, 1);
            assert_eq!(second.permanent.updated, 0);

            // Exceeding max_context_entries fails with ResourceLimit.
            backup.context_unigrams[0].word = "字".into();
            let err = prepare_merge(&local, backup).unwrap_err();
            assert_eq!(err.code(), ErrorCode::ResourceLimit);
        }
    };
    (learning_store) => {
        yivacy_tests!(support);
        use super::*;
        use crate::data::{UserDataExport, UserDictionaryClearScope, UserDictionaryLayer};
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
            phrase.permanent = true;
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
            let freq_page = store.dictionary_page(UserDictionaryLayer::Frequency, 0, 8).unwrap();
            assert_eq!(freq_page.total_count, 0);
            let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
            assert_eq!(export.entries[0].reading, ["jia", "yi"]);
            assert_eq!(export.entries[0].frequency, 3);
            drop(store);

            // Reopening with tighter count_limit clamps loaded overlay and preserves data.
            let tighter = StoreLimits {
                count_limit: 1,
                ..fast_retry_limits()
            };
            let reopened = LearningStore::open_with_limits(db.path(), tighter).unwrap();
            assert_eq!(reopened.overlay().frequency("jiayi", "甲乙"), 1);
            let page = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8).unwrap();
            assert_eq!(page.total_count, 1);
            assert_eq!(page.entries[0].frequency, Some(3));
            let count_only = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 0).unwrap();
            assert_eq!(count_only.total_count, 1);
            assert!(count_only.entries.is_empty());
            drop(reopened);

            // Follow-up non-permanent commit increments permanent frequency without writing to user_entry,
            // and clearing Frequency preserves permanent frequency.
            let reopened = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            let mut follow_up = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
            follow_up.permanent = false;
            assert!(reopened.record(follow_up));
            assert!(reopened.record(plain_event("shu", "数")));
            reopened.flush().unwrap();
            let page = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8).unwrap();
            assert_eq!(page.entries[0].frequency, Some(4));
            assert_eq!(reopened.dictionary_page(UserDictionaryLayer::Frequency, 0, 8).unwrap().total_count, 1);
            reopened.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert_eq!(reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8).unwrap().entries[0].frequency, Some(4));
        }

        #[test]
        fn dictionary_management_and_snapshots_stay_consistent_and_reject_bad_imports() {
            let db = TempDb::new("mgmt");
            let store = LearningStore::open_with_limits(db.path(), fast_retry_limits()).unwrap();
            let initial_snap = store.context_score_snapshot().unwrap();
            assert!(!initial_snap.has_ranking_data());
            assert!(Arc::ptr_eq(&initial_snap, &store.context_score_snapshot().unwrap()));

            let mut perm = plain_event("perm", "永久");
            perm.permanent = true;
            assert!(store.record(plain_event("shu", "数")));
            assert!(store.record(perm.clone()));
            assert!(store.record(perm));
            store.flush().unwrap();

            let after_record = store.context_score_snapshot().unwrap();
            assert!(!Arc::ptr_eq(&initial_snap, &after_record));
            assert!(after_record.is_permanent_phrase("perm", "永久"));

            // Malformed import JSON (unknown field) fails cleanly without mutating state.
            let bad_json = r#"{"entries":[{"layer":"frequency","code":"ci","text":"词","reading":[],"frequency":1,"effective_frequency":1.0,"source":"dictionary","extra":1}],"context_unigrams":[],"context_bigrams":[]}"#.as_bytes();
            assert_eq!(store.import_json(bad_json).unwrap_err().code(), ErrorCode::Parse);
            assert_eq!(store.overlay().frequency("shu", "数"), 1);

            store.delete_dictionary_entry(UserDictionaryLayer::Permanent, "perm".into(), "永久".into()).unwrap();
            assert!(!store.context_score_snapshot().unwrap().is_permanent_phrase("perm", "永久"));
            assert_eq!(store.overlay().frequency("shu", "数"), 1);

            store.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert_eq!(store.overlay().frequency("shu", "数"), 0);

            store.clear().unwrap();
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
        fn space_separated_readings_batched_commits_and_context_limits_remain_consistent() {
            let db = TempDb::new("batch-context");
            let limits = StoreLimits {
                max_context_entries: 2,
                event_publication_batch: 4,
                ..fast_retry_limits()
            };
            let store = LearningStore::open_with_limits(db.path(), limits).unwrap();

            // Non-empty authoritative reading persists space-separated and survives empty-reading upserts.
            let with_reading = path_event("jy", "甲乙", &[("j", "甲", &["jia"]), ("y", "乙", &["yi"])]);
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
                    "SELECT reading FROM user_entry WHERE code = 'jiayi' AND text = '甲乙'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(stored_reading, "jia yi");

            // Context capacity limit (2) caps both unigrams and bigrams across batched events.
            let unigram_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_context_unigram", [], |row| row.get(0))
                .unwrap();
            let bigram_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_context_bigram", [], |row| row.get(0))
                .unwrap();
            assert_eq!(unigram_count, 2);
            assert_eq!(bigram_count, 2);

            // Clearing frequency layer resets cached context counts so new context keys are admitted.
            store.clear_dictionary(UserDictionaryClearScope::Frequency).unwrap();
            assert!(store.record(path_event("xy", "新词", &[("x", "新", &["xin"]), ("y", "词", &["ci"])])));
            store.flush().unwrap();
            let post_clear_unigrams: i64 = conn
                .query_row("SELECT COUNT(*) FROM user_context_unigram", [], |row| row.get(0))
                .unwrap();
            assert_eq!(post_clear_unigrams, 2);
        }
    };
}
