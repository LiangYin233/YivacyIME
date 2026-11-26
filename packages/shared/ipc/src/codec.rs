//! MessagePack wire encoding and decoding for the Yivacy engine IPC channel.
//!
//! Frames carry a 4-byte big-endian payload length prefix matching
//! [`crate::FRAME_HEADER_BYTES`], bounded by [`crate::MAX_REQUEST_BYTES`].
//! Structs travel as maps keyed by field name so `skip_serializing_if` and
//! adjacently tagged enums round-trip; envelopes are `(request_id, body)`.

use crate::candidate::{CandidateItem, CandidateSnapshot, ScreenRect};
use crate::engine::{EngineRequest, EngineRequestEnvelope, EngineResponse, EngineResponseEnvelope};
use crate::{ProtocolErrorCode, FRAME_HEADER_BYTES, MAX_REQUEST_BYTES};
use serde::de::DeserializeOwned;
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
struct BorrowedCandidateSnapshot<'a> {
    revision: u64,
    generation: u64,
    selected_id: Option<u32>,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    candidates: &'a [CandidateItem],
}

#[derive(Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum BorrowedUiPush<'a> {
    Snapshot(BorrowedCandidateSnapshot<'a>),
    Append { candidates: &'a [CandidateItem] },
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
enum BorrowedEnginePush<'a> {
    UiPush(BorrowedUiPush<'a>),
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

/// Appends a length-prefixed `UiPush::Snapshot` notification (`request_id == 0`) from a borrowed slice.
pub fn encode_framed_ui_push_snapshot_into(
    snapshot: &CandidateSnapshot,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedEnginePush::UiPush(BorrowedUiPush::Snapshot(BorrowedCandidateSnapshot {
            revision: snapshot.revision,
            generation: snapshot.generation,
            selected_id: snapshot.selected_id,
            visible: snapshot.visible,
            selectable: snapshot.selectable,
            anchor: snapshot.anchor,
            candidates,
        }));
        serialize_into(&(0u64, &msg), buf)
    })
}

/// Appends a length-prefixed `UiPush::Append` notification (`request_id == 0`) from a borrowed slice.
pub fn encode_framed_ui_push_append_into(
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |buf| {
        let msg = BorrowedEnginePush::UiPush(BorrowedUiPush::Append { candidates });
        serialize_into(&(0u64, &msg), buf)
    })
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
