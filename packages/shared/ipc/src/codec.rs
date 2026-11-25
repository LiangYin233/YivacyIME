//! Compact binary wire encoding and decoding for Yivacy local IPC channels.
//!
//! All multi-byte fixed integers use little-endian byte order; lengths,
//! identifiers, and unsigned counters use unsigned LEB128 varints. Every
//! framed helper writes a 4-byte big-endian payload length prefix matching
//! [`crate::FRAME_HEADER_BYTES`].

use crate::candidate::{
    CandidateIntent, CandidateItem, CandidateNav, CandidateSnapshot, CandidateStateUpdate,
    CandidateViewport, ScreenRect, UiClientMessage, UiServerMessage,
};
use crate::engine::{
    CandidateUpdateKind, EngineHello, EngineRequest, EngineRequestEnvelope, EngineResponse,
    EngineResponseEnvelope, EngineStatus, InputMode, KeyCandidateViewport, KeyContext,
    KeyDecisionResponse, KeyDisposition, KeyEffect, KeyEventPhase, KeyModifiers, KeyPattern,
    KeyPreflightConsume, KeyPreflightRule, KeyRouteRequest, KeyStrokeView, SessionView,
    TeardownPolicy, UserDataExportRequest, UserDictionaryClearRequest, UserDictionaryClearScope,
    UserDictionaryDeleteRequest, UserDictionaryEntry, UserDictionaryLayer,
    UserDictionaryPageRequest, UserDictionaryPageResponse,
};
use crate::{ProtocolErrorCode, FRAME_HEADER_BYTES, MAX_REQUEST_BYTES};

struct Encoder<'a> {
    out: &'a mut Vec<u8>,
}

impl<'a> Encoder<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out }
    }

    fn write_u8(&mut self, value: u8) {
        self.out.push(value);
    }

    fn write_i8(&mut self, value: i8) {
        self.out.push(value as u8);
    }

    fn write_bool(&mut self, value: bool) {
        self.out.push(u8::from(value));
    }

    fn write_u16_le(&mut self, value: u16) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn write_i32_le(&mut self, value: i32) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn write_var_u32(&mut self, mut value: u32) {
        while value >= 0x80 {
            self.out.push(((value as u8) & 0x7f) | 0x80);
            value >>= 7;
        }
        self.out.push(value as u8);
    }

    fn write_var_u64(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.out.push(((value as u8) & 0x7f) | 0x80);
            value >>= 7;
        }
        self.out.push(value as u8);
    }

    fn write_len(&mut self, len: usize) -> Result<(), ProtocolErrorCode> {
        let len = u64::try_from(len).map_err(|_| ProtocolErrorCode::RequestTooLarge)?;
        self.write_var_u64(len);
        Ok(())
    }

    fn write_char(&mut self, value: char) {
        self.write_var_u32(u32::from(value));
    }

    fn write_str(&mut self, value: &str) -> Result<(), ProtocolErrorCode> {
        self.write_len(value.len())?;
        self.out.extend_from_slice(value.as_bytes());
        Ok(())
    }

    fn write_opt_str(&mut self, value: Option<&str>) -> Result<(), ProtocolErrorCode> {
        match value {
            Some(text) => {
                self.write_bool(true);
                self.write_str(text)?;
            }
            None => self.write_bool(false),
        }
        Ok(())
    }

    fn write_opt_u32(&mut self, value: Option<u32>) {
        match value {
            Some(inner) => {
                self.write_bool(true);
                self.write_var_u32(inner);
            }
            None => self.write_bool(false),
        }
    }

    fn write_opt_u64(&mut self, value: Option<u64>) {
        match value {
            Some(inner) => {
                self.write_bool(true);
                self.write_var_u64(inner);
            }
            None => self.write_bool(false),
        }
    }
}

struct Decoder<'a> {
    bytes: &'a [u8],
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn remaining(&self) -> usize {
        self.bytes.len()
    }

    fn finish(self) -> Result<(), ProtocolErrorCode> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(ProtocolErrorCode::InvalidPayload)
        }
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], ProtocolErrorCode> {
        if self.bytes.len() < len {
            return Err(ProtocolErrorCode::InvalidPayload);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn read_u8(&mut self) -> Result<u8, ProtocolErrorCode> {
        let Some((&first, tail)) = self.bytes.split_first() else {
            return Err(ProtocolErrorCode::InvalidPayload);
        };
        self.bytes = tail;
        Ok(first)
    }

    fn read_i8(&mut self) -> Result<i8, ProtocolErrorCode> {
        self.read_u8().map(|byte| byte as i8)
    }

    fn read_bool(&mut self) -> Result<bool, ProtocolErrorCode> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ProtocolErrorCode::InvalidPayload),
        }
    }

    fn read_u16_le(&mut self) -> Result<u16, ProtocolErrorCode> {
        let slice = self.read_exact(2)?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_i32_le(&mut self) -> Result<i32, ProtocolErrorCode> {
        let slice = self.read_exact(4)?;
        Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_var_u64(&mut self) -> Result<u64, ProtocolErrorCode> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for index in 0..10 {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if index == 9 && (byte & 0xfe) != 0 {
                return Err(ProtocolErrorCode::InvalidPayload);
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(ProtocolErrorCode::InvalidPayload)
    }

    fn read_var_u32(&mut self) -> Result<u32, ProtocolErrorCode> {
        let value = self.read_var_u64()?;
        u32::try_from(value).map_err(|_| ProtocolErrorCode::InvalidPayload)
    }

    fn read_len(&mut self) -> Result<usize, ProtocolErrorCode> {
        let len = self.read_var_u64()?;
        usize::try_from(len).map_err(|_| ProtocolErrorCode::InvalidPayload)
    }

    fn read_char(&mut self) -> Result<char, ProtocolErrorCode> {
        let code = self.read_var_u32()?;
        char::from_u32(code).ok_or(ProtocolErrorCode::InvalidPayload)
    }

    fn read_string(&mut self) -> Result<String, ProtocolErrorCode> {
        let len = self.read_len()?;
        let slice = self.read_exact(len)?;
        std::str::from_utf8(slice)
            .map(str::to_owned)
            .map_err(|_| ProtocolErrorCode::InvalidPayload)
    }

    fn read_opt_string(&mut self) -> Result<Option<String>, ProtocolErrorCode> {
        if self.read_bool()? {
            self.read_string().map(Some)
        } else {
            Ok(None)
        }
    }

    fn read_opt_u32(&mut self) -> Result<Option<u32>, ProtocolErrorCode> {
        if self.read_bool()? {
            self.read_var_u32().map(Some)
        } else {
            Ok(None)
        }
    }

    fn read_opt_u64(&mut self) -> Result<Option<u64>, ProtocolErrorCode> {
        if self.read_bool()? {
            self.read_var_u64().map(Some)
        } else {
            Ok(None)
        }
    }

    fn read_vec_with<T>(
        &mut self,
        mut read_item: impl FnMut(&mut Self) -> Result<T, ProtocolErrorCode>,
    ) -> Result<Vec<T>, ProtocolErrorCode> {
        let count = self.read_len()?;
        if count > self.remaining() {
            return Err(ProtocolErrorCode::InvalidPayload);
        }
        let mut items = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            items.push(read_item(self)?);
        }
        Ok(items)
    }
}

fn encode_payload(
    write_body: impl FnOnce(&mut Encoder<'_>) -> Result<(), ProtocolErrorCode>,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut payload = Vec::with_capacity(128);
    let mut encoder = Encoder::new(&mut payload);
    write_body(&mut encoder)?;
    if payload.is_empty() || payload.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(payload)
}

fn encode_framed_into(
    out: &mut Vec<u8>,
    write_body: impl FnOnce(&mut Encoder<'_>) -> Result<(), ProtocolErrorCode>,
) -> Result<(), ProtocolErrorCode> {
    let start = out.len();
    out.extend_from_slice(&[0u8; FRAME_HEADER_BYTES]);
    let mut encoder = Encoder::new(out);
    if let Err(error) = write_body(&mut encoder) {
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

fn decode_payload<T>(
    bytes: &[u8],
    read_body: impl FnOnce(&mut Decoder<'_>) -> Result<T, ProtocolErrorCode>,
) -> Result<T, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let mut decoder = Decoder::new(bytes);
    let value = read_body(&mut decoder)?;
    decoder.finish()?;
    Ok(value)
}

fn write_key_event_phase(encoder: &mut Encoder<'_>, phase: KeyEventPhase) {
    encoder.write_u8(match phase {
        KeyEventPhase::Down => 0,
        KeyEventPhase::Up => 1,
    });
}

fn read_key_event_phase(decoder: &mut Decoder<'_>) -> Result<KeyEventPhase, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(KeyEventPhase::Down),
        1 => Ok(KeyEventPhase::Up),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_user_dict_layer(encoder: &mut Encoder<'_>, layer: UserDictionaryLayer) {
    encoder.write_u8(match layer {
        UserDictionaryLayer::Frequency => 0,
        UserDictionaryLayer::Permanent => 1,
    });
}

fn read_user_dict_layer(
    decoder: &mut Decoder<'_>,
) -> Result<UserDictionaryLayer, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(UserDictionaryLayer::Frequency),
        1 => Ok(UserDictionaryLayer::Permanent),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_user_dict_clear_scope(encoder: &mut Encoder<'_>, scope: UserDictionaryClearScope) {
    encoder.write_u8(match scope {
        UserDictionaryClearScope::Frequency => 0,
        UserDictionaryClearScope::Permanent => 1,
        UserDictionaryClearScope::All => 2,
    });
}

fn read_user_dict_clear_scope(
    decoder: &mut Decoder<'_>,
) -> Result<UserDictionaryClearScope, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(UserDictionaryClearScope::Frequency),
        1 => Ok(UserDictionaryClearScope::Permanent),
        2 => Ok(UserDictionaryClearScope::All),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_candidate_nav(encoder: &mut Encoder<'_>, nav: CandidateNav) {
    match nav {
        CandidateNav::Move { delta } => {
            encoder.write_u8(0);
            encoder.write_i8(delta);
        }
        CandidateNav::Page { delta } => {
            encoder.write_u8(1);
            encoder.write_i8(delta);
        }
    }
}

fn read_candidate_nav(decoder: &mut Decoder<'_>) -> Result<CandidateNav, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(CandidateNav::Move {
            delta: decoder.read_i8()?,
        }),
        1 => Ok(CandidateNav::Page {
            delta: decoder.read_i8()?,
        }),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_key_stroke(encoder: &mut Encoder<'_>, stroke: &KeyStrokeView) {
    let mut flags = 0u8;
    if stroke.extended {
        flags |= 1 << 0;
    }
    if stroke.repeat {
        flags |= 1 << 1;
    }
    if stroke.caps_lock {
        flags |= 1 << 2;
    }
    if stroke.unicode.is_some() {
        flags |= 1 << 3;
    }
    encoder.write_u8(flags);
    encoder.write_u16_le(stroke.virtual_key);
    encoder.write_u16_le(stroke.scan_code);
    encoder.write_u16_le(stroke.modifiers.0);
    if let Some(ch) = stroke.unicode {
        encoder.write_char(ch);
    }
}

fn read_key_stroke(decoder: &mut Decoder<'_>) -> Result<KeyStrokeView, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & !0b1111) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let virtual_key = decoder.read_u16_le()?;
    let scan_code = decoder.read_u16_le()?;
    let modifiers = KeyModifiers(decoder.read_u16_le()?);
    let unicode = if (flags & (1 << 3)) != 0 {
        Some(decoder.read_char()?)
    } else {
        None
    };
    Ok(KeyStrokeView {
        virtual_key,
        scan_code,
        extended: (flags & (1 << 0)) != 0,
        repeat: (flags & (1 << 1)) != 0,
        caps_lock: (flags & (1 << 2)) != 0,
        unicode,
        modifiers,
    })
}

fn write_key_viewport(encoder: &mut Encoder<'_>, viewport: &KeyCandidateViewport) {
    encoder.write_var_u64(viewport.generation);
    encoder.write_var_u32(viewport.page_start);
    encoder.write_u16_le(viewport.page_len);
    encoder.write_opt_u32(viewport.selected_index);
}

fn read_key_viewport(decoder: &mut Decoder<'_>) -> Result<KeyCandidateViewport, ProtocolErrorCode> {
    Ok(KeyCandidateViewport {
        generation: decoder.read_var_u64()?,
        page_start: decoder.read_var_u32()?,
        page_len: decoder.read_u16_le()?,
        selected_index: decoder.read_opt_u32()?,
    })
}

fn write_key_context(encoder: &mut Encoder<'_>, context: &KeyContext) {
    let mut flags = 0u8;
    if context.input_mode == InputMode::English {
        flags |= 1 << 0;
    }
    if context.tap_chorded {
        flags |= 1 << 1;
    }
    if context.preceded_by_digit {
        flags |= 1 << 2;
    }
    if context.viewport.is_some() {
        flags |= 1 << 3;
    }
    encoder.write_u8(flags);
    if let Some(viewport) = &context.viewport {
        write_key_viewport(encoder, viewport);
    }
}

fn read_key_context(decoder: &mut Decoder<'_>) -> Result<KeyContext, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & !0b1111) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let input_mode = if (flags & (1 << 0)) != 0 {
        InputMode::English
    } else {
        InputMode::Chinese
    };
    let viewport = if (flags & (1 << 3)) != 0 {
        Some(read_key_viewport(decoder)?)
    } else {
        None
    };
    Ok(KeyContext {
        input_mode,
        viewport,
        tap_chorded: (flags & (1 << 1)) != 0,
        preceded_by_digit: (flags & (1 << 2)) != 0,
    })
}

fn write_candidate_item(
    encoder: &mut Encoder<'_>,
    item: &CandidateItem,
) -> Result<(), ProtocolErrorCode> {
    encoder.write_var_u32(item.id);
    encoder.write_str(&item.text)?;
    encoder.write_opt_str(item.annotation.as_deref())
}

fn read_candidate_item(decoder: &mut Decoder<'_>) -> Result<CandidateItem, ProtocolErrorCode> {
    Ok(CandidateItem {
        id: decoder.read_var_u32()?,
        text: decoder.read_string()?,
        annotation: decoder.read_opt_string()?,
    })
}

fn write_session_view_parts(
    encoder: &mut Encoder<'_>,
    view: &SessionView,
    candidate_update: CandidateUpdateKind,
    candidates: &[CandidateItem],
) -> Result<(), ProtocolErrorCode> {
    let mut flags = 0u8;
    if view.composing {
        flags |= 1 << 0;
    }
    if view.end_composition {
        flags |= 1 << 1;
    }
    if view.candidates_selectable {
        flags |= 1 << 2;
    }
    if view.teardown_policy == TeardownPolicy::CancelComposition {
        flags |= 1 << 3;
    }
    let update_bits = match candidate_update {
        CandidateUpdateKind::Keep => 0,
        CandidateUpdateKind::Replace => 1,
        CandidateUpdateKind::Append => 2,
    };
    flags |= update_bits << 4;
    if view.commit.is_some() {
        flags |= 1 << 6;
    }
    encoder.write_u8(flags);
    encoder.write_str(&view.preedit)?;
    encoder.write_var_u32(view.cursor_utf16);
    if let Some(commit) = view.commit.as_deref() {
        encoder.write_str(commit)?;
    }
    encoder.write_var_u64(view.generation);
    encoder.write_len(candidates.len())?;
    for candidate in candidates {
        write_candidate_item(encoder, candidate)?;
    }
    Ok(())
}

fn read_session_view(decoder: &mut Decoder<'_>) -> Result<SessionView, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & (1 << 7)) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let teardown_policy = if (flags & (1 << 3)) != 0 {
        TeardownPolicy::CancelComposition
    } else {
        TeardownPolicy::CommitPreedit
    };
    let candidate_update = match (flags >> 4) & 0b11 {
        0 => CandidateUpdateKind::Keep,
        1 => CandidateUpdateKind::Replace,
        2 => CandidateUpdateKind::Append,
        _ => return Err(ProtocolErrorCode::InvalidPayload),
    };
    let preedit = decoder.read_string()?;
    let cursor_utf16 = decoder.read_var_u32()?;
    let commit = if (flags & (1 << 6)) != 0 {
        Some(decoder.read_string()?)
    } else {
        None
    };
    let generation = decoder.read_var_u64()?;
    let candidates = decoder.read_vec_with(read_candidate_item)?;
    Ok(SessionView {
        composing: (flags & (1 << 0)) != 0,
        preedit,
        cursor_utf16,
        commit,
        end_composition: (flags & (1 << 1)) != 0,
        teardown_policy,
        candidates_selectable: (flags & (1 << 2)) != 0,
        generation,
        candidate_update,
        candidates,
    })
}

fn write_key_decision(
    encoder: &mut Encoder<'_>,
    decision: &KeyDecisionResponse,
) -> Result<(), ProtocolErrorCode> {
    let mut flags = 0u8;
    if decision.disposition == KeyDisposition::PassThrough {
        flags |= 1 << 0;
    }
    if decision.awaits_release {
        flags |= 1 << 1;
    }
    if decision.effect.is_some() {
        flags |= 1 << 2;
    }
    if decision.view.is_some() {
        flags |= 1 << 3;
    }
    encoder.write_u8(flags);
    if let Some(effect) = &decision.effect {
        match effect {
            KeyEffect::ToggleInputMode => encoder.write_u8(0),
            KeyEffect::Navigate { nav } => {
                encoder.write_u8(1);
                write_candidate_nav(encoder, *nav);
            }
        }
    }
    if let Some(view) = &decision.view {
        write_session_view_parts(encoder, view, view.candidate_update, &view.candidates)?;
    }
    Ok(())
}

fn read_key_decision(decoder: &mut Decoder<'_>) -> Result<KeyDecisionResponse, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & !0b1111) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let disposition = if (flags & (1 << 0)) != 0 {
        KeyDisposition::PassThrough
    } else {
        KeyDisposition::Consume
    };
    let effect = if (flags & (1 << 2)) != 0 {
        Some(match decoder.read_u8()? {
            0 => KeyEffect::ToggleInputMode,
            1 => KeyEffect::Navigate {
                nav: read_candidate_nav(decoder)?,
            },
            _ => return Err(ProtocolErrorCode::InvalidPayload),
        })
    } else {
        None
    };
    let view = if (flags & (1 << 3)) != 0 {
        Some(read_session_view(decoder)?)
    } else {
        None
    };
    Ok(KeyDecisionResponse {
        disposition,
        effect,
        view,
        awaits_release: (flags & (1 << 1)) != 0,
    })
}

fn write_engine_request(
    encoder: &mut Encoder<'_>,
    request: &EngineRequest,
) -> Result<(), ProtocolErrorCode> {
    match request {
        EngineRequest::Hello { client_id } => {
            encoder.write_u8(0);
            encoder.write_str(client_id)?;
        }
        EngineRequest::Attach => encoder.write_u8(1),
        EngineRequest::Detach => encoder.write_u8(2),
        EngineRequest::Cancel => encoder.write_u8(3),
        EngineRequest::CommitCandidate { candidate_id } => {
            encoder.write_u8(4);
            encoder.write_var_u32(*candidate_id);
        }
        EngineRequest::RouteKeyEvent(route) => {
            encoder.write_u8(5);
            write_key_stroke(encoder, &route.stroke);
            write_key_event_phase(encoder, route.phase);
            write_key_context(encoder, &route.context);
        }
        EngineRequest::QueryCandidates {
            client_id,
            refresh_id,
        } => {
            encoder.write_u8(6);
            encoder.write_str(client_id)?;
            encoder.write_var_u64(*refresh_id);
        }
        EngineRequest::UserDictionaryPage(page) => {
            encoder.write_u8(7);
            write_user_dict_layer(encoder, page.layer);
            encoder.write_var_u64(page.offset);
            encoder.write_u8(page.page_size);
        }
        EngineRequest::UserDictionaryDelete(delete) => {
            encoder.write_u8(8);
            write_user_dict_layer(encoder, delete.layer);
            encoder.write_str(&delete.code)?;
            encoder.write_str(&delete.text)?;
        }
        EngineRequest::UserDictionaryClear(clear) => {
            encoder.write_u8(9);
            write_user_dict_clear_scope(encoder, clear.scope);
        }
        EngineRequest::UserDataExport(export) => {
            encoder.write_u8(10);
            encoder.write_str(&export.path)?;
        }
        EngineRequest::Status => encoder.write_u8(11),
        EngineRequest::Shutdown => encoder.write_u8(12),
    }
    Ok(())
}

fn read_engine_request(decoder: &mut Decoder<'_>) -> Result<EngineRequest, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(EngineRequest::Hello {
            client_id: decoder.read_string()?,
        }),
        1 => Ok(EngineRequest::Attach),
        2 => Ok(EngineRequest::Detach),
        3 => Ok(EngineRequest::Cancel),
        4 => Ok(EngineRequest::CommitCandidate {
            candidate_id: decoder.read_var_u32()?,
        }),
        5 => Ok(EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke: read_key_stroke(decoder)?,
            phase: read_key_event_phase(decoder)?,
            context: read_key_context(decoder)?,
        })),
        6 => Ok(EngineRequest::QueryCandidates {
            client_id: decoder.read_string()?,
            refresh_id: decoder.read_var_u64()?,
        }),
        7 => Ok(EngineRequest::UserDictionaryPage(
            UserDictionaryPageRequest {
                layer: read_user_dict_layer(decoder)?,
                offset: decoder.read_var_u64()?,
                page_size: decoder.read_u8()?,
            },
        )),
        8 => Ok(EngineRequest::UserDictionaryDelete(
            UserDictionaryDeleteRequest {
                layer: read_user_dict_layer(decoder)?,
                code: decoder.read_string()?,
                text: decoder.read_string()?,
            },
        )),
        9 => Ok(EngineRequest::UserDictionaryClear(
            UserDictionaryClearRequest {
                scope: read_user_dict_clear_scope(decoder)?,
            },
        )),
        10 => Ok(EngineRequest::UserDataExport(UserDataExportRequest {
            path: decoder.read_string()?,
        })),
        11 => Ok(EngineRequest::Status),
        12 => Ok(EngineRequest::Shutdown),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_key_preflight_rule(encoder: &mut Encoder<'_>, rule: &KeyPreflightRule) {
    let mut flags = 0u16;
    if rule.consume == KeyPreflightConsume::WhenComposing {
        flags |= 1 << 0;
    }
    if rule.key.scan_code.is_some() {
        flags |= 1 << 1;
    }
    if let Some(extended) = rule.key.extended {
        flags |= 1 << 2;
        if extended {
            flags |= 1 << 3;
        }
    }
    if rule.key.unicode.is_some() {
        flags |= 1 << 4;
    }
    if let Some(mode) = rule.key.input_mode {
        flags |= 1 << 5;
        if mode == InputMode::English {
            flags |= 1 << 6;
        }
    }
    if let Some(composing) = rule.key.when_composing {
        flags |= 1 << 7;
        if composing {
            flags |= 1 << 8;
        }
    }
    encoder.write_u16_le(flags);
    encoder.write_u16_le(rule.key.virtual_key);
    encoder.write_u16_le(rule.key.modifiers.0);
    if let Some(scan_code) = rule.key.scan_code {
        encoder.write_u16_le(scan_code);
    }
    if let Some(ch) = rule.key.unicode {
        encoder.write_char(ch);
    }
}

fn read_key_preflight_rule(
    decoder: &mut Decoder<'_>,
) -> Result<KeyPreflightRule, ProtocolErrorCode> {
    let flags = decoder.read_u16_le()?;
    if (flags & !0x01ff) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let has_extended = (flags & (1 << 2)) != 0;
    let extended_value = (flags & (1 << 3)) != 0;
    let has_mode = (flags & (1 << 5)) != 0;
    let mode_english = (flags & (1 << 6)) != 0;
    let has_composing = (flags & (1 << 7)) != 0;
    let composing_value = (flags & (1 << 8)) != 0;
    if (!has_extended && extended_value)
        || (!has_mode && mode_english)
        || (!has_composing && composing_value)
    {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let virtual_key = decoder.read_u16_le()?;
    let modifiers = KeyModifiers(decoder.read_u16_le()?);
    let scan_code = if (flags & (1 << 1)) != 0 {
        Some(decoder.read_u16_le()?)
    } else {
        None
    };
    let unicode = if (flags & (1 << 4)) != 0 {
        Some(decoder.read_char()?)
    } else {
        None
    };
    let consume = if (flags & (1 << 0)) != 0 {
        KeyPreflightConsume::WhenComposing
    } else {
        KeyPreflightConsume::Always
    };
    Ok(KeyPreflightRule {
        key: KeyPattern {
            virtual_key,
            scan_code,
            extended: has_extended.then_some(extended_value),
            unicode,
            modifiers,
            input_mode: has_mode.then_some(if mode_english {
                InputMode::English
            } else {
                InputMode::Chinese
            }),
            when_composing: has_composing.then_some(composing_value),
        },
        consume,
    })
}

fn write_engine_response(
    encoder: &mut Encoder<'_>,
    response: &EngineResponse,
) -> Result<(), ProtocolErrorCode> {
    match response {
        EngineResponse::CandidatePreview(view) => {
            encoder.write_u8(0);
            write_session_view_parts(encoder, view, view.candidate_update, &view.candidates)?;
        }
        EngineResponse::Update(view) => {
            encoder.write_u8(1);
            write_session_view_parts(encoder, view, view.candidate_update, &view.candidates)?;
        }
        EngineResponse::KeyDecision(decision) => {
            encoder.write_u8(2);
            write_key_decision(encoder, decision)?;
        }
        EngineResponse::Error { code } => {
            encoder.write_u8(3);
            encoder.write_var_u32(*code);
        }
        EngineResponse::Status(status) => {
            encoder.write_u8(4);
            encoder.write_str(&status.engine_version)?;
            encoder.write_str(&status.engine_commit)?;
            encoder.write_bool(status.learning_available);
            encoder.write_var_u64(status.learning_accepted);
            encoder.write_var_u64(status.learning_persisted);
            encoder.write_var_u64(status.learning_pending);
            encoder.write_len(status.dictionary_size)?;
            encoder.write_len(status.session_count)?;
        }
        EngineResponse::Ack => encoder.write_u8(5),
        EngineResponse::UserDictionaryPage(page) => {
            encoder.write_u8(6);
            write_user_dict_layer(encoder, page.layer);
            encoder.write_var_u64(page.offset);
            encoder.write_var_u64(page.total_count);
            encoder.write_len(page.entries.len())?;
            for entry in &page.entries {
                encoder.write_str(&entry.code)?;
                encoder.write_str(&entry.text)?;
                encoder.write_opt_u64(entry.frequency);
            }
        }
        EngineResponse::Shutdown => encoder.write_u8(7),
        EngineResponse::Hello(hello) => {
            encoder.write_u8(8);
            encoder.write_bool(hello.debug_logging);
            encoder.write_len(hello.key_preflight.len())?;
            for rule in &hello.key_preflight {
                write_key_preflight_rule(encoder, rule);
            }
        }
    }
    Ok(())
}

fn read_engine_response(decoder: &mut Decoder<'_>) -> Result<EngineResponse, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(EngineResponse::CandidatePreview(read_session_view(
            decoder,
        )?)),
        1 => Ok(EngineResponse::Update(read_session_view(decoder)?)),
        2 => Ok(EngineResponse::KeyDecision(read_key_decision(decoder)?)),
        3 => Ok(EngineResponse::Error {
            code: decoder.read_var_u32()?,
        }),
        4 => Ok(EngineResponse::Status(EngineStatus {
            engine_version: decoder.read_string()?,
            engine_commit: decoder.read_string()?,
            learning_available: decoder.read_bool()?,
            learning_accepted: decoder.read_var_u64()?,
            learning_persisted: decoder.read_var_u64()?,
            learning_pending: decoder.read_var_u64()?,
            dictionary_size: decoder.read_len()?,
            session_count: decoder.read_len()?,
        })),
        5 => Ok(EngineResponse::Ack),
        6 => Ok(EngineResponse::UserDictionaryPage(
            UserDictionaryPageResponse {
                layer: read_user_dict_layer(decoder)?,
                offset: decoder.read_var_u64()?,
                total_count: decoder.read_var_u64()?,
                entries: decoder.read_vec_with(|dec| {
                    Ok(UserDictionaryEntry {
                        code: dec.read_string()?,
                        text: dec.read_string()?,
                        frequency: dec.read_opt_u64()?,
                    })
                })?,
            },
        )),
        7 => Ok(EngineResponse::Shutdown),
        8 => Ok(EngineResponse::Hello(EngineHello {
            debug_logging: decoder.read_bool()?,
            key_preflight: decoder.read_vec_with(read_key_preflight_rule)?,
        })),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_screen_rect(encoder: &mut Encoder<'_>, anchor: ScreenRect) {
    encoder.write_i32_le(anchor.left);
    encoder.write_i32_le(anchor.top);
    encoder.write_i32_le(anchor.right);
    encoder.write_i32_le(anchor.bottom);
}

fn read_screen_rect(decoder: &mut Decoder<'_>) -> Result<ScreenRect, ProtocolErrorCode> {
    Ok(ScreenRect {
        left: decoder.read_i32_le()?,
        top: decoder.read_i32_le()?,
        right: decoder.read_i32_le()?,
        bottom: decoder.read_i32_le()?,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "borrows split snapshot slices without allocating an intermediate CandidateSnapshot"
)]
fn write_ui_snapshot_parts(
    encoder: &mut Encoder<'_>,
    revision: u64,
    generation: u64,
    selected_id: Option<u32>,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    base_candidates: &[CandidateItem],
    extra_chunks: &[&[CandidateItem]],
) -> Result<(), ProtocolErrorCode> {
    let mut flags = 0u8;
    if visible {
        flags |= 1 << 0;
    }
    if selectable {
        flags |= 1 << 1;
    }
    if selected_id.is_some() {
        flags |= 1 << 2;
    }
    encoder.write_u8(flags);
    encoder.write_var_u64(revision);
    encoder.write_var_u64(generation);
    if let Some(id) = selected_id {
        encoder.write_var_u32(id);
    }
    write_screen_rect(encoder, anchor);
    let total = base_candidates.len() + extra_chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
    encoder.write_len(total)?;
    for candidate in base_candidates {
        write_candidate_item(encoder, candidate)?;
    }
    for chunk in extra_chunks {
        for candidate in *chunk {
            write_candidate_item(encoder, candidate)?;
        }
    }
    Ok(())
}

fn read_ui_snapshot(decoder: &mut Decoder<'_>) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & !0b111) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    let revision = decoder.read_var_u64()?;
    let generation = decoder.read_var_u64()?;
    let selected_id = if (flags & (1 << 2)) != 0 {
        Some(decoder.read_var_u32()?)
    } else {
        None
    };
    let anchor = read_screen_rect(decoder)?;
    let candidates = decoder.read_vec_with(read_candidate_item)?;
    Ok(CandidateSnapshot {
        revision,
        generation,
        selected_id,
        visible: (flags & (1 << 0)) != 0,
        selectable: (flags & (1 << 1)) != 0,
        anchor,
        candidates,
    })
}

fn write_ui_state(encoder: &mut Encoder<'_>, state: &CandidateStateUpdate) {
    let mut flags = 0u8;
    if state.visible {
        flags |= 1 << 0;
    }
    if state.selectable {
        flags |= 1 << 1;
    }
    encoder.write_u8(flags);
    write_screen_rect(encoder, state.anchor);
}

fn read_ui_state(decoder: &mut Decoder<'_>) -> Result<CandidateStateUpdate, ProtocolErrorCode> {
    let flags = decoder.read_u8()?;
    if (flags & !0b11) != 0 {
        return Err(ProtocolErrorCode::InvalidPayload);
    }
    Ok(CandidateStateUpdate {
        visible: (flags & (1 << 0)) != 0,
        selectable: (flags & (1 << 1)) != 0,
        anchor: read_screen_rect(decoder)?,
    })
}

fn write_ui_intent(encoder: &mut Encoder<'_>, intent: &CandidateIntent) {
    encoder.write_var_u32(intent.navigation_id);
    write_candidate_nav(encoder, intent.nav);
}

fn read_ui_intent(decoder: &mut Decoder<'_>) -> Result<CandidateIntent, ProtocolErrorCode> {
    Ok(CandidateIntent {
        navigation_id: decoder.read_var_u32()?,
        nav: read_candidate_nav(decoder)?,
    })
}

fn write_ui_append(
    encoder: &mut Encoder<'_>,
    candidates: &[CandidateItem],
) -> Result<(), ProtocolErrorCode> {
    encoder.write_len(candidates.len())?;
    for candidate in candidates {
        write_candidate_item(encoder, candidate)?;
    }
    Ok(())
}

fn write_ui_client_message(
    encoder: &mut Encoder<'_>,
    message: &UiClientMessage,
) -> Result<(), ProtocolErrorCode> {
    match message {
        UiClientMessage::Hello { client_id } => {
            encoder.write_u8(0);
            encoder.write_str(client_id)?;
        }
        UiClientMessage::Snapshot(snapshot) => {
            encoder.write_u8(1);
            write_ui_snapshot_parts(
                encoder,
                snapshot.revision,
                snapshot.generation,
                snapshot.selected_id,
                snapshot.visible,
                snapshot.selectable,
                snapshot.anchor,
                &snapshot.candidates,
                &[],
            )?;
        }
        UiClientMessage::Append { candidates } => {
            encoder.write_u8(2);
            write_ui_append(encoder, candidates)?;
        }
        UiClientMessage::State(state) => {
            encoder.write_u8(3);
            write_ui_state(encoder, state);
        }
        UiClientMessage::Intent(intent) => {
            encoder.write_u8(4);
            write_ui_intent(encoder, intent);
        }
        UiClientMessage::SettingsOpen => encoder.write_u8(5),
        UiClientMessage::Shutdown => encoder.write_u8(6),
    }
    Ok(())
}

fn read_ui_client_message(decoder: &mut Decoder<'_>) -> Result<UiClientMessage, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(UiClientMessage::Hello {
            client_id: decoder.read_string()?,
        }),
        1 => Ok(UiClientMessage::Snapshot(read_ui_snapshot(decoder)?)),
        2 => Ok(UiClientMessage::Append {
            candidates: decoder.read_vec_with(read_candidate_item)?,
        }),
        3 => Ok(UiClientMessage::State(read_ui_state(decoder)?)),
        4 => Ok(UiClientMessage::Intent(read_ui_intent(decoder)?)),
        5 => Ok(UiClientMessage::SettingsOpen),
        6 => Ok(UiClientMessage::Shutdown),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

fn write_ui_server_message(
    encoder: &mut Encoder<'_>,
    message: &UiServerMessage,
) -> Result<(), ProtocolErrorCode> {
    match message {
        UiServerMessage::Select {
            candidate_id,
            snapshot_revision,
        } => {
            encoder.write_u8(0);
            encoder.write_var_u32(*candidate_id);
            encoder.write_var_u64(*snapshot_revision);
        }
        UiServerMessage::Viewport(viewport) => {
            encoder.write_u8(1);
            encoder.write_len(viewport.page_starts.len())?;
            for &start in &viewport.page_starts {
                encoder.write_var_u32(start);
            }
            encoder.write_var_u32(viewport.navigation_id);
            encoder.write_u16_le(viewport.page_index);
            encoder.write_var_u64(viewport.generation);
            encoder.write_opt_u32(viewport.selected_index);
        }
    }
    Ok(())
}

fn read_ui_server_message(decoder: &mut Decoder<'_>) -> Result<UiServerMessage, ProtocolErrorCode> {
    match decoder.read_u8()? {
        0 => Ok(UiServerMessage::Select {
            candidate_id: decoder.read_var_u32()?,
            snapshot_revision: decoder.read_var_u64()?,
        }),
        1 => Ok(UiServerMessage::Viewport(CandidateViewport {
            page_starts: decoder.read_vec_with(Decoder::read_var_u32)?,
            navigation_id: decoder.read_var_u32()?,
            page_index: decoder.read_u16_le()?,
            generation: decoder.read_var_u64()?,
            selected_index: decoder.read_opt_u32()?,
        })),
        _ => Err(ProtocolErrorCode::InvalidPayload),
    }
}

pub(crate) fn encode_engine_request_bytes(
    request: &EngineRequest,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| write_engine_request(encoder, request))
}

pub(crate) fn decode_engine_request_bytes(
    bytes: &[u8],
) -> Result<EngineRequest, ProtocolErrorCode> {
    decode_payload(bytes, read_engine_request)
}

pub(crate) fn encode_engine_response_bytes(
    response: &EngineResponse,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| write_engine_response(encoder, response))
}

pub(crate) fn decode_engine_response_bytes(
    bytes: &[u8],
) -> Result<EngineResponse, ProtocolErrorCode> {
    decode_payload(bytes, read_engine_response)
}

pub(crate) fn encode_engine_request_envelope_bytes(
    envelope: &EngineRequestEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| {
        encoder.write_var_u64(envelope.request_id);
        write_engine_request(encoder, &envelope.request)
    })
}

pub(crate) fn decode_engine_request_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineRequestEnvelope, ProtocolErrorCode> {
    decode_payload(bytes, |decoder| {
        Ok(EngineRequestEnvelope {
            request_id: decoder.read_var_u64()?,
            request: read_engine_request(decoder)?,
        })
    })
}

pub(crate) fn encode_engine_response_envelope_bytes(
    envelope: &EngineResponseEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| {
        encoder.write_var_u64(envelope.request_id);
        write_engine_response(encoder, &envelope.response)
    })
}

pub(crate) fn decode_engine_response_envelope_bytes(
    bytes: &[u8],
) -> Result<EngineResponseEnvelope, ProtocolErrorCode> {
    decode_payload(bytes, |decoder| {
        Ok(EngineResponseEnvelope {
            request_id: decoder.read_var_u64()?,
            response: read_engine_response(decoder)?,
        })
    })
}

/// Appends one length-prefixed multiplexed engine request frame into `out`.
pub fn encode_framed_engine_request_into(
    request_id: u64,
    request: &EngineRequest,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_var_u64(request_id);
        write_engine_request(encoder, request)
    })
}

/// Appends one length-prefixed multiplexed engine response frame into `out`.
pub fn encode_framed_engine_response_into(
    request_id: u64,
    response: &EngineResponse,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_var_u64(request_id);
        write_engine_response(encoder, response)
    })
}

/// Appends a length-prefixed `CandidatePreview` response frame from a borrowed slice.
pub fn encode_framed_candidate_preview_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_var_u64(request_id);
        encoder.write_u8(0);
        write_session_view_parts(encoder, view, CandidateUpdateKind::Replace, candidates)
    })
}

/// Appends a length-prefixed `Update(Append)` response frame from a borrowed slice.
pub fn encode_framed_candidate_append_into(
    request_id: u64,
    view: &SessionView,
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_var_u64(request_id);
        encoder.write_u8(1);
        write_session_view_parts(encoder, view, CandidateUpdateKind::Append, candidates)
    })
}

pub(crate) fn encode_ui_client_bytes(
    message: &UiClientMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| write_ui_client_message(encoder, message))
}

pub(crate) fn decode_ui_client_bytes(bytes: &[u8]) -> Result<UiClientMessage, ProtocolErrorCode> {
    decode_payload(bytes, read_ui_client_message)
}

pub(crate) fn encode_ui_server_bytes(
    message: &UiServerMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    encode_payload(|encoder| write_ui_server_message(encoder, message))
}

pub(crate) fn decode_ui_server_bytes(bytes: &[u8]) -> Result<UiServerMessage, ProtocolErrorCode> {
    decode_payload(bytes, read_ui_server_message)
}

/// Appends one length-prefixed `UiClientMessage` frame into `out`.
pub fn encode_framed_ui_client_into(
    message: &UiClientMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| write_ui_client_message(encoder, message))
}

/// Appends one length-prefixed `UiClientMessage::Snapshot` frame from borrowed candidate slices.
#[expect(
    clippy::too_many_arguments,
    reason = "borrows split snapshot slices without cloning CandidateSnapshot"
)]
pub fn encode_framed_ui_snapshot_parts_into(
    revision: u64,
    generation: u64,
    selected_id: Option<u32>,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    base_candidates: &[CandidateItem],
    extra_chunks: &[&[CandidateItem]],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_u8(1);
        write_ui_snapshot_parts(
            encoder,
            revision,
            generation,
            selected_id,
            visible,
            selectable,
            anchor,
            base_candidates,
            extra_chunks,
        )
    })
}

/// Appends one length-prefixed `UiClientMessage::Append` frame from a borrowed slice.
pub fn encode_framed_ui_append_into(
    candidates: &[CandidateItem],
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_u8(2);
        write_ui_append(encoder, candidates)
    })
}

/// Appends one length-prefixed `UiClientMessage::State` frame into `out`.
pub fn encode_framed_ui_state_into(
    state: &CandidateStateUpdate,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_u8(3);
        write_ui_state(encoder, state);
        Ok(())
    })
}

/// Appends one length-prefixed `UiClientMessage::Intent` frame into `out`.
pub fn encode_framed_ui_intent_into(
    intent: &CandidateIntent,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| {
        encoder.write_u8(4);
        write_ui_intent(encoder, intent);
        Ok(())
    })
}

/// Appends one length-prefixed `UiServerMessage` frame into `out`.
pub fn encode_framed_ui_server_into(
    message: &UiServerMessage,
    out: &mut Vec<u8>,
) -> Result<(), ProtocolErrorCode> {
    encode_framed_into(out, |encoder| write_ui_server_message(encoder, message))
}
