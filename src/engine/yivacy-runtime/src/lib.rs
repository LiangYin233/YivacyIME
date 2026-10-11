//! Portable engine/session composition loop.

use std::sync::Arc;
use std::thread::{self, ThreadId};
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_input::InputBuffer;
use yivacy_profile::InputProfile;
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningSink, Snapshot, SnapshotStatus, YivacyError,
};

const MAX_CANDIDATES_PER_SNAPSHOT: usize = 64;

/// Process-shared immutable dictionary and built-in profile registry.
#[derive(Clone)]
pub struct Engine {
    dictionary: Arc<MemoryDictionary>,
    context_model: Option<Arc<yivacy_model::ContextModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
}

impl Engine {
    /// Creates the self-contained M0 engine used by tests and first-run harnesses.
    pub fn new() -> Self {
        Self::with_dictionary(built_in_entries())
    }

    /// Creates an engine backed by the supplied immutable dictionary snapshot.
    pub fn with_dictionary(dictionary: MemoryDictionary) -> Self {
        Self {
            dictionary: Arc::new(dictionary),
            context_model: None,
            learning_sink: None,
        }
    }

    /// Attaches a non-blocking commit sink used by local learning storage.
    pub fn with_learning_sink<S>(mut self, sink: Arc<S>) -> Self
    where
        S: LearningSink + 'static,
    {
        self.learning_sink = Some(sink);
        self
    }

    /// Opens one verified `.yvp` pack as an immutable engine snapshot.
    pub fn from_pack_file(path: &std::path::Path) -> Result<Self, YivacyError> {
        Ok(Self::with_dictionary(yivacy_pack::load_file(path)?))
    }

    /// Opens one verified `.yvp` pack and checks its profile tag.
    pub fn from_pack_file_for_profile(
        profile_id: &str,
        path: &std::path::Path,
    ) -> Result<Self, YivacyError> {
        InputProfile::builtin(profile_id)?;
        Ok(Self::with_dictionary(yivacy_pack::load_file_for_profile(
            profile_id, path,
        )?))
    }

    /// Opens the first verified pack in priority order for rollback-safe startup.
    pub fn from_pack_paths(paths: &[&std::path::Path]) -> Result<Self, YivacyError> {
        Ok(Self::with_dictionary(yivacy_pack::load_with_fallback(
            paths,
        )?))
    }

    /// Opens the first verified pack for a specific profile in priority order.
    pub fn from_pack_paths_for_profile(
        profile_id: &str,
        paths: &[&std::path::Path],
    ) -> Result<Self, YivacyError> {
        InputProfile::builtin(profile_id)?;
        Ok(Self::with_dictionary(
            yivacy_pack::load_with_fallback_for_profile(profile_id, paths)?,
        ))
    }

    /// Opens one session per TSF document context, pinned to the caller thread.
    pub fn new_session(&self, profile_id: &str) -> Result<Session, YivacyError> {
        let profile = InputProfile::builtin(profile_id)?;
        Ok(Session {
            dictionary: Arc::clone(&self.dictionary),
            context_model: self.context_model.clone(),
            learning_sink: self.learning_sink.clone(),
            profile,
            owner_thread: thread::current().id(),
            input: InputBuffer::new(),
            timestamp_bucket: 0,
            revision: 0,
            next_candidate_id: 1,
            candidates: Vec::new(),
            candidate_code: String::new(),
            snapshot: Snapshot {
                revision: 0,
                preedit: String::new(),
                cursor_utf16: 0,
                segments: Vec::new(),
                candidates: Vec::new(),
                status: SnapshotStatus::Idle,
                committed: None,
            },
        })
    }

    /// Returns the number of distinct built-in candidate rows.
    pub fn dictionary_size(&self) -> usize {
        self.dictionary.candidate_count()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// A single-thread-owned, deterministic input state machine.
#[derive(Clone)]
pub struct Session {
    dictionary: Arc<MemoryDictionary>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    context_model: Option<Arc<yivacy_model::ContextModel>>,
    profile: InputProfile,
    owner_thread: ThreadId,
    input: InputBuffer,
    timestamp_bucket: i64,
    revision: u64,
    next_candidate_id: u32,
    candidates: Vec<Candidate>,
    candidate_code: String,
    snapshot: Snapshot,
}

impl Session {
    /// Returns the current immutable snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Returns the selected profile id.
    pub fn profile_id(&self) -> &str {
        &self.profile.id
    }

    /// Applies one action. Stale revisions leave the session unchanged.
    pub fn handle(
        &mut self,
        expected_revision: u64,
        action: Action,
    ) -> Result<HandleResult, YivacyError> {
        self.handle_with_candidate(expected_revision, action, None)
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        expected_revision: u64,
        action: Action,
        forced_candidate_id: Option<u32>,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }

        let mut draft_input = self.input.clone();
        let mut draft_candidates = self.candidates.clone();
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let code_before_action = self.input.as_string();
        let mut timestamp_bucket = self.timestamp_bucket;

        match action {
            Action::Key(stroke) => {
                draft_input.apply(&self.profile, &Action::Key(stroke))?;
                if stroke.timestamp_ms != 0 {
                    timestamp_bucket =
                        i64::try_from(stroke.timestamp_ms / 60_000).unwrap_or(i64::MAX);
                }
            }
            Action::Backspace | Action::Delete | Action::MoveCursor { .. } => {
                draft_input.apply(&self.profile, &action)?;
            }
            Action::Cancel | Action::Reset => {
                draft_input.clear();
                draft_candidates.clear();
            }
            Action::Commit => {
                if draft_input.is_empty() {
                    return Err(YivacyError::new(ErrorCode::NoComposition));
                }
                let input_code = draft_input.as_string();
                // The window owns the highlight, so a plain commit falls back to
                // the top-ranked candidate for the code; a click-commit arrives
                // as `forced_candidate_id`.
                let selected = forced_candidate_id
                    .and_then(|candidate_id| {
                        draft_candidates.iter().find(|candidate| {
                            candidate.id == candidate_id
                                && (candidate.code == input_code
                                    || candidate.annotation.as_deref() == Some("abbrev"))
                        })
                    })
                    .or_else(|| {
                        draft_candidates.iter().find(|candidate| {
                            candidate.code == input_code
                                || candidate.annotation.as_deref() == Some("abbrev")
                        })
                    });
                if let Some(selected) = selected {
                    committed = Some(CommitResult {
                        text: selected.text.clone(),
                        source: selected.source,
                        candidate_id: selected.id,
                    });
                } else {
                    committed = Some(CommitResult {
                        text: input_code,
                        source: CandidateSource::Fallback,
                        candidate_id: next_candidate_id,
                    });
                    next_candidate_id = next_candidate_id
                        .checked_add(1)
                        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
                }
                draft_input.clear();
                draft_candidates.clear();
            }
        }

        let code = draft_input.as_string();
        if code.is_empty() {
            draft_candidates.clear();
        }
        let mut candidate_code = self.candidate_code.clone();
        if code.is_empty() {
            candidate_code.clear();
        }
        let segments = yivacy_model::best_segments(&self.dictionary, &code)?;

        let candidate_set_matches_code = candidate_code == code;
        if !code.is_empty() && !candidate_set_matches_code {
            let mut ranked = yivacy_model::exact_candidates(
                &self.dictionary,
                &code,
                MAX_CANDIDATES_PER_SNAPSHOT,
            );
            if ranked.is_empty() {
                ranked = yivacy_model::beam_candidates_with_context(
                    &self.dictionary,
                    &code,
                    64,
                    MAX_CANDIDATES_PER_SNAPSHOT,
                    self.context_model.as_deref(),
                );
            }
            if ranked.is_empty() {
                ranked = yivacy_model::abbreviation_candidates(
                    &self.dictionary,
                    &code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                );
            }
            if ranked.is_empty() {
                ranked = yivacy_model::prefix_candidates(
                    &self.dictionary,
                    &code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                );
            }
            for candidate in &mut ranked {
                if let Some(sink) = &self.learning_sink {
                    let bonus = sink.rank_bonus_q16(
                        &self.profile.id,
                        &candidate.code,
                        &candidate.text,
                        timestamp_bucket,
                    );
                    candidate.score_q16 = candidate.score_q16.saturating_add(bonus);
                    if bonus > 0 {
                        candidate.annotation = Some("user".to_owned());
                    }
                }
            }
            ranked.sort_by(|left, right| {
                right
                    .score_q16
                    .cmp(&left.score_q16)
                    .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
                    .then_with(|| left.text.cmp(&right.text))
                    .then_with(|| left.code.cmp(&right.code))
            });
            for candidate in &mut ranked {
                candidate.id = next_candidate_id;
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
            }
            if ranked.is_empty() {
                ranked.push(Candidate {
                    id: next_candidate_id,
                    text: code.clone(),
                    code: code.clone(),
                    source: CandidateSource::Fallback,
                    score_q16: i32::MIN,
                    annotation: None,
                });
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
            }
            draft_candidates = ranked;
            candidate_code = code.clone();
        }

        if committed.is_some() {
            draft_candidates.clear();
            candidate_code.clear();
        }
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        let status = if draft_input.is_empty() {
            SnapshotStatus::Idle
        } else {
            SnapshotStatus::CandidateVisible
        };
        let snapshot = Snapshot {
            revision: next_revision,
            preedit: code,
            cursor_utf16: draft_input.cursor_utf16(),
            segments,
            candidates: draft_candidates.clone(),
            status,
            committed: committed.clone(),
        };

        self.input = draft_input;
        self.timestamp_bucket = timestamp_bucket;
        self.candidates = draft_candidates;
        self.candidate_code = candidate_code;
        self.next_candidate_id = next_candidate_id;
        self.revision = next_revision;
        self.snapshot = snapshot.clone();

        if let (Some(sink), Some(commit)) = (&self.learning_sink, &committed) {
            let _ = sink.record(LearningEvent {
                profile_id: self.profile.id.clone(),
                code: code_before_action,
                text: commit.text.clone(),
                source: commit.source,
                timestamp_bucket,
            });
        }

        Ok(HandleResult {
            snapshot,
            committed,
        })
    }

    /// Commits a candidate only when both the observed revision and candidate id are current.
    pub fn commit_candidate(
        &mut self,
        expected_revision: u64,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if !self
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
        {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        self.handle_with_candidate(expected_revision, Action::Commit, Some(candidate_id))
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Engine;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};
    use yivacy_types::{
        Action, CandidateSource, ErrorCode, KeyStroke, LearningEvent, LearningSink, SnapshotStatus,
    };

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<LearningEvent>>);

    impl LearningSink for RecordingSink {
        fn record(&self, event: LearningEvent) -> bool {
            self.0.lock().expect("sink lock should work").push(event);
            true
        }
    }

    fn type_code(session: &mut super::Session, code: &str) {
        for key in code.chars() {
            let expected = session.snapshot().revision;
            session
                .handle(expected, Action::Key(KeyStroke::text(key)))
                .expect("key should be accepted");
        }
    }

    fn dictionary_engine() -> Engine {
        Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 100),
            DictionaryEntry::new("数", "shu", 90),
        ]))
    }

    fn temporary_pack_path(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        std::env::temp_dir().join(format!(
            "yivacy-runtime-{label}-{}-{}.yvp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn session_runs_candidate_fallback_commit_and_returns_to_idle() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        assert_eq!(session.snapshot().status, SnapshotStatus::Idle);

        type_code(&mut session, "shu");
        assert_eq!(session.snapshot().preedit, "shu");
        assert_eq!(session.snapshot().candidates[0].text, "书");
        assert_eq!(
            session.snapshot().segments[0].kind,
            yivacy_types::SegmentKind::Exact
        );

        let result = session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("commit should work");
        assert_eq!(
            result.committed.as_ref().map(|commit| commit.text.as_str()),
            Some("书")
        );
        assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
        assert!(result.snapshot.preedit.is_empty());
        assert!(result.snapshot.candidates.is_empty());
    }

    #[test]
    fn empty_input_cancel_and_repeated_reset_are_deterministic() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        let empty = session
            .handle(0, Action::Backspace)
            .expect("empty backspace is a no-op");
        assert_eq!(empty.snapshot.preedit, "");
        let reset = session
            .handle(1, Action::Reset)
            .expect("reset is idempotent");
        assert_eq!(reset.snapshot.revision, 2);
        assert_eq!(reset.snapshot.status, SnapshotStatus::Idle);
        let cancelled = session
            .handle(2, Action::Cancel)
            .expect("cancel on idle is safe");
        assert_eq!(cancelled.snapshot.revision, 3);
    }

    #[test]
    fn raw_input_fallback_and_stale_actions_are_explicit() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "zzq");
        let current_revision = session.snapshot().revision;
        assert_eq!(
            session.snapshot().candidates[0].source,
            CandidateSource::Fallback
        );
        assert_eq!(session.snapshot().candidates[0].text, "zzq");
        assert_eq!(
            session
                .handle(current_revision - 1, Action::Backspace)
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::StaleSnapshot)
        );
        assert_eq!(session.snapshot().revision, current_revision);
    }

    #[test]
    fn candidates_refresh_when_an_edit_changes_the_code() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "shu");
        assert_eq!(session.snapshot().candidates[0].text, "书");
        session
            .handle(
                session.snapshot().revision,
                Action::Key(KeyStroke::text('r')),
            )
            .expect("key can be appended");
        assert_eq!(session.snapshot().preedit, "shur");
        assert_eq!(session.snapshot().status, SnapshotStatus::CandidateVisible);
    }

    #[test]
    fn candidate_ids_are_monotonic_across_snapshot_revisions() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "shu");
        let old_ids: Vec<_> = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.id)
            .collect();
        session
            .handle(session.snapshot().revision, Action::Backspace)
            .expect("backspace should update code");
        let new_ids: Vec<_> = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.id)
            .collect();
        assert!(new_ids
            .iter()
            .all(|id| *id > *old_ids.iter().max().unwrap()));
    }

    #[test]
    fn full_candidate_list_is_returned_without_paging() {
        let dictionary = MemoryDictionary::new(
            (0..11).map(|index| DictionaryEntry::new(format!("词{index}"), "ci", index)),
        );
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "ci");
        // The engine hands the window the whole ranked list; the window paginates.
        assert_eq!(session.snapshot().candidates.len(), 11);
        let candidate_id = session.snapshot().candidates[10].id;
        let committed = session
            .commit_candidate(session.snapshot().revision, candidate_id)
            .expect("any candidate in the full list should commit");
        assert_eq!(
            committed
                .committed
                .as_ref()
                .map(|result| result.candidate_id),
            Some(candidate_id)
        );
    }

    #[test]
    fn pack_engine_feeds_the_same_session_and_snapshot_contract() {
        let path = temporary_pack_path("load");
        let dictionary = MemoryDictionary::new([DictionaryEntry::new("词", "ci", 42)]);
        yivacy_pack::write_atomic(&path, &dictionary).expect("pack should be written");
        let engine = Engine::from_pack_file(&path).expect("pack engine should load");
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "ci");
        assert_eq!(session.snapshot().candidates[0].text, "词");
        assert!(session.snapshot().candidates[0].score_q16 < i32::MAX);
        assert!(session.snapshot().candidates[0].score_q16 > 0);
        assert_eq!(session.snapshot().cursor_utf16, 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn learning_sink_receives_only_successful_commit_events() {
        let sink = Arc::new(RecordingSink::default());
        let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "shu");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());
        session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("commit should work");
        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].profile_id, "pinyin");
        assert_eq!(events[0].code, "shu");
        assert_eq!(events[0].text, "书");
    }

    #[test]
    fn learning_event_uses_key_timestamp_bucket() {
        let sink = Arc::new(RecordingSink::default());
        let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        for (index, key) in "shu".chars().enumerate() {
            let stroke = KeyStroke {
                unicode: Some(key),
                timestamp_ms: 120_000 + (index as u64 * 10),
                ..KeyStroke::default()
            };
            session
                .handle(session.snapshot().revision, Action::Key(stroke))
                .expect("key should be accepted");
        }
        session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("commit should work");
        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events[0].timestamp_bucket, 2);
    }

    #[test]
    fn learning_bonus_reorders_equal_code_candidates() {
        #[derive(Default)]
        struct RankingSink;
        impl LearningSink for RankingSink {
            fn record(&self, _event: LearningEvent) -> bool {
                true
            }

            fn rank_bonus_q16(
                &self,
                _profile_id: &str,
                _code: &str,
                text: &str,
                _timestamp_bucket: i64,
            ) -> i32 {
                if text == "书" {
                    4_096
                } else {
                    0
                }
            }
        }
        let sink = Arc::new(RankingSink);
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("树", "shu", 20),
            DictionaryEntry::new("书", "shu", 20),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "shu");
        assert_eq!(session.snapshot().candidates[0].text, "书");
    }

    #[test]
    fn sessions_share_dictionary_but_isolate_input_and_revision() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::new("树", "shu", 80),
            DictionaryEntry::new("字", "ci", 80),
        ]));
        let mut first = engine.new_session("pinyin").expect("profile should exist");
        let mut second = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut first, "shu");
        assert_eq!(first.snapshot().preedit, "shu");
        assert_eq!(first.snapshot().revision, 3);
        assert_eq!(second.snapshot().preedit, "");
        assert_eq!(second.snapshot().revision, 0);
        type_code(&mut second, "ci");
        assert_eq!(second.snapshot().preedit, "ci");
        assert_eq!(second.snapshot().candidates[0].text, "字");
        assert_eq!(first.snapshot().preedit, "shu");
    }

    #[test]
    fn exact_segmentation_covers_multiple_dictionary_codes_and_raw_tail() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 10),
            DictionaryEntry::new("界", "jie", 10),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "cijiex");
        assert_eq!(
            session
                .snapshot()
                .segments
                .iter()
                .map(|segment| (segment.code.as_str(), segment.kind))
                .collect::<Vec<_>>(),
            vec![
                ("ci", yivacy_types::SegmentKind::Exact),
                ("jie", yivacy_types::SegmentKind::Exact),
                ("x", yivacy_types::SegmentKind::Raw),
            ]
        );
    }

    #[test]
    fn partial_prefix_candidates_are_displayed_but_commit_keeps_raw_code() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 10),
            DictionaryEntry::new("数", "shua", 20),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "sh");
        assert_eq!(session.snapshot().candidates[0].text, "数");
        assert_eq!(
            session.snapshot().segments[0].kind,
            yivacy_types::SegmentKind::Partial
        );
        let result = session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("partial input should fall back on commit");
        assert_eq!(result.committed.expect("commit result").text, "sh");
        assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
    }

    #[test]
    fn abbreviation_inputs_recall_and_commit_hello() {
        let dictionary = MemoryDictionary::new([DictionaryEntry::new("你好", "nihao", 332_885)]);
        let engine = Engine::with_dictionary(dictionary);
        for input in ["nh", "nhao"] {
            let mut session = engine.new_session("pinyin").expect("profile should exist");
            type_code(&mut session, input);
            assert_eq!(session.snapshot().candidates[0].text, "你好");
            assert_eq!(
                session.snapshot().candidates[0].annotation.as_deref(),
                Some("abbrev")
            );
            let result = session
                .handle(session.snapshot().revision, Action::Commit)
                .expect("abbreviation candidate should commit");
            assert_eq!(result.committed.expect("commit result").text, "你好");
        }
    }

    #[test]
    fn runtime_prefers_semantic_sentence_path_with_weak_dictionary_weights() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("今天", "jintian", 501_272),
            DictionaryEntry::new("今天是", "jintianshi", 208_995),
            DictionaryEntry::new("是", "shi", 31_422_712),
            DictionaryEntry::new("你", "ni", 1_422_192),
            DictionaryEntry::new("你的", "nide", 502_307),
            DictionaryEntry::new("的", "de", 76_938_354),
            DictionaryEntry::new("进", "jin", 2_706_350),
            DictionaryEntry::new("天", "tian", 6_797_499),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "jintianshinide");
        assert_eq!(session.snapshot().candidates[0].text, "今天是你的");
    }

    #[test]
    fn runtime_uses_beam_for_complete_multi_entry_input() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 10),
            DictionaryEntry::new("界", "jie", 20),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "cijie");
        assert_eq!(session.snapshot().candidates[0].text, "词界");
        assert_eq!(
            session.snapshot().candidates[0].source,
            CandidateSource::Dictionary
        );
        let result = session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("beam candidate should commit");
        assert_eq!(result.committed.expect("commit event").text, "词界");
    }
}
