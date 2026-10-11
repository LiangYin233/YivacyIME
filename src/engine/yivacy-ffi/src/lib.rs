//! Stable C ABI over the portable session runtime.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use yivacy_runtime::{Engine, Session};
use yivacy_types::{
    Action, CandidateSource, ErrorCode, KeyStroke, Modifiers, SegmentKind, Snapshot, SnapshotStatus,
};

/// Stable status value shared with C hosts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YivacyStatus {
    /// Stable numeric error code. Zero means success.
    pub code: u32,
}

impl YivacyStatus {
    const fn from_code(code: ErrorCode) -> Self {
        Self {
            code: code.as_u32(),
        }
    }

    const fn ok() -> Self {
        Self {
            code: ErrorCode::Ok.as_u32(),
        }
    }
}

/// Stable action tag values accepted by [`YivacyAction::kind`].
pub mod action_kind {
    /// Insert one Unicode scalar key.
    pub const KEY: u32 = 1;
    /// Delete one scalar before the cursor.
    pub const BACKSPACE: u32 = 2;
    /// Delete one scalar at the cursor.
    pub const DELETE: u32 = 3;
    /// Move the cursor by signed scalar positions (`delta`).
    pub const MOVE_CURSOR: u32 = 4;
    /// Select a one-based visible candidate ordinal (`ordinal`).
    pub const SELECT_CANDIDATE: u32 = 5;
    /// Move to a relative candidate page (`page_delta`).
    pub const PAGE: u32 = 6;
    /// Commit the selected or first visible candidate.
    pub const COMMIT: u32 = 7;
    /// Cancel the current composition.
    pub const CANCEL: u32 = 8;
    /// Reset the session to Idle.
    pub const RESET: u32 = 9;
}

/// Stable field tag values accepted by [`yivacy_snapshot_copy_utf16`].
pub mod snapshot_field {
    /// Snapshot preedit; index must be zero.
    pub const PREEDIT: u32 = 1;
    /// Visible candidate text; index is zero-based on the current page.
    pub const CANDIDATE_TEXT: u32 = 2;
    /// Visible candidate input code; index is zero-based on the current page.
    pub const CANDIDATE_CODE: u32 = 3;
    /// Segment code; index is zero-based in the snapshot.
    pub const SEGMENT_CODE: u32 = 4;
}

/// ABI-safe fixed-width action argument. Unused payload fields must be zeroed.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct YivacyAction {
    /// One of the stable [`action_kind`] constants.
    pub kind: u32,
    /// Native virtual-key code for a key action.
    pub virtual_key: u16,
    /// Bit flags: shift=1, control=2, alt=4, super=8.
    pub modifiers: u16,
    /// Unicode scalar for a key action; zero represents no text scalar.
    pub unicode_scalar: u32,
    /// Monotonic platform timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Signed cursor delta for `MOVE_CURSOR`.
    pub delta: i32,
    /// One-based visible candidate ordinal for `SELECT_CANDIDATE`.
    pub ordinal: u16,
    /// Signed relative page offset for `PAGE`.
    pub page_delta: i8,
    /// Reserved for future compatible extension; must be zero.
    pub reserved: u8,
}

impl YivacyAction {
    fn to_action(self) -> Result<Action, ErrorCode> {
        if self.reserved != 0 {
            return Err(ErrorCode::InvalidInput);
        }
        let key_stroke = || -> Result<KeyStroke, ErrorCode> {
            let unicode = if self.unicode_scalar == 0 {
                None
            } else {
                Some(char::from_u32(self.unicode_scalar).ok_or(ErrorCode::InvalidInput)?)
            };
            Ok(KeyStroke {
                virtual_key: self.virtual_key,
                unicode,
                modifiers: Modifiers(self.modifiers),
                timestamp_ms: self.timestamp_ms,
            })
        };
        match self.kind {
            action_kind::KEY => Ok(Action::Key(key_stroke()?)),
            action_kind::BACKSPACE => Ok(Action::Backspace),
            action_kind::DELETE => Ok(Action::Delete),
            action_kind::MOVE_CURSOR => Ok(Action::MoveCursor { delta: self.delta }),
            action_kind::SELECT_CANDIDATE => Ok(Action::SelectCandidate {
                ordinal: self.ordinal,
            }),
            action_kind::PAGE => Ok(Action::Page {
                delta: self.page_delta,
            }),
            action_kind::COMMIT => Ok(Action::Commit),
            action_kind::CANCEL => Ok(Action::Cancel),
            action_kind::RESET => Ok(Action::Reset),
            _ => Err(ErrorCode::InvalidInput),
        }
    }
}

/// Opaque engine handle. Its fields never cross the C ABI.
pub struct YivacyEngine {
    engine: Engine,
}

/// Opaque session handle bound to its creating thread.
pub struct YivacySession {
    _engine: Engine,
    session: Session,
}

/// ABI-safe UTF-16 view of one immutable snapshot allocation.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacySnapshot {
    /// Monotonically increasing revision.
    pub revision: u64,
    /// Borrowed snapshot preedit pointer; valid until snapshot storage is freed.
    pub preedit_utf16: *const u16,
    /// Number of preedit UTF-16 code units, excluding the terminator.
    pub preedit_len: u32,
    /// Cursor in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Borrowed candidate-view pointer; valid until snapshot storage is freed.
    pub candidates: *const YivacyCandidateView,
    /// Visible candidate count.
    pub candidate_count: u32,
    /// Borrowed segment-view pointer; valid until snapshot storage is freed.
    pub segments: *const YivacySegmentView,
    /// Number of segments in this snapshot.
    pub segment_count: u32,
    /// Current zero-based candidate page.
    pub page_index: u16,
    /// Total candidate pages.
    pub page_count: u16,
    /// Current state-machine status: 0 idle, 1 composing, 2 candidate-visible, 3 selecting.
    pub status: u32,
    /// Selected snapshot-local candidate id; zero means no candidate selected.
    pub selected_candidate_id: u32,
}

/// ABI-safe candidate view with borrowed UTF-16 text/code.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyCandidateView {
    /// Candidate identity valid only for the corresponding snapshot.
    pub id: u32,
    /// Borrowed candidate UTF-16 text.
    pub text_utf16: *const u16,
    /// Candidate text length in UTF-16 code units, excluding its terminator.
    pub text_len: u32,
    /// Borrowed UTF-16 code text.
    pub code_utf16: *const u16,
    /// Code length in UTF-16 code units, excluding its terminator.
    pub code_len: u32,
    /// Candidate source: 1 = dictionary, 2 = fallback.
    pub source: u32,
    /// Deterministic diagnostic score, not a probability.
    pub score_q16: i32,
}

/// ABI-safe segment view with snapshot-local scalar ranges and borrowed UTF-16 code.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacySegmentView {
    /// Inclusive start in Unicode-scalar positions.
    pub start: u16,
    /// Exclusive end in Unicode-scalar positions.
    pub end: u16,
    /// Segment kind: 1 = exact, 2 = raw, 3 = partial prefix.
    pub kind: u32,
    /// Borrowed segment code in UTF-16.
    pub code_utf16: *const u16,
    /// Segment code length in UTF-16 code units, excluding its terminator.
    pub code_len: u32,
}

struct OwnedSnapshot {
    preedit: Vec<u16>,
    candidate_text: Vec<Vec<u16>>,
    candidate_code: Vec<Vec<u16>>,
    segment_code: Vec<Vec<u16>>,
    candidates: Vec<YivacyCandidateView>,
    segments: Vec<YivacySegmentView>,
}

/// Opaque owner of all borrowed string/view memory in a [`YivacySnapshot`].
pub struct YivacySnapshotStorage {
    owned: OwnedSnapshot,
}

impl OwnedSnapshot {
    fn from_snapshot(snapshot: &Snapshot) -> Result<Self, ErrorCode> {
        let preedit = utf16_buffer(&snapshot.preedit)?;
        let candidate_text: Vec<Vec<u16>> = snapshot
            .candidates
            .iter()
            .map(|candidate| utf16_buffer(&candidate.text))
            .collect::<Result<_, _>>()?;
        let candidate_code: Vec<Vec<u16>> = snapshot
            .candidates
            .iter()
            .map(|candidate| utf16_buffer(&candidate.code))
            .collect::<Result<_, _>>()?;
        let segment_code: Vec<Vec<u16>> = snapshot
            .segments
            .iter()
            .map(|segment| utf16_buffer(&segment.code))
            .collect::<Result<_, _>>()?;

        let candidates = snapshot
            .candidates
            .iter()
            .zip(candidate_text.iter().zip(candidate_code.iter()))
            .map(|(candidate, (text, code))| {
                Ok(YivacyCandidateView {
                    id: candidate.id,
                    text_utf16: text.as_ptr(),
                    text_len: checked_u32(text.len().saturating_sub(1))?,
                    code_utf16: code.as_ptr(),
                    code_len: checked_u32(code.len().saturating_sub(1))?,
                    source: match candidate.source {
                        CandidateSource::Dictionary => 1,
                        CandidateSource::Fallback => 2,
                    },
                    score_q16: candidate.score_q16,
                })
            })
            .collect::<Result<Vec<_>, ErrorCode>>()?;

        let segments = snapshot
            .segments
            .iter()
            .zip(segment_code.iter())
            .map(|(segment, code)| {
                Ok(YivacySegmentView {
                    start: segment.start,
                    end: segment.end,
                    kind: match segment.kind {
                        SegmentKind::Exact => 1,
                        SegmentKind::Raw => 2,
                        SegmentKind::Partial => 3,
                    },
                    code_utf16: code.as_ptr(),
                    code_len: checked_u32(code.len().saturating_sub(1))?,
                })
            })
            .collect::<Result<Vec<_>, ErrorCode>>()?;

        Ok(Self {
            preedit,
            candidate_text,
            candidate_code,
            segment_code,
            candidates,
            segments,
        })
    }

    fn as_abi_snapshot(&self, snapshot: &Snapshot) -> Result<YivacySnapshot, ErrorCode> {
        Ok(YivacySnapshot {
            revision: snapshot.revision,
            preedit_utf16: self.preedit.as_ptr(),
            preedit_len: checked_u32(self.preedit.len().saturating_sub(1))?,
            cursor_utf16: snapshot.cursor_utf16,
            candidates: self.candidates.as_ptr(),
            candidate_count: checked_u32(self.candidates.len())?,
            segments: self.segments.as_ptr(),
            segment_count: checked_u32(self.segments.len())?,
            page_index: snapshot.page_index,
            page_count: snapshot.page_count,
            status: match snapshot.status {
                SnapshotStatus::Idle => 0,
                SnapshotStatus::Composing => 1,
                SnapshotStatus::CandidateVisible => 2,
                SnapshotStatus::Selecting => 3,
            },
            selected_candidate_id: snapshot.selected_candidate_id.unwrap_or(0),
        })
    }

    fn field(&self, field: u32, index: u32) -> Result<&[u16], ErrorCode> {
        match field {
            snapshot_field::PREEDIT if index == 0 => Ok(&self.preedit),
            snapshot_field::PREEDIT => Err(ErrorCode::CandidateOutOfRange),
            snapshot_field::CANDIDATE_TEXT => self
                .candidate_text
                .get(index as usize)
                .map(Vec::as_slice)
                .ok_or(ErrorCode::CandidateOutOfRange),
            snapshot_field::CANDIDATE_CODE => self
                .candidate_code
                .get(index as usize)
                .map(Vec::as_slice)
                .ok_or(ErrorCode::CandidateOutOfRange),
            snapshot_field::SEGMENT_CODE => self
                .segment_code
                .get(index as usize)
                .map(Vec::as_slice)
                .ok_or(ErrorCode::CandidateOutOfRange),
            _ => Err(ErrorCode::InvalidInput),
        }
    }
}

fn utf16_buffer(text: &str) -> Result<Vec<u16>, ErrorCode> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let required = units.len().checked_add(1).ok_or(ErrorCode::ResourceLimit)?;
    checked_u32(required)?;
    let mut terminated = Vec::with_capacity(required);
    terminated.extend(units);
    terminated.push(0);
    Ok(terminated)
}

fn checked_u32(length: usize) -> Result<u32, ErrorCode> {
    u32::try_from(length).map_err(|_| ErrorCode::ResourceLimit)
}

fn status_for_error(code: ErrorCode) -> YivacyStatus {
    YivacyStatus::from_code(code)
}

fn validate_abi(version: u32) -> Result<(), ErrorCode> {
    if version == yivacy_types::ABI_VERSION {
        Ok(())
    } else {
        Err(ErrorCode::AbiMismatch)
    }
}

unsafe fn out_pointer<'a, T>(pointer: *mut *mut T) -> Result<&'a mut *mut T, ErrorCode> {
    if pointer.is_null() {
        return Err(ErrorCode::InvalidInput);
    }
    // SAFETY: the caller promises a writable output pointer for this ABI function.
    Ok(unsafe { &mut *pointer })
}

unsafe fn out_value<'a, T>(pointer: *mut T) -> Result<&'a mut T, ErrorCode> {
    if pointer.is_null() {
        return Err(ErrorCode::InvalidInput);
    }
    // SAFETY: the caller promises a writable output value for this ABI function.
    Ok(unsafe { &mut *pointer })
}

fn create_snapshot_storage(
    snapshot: &Snapshot,
) -> Result<(Box<YivacySnapshotStorage>, YivacySnapshot), ErrorCode> {
    let owned = OwnedSnapshot::from_snapshot(snapshot)?;
    let abi_snapshot = owned.as_abi_snapshot(snapshot)?;
    Ok((Box::new(YivacySnapshotStorage { owned }), abi_snapshot))
}

/// Returns the fixed C ABI version.
#[no_mangle]
pub extern "C" fn yivacy_abi_version() -> u32 {
    yivacy_types::ABI_VERSION
}

/// Allocates an engine using the built-in exact-lookup dictionary.
///
/// # Safety
/// `out_engine` must point to writable storage for one engine pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_load(
    abi_version: u32,
    out_engine: *mut *mut YivacyEngine,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        let output = unsafe { out_pointer(out_engine)? };
        *output = ptr::null_mut();
        *output = Box::into_raw(Box::new(YivacyEngine {
            engine: Engine::new(),
        }));
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Allocates an engine from one verified UTF-8 `.yvp` path.
///
/// # Safety
/// `pack_path_utf8` must be a readable NUL-terminated UTF-8 string and
/// `out_engine` must point to writable storage for one engine pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_load_pack(
    abi_version: u32,
    pack_path_utf8: *const std::ffi::c_char,
    out_engine: *mut *mut YivacyEngine,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        let output = unsafe { out_pointer(out_engine)? };
        *output = ptr::null_mut();
        if pack_path_utf8.is_null() {
            return Err(ErrorCode::InvalidInput);
        }
        let path = unsafe { std::ffi::CStr::from_ptr(pack_path_utf8) }
            .to_str()
            .map_err(|_| ErrorCode::InvalidInput)?;
        let engine =
            Engine::from_pack_file(std::path::Path::new(path)).map_err(|error| error.code())?;
        *output = Box::into_raw(Box::new(YivacyEngine { engine }));
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Creates one profile session owned by the calling thread.
///
/// # Safety
/// `engine` must be a live engine returned by this library; `profile_utf8` must be
/// NUL-terminated readable UTF-8; `out_session` must be writable pointer storage.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_new(
    abi_version: u32,
    engine: *mut YivacyEngine,
    profile_utf8: *const std::ffi::c_char,
    out_session: *mut *mut YivacySession,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        let output = unsafe { out_pointer(out_session)? };
        *output = ptr::null_mut();
        if engine.is_null() || profile_utf8.is_null() {
            return Err(ErrorCode::InvalidInput);
        }
        let profile_id = unsafe { std::ffi::CStr::from_ptr(profile_utf8) }
            .to_str()
            .map_err(|_| ErrorCode::InvalidProfile)?;
        let engine = unsafe { &*engine };
        let engine_clone = engine.engine.clone();
        let session = engine_clone
            .new_session(profile_id)
            .map_err(|error| error.code())?;
        *output = Box::into_raw(Box::new(YivacySession {
            _engine: engine_clone,
            session,
        }));
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Applies one fixed-width action and returns an immutable UTF-16 snapshot view.
/// The caller owns and must free the returned snapshot storage exactly once.
///
/// # Safety
/// `session` must be a live handle used only on its creating thread; `action` must
/// be readable; both output pointers must refer to writable storage.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_handle(
    abi_version: u32,
    session: *mut YivacySession,
    expected_revision: u64,
    action: *const YivacyAction,
    out_storage: *mut *mut YivacySnapshotStorage,
    out_snapshot: *mut YivacySnapshot,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        if session.is_null() || action.is_null() {
            return Err(ErrorCode::InvalidInput);
        }
        let storage_output = unsafe { out_pointer(out_storage)? };
        *storage_output = ptr::null_mut();
        let snapshot_output = unsafe { out_value(out_snapshot)? };
        let action = unsafe { *action }.to_action()?;
        let session = unsafe { &mut *session };
        session
            .session
            .handle(expected_revision, action)
            .map_err(|error| error.code())?;
        let (storage, snapshot) = create_snapshot_storage(session.session.snapshot())?;
        *snapshot_output = snapshot;
        *storage_output = Box::into_raw(storage);
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Commits the selected visible candidate if both revision and candidate id are current.
///
/// # Safety
/// `session` must be a live handle used only on its creating thread; both output pointers
/// must refer to writable storage. The returned snapshot storage must be freed exactly once.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_commit(
    abi_version: u32,
    session: *mut YivacySession,
    expected_revision: u64,
    candidate_id: u32,
    out_storage: *mut *mut YivacySnapshotStorage,
    out_snapshot: *mut YivacySnapshot,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        if session.is_null() {
            return Err(ErrorCode::InvalidInput);
        }
        let storage_output = unsafe { out_pointer(out_storage)? };
        *storage_output = ptr::null_mut();
        let snapshot_output = unsafe { out_value(out_snapshot)? };
        let session = unsafe { &mut *session };
        session
            .session
            .commit_candidate(expected_revision, candidate_id)
            .map_err(|error| error.code())?;
        let (storage, snapshot) = create_snapshot_storage(session.session.snapshot())?;
        *snapshot_output = snapshot;
        *storage_output = Box::into_raw(storage);
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Copies one terminated UTF-16 snapshot field into a caller-owned buffer.
///
/// On `BufferTooSmall`, writes the complete required capacity including the NUL
/// terminator and does not modify the buffer. `index` is zero-based for candidates
/// and segments, and must be zero for `PREEDIT`.
///
/// # Safety
/// `storage` must be live; `out_required` must be writable. `buffer` must refer to
/// `capacity` writable UTF-16 code units whenever it is non-null.
#[no_mangle]
pub unsafe extern "C" fn yivacy_snapshot_copy_utf16(
    abi_version: u32,
    storage: *const YivacySnapshotStorage,
    field: u32,
    index: u32,
    buffer: *mut u16,
    capacity: u32,
    out_required: *mut u32,
) -> YivacyStatus {
    match catch_unwind(AssertUnwindSafe(|| {
        validate_abi(abi_version)?;
        if storage.is_null() {
            return Err(ErrorCode::InvalidInput);
        }
        let required_output = unsafe { out_value(out_required)? };
        let storage = unsafe { &*storage };
        let source = storage.owned.field(field, index)?;
        let required = checked_u32(source.len())?;
        *required_output = required;
        if buffer.is_null() || capacity < required {
            return Err(ErrorCode::BufferTooSmall);
        }
        unsafe { ptr::copy_nonoverlapping(source.as_ptr(), buffer, source.len()) };
        Ok::<_, ErrorCode>(())
    })) {
        Ok(Ok(())) => YivacyStatus::ok(),
        Ok(Err(error)) => status_for_error(error),
        Err(_) => status_for_error(ErrorCode::Internal),
    }
}

/// Releases one immutable snapshot-view allocation.
///
/// # Safety
/// `storage` must be null or a live storage pointer returned by this library, freed once.
#[no_mangle]
pub unsafe extern "C" fn yivacy_snapshot_storage_free(storage: *mut YivacySnapshotStorage) {
    if !storage.is_null() {
        unsafe { drop(Box::from_raw(storage)) };
    }
}

/// Releases a session. A null handle is a no-op.
///
/// # Safety
/// `session` must be null or a live session pointer returned by this library, freed once.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_free(session: *mut YivacySession) {
    if !session.is_null() {
        unsafe { drop(Box::from_raw(session)) };
    }
}

/// Releases an engine. Sessions retain their own shared-engine clone.
///
/// # Safety
/// `engine` must be null or a live engine pointer returned by this library, freed once.
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_free(engine: *mut YivacyEngine) {
    if !engine.is_null() {
        unsafe { drop(Box::from_raw(engine)) };
    }
}

#[cfg(test)]
mod tests {
    use super::{
        action_kind, snapshot_field, yivacy_abi_version, yivacy_engine_free, yivacy_engine_load,
        yivacy_engine_load_pack, yivacy_session_commit, yivacy_session_free, yivacy_session_handle,
        yivacy_session_new, yivacy_snapshot_copy_utf16, yivacy_snapshot_storage_free, YivacyAction,
        YivacyCandidateView, YivacyEngine, YivacySession, YivacySnapshot, YivacySnapshotStorage,
        YivacyStatus,
    };
    use std::ffi::CString;
    use yivacy_types::{ErrorCode, ABI_VERSION};

    #[test]
    fn abi_version_and_stale_abi_are_stable() {
        assert_eq!(yivacy_abi_version(), ABI_VERSION);
        let mut engine: *mut YivacyEngine = std::ptr::null_mut();
        let status = unsafe { yivacy_engine_load(ABI_VERSION + 1, &mut engine) };
        assert_eq!(
            status,
            YivacyStatus {
                code: ErrorCode::AbiMismatch.as_u32()
            }
        );
        let status = unsafe { yivacy_engine_load(ABI_VERSION, &mut engine) };
        assert_eq!(status.code, ErrorCode::Ok.as_u32());
        assert!(!engine.is_null());
        unsafe { yivacy_engine_free(engine) };
    }

    #[test]
    fn ffi_session_exports_utf16_candidates_and_segments() {
        let mut engine: *mut YivacyEngine = std::ptr::null_mut();
        assert_eq!(
            unsafe { yivacy_engine_load(ABI_VERSION, &mut engine) }.code,
            0
        );
        let profile = CString::new("pinyin").unwrap();
        let mut session: *mut YivacySession = std::ptr::null_mut();
        assert_eq!(
            unsafe { yivacy_session_new(ABI_VERSION, engine, profile.as_ptr(), &mut session) }.code,
            0
        );
        let action = YivacyAction {
            kind: action_kind::KEY,
            unicode_scalar: 's' as u32,
            ..YivacyAction::default()
        };
        let mut storage: *mut YivacySnapshotStorage = std::ptr::null_mut();
        let mut snapshot: YivacySnapshot = unsafe { std::mem::zeroed() };
        let status = unsafe {
            yivacy_session_handle(
                ABI_VERSION,
                session,
                0,
                &action,
                &mut storage,
                &mut snapshot,
            )
        };
        assert_eq!(status.code, 0);
        assert!(!storage.is_null());
        assert_eq!(snapshot.preedit_len, 1);
        assert_eq!(unsafe { *snapshot.preedit_utf16 }, b's' as u16);
        assert_eq!(snapshot.candidate_count, 1);
        assert_eq!(snapshot.segment_count, 1);
        let candidate: YivacyCandidateView = unsafe { *snapshot.candidates };
        assert_eq!(candidate.source, 2);
        let mut tiny = [0xaaaa; 1];
        let mut required = 0;
        let too_small = unsafe {
            yivacy_snapshot_copy_utf16(
                ABI_VERSION,
                storage,
                snapshot_field::PREEDIT,
                0,
                tiny.as_mut_ptr(),
                1,
                &mut required,
            )
        };
        assert_eq!(too_small.code, ErrorCode::BufferTooSmall.as_u32());
        assert_eq!(required, 2);
        assert_eq!(tiny, [0xaaaa]);
        let mut full = [0u16; 2];
        let copied = unsafe {
            yivacy_snapshot_copy_utf16(
                ABI_VERSION,
                storage,
                snapshot_field::PREEDIT,
                0,
                full.as_mut_ptr(),
                2,
                &mut required,
            )
        };
        assert_eq!(copied.code, ErrorCode::Ok.as_u32());
        assert_eq!(full, [b's' as u16, 0]);
        unsafe {
            yivacy_snapshot_storage_free(storage);
            yivacy_session_free(session);
            yivacy_engine_free(engine);
        }
    }

    #[test]
    fn host_can_commit_a_candidate_by_snapshot_id() {
        let mut engine: *mut YivacyEngine = std::ptr::null_mut();
        unsafe { yivacy_engine_load(ABI_VERSION, &mut engine) };
        let profile = CString::new("pinyin").unwrap();
        let mut session: *mut YivacySession = std::ptr::null_mut();
        unsafe { yivacy_session_new(ABI_VERSION, engine, profile.as_ptr(), &mut session) };
        let mut revision = 0;
        let mut storage = std::ptr::null_mut();
        let mut snapshot: YivacySnapshot = unsafe { std::mem::zeroed() };
        for ch in "shu".chars() {
            let action = YivacyAction {
                kind: action_kind::KEY,
                unicode_scalar: ch as u32,
                ..YivacyAction::default()
            };
            let status = unsafe {
                yivacy_session_handle(
                    ABI_VERSION,
                    session,
                    revision,
                    &action,
                    &mut storage,
                    &mut snapshot,
                )
            };
            assert_eq!(status.code, 0);
            revision = snapshot.revision;
            // The candidate and its id are borrowed from this storage. Keep the
            // allocation alive until after the next operation has consumed the
            // snapshot-local id.
            if ch != 'u' {
                unsafe { yivacy_snapshot_storage_free(storage) };
                storage = std::ptr::null_mut();
            }
        }
        let id = unsafe { (*snapshot.candidates).id };
        let status = unsafe {
            yivacy_session_commit(
                ABI_VERSION,
                session,
                revision,
                id,
                &mut storage,
                &mut snapshot,
            )
        };
        assert_eq!(status.code, 0);
        assert_eq!(snapshot.status, 0);
        assert_eq!(snapshot.preedit_len, 0);
        assert!(id > 0);
        unsafe {
            yivacy_snapshot_storage_free(storage);
            yivacy_session_free(session);
            yivacy_engine_free(engine);
        }
    }

    #[test]
    fn host_can_load_a_verified_pack_through_the_abi() {
        let path = std::env::temp_dir().join(format!(
            "yivacy-ffi-pack-{}-{}.yvp",
            std::process::id(),
            1u64
        ));
        let dictionary =
            yivacy_dict::MemoryDictionary::new([yivacy_dict::DictionaryEntry::new("词", "ci", 42)]);
        yivacy_pack::write_atomic(&path, &dictionary).expect("pack should write");
        let path_text = CString::new(path.to_string_lossy().as_bytes()).expect("path is c-safe");
        let mut engine: *mut YivacyEngine = std::ptr::null_mut();
        let status =
            unsafe { yivacy_engine_load_pack(ABI_VERSION, path_text.as_ptr(), &mut engine) };
        assert_eq!(status.code, ErrorCode::Ok.as_u32());
        let profile = CString::new("pinyin").unwrap();
        let mut session: *mut YivacySession = std::ptr::null_mut();
        assert_eq!(
            unsafe { yivacy_session_new(ABI_VERSION, engine, profile.as_ptr(), &mut session) }.code,
            ErrorCode::Ok.as_u32()
        );
        let mut revision = 0;
        let mut storage = std::ptr::null_mut();
        let mut snapshot: YivacySnapshot = unsafe { std::mem::zeroed() };
        for ch in ['c', 'i'] {
            let action = YivacyAction {
                kind: action_kind::KEY,
                unicode_scalar: ch as u32,
                ..YivacyAction::default()
            };
            let status = unsafe {
                yivacy_session_handle(
                    ABI_VERSION,
                    session,
                    revision,
                    &action,
                    &mut storage,
                    &mut snapshot,
                )
            };
            assert_eq!(status.code, ErrorCode::Ok.as_u32());
            revision = snapshot.revision;
            unsafe { yivacy_snapshot_storage_free(storage) };
            storage = std::ptr::null_mut();
        }
        assert_eq!(snapshot.candidate_count, 1);
        unsafe {
            yivacy_session_free(session);
            yivacy_engine_free(engine);
        }
        let _ = std::fs::remove_file(path);
    }
}
