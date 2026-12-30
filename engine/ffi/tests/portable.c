/* Compile as C11 and link with the default yivacy_ffi static library. */
#include "yivacy_ffi.h"
#include <assert.h>
#include <string.h>

int main(void) {
    YivacyEngineOpenOptions options;
    yivacy_engine_open_options_init(&options);
    YivacyEngine *engine = NULL;
    assert(yivacy_engine_open(&options, &engine, NULL) == YIVACY_OK);
    YivacySession *session = NULL;
    assert(yivacy_session_new(engine, &session) == YIVACY_OK);
    yivacy_engine_destroy(engine);
    YivacyUpdate update;
    YivacyKeyEvent event = {0};
    for (const char *p = "uusz-12.5"; *p; ++p) {
        event.key = (uint32_t)*p;
        assert(yivacy_session_route_key(session, &event, YIVACY_QUERY_ASYNC, &update) == YIVACY_OK);
        assert(update.consumed && update.snapshot);
        yivacy_query_destroy(update.query);
        yivacy_snapshot_destroy(update.snapshot);
    }
    YivacyStr text;
    assert(yivacy_session_interrupt_preview(session, YIVACY_INTERRUPT_RAW, &text) == YIVACY_OK);
    assert(text.len == 0);
    event.key = ',';
    assert(yivacy_session_route_key(session, &event, YIVACY_QUERY_ASYNC, &update) == YIVACY_OK);
    assert(!update.consumed && !update.allow_punctuation && !update.snapshot && !update.query);
    YivacySessionOp commit = {YIVACY_SESSION_OP_COMMIT_CURRENT, 0, 0, NULL};
    assert(yivacy_session_update(session, &commit, YIVACY_QUERY_SYNC, &update) == YIVACY_OK);
    const YivacySnapshotView *view = yivacy_snapshot_view(update.snapshot);
    assert(view->committed.has_commit && !update.query);
    assert(strcmp(view->committed.text, "负壹拾贰点伍") == 0);
    yivacy_snapshot_destroy(update.snapshot);
    assert(yivacy_session_route_key(session, &event, YIVACY_QUERY_SYNC, &update) == YIVACY_OK);
    assert(!update.consumed && update.allow_punctuation);
    yivacy_session_destroy(session);
    return 0;
}
