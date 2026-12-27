//! C-compatible next-word prediction projection with owned UTF-8 buffers.

use crate::{YivacyEngine, ffi_guard, optional_utf8_str};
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
        let mut arena = Vec::with_capacity(total_bytes);
        let mut offsets = Vec::with_capacity(predictions.len());
        for prediction in predictions {
            if prediction.text.as_bytes().contains(&0) {
                return Err(YivacyError::new(ErrorCode::Internal));
            }
            offsets.push(arena.len());
            arena.extend_from_slice(prediction.text.as_bytes());
            arena.push(0);
        }
        let strings = arena.into_boxed_slice();
        let base = strings.as_ptr();
        // SAFETY: Every recorded offset lies strictly inside `strings` (ending with a NUL byte),
        // and `Box<[u8]>` keeps the heap allocation at a stable address until drop.
        let items: Box<[YivacyPredictionView]> = offsets
            .into_iter()
            .zip(predictions)
            .map(|(offset, prediction)| YivacyPredictionView {
                text: unsafe { base.add(offset).cast::<c_char>() },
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
            _strings: strings,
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
