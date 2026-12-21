//! C-compatible next-word prediction projection with owned UTF-8 buffers.

use crate::{YivacyEngine, ffi_guard, optional_utf8_str};
use std::ffi::{CString, c_char};
use std::ptr::null;
use yivacy_engine::{ErrorCode, NextPrediction, YivacyError};

/// C-compatible projection of one predicted candidate.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyPredictionView {
    /// NUL-terminated UTF-8 character or word.
    pub text: *const c_char,
    /// Unnormalized score, descending and possibly negative.
    pub logit: f32,
}

/// C-compatible projection of a prediction list.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyPredictionListView {
    pub predictions: *const YivacyPredictionView,
    pub count: usize,
}

/// Opaque prediction handle keeping all string and array buffers alive until destroyed.
pub struct YivacyPrediction {
    view: YivacyPredictionListView,
    _texts: Box<[CString]>,
    _items: Box<[YivacyPredictionView]>,
}

impl YivacyPrediction {
    fn from_predictions(predictions: &[NextPrediction]) -> Result<Self, YivacyError> {
        let texts: Box<[CString]> = predictions
            .iter()
            .map(|prediction| CString::new(prediction.text.as_str()))
            .collect::<Result<_, _>>()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        // SAFETY: `Box<[T]>` and `CString` keep heap allocations at stable addresses
        // until `YivacyPrediction` is dropped, and none of the backing buffers are
        // mutated after construction.
        let items: Box<[YivacyPredictionView]> = texts
            .iter()
            .zip(predictions)
            .map(|(text, prediction)| YivacyPredictionView {
                text: text.as_ptr(),
                logit: prediction.logit,
            })
            .collect();
        let predictions_ptr = if items.is_empty() {
            null()
        } else {
            items.as_ptr()
        };
        Ok(Self {
            view: YivacyPredictionListView {
                predictions: predictions_ptr,
                count: items.len(),
            },
            _texts: texts,
            _items: items,
        })
    }
}

/// Predicts the `top_k` most likely next characters or words after `left_context`.
///
/// `left_context` may be null (empty context). `top_k == 0` yields an empty list.
/// `logit` is unnormalized, descending, and may be negative.
///
/// # Safety
///
/// `engine` must be null or a valid pointer returned by [`yivacy_engine_open`],
/// `left_context` must be null or a valid NUL-terminated UTF-8 string, and
/// `out_prediction` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_engine_predict_next(
    engine: *const YivacyEngine,
    left_context: *const c_char,
    top_k: usize,
    out_prediction: *mut *mut YivacyPrediction,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: `out_prediction` is checked by `write_boxed_out`; `engine`/`left_context` per contract.
        unsafe {
            crate::write_boxed_out(out_prediction, || {
                if engine.is_null() {
                    return Err(YivacyError::new(ErrorCode::InvalidHandle));
                }
                let left_context = optional_utf8_str(left_context)?.unwrap_or_default();
                let engine = &*engine;
                let predictions = engine.inner.predict_next(left_context, top_k)?;
                YivacyPrediction::from_predictions(&predictions)
            })
        }
    })
}

crate::ffi_view!(
    /// Returns the read-only C view backed by `handle`, or null if `handle` is null.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a valid pointer returned by [`yivacy_engine_predict_next`].
    /// The returned pointer remains valid until `yivacy_prediction_destroy(handle)` is called.
    yivacy_prediction_view(YivacyPrediction) -> YivacyPredictionListView
);

crate::ffi_destroy!(
    /// Destroys a [`YivacyPrediction`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_engine_predict_next`].
    yivacy_prediction_destroy(YivacyPrediction)
);
