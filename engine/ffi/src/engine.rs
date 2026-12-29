//! Engine opening, extension resource construction, shared buffers, and `OpenCC` conversion.

use crate::learning::YivacyLearningStore;
use crate::{
    YIVACY_OPEN_STAGE_DICTIONARY, YIVACY_OPEN_STAGE_NONE, YIVACY_OPEN_STAGE_OCTAGRAM,
    YIVACY_OPEN_STAGE_PARAMETERS, YIVACY_OPEN_STAGE_RERANKER, YIVACY_OPENCC_S2HK,
    YIVACY_OPENCC_S2T, YIVACY_OPENCC_S2TW, YIVACY_OPENCC_S2TWP, YIVACY_OPENCC_UNCHANGED, ffi_guard,
    optional_path, optional_utf8_str, required_utf8_str,
};
use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::Arc;
#[cfg(feature = "user-learning")]
use yivacy_engine::LearningSink;
use yivacy_engine::{
    Engine, EngineOpenError, EngineOpenOptions, EngineOpenStage, EngineParameters, ErrorCode,
    ExtensionConfig, ExtensionResources, LocalDateTime, NeuralRerankerInputs, OpenCcProfile,
    SharedResourceBytes, YivacyError, convert_opencc, default_engine_parameters,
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

/// Optional host clock callback invoked by the `uusj`/`uurq` time mode.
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
    pub reranker_intra_threads: u32,
    pub parameters_json: *const c_char,
    pub extension_config: YivacyExtensionConfig,
    pub extension_modes_enabled: bool,
    pub emoji_overrides_json: YivacyBytesView,
    pub symbol_overrides_json: YivacyBytesView,
    pub clock_fn: YivacyClockFn,
    pub clock_user_data: *mut c_void,
    pub learning_store: *const YivacyLearningStore,
}

/// Borrowed view of an opaque [`YivacyBuffer`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyBufferView {
    pub data: *const u8,
    pub len: usize,
}

/// Opaque handle owning a NUL-terminated UTF-8 byte buffer returned by the FFI.
pub struct YivacyBuffer {
    _bytes: Box<[u8]>,
    view: YivacyBufferView,
}

/// Opaque handle owning an immutable [`Engine`].
pub struct YivacyEngine {
    pub(crate) inner: Engine,
}

pub(crate) fn make_utf8_buffer(mut bytes: Vec<u8>) -> YivacyBuffer {
    let len = bytes.len();
    bytes.push(0);
    let boxed = bytes.into_boxed_slice();
    let view = YivacyBufferView {
        data: boxed.as_ptr(),
        len,
    };
    YivacyBuffer {
        _bytes: boxed,
        view,
    }
}

crate::ffi_view!(
    /// Returns the borrowed view of a [`YivacyBuffer`].
    ///
    /// # Safety
    ///
    /// `handle` must be null or a valid [`YivacyBuffer`] pointer.
    yivacy_buffer_view(YivacyBuffer) -> YivacyBufferView
);

crate::ffi_destroy!(
    /// Destroys a [`YivacyBuffer`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique [`YivacyBuffer`] pointer.
    yivacy_buffer_destroy(YivacyBuffer)
);

fn opencc_profile_from_u32(value: u32) -> Result<OpenCcProfile, YivacyError> {
    match value {
        YIVACY_OPENCC_UNCHANGED => Ok(OpenCcProfile::Unchanged),
        YIVACY_OPENCC_S2T => Ok(OpenCcProfile::S2t),
        YIVACY_OPENCC_S2TW => Ok(OpenCcProfile::S2tw),
        YIVACY_OPENCC_S2TWP => Ok(OpenCcProfile::S2twp),
        YIVACY_OPENCC_S2HK => Ok(OpenCcProfile::S2hk),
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_engine_open_options_init(
    out_options: *mut YivacyEngineOpenOptions,
) {
    if out_options.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let defaults = YivacyEngineOpenOptions {
            struct_size: u32::try_from(std::mem::size_of::<YivacyEngineOpenOptions>())
                .expect("YivacyEngineOpenOptions size fits in u32"),
            dictionary: YivacyBytesView::default(),
            octagram: YivacyBytesView::default(),
            reranker_onnx: YivacyBytesView::default(),
            reranker_tokenizer: YivacyBytesView::default(),
            reranker_weights: YivacyBytesView::default(),
            ort_dylib_path: std::ptr::null(),
            reranker_intra_threads: 0,
            parameters_json: std::ptr::null(),
            extension_config: YivacyExtensionConfig::default(),
            extension_modes_enabled: true,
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
    let guard = view.release.map(|release| {
        Arc::new(HostBufferGuard {
            data: view.data,
            len: view.len,
            release,
            user_data: view.user_data as usize,
        })
    });
    if view.data.is_null() {
        return if view.len == 0 {
            Ok(None)
        } else {
            Err(YivacyError::new(ErrorCode::InvalidInput))
        };
    }
    if let Some(guard) = guard {
        return Ok(Some(guard as SharedResourceBytes));
    }
    let slice = if view.len == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `view.data[0..view.len]` is valid for this call.
        unsafe { std::slice::from_raw_parts(view.data, view.len) }
    };
    Ok(Some(Arc::new(slice.to_vec()) as SharedResourceBytes))
}

fn shared_utf8(bytes: Option<&SharedResourceBytes>) -> Result<Option<&str>, YivacyError> {
    bytes
        .map(|bytes| {
            std::str::from_utf8(bytes.as_ref().as_ref())
                .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))
        })
        .transpose()
}

fn build_extension_resources(
    emoji_overrides: Option<&SharedResourceBytes>,
    symbol_overrides: Option<&SharedResourceBytes>,
    clock_fn: YivacyClockFn,
    clock_user_data: *mut c_void,
) -> Result<ExtensionResources, YivacyError> {
    let emoji_str = shared_utf8(emoji_overrides)?;
    let symbol_str = shared_utf8(symbol_overrides)?;
    let clock = clock_fn.map(|callback| -> Arc<dyn Fn() -> LocalDateTime + Send + Sync> {
        let user_data_addr = clock_user_data as usize;
        Arc::new(move || {
            let mut time = YivacyLocalDateTime::default();
            // SAFETY: `callback` and `user_data_addr` remain valid and thread-safe
            // for the lifetime of the opened engine per host contract.
            let ok = unsafe { callback(user_data_addr as *mut c_void, &raw mut time) };
            if ok {
                LocalDateTime::from(time)
            } else {
                UNIX_EPOCH_DATE_TIME
            }
        })
    });
    ExtensionResources::from_overrides(emoji_str, symbol_str, clock)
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
                intra_threads: (opts.reranker_intra_threads != 0)
                    .then_some(opts.reranker_intra_threads as usize),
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
        emoji_overrides.as_ref(),
        symbol_overrides.as_ref(),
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
    engine_opts.extension_modes_enabled = opts.extension_modes_enabled;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_engine_open(
    options: *const YivacyEngineOpenOptions,
    out_engine: *mut *mut YivacyEngine,
    out_stage: *mut u32,
) -> u32 {
    ffi_guard(|| {
        set_stage(out_stage, YIVACY_OPEN_STAGE_NONE);
        // SAFETY: `out_engine` is checked by `write_boxed_out`; `options` is validated below.
        unsafe {
            crate::write_boxed_out(out_engine, || {
                if options.is_null() {
                    return Err(YivacyError::new(ErrorCode::InvalidInput));
                }
                let opts = &*options;
                if opts.struct_size as usize != std::mem::size_of::<YivacyEngineOpenOptions>() {
                    return Err(YivacyError::new(ErrorCode::InvalidInput));
                }
                let engine_opts = parse_open_options(opts).map_err(|(stage, error)| {
                    set_stage(out_stage, stage);
                    error
                })?;
                let engine =
                    Engine::open(engine_opts).map_err(|EngineOpenError { stage, error }| {
                        set_stage(out_stage, stage_to_u32(stage));
                        error
                    })?;
                Ok(YivacyEngine { inner: engine })
            })
        }
    })
}

/// Returns the number of candidate rows in the loaded dictionary.
///
/// # Safety
///
/// `engine` must be null or a valid pointer returned by [`yivacy_engine_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_engine_dictionary_size(engine: *const YivacyEngine) -> usize {
    if engine.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `engine` is non-null and valid per contract.
        unsafe { &*engine }.inner.dictionary_size()
    }))
    .unwrap_or(0)
}

/// Converts `utf8_text` with the selected built-in `OpenCC` profile and returns
/// the result as a NUL-terminated UTF-8 [`YivacyBuffer`].
///
/// # Safety
///
/// `utf8_text` must be a valid NUL-terminated UTF-8 string, and `out_text`
/// must be non-null and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_opencc_convert(
    utf8_text: *const c_char,
    opencc_profile: u32,
    out_text: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: `out_text` is checked by `write_boxed_out`; `utf8_text` by `required_utf8_str`.
        unsafe {
            crate::write_boxed_out(out_text, || {
                let text = required_utf8_str(utf8_text)?;
                let profile = opencc_profile_from_u32(opencc_profile)?;
                let converted = convert_opencc(text, profile);
                Ok(make_utf8_buffer(converted.into_bytes()))
            })
        }
    })
}

crate::ffi_destroy!(
    /// Destroys a [`YivacyEngine`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_engine_open`].
    yivacy_engine_destroy(YivacyEngine)
);
