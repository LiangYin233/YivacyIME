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
        use crate::policy::{decayed_effective_count_with_parameters, Counters};
        use yivacy_rules::LearningParameters;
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
                .map(|(_, c)| c.decayed(&overlay.parameters, overlay.event_sequence))
                .sum();
            if !overlay
                .context_bigrams
                .keys()
                .any(|(p, _)| p == previous)
            {
                return 0;
            }
            let vocab = snapshot.unigram.len().max(1) as f64;
            let transition = overlay
                .context_bigrams
                .get(&(previous.to_owned(), next.to_owned()))
                .map_or(0.0, |c| c.decayed(&overlay.parameters, overlay.event_sequence));
            let unigram = snapshot.unigram.get(next).copied().unwrap_or(0.0);
            let p_cond = (transition + 1.0) / (outgoing + vocab);
            let p_uni = (unigram + 1.0) / (snapshot.total_unigrams + vocab);
            let score = (p_cond / p_uni).log2() * overlay.parameters.context_q16_per_log2_point;
            if !score.is_finite() {
                return 0;
            }
            score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
        }

        #[test]
        fn decay_and_changed_default_weights_follow_event_sequence() {
            let half_life = LearningParameters::DEFAULT.half_life_events as i64;
            let mut overlay = UserOverlay::default();
            let ev = path_event("shu", "数", &[]);
            overlay.increment(&ev);
            overlay.increment(&ev);
            let expected_two = 1.0 + 2.0_f64.powf(-1.0 / half_life as f64);
            assert!((overlay.ranked_frequency("shu", "数") - expected_two).abs() < 1e-12);

            overlay.event_sequence += half_life - 1;
            let mut changed = path_event("shu", "数", &[("a", "甲", &[]), ("b", "乙", &[])]);
            changed.selection_signals.push(LearningSelectionSignal {
                rank: 2,
                changed_default: true,
            });
            overlay.increment(&changed);
            assert_eq!(overlay.frequency("shu", "数"), 3);
            assert!((overlay.ranked_frequency("shu", "数") - (expected_two * 0.5 + 2.0)).abs() < 1e-12);

            let snapshot = overlay.context_score_snapshot();
            assert!(snapshot.has_ranking_data());
            assert!(snapshot.score_q16("甲", "乙") > 0);
            overlay.clear();
            assert!(!overlay.context_score_snapshot().has_ranking_data());
            assert!(snapshot.has_ranking_data());
        }

        #[test]
        fn precomputed_context_scores_and_prefix_upper_bounds_remain_exact() {
            let mut overlay = UserOverlay {
                event_sequence: 10,
                ..UserOverlay::default()
            };
            overlay.context_bigrams.extend([
                (("甲".into(), "乙".into()), Counters { frequency: 7, effective_frequency: 7.0, last_sequence: 10 }),
                (("甲".into(), "丙".into()), Counters { frequency: 3, effective_frequency: 3.0, last_sequence: 5 }),
                (("乙".into(), "甲".into()), Counters { frequency: 4, effective_frequency: 4.0, last_sequence: 8 }),
            ]);
            overlay.context_unigrams.extend([
                ("甲".into(), Counters { frequency: 6, effective_frequency: 6.0, last_sequence: 10 }),
                ("已知".into(), Counters { frequency: 3, effective_frequency: 3.0, last_sequence: 7 }),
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
                snapshot.outgoing["甲"].missing_transition_and_unigram_score_q16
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
            assert_eq!(
                decayed_effective_count_with_parameters(&LearningParameters::DEFAULT, 2.0, 10, 10 + LearningParameters::DEFAULT.half_life_events as i64),
                1.0
            );
        }
    };
    (merge) => {
        yivacy_tests!(support);
        use super::*;
        use crate::overlay::UserOverlay;
        use yivacy_rules::LearningParameters;
        use yivacy_types::ErrorCode;

        #[test]
        fn prepare_merge_rebases_counts_detects_reading_conflicts_and_enforces_capacity() {
            let mut local = UserOverlay::default();
            local.parameters = std::sync::Arc::new(LearningParameters {
                max_context_entries: 1,
                ..Default::default()
            });
            local.increment(&path_event("shu", "数", &[("shu", "数", &["shu"])]));

            let mut backup = UserDataExport {
                event_sequence: 1_000,
                entries: local.to_entries(),
                context_unigrams: local.to_context_unigrams(),
                context_bigrams: Vec::new(),
            };
            backup.entries[0].frequency = Some(10);
            backup.entries[0].effective_frequency = 5.0;
            backup.entries[0].last_sequence = Some(1_000);
            backup.entries[0].reading = vec!["zi".into()]; // conflicts with local ["shu"]

            let (merged, report) = prepare_merge(&local, backup.clone()).unwrap();
            assert_eq!(report.frequency.updated, 1);
            assert_eq!(report.reading_conflicts, 1);
            assert_eq!(merged.event_sequence, 1);
            assert_eq!(merged.counts[&("shu".into(), "数".into())].reading, ["shu"]);

            // Idempotent re-merge reports unchanged.
            let (_, second) = prepare_merge(&merged, UserDataExport {
                event_sequence: merged.event_sequence,
                entries: merged.to_entries(),
                context_unigrams: merged.to_context_unigrams(),
                context_bigrams: merged.to_context_bigrams(),
            }).unwrap();
            assert_eq!(second.frequency.unchanged, 1);
            assert_eq!(second.frequency.updated, 0);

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
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};
        use yivacy_rules::LearningParameters;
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

        fn fast_retry_params() -> LearningParameters {
            LearningParameters {
                retry_initial_ms: 5,
                retry_max_ms: 15,
                max_pending_events: 16,
                event_publication_batch: 4,
                ..Default::default()
            }
        }

        #[test]
        fn persisted_entries_authoritative_readings_and_limits_survive_restart() {
            let db = TempDb::new("persist");
            let params = LearningParameters {
                count_limit: 3,
                ..fast_retry_params()
            };
            let store = LearningStore::open_with_parameters(db.path(), params).unwrap();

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
                    >= LearningParameters::DEFAULT.permanent_preference_q16
            );
            assert_eq!(store.overlay().frequency("jiayi", "甲乙"), 3);
            let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
            assert_eq!(export.entries[0].reading, ["jia", "yi"]);
            drop(store);

            // Reopening with tighter count_limit clamps loaded overlay and preserves data.
            let tighter = LearningParameters {
                count_limit: 1,
                ..fast_retry_params()
            };
            let reopened = LearningStore::open_with_parameters(db.path(), tighter).unwrap();
            assert_eq!(reopened.overlay().frequency("jiayi", "甲乙"), 1);
            let page = reopened.dictionary_page(UserDictionaryLayer::Permanent, 0, 8).unwrap();
            assert_eq!(page.total_count, 1);
            assert_eq!(page.entries[0].frequency, None);
        }

        #[test]
        fn dictionary_management_and_snapshots_stay_consistent_and_reject_bad_imports() {
            let db = TempDb::new("mgmt");
            let store = LearningStore::open_with_parameters(db.path(), fast_retry_params()).unwrap();
            let initial_snap = store.context_score_snapshot().unwrap();
            assert!(!initial_snap.has_ranking_data());
            assert!(Arc::ptr_eq(&initial_snap, &store.context_score_snapshot().unwrap()));

            let mut perm = plain_event("perm", "永久");
            perm.permanent = true;
            assert!(store.record(plain_event("shu", "数")));
            assert!(store.record(perm));
            store.flush().unwrap();

            let after_record = store.context_score_snapshot().unwrap();
            assert!(!Arc::ptr_eq(&initial_snap, &after_record));
            assert!(after_record.is_permanent_phrase("perm", "永久"));

            // Malformed import JSON (unknown field) fails cleanly without mutating state.
            let bad_json = r#"{"event_sequence":1,"entries":[{"layer":"frequency","code":"ci","text":"词","reading":[],"frequency":1,"effective_frequency":1.0,"last_sequence":1,"source":"dictionary","extra":1}],"context_unigrams":[],"context_bigrams":[]}"#.as_bytes();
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
            let params = fast_retry_params();
            let store = Arc::new(LearningStore::open_with_parameters(db.path(), params).unwrap());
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
            for _ in texts.len()..params.max_pending_events {
                assert!(store.record(plain_event("shu", "丁")));
            }
            assert!(!store.record(plain_event("shu", "溢出")));

            // Dropping the blocker drains queued retries in FIFO order.
            conn.execute_batch("DROP TRIGGER reject_writes;").unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while store.stats().pending != 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            store.flush().unwrap();
            assert!(store.is_available());
            assert_eq!(store.stats().persisted, params.max_pending_events as u64);

            let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
            for (idx, t) in texts.iter().enumerate() {
                let row = export.entries.iter().find(|e| e.text == *t).unwrap();
                assert_eq!(row.last_sequence, Some((idx + 1) as i64));
            }
        }

        #[test]
        fn failed_merge_transaction_rolls_back_both_database_and_overlay() {
            let db = TempDb::new("merge-rollback");
            let store = LearningStore::open_with_parameters(db.path(), fast_retry_params()).unwrap();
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
            incoming.entries[0].frequency = Some(99);
            assert!(store.merge_json(&serde_json::to_vec(&incoming).unwrap()).is_err());
            assert_eq!(store.export_json().unwrap(), before);
            conn.execute_batch("DROP TRIGGER reject_merge;").unwrap();
        }
    };
}
