#[cfg(feature = "dict-compiler")]
use crate::buffer::{YivacyBuffer, make_utf8_buffer};
#[cfg(any(feature = "engine", feature = "dict-compiler"))]
use crate::ffi_guard;
#[cfg(feature = "dict-compiler")]
use crate::required_utf8_str;
#[cfg(feature = "dict-compiler")]
use std::ffi::{CString, c_char};
#[cfg(feature = "engine")]
use yivacy_engine::validate_octagram_bytes;
#[cfg(any(feature = "engine", feature = "dict-compiler"))]
use yivacy_types::{ErrorCode, YivacyError};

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

/// # Safety
///
/// `bytes` must be null or point to `len` readable, immutable bytes.
#[cfg(any(feature = "engine", feature = "dict-compiler"))]
unsafe fn validate_bytes(
    bytes: *const u8,
    len: usize,
    validate: impl FnOnce(&[u8]) -> Result<(), YivacyError>,
) -> u32 {
    ffi_guard(|| {
        if bytes.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: Caller guarantees `bytes[0..len]` is readable and immutable for this call.
        let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
        validate(slice)
    })
}

/// Performs a full structural and UTF-8 check of a compiled dictionary image buffer.
///
/// # Safety
///
/// `image_bytes` must point to at least `image_len` readable, immutable bytes
/// for the duration of the call.
#[cfg(any(feature = "engine", feature = "dict-compiler"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_dictionary_validate(
    image_bytes: *const u8,
    image_len: usize,
) -> u32 {
    #[cfg(feature = "dict-compiler")]
    let validate = yivacy_dict::MemoryDictionary::validate_bytes;
    #[cfg(all(feature = "engine", not(feature = "dict-compiler")))]
    let validate = yivacy_engine::MemoryDictionary::validate_bytes;
    // SAFETY: Forwarded from caller preconditions.
    unsafe { validate_bytes(image_bytes, image_len, validate) }
}

/// Validates a compiled Rime Octagram `.gram` buffer without opening an engine.
///
/// # Safety
///
/// `gram_bytes` must point to at least `gram_len` readable, immutable bytes
/// for the duration of the call.
#[cfg(feature = "engine")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_octagram_validate(gram_bytes: *const u8, gram_len: usize) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { validate_bytes(gram_bytes, gram_len, validate_octagram_bytes) }
}

/// # Safety
///
/// `sources` must be null (only when `source_count == 0`) or point to
/// `source_count` valid [`YivacyDictSourceSlice`] entries.
#[cfg(feature = "dict-compiler")]
unsafe fn parse_dict_sources<'a>(
    sources: *const YivacyDictSourceSlice,
    source_count: usize,
) -> Result<Vec<yivacy_dict::importer::DictionarySourceInput<'a>>, YivacyError> {
    if source_count != 0 && sources.is_null() {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    let raw_sources = if source_count == 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `sources[0..source_count]` is readable.
        unsafe { std::slice::from_raw_parts(sources, source_count) }
    };
    let mut inputs = Vec::with_capacity(raw_sources.len());
    for entry in raw_sources {
        // SAFETY: Caller guarantees each `entry.name` is a valid C string.
        let file = unsafe { required_utf8_str(entry.name) }?;
        let bytes = if entry.len == 0 {
            &[]
        } else if entry.bytes.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        } else {
            // SAFETY: Caller guarantees `entry.bytes[0..entry.len]` is readable.
            unsafe { std::slice::from_raw_parts(entry.bytes, entry.len) }
        };
        inputs.push(yivacy_dict::importer::DictionarySourceInput {
            file,
            bytes,
            modified_unix_nanos: entry.modified_unix_nanos,
        });
    }
    Ok(inputs)
}

/// Computes the deterministic SHA-256 hex digest of in-memory `*.dict.yaml`
/// sources without compiling them, returning it as a UTF-8 [`YivacyBuffer`].
///
/// # Safety
///
/// `sources` must be null (only when `source_count == 0`) or point to
/// `source_count` valid [`YivacyDictSourceSlice`] entries. `out_digest` must
/// be non-null and writable.
#[cfg(feature = "dict-compiler")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_dictionary_sources_digest(
    sources: *const YivacyDictSourceSlice,
    source_count: usize,
    out_digest: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: `out_digest` is checked by `write_boxed_out`; sources per caller contract.
        unsafe {
            crate::write_boxed_out(out_digest, || {
                let inputs = parse_dict_sources(sources, source_count)?;
                let digest = yivacy_dict::importer::sources_digest(inputs);
                Ok(make_utf8_buffer(digest.into_bytes()))
            })
        }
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_dictionary_compile_sources(
    sources: *const YivacyDictSourceSlice,
    source_count: usize,
    max_warnings: usize,
    max_errors: usize,
    out_result: *mut *mut YivacyDictCompileResult,
) -> u32 {
    use yivacy_dict::importer::{
        BuildManifest, BuildOptions, DiagnosticSeverity, ImportDiagnostic, build_sources_to_bytes,
    };

    #[derive(serde::Serialize)]
    struct CompileReport<'a> {
        manifest: &'a BuildManifest,
        warning_count: usize,
        error_count: usize,
        errors: Vec<&'a ImportDiagnostic>,
    }

    ffi_guard(|| {
        let mut has_errors = false;
        // SAFETY: `out_result` is checked by `write_boxed_out`; sources per caller contract.
        unsafe {
            crate::write_boxed_out(out_result, || {
                let inputs = parse_dict_sources(sources, source_count)?;
                let options = BuildOptions {
                    max_warnings,
                    max_errors,
                };
                let report = build_sources_to_bytes(inputs, options)?;
                has_errors = report.error_count != 0;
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

                let (image_box, image_data, image_len) = if has_errors {
                    (None, std::ptr::null(), 0)
                } else {
                    let boxed = report.dictionary.into_boxed_slice();
                    let ptr = boxed.as_ptr();
                    let len = boxed.len();
                    (Some(boxed), ptr, len)
                };

                let view = YivacyDictCompileView {
                    image_data,
                    image_len,
                    report_json: report_json.as_ptr(),
                    report_json_len,
                };
                Ok(YivacyDictCompileResult {
                    _image: image_box,
                    _report_json: report_json,
                    view,
                })
            })?;
        }
        if has_errors {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        Ok(())
    })
}

#[cfg(feature = "dict-compiler")]
crate::ffi_view!(
    /// Returns the borrowed view of a [`YivacyDictCompileResult`].
    ///
    /// # Safety
    ///
    /// `handle` must be null or a valid pointer returned by
    /// [`yivacy_dictionary_compile_sources`].
    yivacy_dict_compile_result_view(YivacyDictCompileResult) -> YivacyDictCompileView
);

#[cfg(feature = "dict-compiler")]
crate::ffi_destroy!(
    /// Destroys a [`YivacyDictCompileResult`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by
    /// [`yivacy_dictionary_compile_sources`].
    yivacy_dict_compile_result_destroy(YivacyDictCompileResult)
);
