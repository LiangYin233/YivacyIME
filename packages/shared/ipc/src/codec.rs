//! MessagePack wire encoding and decoding for Yivacy local IPC channels.
//!
//! Frames carry a 4-byte big-endian payload length prefix matching
//! [`crate::FRAME_HEADER_BYTES`], bounded by [`crate::MAX_REQUEST_BYTES`].
//! Structs travel as maps keyed by field name so `skip_serializing_if` and
//! adjacently tagged enums round-trip; engine envelopes are `(request_id, body)`.

use crate::candidate::{
    CandidateIntent, CandidateItem, CandidateSnapshot, CandidateSnapshotRef, CandidateStateUpdate,
    ScreenRect, UiClientMessage, UiServerMessage,
};
use crate::engine::{
    is_zero_u32, CandidateUpdateKind, EngineRequest, EngineRequestEnvelope, EngineResponse,
    EngineResponseEnvelope, SessionView,
};
use crate::{ProtocolErrorCode, FRAME_HEADER_BYTES, MAX_REQUEST_BYTES};
use serde::de::DeserializeOwned;
use serde::ser::SerializeSeq;
use serde::Serialize;
use std::io::Cursor;

fn encode_framed_into(
    out: &mut Vec<u8>,
    write_body: impl FnOnce(&mut Vec<u8>) -> Result<(), ProtocolErrorCode>,
) -> Result<(), ProtocolErrorCode> {
    let start = out.len();
    out.extend_from_slice(&[0u8; FRAME_HEADER_BYTES]);
    if let Err(error) = write_body(out) {
        out.truncate(start);
        return Err(error);
    }
    let payload_len = out.len() - start - FRAME_HEADER_BYTES;
    if payload_len == 0 || payload_len > MAX_REQUEST_BYTES {
        out.truncate(start);
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let Ok(length) = u32::try_from(payload_len) else {
        out.truncate(start);
        return Err(ProtocolErrorCode::RequestTooLarge);
    };
    out[start..start + FRAME_HEADER_BYTES].copy_from_slice(&length.to_be_bytes());
    Ok(())
}

fn serialize_into<T: Serialize + ?Sized>(
    value: &T,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    rmp_serde::encode::write_named(out, value).map_err(|_| ProtocolErrorCode::InvalidPayload)
}

/// Decodes exactly one `T`, rejecting empty, oversized, malformed, or trailing input.
fn deserialize_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ProtocolErrorCode> {
    if bytes.is_empty() {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let mut cursor = Cursor::new(bytes);
    let value = T::deserialize(&mut rmp_serde::Deserializer::new(&mut cursor))
        .map_err(|_| ProtocolErrorCode::InvalidPayload)?;
    if cursor.position() != bytes.len() as u64 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    Ok(value)
}

#[derive(Serialize)]
struct BorrowedSessionView<'a> {
    composing: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    preedit: &'a str,
    #[serde(skip_serializing_if = "is_zero_u32")]
    cursor_utf16: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<&'a str>,
    end_composition: bool,
    teardown_policy: crate::engine::TeardownPolicy,
    candidates_selectable: bool,
    generation: u64,
    candidate_update: CandidateUpdateKind,
    #[serde(skip_serializing_if = "<[CandidateItem]>::is_empty")]
    candidates: &'a [CandidateItem],
}

impl<'a> BorrowedSessionView<'a> {
    fn from_parts(
        view: &'a SessionView,
        candidate_update: CandidateUpdateKind,
        candidates: &'a [CandidateItem],
    ) -> Self {
        let SessionView {
            composing,
            preedit,
            cursor_utf16,
            commit,
            end_composition,
            teardown_policy,
            candidates_selectable,
            generation,
            candidate_update: _,
            candidates: _,
        } = view;
        Self {
            composing: *composing,
            preedit: preedit.as_str(),
            cursor_utf16: *cursor_utf16,
            commit: commit.as_deref(),
            end_composition: *end_composition,
            teardown_policy: *teardown_policy,
            candidates_selectable: *candidates_selectable,
            generation: *generation,
            candidate_update,
            candidates,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
enum BorrowedEngineResponse<'a> {
    CandidatePreview(BorrowedSessionView<'a>),
    Update(BorrowedSessionView<'a>),
}

struct ChainedCandidates<'a> {
    base: &'a [CandidateItem],
    extra: &'a [&'a [CandidateItem]],
}

impl Serialize for ChainedCandidates<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let total = self.base.len() + self.extra.iter().map(|chunk| chunk.len()).sum::<usize>();
        let mut seq = serializer.serialize_seq(Some(total))?;
        for item in self.base {
            seq.serialize_element(item)?;
        }
        for chunk in self.extra {
            for item in *chunk {
                seq.serialize_element(item)?;
            }
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct BorrowedCandidateSnapshot<'a> {
    revision: u64,
    generation: u64,
    selected_id: Option<u32>,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    candidates: ChainedCandidates<'a>,
}

impl<'a> From<&'a CandidateSnapshotRef<'a>> for BorrowedCandidateSnapshot<'a> {
    fn from(snapshot: &'a CandidateSnapshotRef<'a>) -> Self {
        let CandidateSnapshot {
            revision: _,
            generation: _,
            selected_id: _,
            visible: _,
            selectable: _,
            anchor: _,
            candidates: _,
        } = &CandidateSnapshot::default();
        Self {
            revision: snapshot.revision,
            generation: snapshot.generation,
            selected_id: snapshot.selected_id,
            visible: snapshot.visible,
            selectable: snapshot.selectable,
            anchor: snapshot.anchor,
            candidates: ChainedCandidates {
                base: snapshot.base_candidates,
                extra: snapshot.extra_chunks,
            },
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum BorrowedUiClientMessage<'a> {
    Snapshot(BorrowedCandidateSnapshot<'a>),
    Append { candidates: &'a [CandidateItem] },
    State(&'a CandidateStateUpdate),
    Intent(&'a CandidateIntent),
}

pub(crate) fn decode_engine_request_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineRequestEnvelope, ProtocolErrorCode> {
    let (request_id, request) = deserialize_slice(bytes)?;
    Ok(EngineRequestEnvelope {
        request_id,
        request,
    })
}

pub(crate) fn decode_engine_response_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineResponseEnvelope, ProtocolErrorCode> {
    let (request_id, response) = deserialize_slice(bytes)?;
    Ok(EngineResponseEnvelope {
        request_id,
        response,
    })
}

/// Appends one length-prefixed multiplexed engine request frame into `out`.
pub fn encode_framed_engine_request_into(
    request_id: u64,
    request: &EngineRequest,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(&(request_id, request), buf))
}

/// Appends one length-prefixed multiplexed engine response frame into `out`.
pub fn encode_framed_engine_response_into(
    request_id: u64,
    response: &EngineResponse,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(&(request_id, response), buf))
}

/// Appends a length-prefixed `CandidatePreview` response frame from a borrowed slice.
pub fn encode_framed_candidate_preview_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedEngineResponse::CandidatePreview(BorrowedSessionView::from_parts(
            view,
            CandidateUpdateKind::Replace,
            candidates,
        ));
        serialize_into(&(request_id, &msg), buf)
    })
}

/// Appends a length-prefixed `Update(Append)` response frame from a borrowed slice.
pub fn encode_framed_candidate_append_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedEngineResponse::Update(BorrowedSessionView::from_parts(
            view,
            CandidateUpdateKind::Append,
            candidates,
        ));
        serialize_into(&(request_id, &msg), buf)
    })
}

pub(crate) fn decode_ui_client_bytes(bytes: &[u8]) -> Result<UiClientMessage, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

pub(crate) fn decode_ui_server_bytes(bytes: &[u8]) -> Result<UiServerMessage, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

/// Appends one length-prefixed `UiClientMessage` frame into `out`.
pub fn encode_framed_ui_client_into(
    message: &UiClientMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(message, buf))
}

/// Appends one length-prefixed `UiClientMessage::Snapshot` frame from borrowed candidate slices.
pub fn encode_framed_ui_snapshot_into(
    snapshot: &CandidateSnapshotRef<'_>,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedUiClientMessage::Snapshot(BorrowedCandidateSnapshot::from(snapshot));
        serialize_into(&msg, buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::Append` frame from a borrowed slice.
pub fn encode_framed_ui_append_into(
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::Append { candidates }, buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::State` frame into `out`.
pub fn encode_framed_ui_state_into(
    state: &CandidateStateUpdate,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::State(state), buf)
    })
}

/// Appends one length-prefixed `UiClientMessage::Intent` frame into `out`.
pub fn encode_framed_ui_intent_into(
    intent: &CandidateIntent,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        serialize_into(&BorrowedUiClientMessage::Intent(intent), buf)
    })
}

/// Appends one length-prefixed `UiServerMessage` frame into `out`.
pub fn encode_framed_ui_server_into(
    message: &UiServerMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| serialize_into(message, buf))
}

#[cfg(test)]
pub(crate) fn encode_payload_bytes<T: Serialize + ?Sized>(
    value: &T,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut payload = Vec::with_capacity(128);
    serialize_into(value, &mut payload)?;
    if payload.is_empty() || payload.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(payload)
}

#[cfg(test)]
pub(crate) fn decode_payload_bytes<T: DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, ProtocolErrorCode> {
    deserialize_slice(bytes)
}

#[cfg(test)]
pub(crate) fn encode_engine_request_envelope_bytes(
    envelope: &EngineRequestEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload_bytes(&(envelope.request_id, &envelope.request))
}

#[cfg(test)]
pub(crate) fn encode_engine_response_envelope_bytes(
    envelope: &EngineResponseEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload_bytes(&(envelope.request_id, &envelope.response))
}
