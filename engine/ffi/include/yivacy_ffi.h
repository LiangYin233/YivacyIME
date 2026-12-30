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

/* Snapshot projection flags accepted by YivacySessionOp::flags and
 * yivacy_session_snapshot. */
enum {
    YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES = 1u << 0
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
    YIVACY_OPENCC_S2HK = 4u
};

/* Teardown policy reported by YivacySnapshotView::teardown_policy. */
enum {
    YIVACY_TEARDOWN_COMMIT_PREEDIT = 0u,
    YIVACY_TEARDOWN_CANCEL_COMPOSITION = 1u
};

/* Left-context source accepted by yivacy_session_set_left_context. */
enum {
    YIVACY_LEFT_CONTEXT_PROVIDED = 0u,
    YIVACY_LEFT_CONTEXT_HOST = 1u
};

/* Per-session capabilities, initially all enabled. */
enum {
    YIVACY_SESSION_CAP_CONTEXT = 1u << 0,
    YIVACY_SESSION_CAP_LEARNING = 1u << 1,
    YIVACY_SESSION_CAP_PREDICTION = 1u << 2,
    YIVACY_SESSION_CAP_ALL = 7u
};

/* Foreground operation kind accepted by yivacy_session_apply. */
enum {
    YIVACY_SESSION_OP_EDIT_CHAR = 0u,                 /* arg = unicode_scalar */
    YIVACY_SESSION_OP_EDIT_INSERT_TEXT = 1u,          /* text = UTF-8 */
    YIVACY_SESSION_OP_EDIT_BACKSPACE = 2u,
    YIVACY_SESSION_OP_EDIT_DELETE = 3u,
    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR = 4u,          /* arg = i32 delta */
    YIVACY_SESSION_OP_CANCEL = 5u,
    YIVACY_SESSION_OP_RESET = 6u,
    YIVACY_SESSION_OP_REFRESH_CANDIDATES = 7u,
    YIVACY_SESSION_OP_COMMIT = 8u,
    YIVACY_SESSION_OP_COMMIT_TEXT = 9u,               /* text = UTF-8 */
    YIVACY_SESSION_OP_COMMIT_CANDIDATE = 10u,         /* arg = u32 candidate_id */
    YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED = 11u, /* arg = u32 candidate_id */
    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO = 12u,      /* arg = non-negative preedit UTF-8 byte offset */
    YIVACY_SESSION_OP_BREAK_CONTEXT = 13u,            /* clears committed contexts without clearing preedit */
    YIVACY_SESSION_OP_COMMIT_CURRENT = 14u, /* refresh if stale, then commit */
    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR = 15u /* arg = preedit Unicode scalar index, clamped to editable suffix */
};

/* Candidate action accepted by yivacy_session_candidate_action. */
enum {
    YIVACY_CANDIDATE_ACTION_BLOCK = 0u,
    YIVACY_CANDIDATE_ACTION_PIN = 1u,
    YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY = 4u,
    YIVACY_CANDIDATE_ACTION_ADJUST_COUNT = 5u
};

typedef struct YivacyLearningStore YivacyLearningStore;
typedef struct YivacyEngine YivacyEngine;
typedef struct YivacySession YivacySession;
typedef struct YivacySnapshot YivacySnapshot;
typedef struct YivacyCandidateQuery YivacyCandidateQuery;
typedef struct YivacyCandidateQueryResult YivacyCandidateQueryResult;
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
 * valid and thread-safe through engine destruction AND the end of all
 * sessions and queries created from it (including running queries).
 * The callback may run on a worker thread. */
typedef bool (*YivacyClockFn)(void *user_data, YivacyLocalDateTime *out_time);

/* Optional host buffer release callback for zero-copy YivacyBytesView.
 * Must be thread-safe: it may run on any thread that drops the last engine
 * reference. */
typedef void (*YivacyBufferReleaseFn)(void *user_data);

/* Read-only byte buffer passed from host to engine.
 * - data == NULL && len == 0: absent optional resource.
 * - release == NULL: engine copies `data[0..len]` before returning; host may
 *   free or unmap its buffer immediately after the call returns.
 * - release != NULL: zero-copy borrow. `data[0..len]` must remain valid and
 *   immutable until `release(user_data)` is called. See yivacy_engine_open
 *   for when responsibility for release transfers to the engine. */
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
    /* Optional UTF-8 JSON object configuring the engine. Missing fields fall
     * back to engine defaults; unknown fields return YIVACY_ERR_PARSE with
     * YIVACY_OPEN_STAGE_PARAMETERS. Accepted top-level keys:
     *   - pinyin, octagram, reranker, learning (EngineParameters sections)
     *   - extensions: { emoji_enabled, symbol_enabled, opencc_profile }
     *     (opencc_profile: "unchanged" | "s2t" | "s2tw" | "s2twp" | "s2hk")
     *   - extension_modes_enabled: bool (default true; enables uu modes)
     *   - reranker_intra_threads: uint32 (default 0 = runtime default) */
    const char *config_json;
    YivacyBytesView emoji_overrides_json;
    YivacyBytesView symbol_overrides_json;
    /* Both fields follow the lifetime rules of YivacyClockFn. */
    YivacyClockFn clock_fn;
    void *clock_user_data;
    const YivacyLearningStore *learning_store;
} YivacyEngineOpenOptions;

typedef struct YivacySessionOp {
    uint32_t kind;
    uint32_t flags; /* Bitmask of YIVACY_SNAPSHOT_FLAG_* (0 = default) */
    int64_t arg;
    const char *text; /* NULL unless kind is EDIT_INSERT_TEXT or COMMIT_TEXT */
} YivacySessionOp;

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
    const char *raw_code; /* Full raw input code including locked prefix codes */
    size_t locked_text_utf8_bytes; /* UTF-8 byte prefix of `preedit` already locked */
    size_t cursor_utf8_bytes;
    uint32_t cursor_utf16;
    uint32_t status;
    uint64_t generation;
    bool candidates_current; /* Candidates are valid for the current input. */
    bool candidates_changed; /* Refresh the displayed list, including when cleared. */
    uint32_t teardown_policy;
    const YivacyCandidateView *candidates;
    size_t candidate_count;
    YivacyCommitView committed;
} YivacySnapshotView;

enum {
    YIVACY_INTERRUPT_RAW = 1u,
    YIVACY_INTERRUPT_FIRST = 2u,
    YIVACY_QUERY_SYNC = 0u,
    YIVACY_QUERY_ASYNC = 1u,
    YIVACY_KEY_BACKSPACE = 1114112u,
    YIVACY_KEY_DELETE = 1114113u,
    YIVACY_KEY_LEFT = 1114114u,
    YIVACY_KEY_RIGHT = 1114115u,
    YIVACY_KEY_HOME = 1114116u,
    YIVACY_KEY_END = 1114117u,
    YIVACY_KEY_ESCAPE = 1114118u,
    YIVACY_KEY_ENTER = 1114119u
};

/* Length-delimited UTF-8. No NUL terminator is required. */
typedef struct YivacyStr {
    const char *data;
    size_t len;
} YivacyStr;

typedef struct YivacyTokenView {
    YivacyStr code;
    YivacyStr text;
    const YivacyStr *reading; /* syllables, NULL if inferred */
    size_t reading_count;
} YivacyTokenView;

typedef struct YivacyTokenPathView {
    const YivacyTokenView *tokens;
    size_t count;
} YivacyTokenPathView;

/* Zero-initialize. Pass a Unicode scalar (including space) or YIVACY_KEY_*.
 * Handle shortcuts, releases and page navigation before routing. */
typedef struct YivacyKeyEvent {
    uint32_t key;
    uint64_t generation; /* snapshot that supplied the displayed page */
    uint32_t page_start;
    uint16_t page_len; /* numbered slots per page, zero = engine default */
    uint16_t selected_index; /* zero-based within page */
} YivacyKeyEvent;

typedef struct YivacyUpdate {
    YivacySnapshot *snapshot;
    YivacyCandidateQuery *query;
    bool consumed;
    bool allow_punctuation; /* host punctuation policy may handle this key */
} YivacyUpdate;

typedef struct YivacyBufferView {
    const uint8_t *data;
    size_t len;
} YivacyBufferView;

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

/* Always exported regardless of Cargo features. */
const char *yivacy_ffi_engine_version(void);

/* All *_view pointers and their contents are borrowed until the corresponding
 * handle is destroyed. All *_destroy functions accept NULL. */

/* The last error is set by uint32_t status-returning calls on this thread.
 * Returns "" on success. Copy the text before the next FFI call on this thread. */
const char *yivacy_last_error_message(void);

/* Shared UTF-8 byte buffer view and destructor. */
const YivacyBufferView *yivacy_buffer_view(const YivacyBuffer *buffer);
void yivacy_buffer_destroy(YivacyBuffer *buffer);

/* Exported when Cargo feature "engine" or "dict-compiler" is enabled. */
uint32_t yivacy_dictionary_validate(const uint8_t *image_bytes, size_t image_len);

/* Exported when Cargo feature "dict-compiler" is enabled. */
uint32_t yivacy_dictionary_sources_digest(
    const YivacyDictSourceSlice *sources,
    size_t source_count,
    YivacyBuffer **out_digest
);
/* Row errors return YIVACY_ERR_PARSE with a report and no image. Destroy
 * every non-NULL *out_result, including on failure. */
uint32_t yivacy_dictionary_compile_sources(
    const YivacyDictSourceSlice *sources,
    size_t source_count,
    size_t max_warnings,
    size_t max_errors,
    YivacyDictCompileResult **out_result
);
const YivacyDictCompileView *yivacy_dict_compile_result_view(
    const YivacyDictCompileResult *result
);
void yivacy_dict_compile_result_destroy(YivacyDictCompileResult *result);

/* Learning store lifecycle and JSON command channel.
 * Functional when Cargo feature "user-learning" is enabled; otherwise returns
 * YIVACY_ERR_UNSUPPORTED_PACK.
 * Supported `op` values in `req_json`: stats, export, merge, list_entries,
 * delete_entry, adjust_entry_count, list_bigrams, delete_bigram, set_override,
 * clear_override, clear_all_overrides, list_overrides, clear. */
uint32_t yivacy_learning_store_open(const char *db_path, YivacyLearningStore **out_store);
uint32_t yivacy_learning_store_flush(const YivacyLearningStore *store);
uint32_t yivacy_learning_store_exec(
    const YivacyLearningStore *store,
    const uint8_t *req_json,
    size_t req_len,
    YivacyBuffer **out_resp_json
);
void yivacy_learning_store_destroy(YivacyLearningStore *store);

/* Engine, session, OpenCC, Octagram validator, and prediction APIs.
 * Exported when Cargo feature "engine" is enabled (on by default). */
void yivacy_engine_open_options_init(YivacyEngineOpenOptions *out_options);

uint32_t yivacy_opencc_convert(
    const char *utf8_text,
    uint32_t opencc_profile,
    YivacyBuffer **out_text
);

uint32_t yivacy_octagram_validate(const uint8_t *gram_bytes, size_t gram_len);

/* Initialize options with yivacy_engine_open_options_init. NULL options,
 * NULL out_engine or a struct_size mismatch leave all resources with the
 * caller. Otherwise each non-NULL release callback is taken over and called
 * exactly once per view, even if opening fails. out_stage is optional. */
uint32_t yivacy_engine_open(
    const YivacyEngineOpenOptions *options,
    YivacyEngine **out_engine,
    uint32_t *out_stage
);
size_t yivacy_engine_dictionary_size(const YivacyEngine *engine);
void yivacy_engine_destroy(YivacyEngine *engine);

uint32_t yivacy_engine_predict_next(
    const YivacyEngine *engine,
    const char *left_context,
    size_t top_k,
    YivacyPrediction **out_prediction
);
const YivacyPredictionListView *yivacy_prediction_view(const YivacyPrediction *prediction);
void yivacy_prediction_destroy(YivacyPrediction *prediction);

/* Session lifecycle, hot-path operations, and candidate actions (creator thread). */
uint32_t yivacy_session_new(const YivacyEngine *engine, YivacySession **out_session);
/* Cancels pending work. Query/result handles remain owned by the caller.
 * Never race destruction or any other session call against a session call. */
void yivacy_session_destroy(YivacySession *session);
/* Replace enabled capabilities; changes to context/learning invalidate existing
 * candidate results, preserving current composition. Unknown bits are errors. */
uint32_t yivacy_session_set_capabilities(YivacySession *session, uint32_t flags);
uint32_t yivacy_session_predict_next(
    const YivacySession *session, const char *left_context, size_t top_k,
    YivacyPrediction **out_prediction
);
uint32_t yivacy_session_set_left_context(
    YivacySession *session,
    const char *utf8_text,
    uint32_t source
);
/* Borrowed views, including nested arrays and strings, expire on the next
 * non-const call on this session or destruction. Never free them. Unknown
 * candidate or absent path returns OK with {NULL, 0}. Preview never refreshes
 * or learns. Extension modes return empty and stale candidates use raw code. */
uint32_t yivacy_session_candidate_token_path(
    YivacySession *session, uint32_t candidate_id, YivacyTokenPathView *out
);
uint32_t yivacy_session_interrupt_preview(
    YivacySession *session, uint32_t policy, YivacyStr *out
);

/* Required out is cleared on error. Both handles transfer independently to
 * the caller. Destroy snapshot after rendering. Run or destroy query once.
 * SYNC resolves edits inline. ASYNC returns optional work. Selection keys
 * and COMMIT_CURRENT resolve stale candidates inline even in ASYNC mode.
 * Stale rows are omitted and composition remains visible. A null query means no new work: a cursor move
 * can retain an outstanding query. Render any returned snapshot.
 * Release or transfer both handles before reusing the output slot.
 * REFRESH_CANDIDATES follows mode in update (always synchronous in apply).
 * No snapshot for unchanged pass-through or idle BREAK_CONTEXT/refresh. Enter commits
 * displayed preedit, space selects, digits 1..9,0 select positions 1..10
 * outside extensions. A digit without a matching row edits the composition.
 * Unmapped punctuation stays with the host. */
uint32_t yivacy_session_update(
    YivacySession *session, const YivacySessionOp *op, uint32_t mode, YivacyUpdate *out
);
uint32_t yivacy_session_route_key(
    YivacySession *session, const YivacyKeyEvent *event, uint32_t mode, YivacyUpdate *out
);

uint32_t yivacy_session_candidate_token_path_json(
    const YivacySession *session,
    uint32_t candidate_id,
    YivacyBuffer **out_json
);
uint32_t yivacy_session_snapshot(
    const YivacySession *session,
    uint32_t flags,
    YivacySnapshot **out_snapshot
);
/* EDIT operations can leave previous candidates visible but stale. Check
 * candidates_current before selecting. Use REFRESH_CANDIDATES or the query
 * pipeline to recompute. Pass NULL for out_snapshot to skip projection. */
uint32_t yivacy_session_apply(
    YivacySession *session,
    const YivacySessionOp *op,
    YivacySnapshot **out_snapshot
);
/* Applies YIVACY_CANDIDATE_ACTION_* (`delta` used for ADJUST_COUNT).
 * Optional `out_result_json` receives `{"code","text","deleted_entries"}`. */
uint32_t yivacy_session_candidate_action(
    YivacySession *session,
    uint32_t candidate_id,
    uint32_t action,
    int64_t delta,
    YivacyBuffer **out_result_json
);

/* Prepare, cancel and apply on the session's creator thread. Only run may
 * execute on a worker. Cancellation does not transfer handle ownership. */
uint32_t yivacy_session_prepare_query(
    YivacySession *session,
    YivacyCandidateQuery **out_query
);
uint32_t yivacy_session_cancel_query(YivacySession *session);
/* Consumes query even on error. Cancellation returns OK with *out_result
 * set to NULL. Destroy only queries never passed to run. */
uint32_t yivacy_query_run(
    YivacyCandidateQuery *query,
    YivacyCandidateQueryResult **out_result
);
void yivacy_query_destroy(YivacyCandidateQuery *query);
/* Consumes result even on error. Stale or cancelled results return OK with
 * false and NULL. Both outputs are optional. Destroy only results never
 * passed to apply_query. */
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
