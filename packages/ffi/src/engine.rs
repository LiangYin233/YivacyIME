//! Engine opening, extension resource construction, and user learning store FFI.

use crate::{
    destroy_boxed, ffi_guard, optional_path, optional_utf8_str, required_utf8_str,
    YIVACY_OPENCC_S2HK, YIVACY_OPENCC_S2HKP, YIVACY_OPENCC_S2T, YIVACY_OPENCC_S2TW,
    YIVACY_OPENCC_S2TWP, YIVACY_OPENCC_UNCHANGED, YIVACY_OPEN_STAGE_DICTIONARY,
    YIVACY_OPEN_STAGE_NONE, YIVACY_OPEN_STAGE_OCTAGRAM, YIVACY_OPEN_STAGE_PARAMETERS,
    YIVACY_OPEN_STAGE_RERANKER,
};
#[cfg(feature = "user-learning")]
use crate::{YIVACY_USER_CLEAR_ALL, YIVACY_USER_CLEAR_FREQUENCY, YIVACY_USER_CLEAR_PERMANENT};
use std::ffi::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::Arc;
#[cfg(feature = "user-learning")]
use yivacy_engine::LearningSink;
use yivacy_engine::{
    default_engine_parameters, EmojiTable, Engine, EngineOpenError, EngineOpenOptions,
    EngineOpenStage, EngineParameters, ErrorCode, ExtensionConfig, ExtensionResources,
    LocalDateTime, ModeRegistry, NeuralRerankerPaths, OpenCcProfile, SymbolTable, YivacyError,
};
#[cfg(feature = "user-learning")]
use yivacy_user::{LearningStore, UserDictionaryClearScope};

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

/// Options accepted by [`yivacy_engine_open`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyEngineOpenOptions {
    pub struct_size: u32,
    pub dictionary_path: *const c_char,
    pub allow_missing_dictionary: bool,
    pub octagram_path: *const c_char,
    pub reranker_dir: *const c_char,
    pub ort_dylib_path: *const c_char,
    pub parameters_json: *const c_char,
    pub extension_config: YivacyExtensionConfig,
    pub emoji_overrides_path: *const c_char,
    pub symbol_overrides_path: *const c_char,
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
            dictionary_path: std::ptr::null(),
            allow_missing_dictionary: false,
            octagram_path: std::ptr::null(),
            reranker_dir: std::ptr::null(),
            ort_dylib_path: std::ptr::null(),
            parameters_json: std::ptr::null(),
            extension_config: YivacyExtensionConfig::default(),
            emoji_overrides_path: std::ptr::null(),
            symbol_overrides_path: std::ptr::null(),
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

/// Exports user learning data as UTF-8 JSON allocated for [`crate::yivacy_buffer_free`].
///
/// # Safety
///
/// `store` must be a valid store handle, and `out_bytes`/`out_len` must be valid writable pointers.
#[no_mangle]
pub unsafe extern "C" fn yivacy_learning_store_export_json(
    store: *const YivacyLearningStore,
    out_bytes: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    ffi_guard(|| {
        if out_bytes.is_null() || out_len.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_bytes` and `out_len` are non-null and writable per contract.
        unsafe {
            *out_bytes = null_mut();
            *out_len = 0;
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid.
            let store = unsafe { &*store };
            let bytes = store.inner.export_json()?;
            let len = bytes.len();
            if len > 0 {
                let raw = Box::into_raw(bytes.into_boxed_slice()).cast::<u8>();
                // SAFETY: `out_bytes` and `out_len` are valid and writable.
                unsafe {
                    *out_bytes = raw;
                    *out_len = len;
                }
            }
            Ok(())
        }
        #[cfg(not(feature = "user-learning"))]
        {
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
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

fn build_extension_resources(
    emoji_overrides: Option<PathBuf>,
    symbol_overrides: Option<PathBuf>,
    clock_fn: YivacyClockFn,
    clock_user_data: *mut c_void,
) -> Result<ExtensionResources, YivacyError> {
    let emoji_table = match emoji_overrides {
        Some(path) => EmojiTable::load_with_overrides(&path)?,
        None => EmojiTable::builtin(),
    };
    let symbol_table = match symbol_overrides {
        Some(path) => SymbolTable::load_with_overrides(&path)?,
        None => SymbolTable::builtin(),
    };
    let mode_registry = match clock_fn {
        Some(callback) => {
            // Store the opaque host context pointer as an integer across `Send + Sync`
            // closure bounds; the host guarantees thread-safety when async queries run.
            let user_data_addr = clock_user_data as usize;
            ModeRegistry::builtin_with_clock(move || {
                let mut time = YivacyLocalDateTime::default();
                // SAFETY: Host provided a valid `YivacyClockFn` and matching `user_data`.
                let ok = unsafe { callback(user_data_addr as *mut c_void, &mut time) };
                if ok {
                    LocalDateTime::from(time)
                } else {
                    UNIX_EPOCH_DATE_TIME
                }
            })
        }
        None => ModeRegistry::builtin(),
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
/// All C string fields in `opts` must be null or NUL-terminated UTF-8 strings, and
/// `opts.learning_store` must be null or a valid [`YivacyLearningStore`] pointer.
unsafe fn parse_open_options(
    opts: &YivacyEngineOpenOptions,
) -> Result<EngineOpenOptions, (u32, YivacyError)> {
    // SAFETY: Caller guarantees all C string pointers in `opts` are null or NUL-terminated.
    let (
        dict_path,
        octagram_path,
        reranker_dir,
        ort_dylib_path,
        parameters_json,
        emoji_overrides,
        symbol_overrides,
    ) = unsafe {
        (
            optional_path(opts.dictionary_path),
            optional_path(opts.octagram_path),
            optional_path(opts.reranker_dir),
            optional_path(opts.ort_dylib_path),
            optional_utf8_str(opts.parameters_json),
            optional_path(opts.emoji_overrides_path),
            optional_path(opts.symbol_overrides_path),
        )
    };
    let dict_path = dict_path.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let octagram_path = octagram_path.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let reranker_dir = reranker_dir.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let ort_dylib_path = ort_dylib_path.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let parameters_json = parameters_json.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let emoji_overrides = emoji_overrides.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;
    let symbol_overrides = symbol_overrides.map_err(|e| (YIVACY_OPEN_STAGE_NONE, e))?;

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

    let dictionary_path = match dict_path {
        Some(path) => path,
        None if opts.allow_missing_dictionary => PathBuf::new(),
        None => {
            return Err((
                YIVACY_OPEN_STAGE_DICTIONARY,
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

    let mut engine_opts = EngineOpenOptions::new(dictionary_path);
    engine_opts.allow_missing_dictionary = opts.allow_missing_dictionary;
    engine_opts.octagram_path = octagram_path;
    engine_opts.reranker_paths =
        reranker_dir.map(|dir| NeuralRerankerPaths::from_dir(dir, ort_dylib_path));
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
