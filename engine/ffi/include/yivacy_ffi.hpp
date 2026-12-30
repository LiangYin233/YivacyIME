#pragma once

#include "yivacy_ffi.h"
#include <memory>
#include <utility>
#include <string_view>

// Optional C++17 ownership helpers. Session operations stay on the creator
// thread. Check status before use. Flush a store explicitly to observe errors.
namespace yivacy::ffi {

template <auto Destroy>
struct Deleter {
    template <class T>
    void operator()(T *p) const noexcept { Destroy(p); }
};

template <class T, auto Destroy>
using Owner = std::unique_ptr<T, Deleter<Destroy>>;

using Engine = Owner<YivacyEngine, yivacy_engine_destroy>;
using Session = Owner<YivacySession, yivacy_session_destroy>;
using Snapshot = Owner<YivacySnapshot, yivacy_snapshot_destroy>;
using Query = Owner<YivacyCandidateQuery, yivacy_query_destroy>;
using Result = Owner<YivacyCandidateQueryResult, yivacy_query_result_destroy>;
using Buffer = Owner<YivacyBuffer, yivacy_buffer_destroy>;
using Prediction = Owner<YivacyPrediction, yivacy_prediction_destroy>;
using Store = Owner<YivacyLearningStore, yivacy_learning_store_destroy>;

inline std::string_view text(YivacyStr value) noexcept {
    return value.len ? std::string_view(value.data, value.len) : std::string_view{};
}

struct Update {
    uint32_t status;
    Snapshot snapshot;
    Query query;
    bool consumed;
    bool allow_punctuation;

    Update(uint32_t code, YivacyUpdate &&raw) noexcept
        : status(code), snapshot(std::exchange(raw.snapshot, nullptr)),
          query(std::exchange(raw.query, nullptr)),
          consumed(raw.consumed), allow_punctuation(raw.allow_punctuation) {}
};

[[nodiscard]] inline Update route(YivacySession *session, YivacyKeyEvent event,
                                  uint32_t mode = YIVACY_QUERY_ASYNC) noexcept {
    YivacyUpdate raw{};
    const auto code = yivacy_session_route_key(session, &event, mode, &raw);
    return {code, std::move(raw)};
}

[[nodiscard]] inline Update apply(YivacySession *session, YivacySessionOp op,
                                  uint32_t mode = YIVACY_QUERY_ASYNC) noexcept {
    YivacyUpdate raw{};
    const auto code = yivacy_session_update(session, &op, mode, &raw);
    return {code, std::move(raw)};
}

// Apply the override without JSON and retire the previous ranking immediately.
[[nodiscard]] inline Update candidate_action(YivacySession *session, uint32_t id,
                                             uint32_t action, int64_t delta = 0,
                                             uint32_t mode = YIVACY_QUERY_ASYNC) noexcept {
    if (mode != YIVACY_QUERY_ASYNC && mode != YIVACY_QUERY_SYNC)
        return {YIVACY_ERR_INVALID_INPUT, {}};
    const auto code = yivacy_session_candidate_action(session, id, action, delta, nullptr);
    if (code != YIVACY_OK)
        return {code, {}};
    return apply(session, {YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, 0, nullptr}, mode);
}

template <class Handle>
struct Outcome {
    uint32_t status;
    Handle value;
};

[[nodiscard]] inline Outcome<Session> new_session(const YivacyEngine *engine) noexcept {
    YivacySession *raw = nullptr;
    const auto code = yivacy_session_new(engine, &raw);
    return {code, Session(raw)};
}

[[nodiscard]] inline Outcome<Prediction> predict(const YivacyEngine *engine,
                                                 const char *context, size_t limit) noexcept {
    YivacyPrediction *raw = nullptr;
    const auto code = yivacy_engine_predict_next(engine, context, limit, &raw);
    return {code, Prediction(raw)};
}

[[nodiscard]] inline Outcome<Prediction> predict(const YivacySession *session,
                                                 const char *context, size_t limit) noexcept {
    YivacyPrediction *raw = nullptr;
    const auto code = yivacy_session_predict_next(session, context, limit, &raw);
    return {code, Prediction(raw)};
}

[[nodiscard]] inline Outcome<Result> run(Query query) noexcept {
    YivacyCandidateQueryResult *raw = nullptr;
    const auto code = yivacy_query_run(query.release(), &raw);
    return {code, Result(raw)};
}

[[nodiscard]] inline Outcome<Snapshot> publish(YivacySession *session, Result result) noexcept {
    YivacySnapshot *raw = nullptr;
    const auto code = yivacy_session_apply_query(session, result.release(), nullptr, &raw);
    return {code, Snapshot(raw)};
}

} // namespace yivacy::ffi
