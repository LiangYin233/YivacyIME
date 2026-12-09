//! C-compatible next-character prediction projection with owned UTF-8 buffers.

use crate::{destroy_boxed, ffi_guard, optional_utf8_str, YivacyEngine};
use std::ffi::{c_char, CString};
use std::ptr::{null, null_mut};
use yivacy_engine::{CharPrediction, ErrorCode, YivacyError};

/// C-compatible projection of one predicted single-character candidate.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyPredictionView {
    /// NUL-terminated UTF-8 single character.
    pub text: *const c_char,
    /// Unnormalized model score, descending and possibly negative.
    pub logit: f32,
}

/// C-compatible projection of a predicted character list.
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
    fn from_predictions(predictions: &[CharPrediction]) -> Self {
        let texts: Box<[CString]> = predictions
            .iter()
            .map(|prediction| {
                let mut buffer = [0u8; 4];
                CString::new(&*prediction.ch.encode_utf8(&mut buffer))
                    .expect("a CJK character encodes without NUL")
            })
            .collect();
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
        Self {
            view: YivacyPredictionListView {
                predictions: predictions_ptr,
                count: items.len(),
            },
            _texts: texts,
            _items: items,
        }
    }
}

/// Predicts the `top_k` most likely next characters after `left_context`.
///
/// `left_context` may be null (empty context). `top_k == 0` yields an empty list.
/// `logit` is unnormalized, descending, and may be negative.
///
/// # Safety
///
/// `engine` must be null or a valid pointer returned by [`yivacy_engine_open`],
/// `left_context` must be null or a valid NUL-terminated UTF-8 string, and
/// `out_prediction` must be writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_engine_predict_next(
    engine: *const YivacyEngine,
    left_context: *const c_char,
    top_k: usize,
    out_prediction: *mut *mut YivacyPrediction,
) -> u32 {
    ffi_guard(|| {
        if out_prediction.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_prediction` is non-null and writable per contract.
        unsafe {
            *out_prediction = null_mut();
        }
        if engine.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: Pointer validity of `left_context` is forwarded from caller contract.
        let left_context = unsafe { optional_utf8_str(left_context) }?.unwrap_or_default();
        // SAFETY: `engine` is non-null and valid per contract.
        let engine = unsafe { &*engine };
        let predictions = engine.inner.predict_next_characters(left_context, top_k)?;
        let prediction = Box::new(YivacyPrediction::from_predictions(&predictions));
        // SAFETY: `out_prediction` is valid and writable.
        unsafe {
            *out_prediction = Box::into_raw(prediction);
        }
        Ok(())
    })
}

/// Returns the read-only C view backed by `prediction`, or null if `prediction` is null.
///
/// # Safety
///
/// `prediction` must be null or a valid pointer returned by [`yivacy_engine_predict_next`].
/// The returned pointer remains valid until `yivacy_prediction_destroy(prediction)` is called.
#[no_mangle]
pub unsafe extern "C" fn yivacy_prediction_view(
    prediction: *const YivacyPrediction,
) -> *const YivacyPredictionListView {
    if prediction.is_null() {
        return null();
    }
    // SAFETY: `prediction` is non-null and valid for the duration of the call.
    let prediction = unsafe { &*prediction };
    &prediction.view as *const YivacyPredictionListView
}

/// Destroys a [`YivacyPrediction`] handle.
///
/// # Safety
///
/// `prediction` must be null or a unique pointer returned by [`yivacy_engine_predict_next`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_prediction_destroy(prediction: *mut YivacyPrediction) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_engine_predict_next`.
    unsafe {
        destroy_boxed(prediction);
    }
}
