#ifndef YIVACY_FFI_H
#define YIVACY_FFI_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct YivacyEngine YivacyEngine;
typedef struct YivacySession YivacySession;
typedef struct YivacySnapshotStorage YivacySnapshotStorage;

typedef struct YivacyStatus {
    uint32_t code;
} YivacyStatus;

typedef struct YivacyAction {
    uint32_t kind;               /* key=1, backspace=2, delete=3, move=4, select=5, page=6, commit=7, cancel=8, reset=9 */
    uint16_t virtual_key;
    uint16_t modifiers;          /* shift=1, control=2, alt=4, super=8 */
    uint32_t unicode_scalar;     /* zero means no text scalar */
    uint64_t timestamp_ms;
    int32_t delta;
    uint16_t ordinal;
    int8_t page_delta;
    uint8_t reserved;
} YivacyAction;

typedef struct YivacyCandidateView {
    uint32_t id;
    const uint16_t *text_utf16;
    uint32_t text_len;
    const uint16_t *code_utf16;
    uint32_t code_len;
    uint32_t source;             /* 1 dictionary, 2 fallback */
    int32_t score_q16;
} YivacyCandidateView;

typedef struct YivacySegmentView {
    uint16_t start;
    uint16_t end;
    uint32_t kind;               /* 1 exact, 2 raw */
    const uint16_t *code_utf16;
    uint32_t code_len;
} YivacySegmentView;

typedef struct YivacySnapshot {
    uint64_t revision;
    const uint16_t *preedit_utf16;
    uint32_t preedit_len;
    uint32_t cursor_utf16;
    const YivacyCandidateView *candidates;
    uint32_t candidate_count;
    const YivacySegmentView *segments;
    uint32_t segment_count;
    uint16_t page_index;
    uint16_t page_count;
    uint32_t status;              /* 0 idle, 1 composing, 2 candidate-visible, 3 selecting */
    uint32_t selected_candidate_id; /* 0 when no candidate is selected */
} YivacySnapshot;

enum {
    YIVACY_ACTION_KEY = 1,
    YIVACY_ACTION_BACKSPACE = 2,
    YIVACY_ACTION_DELETE = 3,
    YIVACY_ACTION_MOVE_CURSOR = 4,
    YIVACY_ACTION_SELECT_CANDIDATE = 5,
    YIVACY_ACTION_PAGE = 6,
    YIVACY_ACTION_COMMIT = 7,
    YIVACY_ACTION_CANCEL = 8,
    YIVACY_ACTION_RESET = 9
};

enum {
    YIVACY_FIELD_PREEDIT = 1,
    YIVACY_FIELD_CANDIDATE_TEXT = 2,
    YIVACY_FIELD_CANDIDATE_CODE = 3,
    YIVACY_FIELD_SEGMENT_CODE = 4
};

uint32_t yivacy_abi_version(void);
YivacyStatus yivacy_engine_load(uint32_t abi_version, YivacyEngine **out_engine);
YivacyStatus yivacy_engine_load_pack(uint32_t abi_version, const char *pack_path_utf8,
                                     YivacyEngine **out_engine);
YivacyStatus yivacy_session_new(uint32_t abi_version, YivacyEngine *engine,
                                const char *profile_utf8, YivacySession **out_session);
YivacyStatus yivacy_session_handle(uint32_t abi_version, YivacySession *session,
                                   uint64_t expected_revision, const YivacyAction *action,
                                   YivacySnapshotStorage **out_storage,
                                   YivacySnapshot *out_snapshot);
YivacyStatus yivacy_session_commit(uint32_t abi_version, YivacySession *session,
                                   uint64_t expected_revision, uint32_t candidate_id,
                                   YivacySnapshotStorage **out_storage,
                                   YivacySnapshot *out_snapshot);
YivacyStatus yivacy_snapshot_copy_utf16(uint32_t abi_version,
                                        const YivacySnapshotStorage *storage,
                                        uint32_t field, uint32_t index, uint16_t *buffer,
                                        uint32_t capacity, uint32_t *out_required);
void yivacy_snapshot_storage_free(YivacySnapshotStorage *storage);
void yivacy_session_free(YivacySession *session);
void yivacy_engine_free(YivacyEngine *engine);

#ifdef __cplusplus
}
#endif

#endif /* YIVACY_FFI_H */
