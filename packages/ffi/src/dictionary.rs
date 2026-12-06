use crate::{ffi_guard, required_utf8_str};
use std::ffi::c_char;
use std::path::Path;

/// Performs a full structural and UTF-8 check of a compiled dictionary image.
///
/// # Safety
///
/// `image_path` must be null or a valid NUL-terminated UTF-8 string. The caller
/// must keep the image file stable during validation.
#[no_mangle]
pub unsafe extern "C" fn yivacy_dictionary_validate(image_path: *const c_char) -> u32 {
    ffi_guard(|| {
        // SAFETY: The caller supplies a NUL-terminated path.
        let path = unsafe { required_utf8_str(image_path) }?;
        yivacy_dict::load_image_file(Path::new(path))?.validate()
    })
}

/// Compiles top-level Rime sources into a new dictionary image and returns a
/// UTF-8 JSON report. Row errors return the report and a parse error code.
///
/// # Safety
///
/// Each path must be null or a NUL-terminated UTF-8 string. Both output
/// pointers must be non-null and writable, and cannot alias other arguments.
/// The caller owns the staging path and must not use it during compilation.
/// Release the report using [`crate::yivacy_buffer_free`].
#[cfg(feature = "dict-compiler")]
#[no_mangle]
pub unsafe extern "C" fn yivacy_dictionary_compile_directory(
    source_directory: *const c_char,
    staging_image: *const c_char,
    max_warnings: usize,
    out_json: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    use yivacy_engine::{ErrorCode, YivacyError};
    use yivacy_rime_import::{
        build_directory_to_file, BuildManifest, BuildOptions, DiagnosticSeverity, ImportDiagnostic,
    };

    #[derive(serde::Serialize)]
    struct CompileReport<'a> {
        manifest: &'a BuildManifest,
        warning_count: usize,
        error_count: usize,
        errors: Vec<&'a ImportDiagnostic>,
    }

    ffi_guard(|| {
        if out_json.is_null() || out_len.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: The caller supplies valid output slots and C strings.
        let (source, image) = unsafe {
            *out_json = std::ptr::null_mut();
            *out_len = 0;
            (
                Path::new(required_utf8_str(source_directory)?),
                Path::new(required_utf8_str(staging_image)?),
            )
        };
        let options = BuildOptions {
            max_warnings,
            ..BuildOptions::default()
        };
        let report = build_directory_to_file(source, options, image)?;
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
        let len = json.len();
        // SAFETY: The caller supplies valid output slots. The boxed slice is
        // released by yivacy_buffer_free.
        unsafe {
            *out_json = Box::into_raw(json.into_boxed_slice()).cast();
            *out_len = len;
        }
        if report.error_count != 0 {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        Ok(())
    })
}
