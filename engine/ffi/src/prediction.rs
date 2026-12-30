//! C-compatible next-word prediction projection with owned UTF-8 buffers.

use crate::{INVALID_HANDLE, YivacyEngine, YivacySession, ffi_boxed_out, optional_utf8_str};
use std::ffi::c_char;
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
    _strings: Box<[u8]>,
    _items: Box<[YivacyPredictionView]>,
}

impl YivacyPrediction {
    fn from_predictions(predictions: &[NextPrediction]) -> Result<Self, YivacyError> {
        let total_bytes: usize = predictions.iter().map(|p| p.text.len() + 1).sum();
        let mut strings = vec![0; total_bytes].into_boxed_slice();
        let mut remaining = strings.as_mut();
        let mut items = Vec::with_capacity(predictions.len());
        for prediction in predictions {
            let text = prediction.text.as_bytes();
            if text.contains(&0) {
                return Err(YivacyError::new(ErrorCode::Internal));
            }
            let slot = remaining
                .split_off_mut(..text.len() + 1)
                .expect("prediction size includes every string and terminator");
            slot[..text.len()].copy_from_slice(text);
            items.push(YivacyPredictionView {
                text: slot.as_ptr().cast(),
                logit: prediction.logit,
            });
        }
        let items = items.into_boxed_slice();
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
            _strings: strings,
            _items: items,
        })
    }
}

/// Predicts the `top_k` most likely next characters or words after `left_context`.
///
/// `left_context` may be null (empty context). With a prediction source, `top_k == 0` yields
/// an empty list. Without a source the engine returns `UnsupportedPack`.
/// `logit` is unnormalized, descending, and may be negative.
///
/// # Safety
///
/// `engine` must be null or a valid pointer returned by [`crate::yivacy_engine_open`],
/// `left_context` must be null or a valid NUL-terminated UTF-8 string, and
/// `out_prediction` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_engine_predict_next(
    engine: *const YivacyEngine,
    left_context: *const c_char,
    top_k: usize,
    out_prediction: *mut *mut YivacyPrediction,
) -> u32 {
    // SAFETY: `out_prediction` is checked by `ffi_boxed_out`; `engine`/`left_context` per contract.
    unsafe {
        ffi_boxed_out(out_prediction, || {
            let engine = engine.as_ref().ok_or(INVALID_HANDLE)?;
            let left_context = optional_utf8_str(left_context)?.unwrap_or_default();
            let predictions = engine.inner.predict_next(left_context, top_k)?;
            YivacyPrediction::from_predictions(&predictions)
        })
    }
}

/// Predicts next words with the session capabilities; disabled prediction returns an empty list.
///
/// # Safety
/// `session` must be valid on its owner thread; `left_context` is null or a
/// NUL-terminated UTF-8 string and `out_prediction` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_predict_next(
    session: *const YivacySession,
    left_context: *const c_char,
    top_k: usize,
    out_prediction: *mut *mut YivacyPrediction,
) -> u32 {
    // SAFETY: Pointers are validated and used according to the contract above.
    unsafe {
        ffi_boxed_out(out_prediction, || {
            let session = session.as_ref().ok_or(INVALID_HANDLE)?;
            let text = optional_utf8_str(left_context)?.unwrap_or_default();
            YivacyPrediction::from_predictions(&session.inner.predict_next(text, top_k)?)
        })
    }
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(prediction);
}
