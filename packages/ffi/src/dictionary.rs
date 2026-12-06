use crate::ffi_guard;
#[cfg(feature = "dict-compiler")]
use crate::required_utf8_str;
#[cfg(feature = "dict-compiler")]
use std::ffi::c_char;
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

/// Compiles in-memory `*.dict.yaml` sources into a new dictionary image buffer and
/// returns a UTF-8 JSON report. Row errors return the report and `YIVACY_ERR_PARSE`.
///
/// # Safety
///
/// `sources` must be null (only when `source_count == 0`) or point to
/// `source_count` valid [`YivacyDictSourceSlice`] entries. Output pointers must
/// be non-null and writable, and cannot alias other arguments. Release each
/// non-null `out_image` and `out_json` with [`crate::yivacy_buffer_free`].
#[cfg(feature = "dict-compiler")]
#[no_mangle]
pub unsafe extern "C" fn yivacy_dictionary_compile_sources(
    sources: *const YivacyDictSourceSlice,
    source_count: usize,
    max_warnings: usize,
    out_image: *mut *mut u8,
    out_image_len: *mut usize,
    out_json: *mut *mut u8,
    out_json_len: *mut usize,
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
        if out_image.is_null()
            || out_image_len.is_null()
            || out_json.is_null()
            || out_json_len.is_null()
        {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: Output slots are non-null and writable per contract.
        unsafe {
            *out_image = std::ptr::null_mut();
            *out_image_len = 0;
            *out_json = std::ptr::null_mut();
            *out_json_len = 0;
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
        let json = serde_json::to_vec(&CompileReport {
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

        let json_len = json.len();
        // SAFETY: Caller supplies valid output slots; released via `yivacy_buffer_free`.
        unsafe {
            *out_json = Box::into_raw(json.into_boxed_slice()).cast();
            *out_json_len = json_len;
        }
        if report.error_count != 0 {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let image_len = report.dictionary.len();
        // SAFETY: Caller supplies valid output slots; released via `yivacy_buffer_free`.
        unsafe {
            *out_image = Box::into_raw(report.dictionary.into_boxed_slice()).cast();
            *out_image_len = image_len;
        }
        Ok(())
    })
}
