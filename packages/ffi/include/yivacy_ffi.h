#ifndef YIVACY_FFI_H
#define YIVACY_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Error codes (0 = success, non-zero matches yivacy_types::ErrorCode). */
enum {
    YIVACY_OK = 0u,
    YIVACY_ERR_INVALID_INPUT = 1001u,
    YIVACY_ERR_INPUT_TOO_LONG = 1004u,
    YIVACY_ERR_CANDIDATE_OUT_OF_RANGE = 1005u,
    YIVACY_ERR_NO_COMPOSITION = 2002u,
    YIVACY_ERR_INVALID_HANDLE = 3002u,
    YIVACY_ERR_RESOURCE_LIMIT = 4001u,
    YIVACY_ERR_CORRUPT_PACK = 4002u,
    YIVACY_ERR_UNSUPPORTED_PACK = 4003u,
    YIVACY_ERR_IO = 4004u,
    YIVACY_ERR_PARSE = 4005u,
    YIVACY_ERR_INTERNAL = 5001u
};

/* Resource stage reported when yivacy_engine_open fails. */
enum {
    YIVACY_OPEN_STAGE_NONE = 0u,
    YIVACY_OPEN_STAGE_DICTIONARY = 1u,
    YIVACY_OPEN_STAGE_OCTAGRAM = 2u,
    YIVACY_OPEN_STAGE_RERANKER = 3u,
    YIVACY_OPEN_STAGE_PARAMETERS = 4u
};

/* Session status carried by YivacySnapshotView::status. */
enum {
    YIVACY_SNAPSHOT_STATUS_IDLE = 0u,
    YIVACY_SNAPSHOT_STATUS_COMPOSING = 1u,
    YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE = 2u
};

/* Candidate source classification carried by YivacyCandidateView::source. */
enum {
    YIVACY_CANDIDATE_SOURCE_DICTIONARY = 0u,
    YIVACY_CANDIDATE_SOURCE_FALLBACK = 1u,
    YIVACY_CANDIDATE_SOURCE_GENERATED = 2u
};

/* Bitmask flags carried by YivacyCandidateView::attributes_mask. */
enum {
    YIVACY_CANDIDATE_ATTR_ABBREVIATION = 1u << 0,
    YIVACY_CANDIDATE_ATTR_GRAM = 1u << 1,
    YIVACY_CANDIDATE_ATTR_ONNX = 1u << 2,
    YIVACY_CANDIDATE_ATTR_USER = 1u << 3,
    YIVACY_CANDIDATE_ATTR_CORRECTION = 1u << 4,
    YIVACY_CANDIDATE_ATTR_PINNED = 1u << 5
};

/* OpenCC candidate output profile. */
enum {
    YIVACY_OPENCC_UNCHANGED = 0u,
    YIVACY_OPENCC_S2T = 1u,
    YIVACY_OPENCC_S2TW = 2u,
    YIVACY_OPENCC_S2TWP = 3u,
    YIVACY_OPENCC_S2HK = 4u,
    YIVACY_OPENCC_S2HKP = 5u
};

/* Teardown policy reported by YivacySnapshotView::teardown_policy. */
enum {
    YIVACY_TEARDOWN_COMMIT_PREEDIT = 0u,
    YIVACY_TEARDOWN_CANCEL_COMPOSITION = 1u
};

/* Clear scope accepted by yivacy_learning_store_clear. */
enum {
    YIVACY_USER_CLEAR_FREQUENCY = 0u,
    YIVACY_USER_CLEAR_PERMANENT = 1u,
    YIVACY_USER_CLEAR_ALL = 2u,
    YIVACY_USER_CLEAR_CONTEXT_BIGRAM = 3u
};

/* Ordering accepted by yivacy_learning_store_list_entries. */
enum {
    YIVACY_USER_SORT_FREQUENCY = 0u,    /* descending count, then code, text */
    YIVACY_USER_SORT_INSERTION = 1u,    /* ascending insertion order in the layer */
    YIVACY_USER_SORT_ALPHABETICAL = 2u  /* ascending code, then text */
};

/* Candidate action accepted by yivacy_session_candidate_action. */
enum {
    YIVACY_CANDIDATE_ACTION_BLOCK = 0u,
    YIVACY_CANDIDATE_ACTION_PIN = 1u,
    YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY = 4u
};

/* Candidate override kind accepted by yivacy_learning_store_set_override. */
enum {
    YIVACY_CANDIDATE_OVERRIDE_BLOCKED = 1u,
    YIVACY_CANDIDATE_OVERRIDE_PINNED = 2u
};

typedef struct YivacyLearningStore YivacyLearningStore;
typedef struct YivacyEngine YivacyEngine;
typedef struct YivacySession YivacySession;
typedef struct YivacySnapshot YivacySnapshot;
typedef struct YivacyCandidateQuery YivacyCandidateQuery;
typedef struct YivacyCandidateQueryResult YivacyCandidateQueryResult;
typedef struct YivacyCandidateActionResult YivacyCandidateActionResult;
typedef struct YivacyBuffer YivacyBuffer;
typedef struct YivacyDictCompileResult YivacyDictCompileResult;
typedef struct YivacyPrediction YivacyPrediction;

typedef struct YivacyLocalDateTime {
    int32_t year;
    uint8_t month;
    uint8_t day;
    uint8_t weekday;
    uint8_t hour;
    uint8_t minute;
    uint8_t second;
    int16_t utc_offset_minutes;
    int64_t unix_seconds;
} YivacyLocalDateTime;

/* Optional local-clock callback invoked by the `uusj`/`uurq` time mode.
 * When non-NULL, both this function's code and `clock_user_data` MUST remain
 * valid and thread-safe from `yivacy_engine_open` until
 * `yivacy_engine_close` returns. The callback may run on an engine worker
 * thread. */
typedef bool (*YivacyClockFn)(void *user_data, YivacyLocalDateTime *out_time);

typedef struct YivacyExtensionConfig {
    bool emoji_enabled;
    bool symbol_enabled;
    uint32_t opencc_profile;
} YivacyExtensionConfig;

/* Optional host buffer release callback for zero-copy YivacyBytesView.
 * Must be thread-safe: it may run on any thread that drops the last engine
 * reference. */
typedef void (*YivacyBufferReleaseFn)(void *user_data);

/* Read-only byte buffer passed from host to engine.
 * - data == NULL && len == 0: absent optional resource.
 * - release == NULL: engine copies `data[0..len]` before returning; host may
 *   free or unmap its buffer immediately after the call returns.
 * - release != NULL: zero-copy borrow. `data[0..len]` must remain valid and
 *   immutable until `release(user_data)` is called. When non-NULL, the engine
 *   guarantees `release(user_data)` is called exactly once (even on failure). */
typedef struct YivacyBytesView {
    const uint8_t *data;
    size_t len;
    YivacyBufferReleaseFn release;
    void *user_data;
} YivacyBytesView;

typedef struct YivacyDictSourceSlice {
    const char *name;
    const uint8_t *bytes;
    size_t len;
    uint64_t modified_unix_nanos;
} YivacyDictSourceSlice;

typedef struct YivacyEngineOpenOptions {
    uint32_t struct_size;
    YivacyBytesView dictionary;
    YivacyBytesView octagram;
    YivacyBytesView reranker_onnx;
    YivacyBytesView reranker_tokenizer;
    YivacyBytesView reranker_weights;
    const char *ort_dylib_path;
    const char *parameters_json;
    YivacyExtensionConfig extension_config;
    YivacyBytesView emoji_overrides_json;
    YivacyBytesView symbol_overrides_json;
    /* `clock_fn` and `clock_user_data` form one callback contract. When
     * `clock_fn` is non-NULL, both remain valid and thread-safe from
     * `yivacy_engine_open` until `yivacy_engine_close` returns. */
    YivacyClockFn clock_fn;
    void *clock_user_data;
    const YivacyLearningStore *learning_store;
} YivacyEngineOpenOptions;

typedef struct YivacyCandidateView {
    uint32_t id;
    const char *text;
    const char *code;
    const char *annotation; /* NULL when absent */
    uint16_t consumed_code_len;
    uint32_t source;
    int32_t score_q16;
    uint32_t attributes_mask;
} YivacyCandidateView;

typedef struct YivacyCommitView {
    bool has_commit;
    const char *text; /* NULL when has_commit is false */
    uint32_t source;
    uint32_t candidate_id;
} YivacyCommitView;

typedef struct YivacySnapshotView {
    const char *preedit;
    size_t cursor_utf8_bytes;
    uint32_t cursor_utf16;
    uint32_t status;
    uint64_t generation;
    bool candidates_current;
    bool candidates_changed;
    uint32_t teardown_policy;
    const YivacyCandidateView *candidates;
    size_t candidate_count;
    YivacyCommitView committed;
} YivacySnapshotView;

typedef struct YivacyBufferView {
    const uint8_t *data;
    size_t len;
} YivacyBufferView;

/* Read-only projection of one applied candidate action. `code` and `text` are
 * NUL-terminated UTF-8 and stay valid until the owning
 * YivacyCandidateActionResult is destroyed. */
typedef struct YivacyCandidateActionView {
    const char *code;
    const char *text;
    uint64_t deleted_entries;
} YivacyCandidateActionView;

typedef struct YivacyPredictionView {
    const char *text; /* NUL-terminated UTF-8 character or learned word */
    float logit;      /* unnormalized score: descending, may be negative */
} YivacyPredictionView;

typedef struct YivacyPredictionListView {
    const YivacyPredictionView *predictions; /* NULL when count == 0 */
    size_t count;
} YivacyPredictionListView;

typedef struct YivacyDictCompileView {
    const uint8_t *image_data; /* NULL when compilation failed with row errors */
    size_t image_len;
    const char *report_json; /* NUL-terminated UTF-8 */
    size_t report_json_len;
} YivacyDictCompileView;

const char *yivacy_ffi_engine_version(void);

void yivacy_engine_open_options_init(YivacyEngineOpenOptions *out_options);

/* Shared byte buffer view and destructor (used by yivacy_learning_store_export_json). */
const YivacyBufferView *yivacy_buffer_view(const YivacyBuffer *buffer);
void yivacy_buffer_destroy(YivacyBuffer *buffer);

/* Fully validate a compiled image buffer. Keep the bytes immutable during the call. */
uint32_t yivacy_dictionary_validate(const uint8_t *image_bytes, size_t image_len);

/* Exported by builds with the Cargo feature "dict-compiler".
 * Compiles in-memory `*.dict.yaml` sources into a YivacyDictCompileResult.
 * Row errors return YIVACY_ERR_PARSE with a non-null out_result whose
 * image_data is NULL and report_json describes the errors.
 * A max_warnings value of zero retains only the warning count.
 * Inspect via yivacy_dict_compile_result_view and free with
 * yivacy_dict_compile_result_destroy. */
uint32_t yivacy_dictionary_compile_sources(
    const YivacyDictSourceSlice *sources,
    size_t source_count,
    size_t max_warnings,
    YivacyDictCompileResult **out_result
);
const YivacyDictCompileView *yivacy_dict_compile_result_view(
    const YivacyDictCompileResult *result
);
void yivacy_dict_compile_result_destroy(YivacyDictCompileResult *result);

/* Learning store lifecycle and user data maintenance. */
uint32_t yivacy_learning_store_open(const char *db_path, YivacyLearningStore **out_store);
uint32_t yivacy_learning_store_flush(const YivacyLearningStore *store);
uint32_t yivacy_learning_store_export_json(
    const YivacyLearningStore *store,
    YivacyBuffer **out_buffer
);
uint32_t yivacy_learning_store_merge_json(
    const YivacyLearningStore *store,
    const uint8_t *bytes,
    size_t len
);
/* Lists user dictionary entries for a layer (YIVACY_USER_CLEAR_FREQUENCY or
 * YIVACY_USER_CLEAR_PERMANENT) as UTF-8 JSON inside a YivacyBuffer.
 * `sort` orders the layer before the page window is taken (YIVACY_USER_SORT_*).
 * `search` is NULL or a NUL-terminated UTF-8 needle matched case-insensitively
 * against both code and text after trimming; an empty needle lists every entry.
 * The response `total_count` counts the rows that survive the filter. */
uint32_t yivacy_learning_store_list_entries(
    const YivacyLearningStore *store,
    uint32_t layer,
    uint64_t offset,
    uint8_t page_size,
    uint32_t sort,
    const char *search,
    YivacyBuffer **out_json
);
/* Deletes one permanent user entry; optional `out_deleted_rows` is zeroed before validation. */
uint32_t yivacy_learning_store_delete_entry(
    const YivacyLearningStore *store,
    const char *code,
    const char *text,
    uint64_t *out_deleted_rows
);
/* Records or replaces the candidate override stored for `code` and `text`.
 * `kind` is one of YIVACY_CANDIDATE_OVERRIDE_*; the ranking offset always
 * comes from the kind's fixed tier. */
uint32_t yivacy_learning_store_set_override(
    const YivacyLearningStore *store,
    const char *code,
    const char *text,
    uint32_t kind
);
/* Removes the candidate override stored for `code` and `text`. */
uint32_t yivacy_learning_store_clear_override(
    const YivacyLearningStore *store,
    const char *code,
    const char *text
);
/* Removes every stored candidate override. */
uint32_t yivacy_learning_store_clear_all_overrides(const YivacyLearningStore *store);
/* Lists one bounded page of stored candidate overrides as UTF-8 JSON inside a
 * YivacyBuffer. */
uint32_t yivacy_learning_store_list_overrides(
    const YivacyLearningStore *store,
    uint64_t offset,
    uint8_t page_size,
    YivacyBuffer **out_json
);
uint32_t yivacy_learning_store_clear(const YivacyLearningStore *store, uint32_t scope);
void yivacy_learning_store_destroy(YivacyLearningStore *store);

/* Engine lifecycle. */
uint32_t yivacy_engine_open(
    const YivacyEngineOpenOptions *options,
    YivacyEngine **out_engine,
    uint32_t *out_stage
);
size_t yivacy_engine_dictionary_size(const YivacyEngine *engine);
void yivacy_engine_destroy(YivacyEngine *engine);

/* Predicts single characters and learned word continuations.
 * - `left_context` is NULL or NUL-terminated UTF-8; NULL means an empty context.
 * - `top_k == 0` returns YIVACY_OK with an empty list.
 * - `logit` is unnormalized, descending, and may be negative.
 * - With only learning_store, returns learned bigrams for the longest matching
 *   suffix, or an empty list when none match.
 * - Without either a reranker or learning_store, returns YIVACY_ERR_UNSUPPORTED_PACK
 *   even for top_k == 0.
 * Inspect via yivacy_prediction_view and free with yivacy_prediction_destroy;
 * the view pointers stay valid until then. */
uint32_t yivacy_engine_predict_next(
    const YivacyEngine *engine,
    const char *left_context,
    size_t top_k,
    YivacyPrediction **out_prediction
);
const YivacyPredictionListView *yivacy_prediction_view(const YivacyPrediction *prediction);
void yivacy_prediction_destroy(YivacyPrediction *prediction);

/* Session lifecycle and foreground operations (pinned to creator thread). */
uint32_t yivacy_session_new(const YivacyEngine *engine, YivacySession **out_session);
void yivacy_session_destroy(YivacySession *session);
uint32_t yivacy_session_set_left_context(YivacySession *session, const char *utf8_text);
uint32_t yivacy_session_snapshot(const YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_edit_char(
    YivacySession *session,
    uint32_t unicode_scalar,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_edit_insert_text(
    YivacySession *session,
    const char *utf8_text,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_edit_backspace(YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_edit_delete(YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_edit_move_cursor(
    YivacySession *session,
    int32_t delta,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_cancel(YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_reset(YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_refresh_candidates(
    YivacySession *session,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_commit(YivacySession *session, YivacySnapshot **out_snapshot);
uint32_t yivacy_session_commit_text(
    YivacySession *session,
    const char *utf8_text,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_commit_candidate(
    YivacySession *session,
    uint32_t candidate_id,
    YivacySnapshot **out_snapshot
);
uint32_t yivacy_session_select_candidate_deferred(
    YivacySession *session,
    uint32_t candidate_id,
    YivacySnapshot **out_snapshot
);

/* Applies one candidate action (YIVACY_CANDIDATE_ACTION_*) to `candidate_id`.
 * The engine recomputes the canonical reading and text from its own candidate
 * metadata, persists the result, and does not refresh candidates; call
 * yivacy_session_refresh_candidates afterwards to see the new ranking.
 * `out_result` may be NULL; when non-NULL it receives an owned
 * YivacyCandidateActionResult that must be released with
 * yivacy_candidate_action_result_destroy. */
uint32_t yivacy_session_candidate_action(
    YivacySession *session,
    uint32_t candidate_id,
    uint32_t action,
    YivacyCandidateActionResult **out_result
);
/* Changes the stored usage count of `candidate_id` by `delta`; a negative
 * value lowers the count. A user dictionary word adjusts its permanent row,
 * any other candidate adjusts its dynamic frequency row. The engine recomputes
 * the canonical reading and text from its own candidate metadata and persists
 * the result; it does not refresh candidates. `out_result` may be NULL; when
 * non-NULL it receives an owned YivacyCandidateActionResult that must be
 * released with yivacy_candidate_action_result_destroy. */
uint32_t yivacy_session_candidate_adjust_count(
    YivacySession *session,
    uint32_t candidate_id,
    int64_t delta,
    YivacyCandidateActionResult **out_result
);
/* Returns the read-only view backed by `result`, or NULL when `result` is NULL.
 * The returned pointer stays valid until yivacy_candidate_action_result_destroy
 * is called. */
const YivacyCandidateActionView *yivacy_candidate_action_result_view(
    const YivacyCandidateActionResult *result
);
void yivacy_candidate_action_result_destroy(YivacyCandidateActionResult *result);

/* Cancellable off-thread candidate query pipeline. */
uint32_t yivacy_session_prepare_query(
    YivacySession *session,
    YivacyCandidateQuery **out_query
);
uint32_t yivacy_session_cancel_query(YivacySession *session);
uint32_t yivacy_query_run(
    YivacyCandidateQuery *query,
    YivacyCandidateQueryResult **out_result
);
void yivacy_query_destroy(YivacyCandidateQuery *query);
uint32_t yivacy_session_apply_query(
    YivacySession *session,
    YivacyCandidateQueryResult *result,
    bool *out_applied,
    YivacySnapshot **out_snapshot
);
void yivacy_query_result_destroy(YivacyCandidateQueryResult *result);

/* Snapshot projection accessors. */
const YivacySnapshotView *yivacy_snapshot_view(const YivacySnapshot *snapshot);
void yivacy_snapshot_destroy(YivacySnapshot *snapshot);

#ifdef __cplusplus
}
#endif

#endif /* YIVACY_FFI_H */
