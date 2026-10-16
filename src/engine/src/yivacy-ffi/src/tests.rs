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
    let status = unsafe { yivacy_engine_load(ABI_VERSION - 1, &mut engine) };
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
    let mut session: *mut YivacySession = std::ptr::null_mut();
    assert_eq!(
        unsafe { yivacy_session_new(ABI_VERSION, engine, &mut session) }.code,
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
        yivacy_session_handle(ABI_VERSION, session, &action, &mut storage, &mut snapshot)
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
    let mut session: *mut YivacySession = std::ptr::null_mut();
    unsafe { yivacy_session_new(ABI_VERSION, engine, &mut session) };
    // The session owns the shared resources it needs after the engine handle closes.
    unsafe { yivacy_engine_free(engine) };
    let mut storage = std::ptr::null_mut();
    let mut snapshot: YivacySnapshot = unsafe { std::mem::zeroed() };
    for ch in "shu".chars() {
        let action = YivacyAction {
            kind: action_kind::KEY,
            unicode_scalar: ch as u32,
            ..YivacyAction::default()
        };
        let status = unsafe {
            yivacy_session_handle(ABI_VERSION, session, &action, &mut storage, &mut snapshot)
        };
        assert_eq!(status.code, 0);
        // The candidate and its id are borrowed from this storage. Keep the
        // allocation alive until after the next operation has consumed the
        // snapshot-local id.
        if ch != 'u' {
            unsafe { yivacy_snapshot_storage_free(storage) };
            storage = std::ptr::null_mut();
        }
    }
    let candidate: YivacyCandidateView = unsafe { *snapshot.candidates };
    let id = candidate.id;
    assert!(candidate.text_len > 0);
    let expected_text = String::from_utf16(unsafe {
        std::slice::from_raw_parts(candidate.text_utf16, candidate.text_len as usize)
    })
    .unwrap();
    unsafe { yivacy_snapshot_storage_free(storage) };
    storage = std::ptr::null_mut();
    let status =
        unsafe { yivacy_session_commit(ABI_VERSION, session, id, &mut storage, &mut snapshot) };
    assert_eq!(status.code, 0);
    assert_eq!(snapshot.status, 0);
    assert_eq!(snapshot.preedit_len, 0);
    assert!(id > 0);
    let mut required = 0;
    let sizing = unsafe {
        yivacy_snapshot_copy_utf16(
            ABI_VERSION,
            storage,
            snapshot_field::COMMITTED_TEXT,
            0,
            std::ptr::null_mut(),
            0,
            &mut required,
        )
    };
    assert_eq!(sizing.code, ErrorCode::BufferTooSmall.as_u32());
    let mut committed = vec![0u16; required as usize];
    let copied = unsafe {
        yivacy_snapshot_copy_utf16(
            ABI_VERSION,
            storage,
            snapshot_field::COMMITTED_TEXT,
            0,
            committed.as_mut_ptr(),
            committed.len() as u32,
            &mut required,
        )
    };
    assert_eq!(copied.code, ErrorCode::Ok.as_u32());
    let committed_text = String::from_utf16(&committed[..required as usize - 1]).unwrap();
    assert_eq!(committed_text, expected_text);
    unsafe {
        yivacy_snapshot_storage_free(storage);
        yivacy_session_free(session);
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
        yivacy_dict::MemoryDictionary::new([yivacy_dict::DictionaryEntry::from_syllables(
            "词",
            ["ci"],
            42,
        )]);
    std::fs::write(&path, yivacy_pack::encode(&dictionary)).expect("pack should write");
    let path_text = CString::new(path.to_string_lossy().as_bytes()).expect("path is c-safe");
    let mut engine: *mut YivacyEngine = std::ptr::null_mut();
    let status = unsafe { yivacy_engine_load_pack(ABI_VERSION, path_text.as_ptr(), &mut engine) };
    assert_eq!(status.code, ErrorCode::Ok.as_u32());
    let mut session: *mut YivacySession = std::ptr::null_mut();
    assert_eq!(
        unsafe { yivacy_session_new(ABI_VERSION, engine, &mut session) }.code,
        ErrorCode::Ok.as_u32()
    );
    let mut storage = std::ptr::null_mut();
    let mut snapshot: YivacySnapshot = unsafe { std::mem::zeroed() };
    for ch in ['c', 'i'] {
        let action = YivacyAction {
            kind: action_kind::KEY,
            unicode_scalar: ch as u32,
            ..YivacyAction::default()
        };
        let status = unsafe {
            yivacy_session_handle(ABI_VERSION, session, &action, &mut storage, &mut snapshot)
        };
        assert_eq!(status.code, ErrorCode::Ok.as_u32());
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
