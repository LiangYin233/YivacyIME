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
            learning_sink: self.learning_sink.clone(),
            profile,
            owner_thread: thread::current().id(),
            input: InputBuffer::new(),
            timestamp_bucket: 0,
            revision: 0,
            next_candidate_id: 1,
            page_index: 0,
            candidates: Vec::new(),
            candidate_code: String::new(),
            visible_ids: Vec::new(),
            selected_candidate_id: None,
            snapshot: Snapshot {
                revision: 0,
                preedit: String::new(),
                cursor_utf16: 0,
                segments: Vec::new(),
                candidates: Vec::new(),
                page_index: 0,
                page_count: 0,
                status: SnapshotStatus::Idle,
                selected_candidate_id: None,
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
    profile: InputProfile,
    owner_thread: ThreadId,
    input: InputBuffer,
    timestamp_bucket: i64,
    revision: u64,
    next_candidate_id: u32,
    page_index: u16,
    candidates: Vec<Candidate>,
    candidate_code: String,
    visible_ids: Vec<u32>,
    selected_candidate_id: Option<u32>,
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
        let mut draft_page = self.page_index;
        let mut draft_selection = self.selected_candidate_id;
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let code_before_action = self.input.as_string();
        let mut timestamp_bucket = self.timestamp_bucket;

        match action {
            Action::Key(stroke) => {
                if draft_input.apply(&self.profile, &Action::Key(stroke))? {
                    draft_page = 0;
                    draft_selection = None;
                    if stroke.timestamp_ms != 0 {
                        timestamp_bucket =
                            i64::try_from(stroke.timestamp_ms / 60_000).unwrap_or(i64::MAX);
                    }
                }
            }
            Action::Backspace | Action::Delete | Action::MoveCursor { .. } => {
                if draft_input.apply(&self.profile, &action)? {
                    draft_page = 0;
                    draft_selection = None;
                }
            }
            Action::Cancel | Action::Reset => {
                draft_input.clear();
                draft_candidates.clear();
                draft_page = 0;
                draft_selection = None;
            }
            Action::SelectCandidate { ordinal } => {
                let Some(index) = usize::from(ordinal).checked_sub(1) else {
                    return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
                };
                let Some(candidate) =
                    current_page_slice(&draft_candidates, draft_page, self.page_size()).get(index)
                else {
                    return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
                };
                draft_selection = Some(candidate.id);
            }
            Action::Page { delta } => {
                let page_count = page_count(draft_candidates.len(), self.page_size());
                if page_count != 0 {
                    let max_page = i64::from(page_count - 1);
                    draft_page =
                        (i64::from(draft_page) + i64::from(delta)).clamp(0, max_page) as u16;
                }
                draft_selection = None;
            }
            Action::Commit => {
                if !draft_input.is_empty() {
                    let input_code = draft_input.as_string();
                    let visible =
                        current_page_slice(&draft_candidates, draft_page, self.page_size());
                    let selected = forced_candidate_id
                        .and_then(|candidate_id| {
                            visible.iter().find(|candidate| {
                                candidate.id == candidate_id && candidate.code == input_code
                            })
                        })
                        .or_else(|| {
                            draft_selection.and_then(|selected_id| {
                                visible.iter().find(|candidate| {
                                    candidate.id == selected_id && candidate.code == input_code
                                })
                            })
                        })
                        .or_else(|| {
                            visible
                                .iter()
                                .find(|candidate| candidate.code == input_code)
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
                    draft_page = 0;
                    draft_selection = None;
                } else {
                    return Err(YivacyError::new(ErrorCode::NoComposition));
                }
            }
        }

        let code = draft_input.as_string();
        if code.is_empty() {
            draft_candidates.clear();
            draft_selection = None;
        }
        let mut candidate_code = self.candidate_code.clone();
        if code.is_empty() {
            candidate_code.clear();
        }
        let segments = yivacy_model::best_segments(&self.dictionary, &code)?;

        let selected_index = draft_selection.and_then(|selected_id| {
            draft_candidates
                .iter()
                .position(|candidate| candidate.id == selected_id)
        });
        let candidate_set_matches_code = candidate_code == code;
        if !code.is_empty() && !candidate_set_matches_code {
            let mut ranked = yivacy_model::exact_candidates(
                &self.dictionary,
                &code,
                MAX_CANDIDATES_PER_SNAPSHOT,
            );
            if ranked.is_empty() {
                ranked = yivacy_model::beam_candidates(
                    &self.dictionary,
                    &code,
                    64,
                    MAX_CANDIDATES_PER_SNAPSHOT,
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
            draft_selection = selected_index
                .and_then(|index| draft_candidates.get(index))
                .map(|candidate| candidate.id);
        }

        if committed.is_some() {
            draft_candidates.clear();
            candidate_code.clear();
        }
        let next_revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        let current_slice = current_page_slice(&draft_candidates, draft_page, self.page_size());
        let total_pages = page_count(draft_candidates.len(), self.page_size());
        let visible_ids = current_slice.iter().map(|candidate| candidate.id).collect();
        let status = if draft_input.is_empty() {
            SnapshotStatus::Idle
        } else if draft_selection.is_some() {
            SnapshotStatus::Selecting
        } else {
            SnapshotStatus::CandidateVisible
        };
        let snapshot = Snapshot {
            revision: next_revision,
            preedit: code,
            cursor_utf16: draft_input.cursor_utf16(),
            segments,
            candidates: current_slice.to_vec(),
            page_index: if total_pages == 0 { 0 } else { draft_page },
            page_count: total_pages,
            status,
            selected_candidate_id: draft_selection,
            committed: committed.clone(),
        };

        self.input = draft_input;
        self.timestamp_bucket = timestamp_bucket;
        self.candidates = draft_candidates;
        self.candidate_code = candidate_code;
        self.page_index = draft_page;
        self.selected_candidate_id = draft_selection;
        self.visible_ids = visible_ids;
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
        if !self.visible_ids.contains(&candidate_id) {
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

    fn page_size(&self) -> usize {
        usize::from(self.profile.candidate_page_size)
    }
}

fn page_count(candidate_count: usize, page_size: usize) -> u16 {
    if candidate_count == 0 || page_size == 0 {
        return 0;
    }
    u16::try_from(candidate_count.div_ceil(page_size)).unwrap_or(u16::MAX)
}

fn current_page_slice(candidates: &[Candidate], page_index: u16, page_size: usize) -> &[Candidate] {
    if page_size == 0 {
        return &[];
    }
    let start = usize::from(page_index).saturating_mul(page_size);
    candidates.get(start..).map_or(&[], |remaining| {
        &remaining[..remaining.len().min(page_size)]
    })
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
    fn selecting_is_cleared_when_an_edit_changes_candidate_meaning() {
        let engine = dictionary_engine();
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "shu");
        session
            .handle(
                session.snapshot().revision,
                Action::SelectCandidate { ordinal: 2 },
            )
            .expect("visible candidate can be selected");
        assert_eq!(session.snapshot().status, SnapshotStatus::Selecting);
        session
            .handle(
                session.snapshot().revision,
                Action::Key(KeyStroke::text('r')),
            )
            .expect("key can be appended after selection");
        assert_eq!(session.snapshot().preedit, "shur");
        assert_eq!(session.snapshot().status, SnapshotStatus::CandidateVisible);
        assert_eq!(session.snapshot().selected_candidate_id, None);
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
    fn candidate_page_and_utf16_cursor_are_consistent() {
        let dictionary = MemoryDictionary::new(
            (0..11).map(|index| DictionaryEntry::new(format!("词{index}"), "ci", index)),
        );
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, "ci");
        assert_eq!(session.snapshot().page_count, 2);
        assert_eq!(session.snapshot().candidates.len(), 9);
        let paged = session
            .handle(session.snapshot().revision, Action::Page { delta: 1 })
            .expect("next page should work");
        assert_eq!(paged.snapshot.page_index, 1);
        assert_eq!(paged.snapshot.candidates.len(), 2);
        assert!(paged
            .snapshot
            .candidates
            .iter()
            .all(|candidate| candidate.id > 9));
        let candidate_id = paged.snapshot.candidates[0].id;
        let committed = session
            .commit_candidate(paged.snapshot.revision, candidate_id)
            .expect("current page candidate should commit");
        assert!(committed.committed.is_some());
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
        assert_eq!(session.snapshot().candidates[0].score_q16, 42 << 16);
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
