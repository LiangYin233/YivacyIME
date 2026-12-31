#include "yivacy_ffi.hpp"
#include <cassert>
#include <future>
#include <fstream>
#include <iterator>
#include <vector>
#include <type_traits>

// Optional fixture with 你好, 今天 and 世界. Exercise the same operations
// as a host with a nine-key page and a worker dispatched by the UI thread.
static void test_composition(const char *dictionary) {
    namespace ffi = yivacy::ffi;
    std::ifstream input(dictionary, std::ios::binary);
    std::vector<uint8_t> image(std::istreambuf_iterator<char>(input), {});
    assert(!image.empty());
    YivacyEngineOpenOptions opts{};
    yivacy_engine_open_options_init(&opts);
    opts.dictionary = {image.data(), image.size(), nullptr, nullptr};
    YivacyEngine *raw = nullptr;
    assert(yivacy_engine_open(&opts, &raw, nullptr) == YIVACY_OK);
    ffi::Engine engine(raw);
    auto [status, session] = ffi::new_session(engine.get());
    assert(status == YIVACY_OK);
    auto *s = session.get();
    auto sentence = ffi::apply(s, {YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, 0, "nihaojintian"},
                               YIVACY_QUERY_SYNC);
    assert(sentence.status == YIVACY_OK && !sentence.query);
    const auto *page = yivacy_snapshot_view(sentence.snapshot.get());
    assert(page && page->candidate_count);
    auto find = [](const YivacySnapshotView *list, std::string_view text) {
        for (size_t i = 0; i < list->candidate_count; ++i)
            if (list->candidates[i].text == text)
                return list->candidates[i].id;
        return UINT32_MAX;
    };
    YivacyTokenPathView path{};
    assert(yivacy_session_candidate_token_path(s, find(page, "你好今天"), &path) == YIVACY_OK);
    assert(path.count == 2 && ffi::text(path.tokens[1].text) == "今天");
    assert(ffi::text(path.tokens[0].reading[1]) == "hao");
    auto reset = ffi::apply(s, {YIVACY_SESSION_OP_CANCEL, 0, 0, nullptr});
    assert(reset.status == YIVACY_OK);
    auto full = ffi::apply(s, {YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, 0, "nihaoshijie"},
                           YIVACY_QUERY_SYNC);
    assert(full.status == YIVACY_OK);
    auto id = find(yivacy_snapshot_view(full.snapshot.get()), "你好");
    auto partial = ffi::apply(s, {YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED, 0, id, nullptr});
    assert(partial.status == YIVACY_OK && partial.query);
    auto late = std::async(std::launch::async, ffi::run, std::move(partial.query));
    auto click = ffi::apply(s, {YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, 0, 3, nullptr});
    assert(!click.query && yivacy_snapshot_view(click.snapshot.get())->cursor_utf8_bytes == 7);
    YivacyStr preview{};
    assert(yivacy_session_interrupt_preview(s, YIVACY_INTERRUPT_FIRST, &preview) == YIVACY_OK);
    assert(ffi::text(preview) == "nihaoshijie");
    auto commit = ffi::apply(s, {YIVACY_SESSION_OP_COMMIT_CURRENT, 0, 0, nullptr});
    assert(commit.status == YIVACY_OK && !commit.query);
    assert(std::string_view(yivacy_snapshot_view(commit.snapshot.get())->committed.text) == "你好世界");
    auto [code, result] = late.get();
    assert(code == YIVACY_OK);
    if (result) {
        auto [published, ignored] = ffi::publish(s, std::move(result));
        assert(published == YIVACY_OK && !ignored);
    }
    auto next = ffi::apply(s, {YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, 0, "nihao"});
    assert(next.query);
    auto selected = ffi::apply(s, {YIVACY_SESSION_OP_COMMIT_CURRENT, 0, 0, nullptr});
    assert(selected.status == YIVACY_OK);
    assert(std::string_view(yivacy_snapshot_view(selected.snapshot.get())->committed.text) == "你好");
    auto cancelled = ffi::run(std::move(next.query));
    assert(cancelled.status == YIVACY_OK && !cancelled.value);
}

int main(int argc, char **argv) {
    if (argc == 2)
        test_composition(argv[1]);
    namespace ffi = yivacy::ffi;
    YivacyEngineOpenOptions options{};
    yivacy_engine_open_options_init(&options);
    YivacyEngine *raw = nullptr;
    assert(yivacy_engine_open(&options, &raw, nullptr) == YIVACY_OK);
    ffi::Engine engine(raw);
    static_assert(!std::is_copy_constructible_v<ffi::Update>);
    static_assert(!std::is_constructible_v<ffi::Update, uint32_t, YivacyUpdate &>);
    auto [opened, session] = ffi::new_session(engine.get());
    assert(opened == YIVACY_OK && session);
    auto *handle = session.get();
    auto [predicted, prediction] = ffi::predict(handle, "你好", 0);
    assert(predicted == YIVACY_ERR_UNSUPPORTED_PACK && !prediction);
    auto rejected = std::async(std::launch::async, [handle] {
        return ffi::apply(handle, {YIVACY_SESSION_OP_EDIT_CHAR, 0, 'a', nullptr});
    }).get();
    assert(rejected.status == YIVACY_ERR_INVALID_HANDLE && !rejected.snapshot && !rejected.query);
    auto invalid = ffi::candidate_action(handle, 0, YIVACY_CANDIDATE_ACTION_PIN);
    assert(invalid.status == YIVACY_ERR_CANDIDATE_OUT_OF_RANGE && !invalid.query);
    auto edit = ffi::apply(handle, {YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, 0, "uusz100"});
    assert(edit.status == YIVACY_OK && edit.snapshot && edit.query);
    auto home = ffi::apply(handle, {YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, 0, 0, nullptr});
    assert(home.status == YIVACY_OK && !home.query);
    auto click = ffi::apply(handle, {YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, 0, 2, nullptr});
    assert(click.status == YIVACY_OK && !click.query);
    auto [rc, result] = std::async(std::launch::async, ffi::run, std::move(edit.query)).get();
    assert(rc == YIVACY_OK && result && !edit.query);
    auto [status, snapshot] = ffi::publish(handle, std::move(result));
    assert(status == YIVACY_OK && snapshot && !result);
    auto view = yivacy_snapshot_view(snapshot.get());
    assert(view->candidate_count && view->candidates_current && view->cursor_utf8_bytes == 2);
    YivacyTokenPathView path{};
    assert(yivacy_session_candidate_token_path(handle, view->candidates[0].id, &path) == YIVACY_OK);
    auto selected = ffi::apply(handle, {YIVACY_SESSION_OP_COMMIT_CANDIDATE, 0, view->candidates[0].id, nullptr});
    assert(selected.status == YIVACY_OK && !selected.query);
    auto idle = ffi::apply(handle, {YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, 0, nullptr});
    assert(idle.status == YIVACY_OK && !idle.snapshot && !idle.query);
    session.reset();
    assert(std::string_view(yivacy_snapshot_view(selected.snapshot.get())->committed.text) == "壹佰");
    assert(std::string_view(view->preedit) == "uusz100");
}
