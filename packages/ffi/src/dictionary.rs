use crate::ffi_guard;
#[cfg(feature = "dict-compiler")]
use crate::{destroy_boxed, required_utf8_str};
#[cfg(feature = "dict-compiler")]
use std::ffi::{c_char, CString};
#[cfg(feature = "dict-compiler")]
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_engine::{ErrorCode, YivacyError};

/// One in-memory `*.dict.yaml` source slice passed to [`yivacy_dictionary_compile_sources`].
#[cfg(feature = "dict-compiler")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyDictSourceSlice {
    pub name: *const c_char,
    pub bytes: *const u8,
    pub len: usize,
    pub modified_unix_nanos: u64,
}

/// Borrowed view of a compiled dictionary image and its JSON report.
#[cfg(feature = "dict-compiler")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyDictCompileView {
    pub image_data: *const u8,
    pub image_len: usize,
    pub report_json: *const c_char,
    pub report_json_len: usize,
}

/// Opaque handle owning a dictionary compilation result and report.
#[cfg(feature = "dict-compiler")]
pub struct YivacyDictCompileResult {
    _image: Option<Box<[u8]>>,
    _report_json: CString,
    view: YivacyDictCompileView,
}

struct BorrowedImageBytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: Only used synchronously within `yivacy_dictionary_validate` while the
// caller guarantees `ptr[0..len]` remains valid and immutable.
unsafe impl Send for BorrowedImageBytes {}
// SAFETY: Shared read-only slice for the duration of `yivacy_dictionary_validate`.
unsafe impl Sync for BorrowedImageBytes {}

impl AsRef<[u8]> for BorrowedImageBytes {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: Validated non-null and bounded by `len` at construction.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Performs a full structural and UTF-8 check of a compiled dictionary image buffer.
///
/// # Safety
///
/// `image_bytes` must point to at least `image_len` readable, immutable bytes
/// for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn yivacy_dictionary_validate(
    image_bytes: *const u8,
    image_len: usize,
) -> u32 {
    ffi_guard(|| {
        if image_bytes.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let dict = MemoryDictionary::from_shared(Arc::new(BorrowedImageBytes {
            ptr: image_bytes,
            len: image_len,
        }))?;
        dict.validate()
    })
}

/// Compiles in-memory `*.dict.yaml` sources into a [`YivacyDictCompileResult`].
/// Row errors return `YIVACY_ERR_PARSE` with a non-null `out_result` whose
/// `image_data` is null and `report_json` describes the errors.
///
/// # Safety
///
/// `sources` must be null (only when `source_count == 0`) or point to
/// `source_count` valid [`YivacyDictSourceSlice`] entries. `out_result` must
/// be non-null and writable. Release any non-null result via
/// [`yivacy_dict_compile_result_destroy`].
#[cfg(feature = "dict-compiler")]
#[no_mangle]
pub unsafe extern "C" fn yivacy_dictionary_compile_sources(
    sources: *const YivacyDictSourceSlice,
    source_count: usize,
    max_warnings: usize,
    out_result: *mut *mut YivacyDictCompileResult,
) -> u32 {
    use yivacy_rime_import::{
        build_sources_to_bytes, BuildManifest, BuildOptions, DiagnosticSeverity,
        DictionarySourceInput, ImportDiagnostic,
    };

    #[derive(serde::Serialize)]
    struct CompileReport<'a> {
        manifest: &'a BuildManifest,
        warning_count: usize,
        error_count: usize,
        errors: Vec<&'a ImportDiagnostic>,
    }

    ffi_guard(|| {
        if out_result.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_result` is non-null and writable per contract.
        unsafe {
            *out_result = std::ptr::null_mut();
        }
        if source_count != 0 && sources.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let raw_sources = if source_count == 0 {
            &[]
        } else {
            // SAFETY: Caller supplies `source_count` valid entries.
            unsafe { std::slice::from_raw_parts(sources, source_count) }
        };
        let mut inputs = Vec::with_capacity(raw_sources.len());
        for entry in raw_sources {
            // SAFETY: Caller guarantees `entry.name` is a valid NUL-terminated UTF-8 string.
            let file = unsafe { required_utf8_str(entry.name) }?;
            let bytes = if entry.len == 0 {
                &[]
            } else if entry.bytes.is_null() {
                return Err(YivacyError::new(ErrorCode::InvalidInput));
            } else {
                // SAFETY: Caller guarantees `entry.bytes[0..entry.len]` is valid.
                unsafe { std::slice::from_raw_parts(entry.bytes, entry.len) }
            };
            inputs.push(DictionarySourceInput {
                file,
                bytes,
                modified_unix_nanos: entry.modified_unix_nanos,
            });
        }
        let options = BuildOptions {
            max_warnings,
            ..BuildOptions::default()
        };
        let report = build_sources_to_bytes(inputs, options)?;
        let json_bytes = serde_json::to_vec(&CompileReport {
            manifest: &report.manifest,
            warning_count: report.warning_count,
            error_count: report.error_count,
            errors: report
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
                .collect(),
        })
        .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        let report_json_len = json_bytes.len();
        let report_json =
            CString::new(json_bytes).map_err(|_| YivacyError::new(ErrorCode::Internal))?;

        let (image_box, image_data, image_len) = if report.error_count == 0 {
            let boxed = report.dictionary.into_boxed_slice();
            let ptr = boxed.as_ptr();
            let len = boxed.len();
            (Some(boxed), ptr, len)
        } else {
            (None, std::ptr::null(), 0)
        };

        let view = YivacyDictCompileView {
            image_data,
            image_len,
            report_json: report_json.as_ptr(),
            report_json_len,
        };
        let boxed = Box::new(YivacyDictCompileResult {
            _image: image_box,
            _report_json: report_json,
            view,
        });
        // SAFETY: `out_result` is valid and writable.
        unsafe {
            *out_result = Box::into_raw(boxed);
        }
        if report.error_count != 0 {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        Ok(())
    })
}

/// Returns the borrowed view of a [`YivacyDictCompileResult`].
///
/// # Safety
///
/// `result` must be null or a valid pointer returned by
/// [`yivacy_dictionary_compile_sources`].
#[cfg(feature = "dict-compiler")]
#[no_mangle]
pub unsafe extern "C" fn yivacy_dict_compile_result_view(
    result: *const YivacyDictCompileResult,
) -> *const YivacyDictCompileView {
    if result.is_null() {
        return std::ptr::null();
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `result` is non-null and valid per contract.
        let result = unsafe { &*result };
        &result.view as *const YivacyDictCompileView
    }))
    .unwrap_or(std::ptr::null())
}

/// Destroys a [`YivacyDictCompileResult`] handle.
///
/// # Safety
///
/// `result` must be null or a unique pointer returned by
/// [`yivacy_dictionary_compile_sources`].
#[cfg(feature = "dict-compiler")]
#[no_mangle]
pub unsafe extern "C" fn yivacy_dict_compile_result_destroy(result: *mut YivacyDictCompileResult) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_dictionary_compile_sources`.
    unsafe {
        destroy_boxed(result);
    }
}
