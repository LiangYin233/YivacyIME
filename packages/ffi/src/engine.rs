//! Engine opening, extension resource construction, and user learning store FFI.

use crate::{
    destroy_boxed, ffi_guard, optional_path, optional_utf8_str, required_utf8_str,
    YIVACY_OPENCC_S2HK, YIVACY_OPENCC_S2HKP, YIVACY_OPENCC_S2T, YIVACY_OPENCC_S2TW,
    YIVACY_OPENCC_S2TWP, YIVACY_OPENCC_UNCHANGED, YIVACY_OPEN_STAGE_DICTIONARY,
    YIVACY_OPEN_STAGE_NONE, YIVACY_OPEN_STAGE_OCTAGRAM, YIVACY_OPEN_STAGE_PARAMETERS,
    YIVACY_OPEN_STAGE_RERANKER,
};
#[cfg(feature = "user-learning")]
use crate::{
    YIVACY_CANDIDATE_OVERRIDE_BLOCKED, YIVACY_CANDIDATE_OVERRIDE_BOOST,
    YIVACY_CANDIDATE_OVERRIDE_LOWER, YIVACY_CANDIDATE_OVERRIDE_PINNED, YIVACY_USER_CLEAR_ALL,
    YIVACY_USER_CLEAR_FREQUENCY, YIVACY_USER_CLEAR_PERMANENT, YIVACY_USER_SORT_ALPHABETICAL,
    YIVACY_USER_SORT_FREQUENCY, YIVACY_USER_SORT_INSERTION,
};
use std::ffi::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null_mut;
use std::sync::Arc;
#[cfg(feature = "user-learning")]
use yivacy_engine::LearningSink;
use yivacy_engine::{
    default_engine_parameters, Engine, EngineOpenError, EngineOpenOptions, EngineOpenStage,
    EngineParameters, ErrorCode, ExtensionConfig, ExtensionResources, LocalDateTime, ModeRegistry,
    NeuralRerankerInputs, OpenCcProfile, PresentationKind, PresentationTable, SharedResourceBytes,
    YivacyError,
};
#[cfg(feature = "user-learning")]
use yivacy_user::{
    CandidateOverride, CandidateOverrideKind, LearningStore, UserDictionaryClearScope,
    UserDictionaryLayer, UserDictionarySort,
};

/// C-compatible local date and time passed from the host clock callback.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct YivacyLocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub utc_offset_minutes: i16,
    pub unix_seconds: i64,
}

impl From<YivacyLocalDateTime> for LocalDateTime {
    fn from(value: YivacyLocalDateTime) -> Self {
        Self {
            year: value.year,
            month: value.month,
            day: value.day,
            weekday: value.weekday,
            hour: value.hour,
            minute: value.minute,
            second: value.second,
            utc_offset_minutes: value.utc_offset_minutes,
            unix_seconds: value.unix_seconds,
        }
    }
}

/// Optional host clock callback invoked by the `time\` mode provider.
pub type YivacyClockFn = Option<
    unsafe extern "C" fn(user_data: *mut c_void, out_time: *mut YivacyLocalDateTime) -> bool,
>;

/// C-compatible extension configuration mirroring [`ExtensionConfig`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YivacyExtensionConfig {
    pub emoji_enabled: bool,
    pub symbol_enabled: bool,
    pub opencc_profile: u32,
}

impl Default for YivacyExtensionConfig {
    fn default() -> Self {
        Self {
            emoji_enabled: true,
            symbol_enabled: true,
            opencc_profile: YIVACY_OPENCC_UNCHANGED,
        }
    }
}

/// Optional host buffer release callback for zero-copy [`YivacyBytesView`].
pub type YivacyBufferReleaseFn = Option<unsafe extern "C" fn(user_data: *mut c_void)>;

/// Read-only byte buffer passed from host to engine.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyBytesView {
    pub data: *const u8,
    pub len: usize,
    pub release: YivacyBufferReleaseFn,
    pub user_data: *mut c_void,
}

impl Default for YivacyBytesView {
    fn default() -> Self {
        Self {
            data: std::ptr::null(),
            len: 0,
            release: None,
            user_data: null_mut(),
        }
    }
}

/// Options accepted by [`yivacy_engine_open`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyEngineOpenOptions {
    pub struct_size: u32,
    pub dictionary: YivacyBytesView,
    pub octagram: YivacyBytesView,
    pub reranker_onnx: YivacyBytesView,
    pub reranker_tokenizer: YivacyBytesView,
    pub reranker_weights: YivacyBytesView,
    pub ort_dylib_path: *const c_char,
    pub parameters_json: *const c_char,
    pub extension_config: YivacyExtensionConfig,
    pub emoji_overrides_json: YivacyBytesView,
    pub symbol_overrides_json: YivacyBytesView,
    pub clock_fn: YivacyClockFn,
    pub clock_user_data: *mut c_void,
    pub learning_store: *const YivacyLearningStore,
}

/// Opaque handle owning a shared [`LearningStore`].
#[cfg(feature = "user-learning")]
pub struct YivacyLearningStore {
    pub(crate) inner: Arc<LearningStore>,
}

/// Stub handle compiled when `user-learning` is disabled.
#[cfg(not(feature = "user-learning"))]
pub struct YivacyLearningStore {
    _private: (),
}

/// Opaque handle owning an immutable [`Engine`].
pub struct YivacyEngine {
    pub(crate) inner: Engine,
}

fn opencc_profile_from_u32(value: u32) -> Result<OpenCcProfile, YivacyError> {
    match value {
        YIVACY_OPENCC_UNCHANGED => Ok(OpenCcProfile::Unchanged),
        YIVACY_OPENCC_S2T => Ok(OpenCcProfile::S2t),
        YIVACY_OPENCC_S2TW => Ok(OpenCcProfile::S2tw),
        YIVACY_OPENCC_S2TWP => Ok(OpenCcProfile::S2twp),
        YIVACY_OPENCC_S2HK => Ok(OpenCcProfile::S2hk),
        YIVACY_OPENCC_S2HKP => Ok(OpenCcProfile::S2hkp),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

fn stage_to_u32(stage: EngineOpenStage) -> u32 {
    match stage {
        EngineOpenStage::Dictionary => YIVACY_OPEN_STAGE_DICTIONARY,
        EngineOpenStage::Octagram => YIVACY_OPEN_STAGE_OCTAGRAM,
        EngineOpenStage::Reranker => YIVACY_OPEN_STAGE_RERANKER,
        EngineOpenStage::Parameters => YIVACY_OPEN_STAGE_PARAMETERS,
    }
}

const UNIX_EPOCH_DATE_TIME: LocalDateTime = LocalDateTime {
    year: 1970,
    month: 1,
    day: 1,
    weekday: 4,
    hour: 0,
    minute: 0,
    second: 0,
    utc_offset_minutes: 0,
    unix_seconds: 0,
};

const _: () = assert!(std::mem::size_of::<YivacyEngineOpenOptions>() <= u32::MAX as usize);

/// Initializes a [`YivacyEngineOpenOptions`] struct with default values.
///
/// # Safety
///
/// `out_options` must be null or a valid, writable pointer to [`YivacyEngineOpenOptions`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_open_options_init(
    out_options: *mut YivacyEngineOpenOptions,
) {
    if out_options.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let defaults = YivacyEngineOpenOptions {
            struct_size: std::mem::size_of::<YivacyEngineOpenOptions>() as u32,
            dictionary: YivacyBytesView::default(),
            octagram: YivacyBytesView::default(),
            reranker_onnx: YivacyBytesView::default(),
            reranker_tokenizer: YivacyBytesView::default(),
            reranker_weights: YivacyBytesView::default(),
            ort_dylib_path: std::ptr::null(),
            parameters_json: std::ptr::null(),
            extension_config: YivacyExtensionConfig::default(),
            emoji_overrides_json: YivacyBytesView::default(),
            symbol_overrides_json: YivacyBytesView::default(),
            clock_fn: None,
            clock_user_data: null_mut(),
            learning_store: std::ptr::null(),
        };
        // SAFETY: Caller guarantees `out_options` is valid and writable.
        unsafe {
            *out_options = defaults;
        }
    }));
}

#[cfg(feature = "user-learning")]
fn parse_clear_scope(scope: u32) -> Result<UserDictionaryClearScope, YivacyError> {
    match scope {
        YIVACY_USER_CLEAR_FREQUENCY => Ok(UserDictionaryClearScope::Frequency),
        YIVACY_USER_CLEAR_PERMANENT => Ok(UserDictionaryClearScope::Permanent),
        YIVACY_USER_CLEAR_ALL => Ok(UserDictionaryClearScope::All),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

/// Opens a SQLite-backed user learning store at `db_path`.
///
/// # Safety
///
/// `db_path` must point to a valid NUL-terminated UTF-8 path string, and
/// `out_store` must be a valid, writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_open(
    db_path: *const c_char,
    out_store: *mut *mut YivacyLearningStore,
) -> u32 {
    ffi_guard(|| {
        if out_store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_store` is non-null and writable per contract.
        unsafe {
            *out_store = null_mut();
        }
        // SAFETY: `db_path` is checked by `required_utf8_str`.
        let path = unsafe { required_utf8_str(db_path) }?;
        #[cfg(feature = "user-learning")]
        {
            let store = LearningStore::open(path)?;
            let boxed = Box::new(YivacyLearningStore {
                inner: Arc::new(store),
            });
            // SAFETY: `out_store` is valid and writable.
            unsafe {
                *out_store = Box::into_raw(boxed);
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = path;
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Flushes queued learning events to SQLite.
///
/// # Safety
///
/// `store` must be a valid pointer obtained from [`yivacy_learning_store_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_flush(store: *const YivacyLearningStore) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and borrowed for the duration of the call.
            let store = unsafe { &*store };
            store.inner.flush()
        }
        #[cfg(not(feature = "user-learning"))]
        {
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Borrowed view of an opaque [`YivacyBuffer`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyBufferView {
    pub data: *const u8,
    pub len: usize,
}

/// Opaque handle owning a byte buffer returned by the FFI (e.g. JSON export).
pub struct YivacyBuffer {
    _bytes: Box<[u8]>,
    view: YivacyBufferView,
}

/// Exports user learning data as a [`YivacyBuffer`] (NUL-terminated UTF-8 JSON;
/// `view.len` excludes the trailing NUL).
///
/// # Safety
///
/// `store` must be a valid store handle, and `out_buffer` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_export_json(
    store: *const YivacyLearningStore,
    out_buffer: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        if out_buffer.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_buffer` is non-null and writable per contract.
        unsafe {
            *out_buffer = null_mut();
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            let bytes = store.inner.export_json()?;
            // SAFETY: `out_buffer` is valid and writable.
            unsafe {
                *out_buffer = boxed_json_buffer(bytes);
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Returns the borrowed view of a [`YivacyBuffer`].
///
/// # Safety
///
/// `buffer` must be null or a valid pointer returned by
/// [`yivacy_learning_store_export_json`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_buffer_view(
    buffer: *const YivacyBuffer,
) -> *const YivacyBufferView {
    if buffer.is_null() {
        return std::ptr::null();
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `buffer` is non-null and valid per contract.
        let buffer = unsafe { &*buffer };
        &buffer.view as *const YivacyBufferView
    }))
    .unwrap_or(std::ptr::null())
}

/// Destroys a [`YivacyBuffer`] handle.
///
/// # Safety
///
/// `buffer` must be null or a unique pointer returned by
/// [`yivacy_learning_store_export_json`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_buffer_destroy(buffer: *mut YivacyBuffer) {
    // SAFETY: Caller passes null or a unique handle.
    unsafe {
        destroy_boxed(buffer);
    }
}

/// Atomically merges a validated user learning JSON backup into `store`.
///
/// # Safety
///
/// `store` must be valid, and `bytes` must point to `len` readable bytes (or be ignored if `len == 0`).
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_merge_json(
    store: *const YivacyLearningStore,
    bytes: *const u8,
    len: usize,
) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        if bytes.is_null() || len == 0 {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is valid and `bytes` covers `len` readable bytes per contract.
            let (store, slice) = unsafe { (&*store, std::slice::from_raw_parts(bytes, len)) };
            store.inner.merge_json(slice).map(|_| ())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (bytes, len);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

#[cfg(feature = "user-learning")]
fn boxed_json_buffer(mut bytes: Vec<u8>) -> *mut YivacyBuffer {
    let len = bytes.len();
    bytes.push(0);
    let boxed = bytes.into_boxed_slice();
    let view = YivacyBufferView {
        data: boxed.as_ptr(),
        len,
    };
    Box::into_raw(Box::new(YivacyBuffer {
        _bytes: boxed,
        view,
    }))
}

#[cfg(feature = "user-learning")]
fn parse_user_layer(layer: u32) -> Result<UserDictionaryLayer, YivacyError> {
    match layer {
        YIVACY_USER_CLEAR_FREQUENCY => Ok(UserDictionaryLayer::Frequency),
        YIVACY_USER_CLEAR_PERMANENT => Ok(UserDictionaryLayer::Permanent),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

#[cfg(feature = "user-learning")]
fn parse_user_sort(sort: u32) -> Result<UserDictionarySort, YivacyError> {
    match sort {
        YIVACY_USER_SORT_FREQUENCY => Ok(UserDictionarySort::Frequency),
        YIVACY_USER_SORT_INSERTION => Ok(UserDictionarySort::Insertion),
        YIVACY_USER_SORT_ALPHABETICAL => Ok(UserDictionarySort::Alphabetical),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

/// Lists user dictionary entries for `layer` (`YIVACY_USER_CLEAR_FREQUENCY` or
/// `YIVACY_USER_CLEAR_PERMANENT`) as a UTF-8 JSON [`YivacyBuffer`].
///
/// `sort` orders the layer before the page window is taken
/// (`YIVACY_USER_SORT_FREQUENCY`, `YIVACY_USER_SORT_INSERTION`, or
/// `YIVACY_USER_SORT_ALPHABETICAL`). `search` is null or a NUL-terminated
/// UTF-8 needle matched case-insensitively against both code and text after
/// trimming; the returned `total_count` counts the filtered rows.
///
/// # Safety
///
/// `store` must be valid, `search` must be null or a NUL-terminated UTF-8
/// string, and `out_json` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_list_entries(
    store: *const YivacyLearningStore,
    layer: u32,
    offset: u64,
    page_size: u8,
    sort: u32,
    search: *const c_char,
    out_json: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        if out_json.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_json` is non-null and writable per contract.
        unsafe {
            *out_json = null_mut();
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            let layer = parse_user_layer(layer)?;
            let sort = parse_user_sort(sort)?;
            // SAFETY: `search` is null or a NUL-terminated UTF-8 string per contract.
            let search = unsafe { optional_utf8_str(search) }?.unwrap_or_default();
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            let page =
                store
                    .inner
                    .dictionary_page(layer, offset, page_size, sort, search.to_owned())?;
            let json =
                serde_json::to_vec(&page).map_err(|_| YivacyError::new(ErrorCode::Internal))?;
            // SAFETY: `out_json` is valid and writable.
            unsafe {
                *out_json = boxed_json_buffer(json);
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (layer, offset, page_size, sort, search);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Deletes one user dictionary entry by normalized `code` and surface `text`
/// from both user layers, writing the deleted row count to `out_deleted_rows`.
///
/// # Safety
///
/// `store` must be valid, `code` and `text` must be valid NUL-terminated UTF-8
/// strings, and `out_deleted_rows` must be null or a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_delete_entry(
    store: *const YivacyLearningStore,
    code: *const c_char,
    text: *const c_char,
    out_deleted_rows: *mut u64,
) -> u32 {
    ffi_guard(|| {
        if !out_deleted_rows.is_null() {
            // SAFETY: `out_deleted_rows` is non-null and writable per contract.
            unsafe {
                *out_deleted_rows = 0;
            }
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `code` and `text` are checked by `required_utf8_str`.
        let code = unsafe { required_utf8_str(code) }?;
        // SAFETY: `text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(text) }?;
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            let deleted = store
                .inner
                .delete_dictionary_entry(code.to_owned(), text.to_owned())?;
            if !out_deleted_rows.is_null() {
                // SAFETY: `out_deleted_rows` is non-null and writable per contract.
                unsafe {
                    *out_deleted_rows = deleted;
                }
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (code, text);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

#[cfg(feature = "user-learning")]
fn parse_override_kind(kind: u32) -> Result<CandidateOverrideKind, YivacyError> {
    match kind {
        YIVACY_CANDIDATE_OVERRIDE_BLOCKED => Ok(CandidateOverrideKind::Blocked),
        YIVACY_CANDIDATE_OVERRIDE_PINNED => Ok(CandidateOverrideKind::Pinned),
        YIVACY_CANDIDATE_OVERRIDE_BOOST => Ok(CandidateOverrideKind::Boost),
        YIVACY_CANDIDATE_OVERRIDE_LOWER => Ok(CandidateOverrideKind::Lower),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

/// Records or replaces the candidate override stored for `code` and `text`.
///
/// `kind` is one of `YIVACY_CANDIDATE_OVERRIDE_*`; the ranking offset always
/// comes from the kind's fixed tier.
///
/// # Safety
///
/// `store` must be valid, and `code` and `text` must be valid NUL-terminated
/// UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_set_override(
    store: *const YivacyLearningStore,
    code: *const c_char,
    text: *const c_char,
    kind: u32,
) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `code` and `text` are checked by `required_utf8_str`.
        let code = unsafe { required_utf8_str(code) }?;
        // SAFETY: `text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(text) }?;
        #[cfg(feature = "user-learning")]
        {
            let kind = parse_override_kind(kind)?;
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            store.inner.set_override(
                code.to_owned(),
                text.to_owned(),
                kind,
                CandidateOverride::new(kind).weight,
            )
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (code, text, kind);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Removes the candidate override stored for `code` and `text`.
///
/// # Safety
///
/// `store` must be valid, and `code` and `text` must be valid NUL-terminated
/// UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_clear_override(
    store: *const YivacyLearningStore,
    code: *const c_char,
    text: *const c_char,
) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `code` and `text` are checked by `required_utf8_str`.
        let code = unsafe { required_utf8_str(code) }?;
        // SAFETY: `text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(text) }?;
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            store.inner.clear_override(code.to_owned(), text.to_owned())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (code, text);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Removes every stored candidate override.
///
/// # Safety
///
/// `store` must be a valid handle obtained from [`yivacy_learning_store_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_clear_all_overrides(
    store: *const YivacyLearningStore,
) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            store.inner.clear_all_overrides()
        }
        #[cfg(not(feature = "user-learning"))]
        {
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Lists one bounded page of stored candidate overrides as a UTF-8 JSON
/// [`YivacyBuffer`].
///
/// # Safety
///
/// `store` must be valid, and `out_json` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_list_overrides(
    store: *const YivacyLearningStore,
    offset: u64,
    page_size: u8,
    out_json: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        if out_json.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_json` is non-null and writable per contract.
        unsafe {
            *out_json = null_mut();
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            let page = store.inner.override_page(offset, page_size)?;
            let json =
                serde_json::to_vec(&page).map_err(|_| YivacyError::new(ErrorCode::Internal))?;
            // SAFETY: `out_json` is valid and writable.
            unsafe {
                *out_json = boxed_json_buffer(json);
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = (offset, page_size);
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Clears the requested user dictionary scope in `store`.
///
/// # Safety
///
/// `store` must be a valid handle obtained from [`yivacy_learning_store_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_clear(
    store: *const YivacyLearningStore,
    scope: u32,
) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            let scope = parse_clear_scope(scope)?;
            // SAFETY: `store` is valid and borrowed for this call.
            let store = unsafe { &*store };
            store.inner.clear_dictionary(scope)
        }
        #[cfg(not(feature = "user-learning"))]
        {
            let _ = scope;
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Closes and destroys a [`YivacyLearningStore`] handle.
///
/// # Safety
///
/// `store` must be null or a unique pointer returned by [`yivacy_learning_store_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_destroy(store: *mut YivacyLearningStore) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_learning_store_open`.
    unsafe {
        destroy_boxed(store);
    }
}

struct HostBufferGuard {
    data: *const u8,
    len: usize,
    release: unsafe extern "C" fn(*mut c_void),
    user_data: usize,
}

// SAFETY: Host contract guarantees `data[0..len]` is immutable and `release` is thread-safe.
unsafe impl Send for HostBufferGuard {}
// SAFETY: Shared read-only slice for the lifetime of the `Arc`.
unsafe impl Sync for HostBufferGuard {}

impl AsRef<[u8]> for HostBufferGuard {
    fn as_ref(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: Validated non-null and bounded by `len` when `len > 0`.
            unsafe { std::slice::from_raw_parts(self.data, self.len) }
        }
    }
}

impl Drop for HostBufferGuard {
    fn drop(&mut self) {
        // SAFETY: Host provided a valid `release` callback and matching `user_data`.
        unsafe {
            (self.release)(self.user_data as *mut c_void);
        }
    }
}

/// Converts a [`YivacyBytesView`] into an optional [`SharedResourceBytes`].
///
/// When `view.release` is `Some`, ownership of the release callback is captured
/// immediately so that even subsequent validation errors invoke `release` once.
unsafe fn bytes_view_to_shared(
    view: YivacyBytesView,
) -> Result<Option<SharedResourceBytes>, YivacyError> {
    match view.release {
        Some(release) => {
            let guard = Arc::new(HostBufferGuard {
                data: view.data,
                len: view.len,
                release,
                user_data: view.user_data as usize,
            });
            if view.data.is_null() {
                if view.len == 0 {
                    return Ok(None);
                }
                return Err(YivacyError::new(ErrorCode::InvalidInput));
            }
            Ok(Some(guard as SharedResourceBytes))
        }
        None => {
            if view.data.is_null() {
                if view.len == 0 {
                    return Ok(None);
                }
                return Err(YivacyError::new(ErrorCode::InvalidInput));
            }
            let slice = if view.len == 0 {
                &[]
            } else {
                // SAFETY: Caller guarantees `view.data[0..view.len]` is valid for this call.
                unsafe { std::slice::from_raw_parts(view.data, view.len) }
            };
            Ok(Some(Arc::new(slice.to_vec()) as SharedResourceBytes))
        }
    }
}

fn build_extension_resources(
    emoji_overrides: Option<SharedResourceBytes>,
    symbol_overrides: Option<SharedResourceBytes>,
    clock_fn: YivacyClockFn,
    clock_user_data: *mut c_void,
) -> Result<ExtensionResources, YivacyError> {
    let emoji_str = emoji_overrides
        .as_ref()
        .map(|bytes| {
            std::str::from_utf8(bytes.as_ref().as_ref())
                .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))
        })
        .transpose()?;
    let symbol_str = symbol_overrides
        .as_ref()
        .map(|bytes| {
            std::str::from_utf8(bytes.as_ref().as_ref())
                .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))
        })
        .transpose()?;
    let emoji_table = PresentationTable::from_overrides_json(PresentationKind::Emoji, emoji_str)?;
    let symbol_table =
        PresentationTable::from_overrides_json(PresentationKind::Symbol, symbol_str)?;
    let mode_registry = match clock_fn {
        Some(callback) => {
            // Store the opaque host context pointer as an integer across `Send + Sync`
            // closure bounds. The host owns the callback code and user data until
            // `yivacy_engine_close` returns; a null user-data pointer is passed through
            // unchanged for callbacks that use it as an optional context.
            let user_data_addr = clock_user_data as usize;
            ModeRegistry::builtin_with_clock(move || {
                let mut time = YivacyLocalDateTime::default();
                // SAFETY: `callback` and `user_data_addr` were provided by the host and
                // remain valid and thread-safe for the lifetime of the opened engine.
                let ok = unsafe { callback(user_data_addr as *mut c_void, &mut time) };
                if ok {
                    LocalDateTime::from(time)
                } else {
                    UNIX_EPOCH_DATE_TIME
                }
            })
        }
        None => {
            // A null callback is the disabled form; its user-data pointer is ignored.
            ModeRegistry::builtin()
        }
    };
    Ok(ExtensionResources::new(
        emoji_table,
        symbol_table,
        mode_registry,
    ))
}

fn set_stage(out_stage: *mut u32, stage: u32) {
    if !out_stage.is_null() {
        // SAFETY: Caller passed a valid writable pointer when non-null.
        unsafe {
            *out_stage = stage;
        }
    }
}

/// # Safety
///
/// All C string fields in `opts` must be null or NUL-terminated UTF-8 strings,
/// all [`YivacyBytesView`] fields must satisfy the `YivacyBytesView` contract, and
/// `opts.learning_store` must be null or a valid [`YivacyLearningStore`] pointer.
unsafe fn parse_open_options(
    opts: &YivacyEngineOpenOptions,
) -> Result<EngineOpenOptions, (u32, YivacyError)> {
    // Capture all release callbacks upfront so any validation failure releases them once.
    // SAFETY: Caller guarantees all `YivacyBytesView` and C string pointers are valid.
    let (
        dictionary_bytes,
        octagram_bytes,
        reranker_onnx,
        reranker_tokenizer,
        reranker_weights,
        emoji_overrides,
        symbol_overrides,
        ort_dylib_path,
        parameters_json,
    ) = unsafe {
        (
            bytes_view_to_shared(opts.dictionary),
            bytes_view_to_shared(opts.octagram),
            bytes_view_to_shared(opts.reranker_onnx),
            bytes_view_to_shared(opts.reranker_tokenizer),
            bytes_view_to_shared(opts.reranker_weights),
            bytes_view_to_shared(opts.emoji_overrides_json),
            bytes_view_to_shared(opts.symbol_overrides_json),
            optional_path(opts.ort_dylib_path),
            optional_utf8_str(opts.parameters_json),
        )
    };
    let dictionary_bytes = dictionary_bytes.map_err(|e| (YIVACY_OPEN_STAGE_DICTIONARY, e))?;
    let octagram_bytes = octagram_bytes.map_err(|e| (YIVACY_OPEN_STAGE_OCTAGRAM, e))?;
    let reranker_onnx = reranker_onnx.map_err(|e| (YIVACY_OPEN_STAGE_RERANKER, e))?;
    let reranker_tokenizer = reranker_tokenizer.map_err(|e| (YIVACY_OPEN_STAGE_RERANKER, e))?;
    let reranker_weights = reranker_weights.map_err(|e| (YIVACY_OPEN_STAGE_RERANKER, e))?;
    let emoji_overrides = emoji_overrides.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let symbol_overrides = symbol_overrides.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let ort_dylib_path = ort_dylib_path.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let parameters_json = parameters_json.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;

    let parameters = match parameters_json {
        Some(json) => serde_json::from_str::<EngineParameters>(json)
            .map(Arc::new)
            .map_err(|_| {
                (
                    YIVACY_OPEN_STAGE_PARAMETERS,
                    YivacyError::new(ErrorCode::Parse),
                )
            })?,
        None => Arc::clone(default_engine_parameters()),
    };

    let opencc_profile = opencc_profile_from_u32(opts.extension_config.opencc_profile)
        .map_err(|error| (YIVACY_OPEN_STAGE_PARAMETERS, error))?;

    let reranker_inputs = match (reranker_onnx, reranker_tokenizer, reranker_weights) {
        (None, None, None) => None,
        (Some(onnx_bytes), Some(tokenizer_bytes), Some(weights_bytes)) => {
            Some(NeuralRerankerInputs {
                onnx_bytes,
                tokenizer_bytes,
                weights_bytes,
                dylib_path: ort_dylib_path,
            })
        }
        _ => {
            return Err((
                YIVACY_OPEN_STAGE_RERANKER,
                YivacyError::new(ErrorCode::InvalidInput),
            ));
        }
    };

    let resources = build_extension_resources(
        emoji_overrides,
        symbol_overrides,
        opts.clock_fn,
        opts.clock_user_data,
    )
    .map_err(|error| (YIVACY_OPEN_STAGE_NONE, error))?;

    let mut engine_opts = EngineOpenOptions::new();
    engine_opts.dictionary_bytes = dictionary_bytes;
    engine_opts.octagram_bytes = octagram_bytes;
    engine_opts.reranker_inputs = reranker_inputs;
    engine_opts.parameters = parameters;
    engine_opts.extension_config = ExtensionConfig {
        emoji_enabled: opts.extension_config.emoji_enabled,
        symbol_enabled: opts.extension_config.symbol_enabled,
        opencc_profile,
    };
    engine_opts.extension_resources = Some(Arc::new(resources));

    if !opts.learning_store.is_null() {
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: Non-null `learning_store` is a valid handle owned by the caller.
            let store = unsafe { &*opts.learning_store };
            engine_opts.learning_sink = Some(Arc::clone(&store.inner) as Arc<dyn LearningSink>);
        }
        #[cfg(not(feature = "user-learning"))]
        {
            return Err((
                YIVACY_OPEN_STAGE_NONE,
                YivacyError::new(ErrorCode::UnsupportedPack),
            ));
        }
    }

    Ok(engine_opts)
}

/// Opens a shared [`YivacyEngine`] from C options.
///
/// # Safety
///
/// `options` must point to a valid [`YivacyEngineOpenOptions`] initialized with
/// `struct_size == sizeof(YivacyEngineOpenOptions)`, `out_engine` must be writable,
/// and `out_stage` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_open(
    options: *const YivacyEngineOpenOptions,
    out_engine: *mut *mut YivacyEngine,
    out_stage: *mut u32,
) -> u32 {
    ffi_guard(|| {
        set_stage(out_stage, YIVACY_OPEN_STAGE_NONE);
        if out_engine.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_engine` is non-null and writable per contract.
        unsafe {
            *out_engine = null_mut();
        }
        if options.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `options` is non-null and points to `YivacyEngineOpenOptions`.
        let opts = unsafe { &*options };
        if opts.struct_size as usize != std::mem::size_of::<YivacyEngineOpenOptions>() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }

        // SAFETY: Pointer validity of `opts` fields is forwarded from caller contract.
        let engine_opts = unsafe { parse_open_options(opts) }.map_err(|(stage, error)| {
            set_stage(out_stage, stage);
            error
        })?;

        let engine = Engine::open(engine_opts).map_err(|EngineOpenError { stage, error }| {
            set_stage(out_stage, stage_to_u32(stage));
            error
        })?;

        let boxed = Box::new(YivacyEngine { inner: engine });
        // SAFETY: `out_engine` is valid and writable.
        unsafe {
            *out_engine = Box::into_raw(boxed);
        }
        Ok(())
    })
}

/// Returns the number of candidate rows in the loaded dictionary.
///
/// # Safety
///
/// `engine` must be null or a valid pointer returned by [`yivacy_engine_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_dictionary_size(engine: *const YivacyEngine) -> usize {
    if engine.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `engine` is non-null and valid per contract.
        let engine = unsafe { &*engine };
        engine.inner.dictionary_size()
    }))
    .unwrap_or(0)
}

/// Destroys a [`YivacyEngine`] handle.
///
/// # Safety
///
/// `engine` must be null or a unique pointer returned by [`yivacy_engine_open`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_destroy(engine: *mut YivacyEngine) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_engine_open`.
    unsafe {
        destroy_boxed(engine);
    }
}
