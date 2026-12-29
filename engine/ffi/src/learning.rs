//! Local `SQLite` user learning store lifecycle and JSON command executor.

use crate::engine::YivacyBuffer;
#[cfg(feature = "user-learning")]
use crate::engine::make_utf8_buffer;
#[cfg(feature = "user-learning")]
use crate::write_optional_boxed_out;
use crate::{clear_out, ffi_guard, required_utf8_str};
use std::ffi::c_char;
#[cfg(feature = "user-learning")]
use std::sync::Arc;
use yivacy_engine::{ErrorCode, YivacyError};
#[cfg(feature = "user-learning")]
use yivacy_user::{
    CandidateOverrideKind, LearningStore, UserDictionaryClearScope, UserDictionaryLayer,
    UserDictionarySort,
};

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

#[cfg(feature = "user-learning")]
#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum LearningStoreCommand {
    Stats,
    Export,
    Merge {
        data: serde_json::Value,
    },
    ListEntries {
        layer: UserDictionaryLayer,
        #[serde(default)]
        offset: u64,
        page_size: u8,
        #[serde(default)]
        sort: UserDictionarySort,
        #[serde(default)]
        search: String,
    },
    DeleteEntry {
        layer: UserDictionaryLayer,
        code: String,
        text: String,
    },
    AdjustEntryCount {
        layer: UserDictionaryLayer,
        code: String,
        text: String,
        delta: i64,
    },
    ListBigrams {
        #[serde(default)]
        offset: u64,
        page_size: u8,
        #[serde(default)]
        sort: UserDictionarySort,
        #[serde(default)]
        search: String,
    },
    DeleteBigram {
        previous_word: String,
        next_word: String,
    },
    SetOverride {
        code: String,
        text: String,
        kind: CandidateOverrideKind,
    },
    ClearOverride {
        code: String,
        text: String,
    },
    ClearAllOverrides,
    ListOverrides {
        #[serde(default)]
        offset: u64,
        page_size: u8,
    },
    Clear {
        scope: UserDictionaryClearScope,
    },
}

#[cfg(feature = "user-learning")]
#[derive(serde::Serialize)]
struct StatsResponse {
    accepted: u64,
    persisted: u64,
    pending: u64,
    available: bool,
}

#[cfg(feature = "user-learning")]
#[derive(serde::Serialize)]
struct DeletedResponse {
    deleted_rows: u64,
}

#[cfg(feature = "user-learning")]
fn to_json_bytes(value: &impl serde::Serialize) -> Result<Vec<u8>, YivacyError> {
    serde_json::to_vec(value).map_err(|_| YivacyError::new(ErrorCode::Internal))
}

#[cfg(feature = "user-learning")]
fn execute_command(store: &LearningStore, req_bytes: &[u8]) -> Result<Vec<u8>, YivacyError> {
    let command: LearningStoreCommand =
        serde_json::from_slice(req_bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    match command {
        LearningStoreCommand::Stats => {
            let stats = store.stats();
            to_json_bytes(&StatsResponse {
                accepted: stats.accepted,
                persisted: stats.persisted,
                pending: stats.pending,
                available: store.is_available(),
            })
        }
        LearningStoreCommand::Export => store.export_json(),
        LearningStoreCommand::Merge { data } => {
            let bytes = to_json_bytes(&data)?;
            let report = store.merge_json(&bytes)?;
            to_json_bytes(&report)
        }
        LearningStoreCommand::ListEntries {
            layer,
            offset,
            page_size,
            sort,
            search,
        } => {
            let page = store.dictionary_page(layer, offset, page_size, sort, search)?;
            to_json_bytes(&page)
        }
        LearningStoreCommand::DeleteEntry { layer, code, text } => {
            let deleted_rows = store.delete_dictionary_entry(layer, code, text)?;
            to_json_bytes(&DeletedResponse { deleted_rows })
        }
        LearningStoreCommand::AdjustEntryCount {
            layer,
            code,
            text,
            delta,
        } => {
            store.adjust_dictionary_frequency(layer, code, text, delta)?;
            Ok(b"{}".to_vec())
        }
        LearningStoreCommand::ListBigrams {
            offset,
            page_size,
            sort,
            search,
        } => {
            let page = store.bigram_page(offset, page_size, sort, search)?;
            to_json_bytes(&page)
        }
        LearningStoreCommand::DeleteBigram {
            previous_word,
            next_word,
        } => {
            let deleted_rows = store.delete_bigram(previous_word, next_word)?;
            to_json_bytes(&DeletedResponse { deleted_rows })
        }
        LearningStoreCommand::SetOverride { code, text, kind } => {
            store.set_override(code, text, kind)?;
            Ok(b"{}".to_vec())
        }
        LearningStoreCommand::ClearOverride { code, text } => {
            store.clear_override(code, text)?;
            Ok(b"{}".to_vec())
        }
        LearningStoreCommand::ClearAllOverrides => {
            store.clear_all_overrides()?;
            Ok(b"{}".to_vec())
        }
        LearningStoreCommand::ListOverrides { offset, page_size } => {
            let page = store.override_page(offset, page_size)?;
            to_json_bytes(&page)
        }
        LearningStoreCommand::Clear { scope } => {
            store.clear_dictionary(scope)?;
            Ok(b"{}".to_vec())
        }
    }
}

/// Opens a `SQLite`-backed user learning store at `db_path`.
///
/// # Safety
///
/// `db_path` must point to a valid NUL-terminated UTF-8 path string, and
/// `out_store` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_learning_store_open(
    db_path: *const c_char,
    out_store: *mut *mut YivacyLearningStore,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: `out_store` is checked by `write_boxed_out`; `db_path` by `required_utf8_str`.
        unsafe {
            crate::write_boxed_out(out_store, || {
                let path = required_utf8_str(db_path)?;
                #[cfg(feature = "user-learning")]
                {
                    let store = LearningStore::open(path)?;
                    Ok(YivacyLearningStore {
                        inner: Arc::new(store),
                    })
                }
                #[cfg(not(feature = "user-learning"))]
                {
                    let _ = path;
                    Err(YivacyError::new(ErrorCode::UnsupportedPack))
                }
            })
        }
    })
}

/// Flushes buffered learning writes to `SQLite`.
///
/// # Safety
///
/// `store` must be a valid pointer obtained from [`yivacy_learning_store_open`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_learning_store_flush(store: *const YivacyLearningStore) -> u32 {
    ffi_guard(|| {
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is non-null and valid per contract.
            unsafe { &(*store).inner }.flush()
        }
        #[cfg(not(feature = "user-learning"))]
        {
            Err(YivacyError::new(ErrorCode::UnsupportedPack))
        }
    })
}

/// Executes one JSON management command against `store` and optionally writes
/// the UTF-8 JSON response into `out_resp_json`.
///
/// Supported `op` values: `stats`, `export`, `merge`, `list_entries`,
/// `delete_entry`, `adjust_entry_count`, `list_bigrams`, `delete_bigram`,
/// `set_override`, `clear_override`, `clear_all_overrides`, `list_overrides`,
/// and `clear`. Pass `out_resp_json = NULL` to discard the response body.
///
/// # Safety
///
/// `store` must be valid, `req_json` must point to `req_len` readable bytes,
/// and `out_resp_json` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_learning_store_exec(
    store: *const YivacyLearningStore,
    req_json: *const u8,
    req_len: usize,
    out_resp_json: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Caller guarantees `out_resp_json` is null or writable.
        unsafe {
            clear_out(out_resp_json);
        }
        if store.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        if req_json.is_null() || req_len == 0 {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        #[cfg(feature = "user-learning")]
        {
            // SAFETY: `store` is valid and `req_json` covers `req_len` readable bytes.
            let slice = unsafe { std::slice::from_raw_parts(req_json, req_len) };
            // SAFETY: `store` is non-null and valid per contract.
            let response = execute_command(unsafe { &(*store).inner }, slice)?;
            if !out_resp_json.is_null() {
                // SAFETY: `out_resp_json` is non-null and writable per contract.
                unsafe {
                    write_optional_boxed_out(out_resp_json, make_utf8_buffer(response));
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

crate::ffi_destroy!(
    /// Closes and destroys a [`YivacyLearningStore`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_learning_store_open`].
    yivacy_learning_store_destroy(YivacyLearningStore)
);
