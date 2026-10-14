//! Session owner of the algorithm library.
//!
//! One host instance owns one active [`Session`] at a time. The latest
//! successful attach selects the connection that may use it; a disconnect or
//! detach from that owner releases the session.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_engine::{
    Action, ConfigCandidateNav, ConfigInputMode, ConfigKeyMapping, ConfigKeyOutput,
    ConfigKeyPattern, Engine, Session,
};
use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, EditRequest, EngineRequest, EngineResponse,
    EngineStatus, ErrorResponse, HelloRequest, HelloResponse, InputRequest, KeyContext,
    KeyDecisionResponse, KeyDisposition, KeyEffect, KeyRouteRequest, StatusResponse,
    UpdateResponse,
};

use super::view;

/// Connection identifier assigned by the transport; unique per accepted pipe
/// connection for the lifetime of the process.
pub type ConnectionId = u64;

struct ClientRecord {
    client_id: String,
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
}

/// Single-threaded owner of the engine and its active session.
pub struct EngineHost {
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_commit: String,
    started_ms: u64,
    session: Option<ActiveSession>,
    clients: HashMap<ConnectionId, ClientRecord>,
    key_mappings: Vec<ConfigKeyMapping>,
}

impl EngineHost {
    /// Creates a host bound to one immutable engine snapshot.
    pub fn new(
        engine: Engine,
        profile_id: impl Into<String>,
        pack_id: Option<String>,
        engine_commit: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            profile_id: profile_id.into(),
            pack_id,
            engine_commit: engine_commit.into(),
            started_ms: now_ms(),
            session: None,
            clients: HashMap::new(),
            key_mappings: Vec::new(),
        }
    }

    pub fn with_key_mappings(mut self, mappings: Vec<ConfigKeyMapping>) -> Self {
        self.key_mappings = mappings;
        self
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub fn session_count(&self) -> usize {
        usize::from(self.session.is_some())
    }

    pub fn has_client(&self, connection: ConnectionId) -> bool {
        self.clients.contains_key(&connection)
    }

    /// Applies one validated request and produces exactly one response.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_with_refresh_cancellation(connection, request, None)
    }

    /// Applies one request with an optional cooperative refresh-cancel token.
    pub fn handle_with_refresh_cancellation(
        &mut self,
        connection: ConnectionId,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> EngineResponse {
        if !matches!(request, EngineRequest::Hello(_)) && !self.has_client(connection) {
            return error(error_code::HELLO_REQUIRED);
        }
        match request {
            EngineRequest::Hello(hello) => self.hello(connection, hello),
            EngineRequest::Attach(attach) => self.attach(connection, attach),
            EngineRequest::Detach => self.detach(connection),
            EngineRequest::Input(input) => self.input(connection, input),
            EngineRequest::Edit(edit) => self.edit(connection, edit),
            EngineRequest::RouteKey(route) => self.route_key(connection, route),
            EngineRequest::RefreshCandidates { .. } => {
                self.refresh_candidates(connection, cancellation.as_deref())
            }
            EngineRequest::InputInterrupt(_) => error(error_code::INVALID_INPUT),
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::Shutdown if self.clients.contains_key(&connection) => {
                EngineResponse::Shutdown
            }
            EngineRequest::Shutdown => error(error_code::INVALID_INPUT),
            // Configuration assembly is owned by Backend.
            EngineRequest::Apply(_) => error(error_code::INVALID_INPUT),
        }
    }

    /// Releases the active session when its owning pipe connection closes.
    pub fn disconnect(&mut self, connection: ConnectionId) {
        self.clients.remove(&connection);
        if self
            .session
            .as_ref()
            .is_some_and(|active| active.owner == connection)
        {
            self.session = None;
        }
    }

    /// Reports backend identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        EngineStatus {
            engine_commit: self.engine_commit.clone(),
            started_ms: self.started_ms,
            config_generation: 0,
            profile_id: self.profile_id.clone(),
            pack_id: self.pack_id.clone(),
            dictionary_size: self.engine.dictionary_size(),
            session_count: self.session_count(),
            clients: self
                .clients
                .values()
                .map(|record| ClientStatus {
                    client_id: record.client_id.clone(),
                })
                .collect(),
        }
    }

    fn hello(&mut self, connection: ConnectionId, hello: HelloRequest) -> EngineResponse {
        // A repeated hello means the connection is reusing its identity after
        // a restart. A session never survives re-registration by its owner.
        self.disconnect(connection);
        self.clients.insert(
            connection,
            ClientRecord {
                client_id: hello.client_id,
            },
        );
        EngineResponse::Hello(HelloResponse {
            started_ms: self.started_ms,
        })
    }

    fn attach(&mut self, connection: ConnectionId, attach: AttachRequest) -> EngineResponse {
        if !self.clients.contains_key(&connection) {
            return error(error_code::INVALID_INPUT);
        }
        let session = match self.engine.new_session(&attach.profile_id) {
            Ok(session) => session,
            Err(failure) => return error(failure.code().as_u32()),
        };
        let view = view::session_view(session.snapshot(), session.candidates_current());
        self.session = Some(ActiveSession {
            owner: connection,
            session,
        });
        EngineResponse::Update(UpdateResponse { view })
    }

    fn detach(&mut self, connection: ConnectionId) -> EngineResponse {
        if self
            .session
            .as_ref()
            .is_some_and(|active| active.owner == connection)
        {
            self.session = None;
        }
        // Detach is idempotent. A delayed request from an old owner must not
        // clear a session that a different connection has since attached.
        EngineResponse::Ack
    }

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let result = match view::candidate_id(input.action) {
            Some(candidate_id) => active.session.commit_candidate(candidate_id),
            None => match view::action(input.action) {
                Ok(action) => active.session.handle(action),
                Err(failure) => Err(failure),
            },
        };
        match result {
            Ok(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn edit(&mut self, connection: ConnectionId, edit: EditRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let action = view::edit_action(edit.action);
        match active.session.edit(action) {
            Ok(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn route_key(&mut self, connection: ConnectionId, route: KeyRouteRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        if let Some(mapping) = self
            .key_mappings
            .iter()
            .find(|mapping| key_matches(&mapping.key, route.stroke, route.context.input_mode))
            .map(|mapping| mapping.output.clone())
        {
            if route.context.navigation_pending
                && matches!(
                    mapping,
                    ConfigKeyOutput::Commit | ConfigKeyOutput::SelectCandidate
                )
            {
                // These actions resolve the UI's selected candidate. Keep the
                // key eaten until the candidate window acknowledges its page.
                return key_decision(KeyDisposition::Consume, None, None);
            }
            return apply_key_output(active, mapping, &route.context, route.stroke);
        }
        if route.context.navigation_pending
            && (route.stroke.virtual_key == 0x0d
                || (0x31..=0x39).contains(&route.stroke.virtual_key)
                    && route.stroke.modifiers.0 & yivacy_ipc::engine::KeyModifiers::SHIFT == 0)
        {
            // Enter and unshifted digits can commit a viewport selection.
            // The UI is still acknowledging its current page, so don't read
            // a stale selection while still claiming the key.
            return key_decision(KeyDisposition::Consume, None, None);
        }
        route_builtin_key(active, &route)
    }

    fn refresh_candidates(
        &mut self,
        connection: ConnectionId,
        cancellation: Option<&AtomicBool>,
    ) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let refreshed = match cancellation {
            Some(token) => match active.session.refresh_candidates_cancellable(token) {
                Ok(result) => result,
                Err(failure) => return error(failure.code().as_u32()),
            },
            None => match active.session.refresh_candidates() {
                Ok(result) => Some(result),
                Err(failure) => return error(failure.code().as_u32()),
            },
        };
        match refreshed {
            Some(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            None => EngineResponse::Update(UpdateResponse {
                view: view::session_view(active.session.snapshot(), false),
            }),
        }
    }
}

pub fn input_appends_to_composition(
    mappings: &[ConfigKeyMapping],
    stroke: yivacy_ipc::engine::KeyStrokeView,
    mode: yivacy_ipc::engine::InputMode,
) -> bool {
    if let Some(mapping) = mappings
        .iter()
        .find(|mapping| key_matches(&mapping.key, stroke, mode))
    {
        return matches!(mapping.output, ConfigKeyOutput::InsertCode { .. });
    }
    if mode != yivacy_ipc::engine::InputMode::Chinese || stroke.modifiers.has_host_shortcut() {
        return false;
    }
    let character = stroke
        .unicode
        .or_else(|| char::from_u32(u32::from(stroke.virtual_key + 32)));
    (0x41..=0x5a).contains(&stroke.virtual_key)
        && character.is_some_and(|character| character.is_ascii_alphabetic())
}

fn key_matches(
    key: &ConfigKeyPattern,
    stroke: yivacy_ipc::engine::KeyStrokeView,
    mode: yivacy_ipc::engine::InputMode,
) -> bool {
    key.virtual_key == stroke.virtual_key
        && key.scan_code.is_none_or(|value| value == stroke.scan_code)
        && key.extended.is_none_or(|value| value == stroke.extended)
        && key
            .unicode
            .is_none_or(|value| Some(value) == stroke.unicode)
        && key.modifiers.0 == stroke.modifiers.0
        && key.input_mode.is_none_or(|value| {
            matches!(
                (value, mode),
                (
                    ConfigInputMode::Chinese,
                    yivacy_ipc::engine::InputMode::Chinese
                ) | (
                    ConfigInputMode::English,
                    yivacy_ipc::engine::InputMode::English
                )
            )
        })
}

fn apply_key_output(
    active: &mut ActiveSession,
    output: ConfigKeyOutput,
    context: &KeyContext,
    stroke: yivacy_ipc::engine::KeyStrokeView,
) -> EngineResponse {
    match output {
        ConfigKeyOutput::InsertCode { text } => apply_edit(active, Action::InsertText(text)),
        ConfigKeyOutput::CommitText { text } => apply_action(active, Action::CommitText(text)),
        ConfigKeyOutput::Backspace => {
            if is_composing(active) {
                apply_edit(active, Action::Backspace)
            } else {
                pass_through(active)
            }
        }
        ConfigKeyOutput::Delete => {
            if is_composing(active) {
                apply_edit(active, Action::Delete)
            } else {
                pass_through(active)
            }
        }
        ConfigKeyOutput::Cancel => {
            if is_composing(active) {
                apply_action(active, Action::Cancel)
            } else {
                pass_through(active)
            }
        }
        ConfigKeyOutput::Commit => commit_active(active, context),
        ConfigKeyOutput::SelectCandidate => select_current_candidate(active, context),
        ConfigKeyOutput::Navigate { nav } => navigate(active, nav),
        ConfigKeyOutput::ToggleInputMode => key_decision(
            KeyDisposition::Consume,
            Some(KeyEffect::ToggleInputMode),
            None,
        ),
        ConfigKeyOutput::PassThrough => pass_key_to_host(active, stroke),
    }
}

fn route_builtin_key(active: &mut ActiveSession, route: &KeyRouteRequest) -> EngineResponse {
    use yivacy_ipc::engine::InputMode;
    let stroke = route.stroke;
    let vk = stroke.virtual_key;
    let composing = is_composing(active);
    if matches!(vk, 0x10 | 0xa0 | 0xa1) {
        return if stroke.repeat {
            pass_through(active)
        } else {
            key_decision(
                KeyDisposition::Consume,
                Some(KeyEffect::ToggleInputMode),
                None,
            )
        };
    }
    if stroke.modifiers.has_host_shortcut() {
        return pass_through(active);
    }
    if route.context.input_mode == InputMode::English {
        return pass_key_to_host(active, stroke);
    }
    match vk {
        0x08 if composing => apply_edit(active, Action::Backspace),
        0x2e if composing => apply_edit(active, Action::Delete),
        0x1b if composing => apply_action(active, Action::Cancel),
        0x0d if composing => commit_active(active, &route.context),
        0x21 if composing => navigate(active, ConfigCandidateNav::Page { delta: -1 }),
        0x22 if composing => navigate(active, ConfigCandidateNav::Page { delta: 1 }),
        0x25 | 0x26 if composing => navigate(active, ConfigCandidateNav::Move { delta: -1 }),
        0x27 | 0x28 if composing => navigate(active, ConfigCandidateNav::Move { delta: 1 }),
        0x31..=0x39
            if composing && stroke.modifiers.0 & yivacy_ipc::engine::KeyModifiers::SHIFT == 0 =>
        {
            let ordinal = usize::from(vk - 0x30);
            if !active.session.candidates_current() {
                key_decision(KeyDisposition::Consume, None, None)
            } else if let Some(id) = candidate_at(active, &route.context, ordinal) {
                commit_candidate(active, id)
            } else {
                pass_key_to_host(active, stroke)
            }
        }
        0x30 if composing => pass_key_to_host(active, stroke),
        0x41..=0x5a => {
            let character = stroke
                .unicode
                .or_else(|| char::from_u32(u32::from(vk + 32)));
            match character {
                Some(character) if composing && character.is_ascii_alphabetic() => apply_edit(
                    active,
                    Action::Key(yivacy_engine::KeyStroke {
                        virtual_key: stroke.virtual_key,
                        unicode: Some(character.to_ascii_lowercase()),
                        modifiers: yivacy_engine::Modifiers(stroke.modifiers.0),
                        timestamp_ms: stroke.timestamp_ms,
                    }),
                ),
                Some(character)
                    if character.is_ascii_lowercase()
                        && !stroke.caps_lock
                        && stroke.modifiers.0 & yivacy_ipc::engine::KeyModifiers::SHIFT == 0 =>
                {
                    apply_edit(
                        active,
                        Action::Key(yivacy_engine::KeyStroke {
                            virtual_key: stroke.virtual_key,
                            unicode: Some(character),
                            modifiers: yivacy_engine::Modifiers(stroke.modifiers.0),
                            timestamp_ms: stroke.timestamp_ms,
                        }),
                    )
                }
                _ => pass_key_to_host(active, stroke),
            }
        }
        _ if composing && is_text_key(stroke) => pass_key_to_host(active, stroke),
        _ => pass_through(active),
    }
}

fn is_text_key(stroke: yivacy_ipc::engine::KeyStrokeView) -> bool {
    stroke
        .unicode
        .is_some_and(|character| !character.is_control())
        || is_printable_key(stroke.virtual_key)
}

fn is_printable_key(vk: u16) -> bool {
    matches!(vk, 0x20 | 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x6f | 0xba..=0xc0 | 0xdb..=0xde | 0xe2)
}

fn is_composing(active: &ActiveSession) -> bool {
    !active.session.snapshot().preedit.is_empty()
}

fn apply_edit(active: &mut ActiveSession, action: Action) -> EngineResponse {
    if !is_composing(active) && matches!(&action, Action::Backspace | Action::Delete) {
        return pass_through(active);
    }
    match active.session.edit(action) {
        Ok(result) => key_decision(
            KeyDisposition::Consume,
            None,
            Some(view::session_view(
                &result.snapshot,
                active.session.candidates_current(),
            )),
        ),
        Err(failure) => error(failure.code().as_u32()),
    }
}

fn apply_action(active: &mut ActiveSession, action: Action) -> EngineResponse {
    match active.session.handle(action) {
        Ok(result) => key_decision(
            KeyDisposition::Consume,
            None,
            Some(view::session_view(
                &result.snapshot,
                active.session.candidates_current(),
            )),
        ),
        Err(failure) if failure.code() == yivacy_engine::ErrorCode::NoComposition => {
            pass_through(active)
        }
        Err(failure) => error(failure.code().as_u32()),
    }
}

fn commit_active(active: &mut ActiveSession, context: &KeyContext) -> EngineResponse {
    if !is_composing(active) {
        return pass_through(active);
    }
    if !active.session.candidates_current() {
        return key_decision(KeyDisposition::Consume, None, None);
    }
    if let Some(id) = selected_candidate(active, context) {
        return commit_candidate(active, id);
    }
    apply_action(active, Action::Commit)
}

fn select_current_candidate(active: &mut ActiveSession, context: &KeyContext) -> EngineResponse {
    if !is_composing(active) {
        return pass_through(active);
    }
    if !active.session.candidates_current() {
        return key_decision(KeyDisposition::Consume, None, None);
    }
    match selected_candidate(active, context) {
        Some(id) => commit_candidate(active, id),
        None => key_decision(KeyDisposition::Consume, None, None),
    }
}

fn candidate_at(active: &ActiveSession, context: &KeyContext, ordinal: usize) -> Option<u32> {
    if ordinal == 0 || !active.session.candidates_current() {
        return None;
    }
    let visible = context
        .viewport
        .as_ref()
        .map(|viewport| &viewport.visible_ids);
    let candidate_id = match visible {
        Some(ids) => *ids.get(ordinal - 1)?,
        None => active.session.snapshot().candidates.get(ordinal - 1)?.id,
    };
    active
        .session
        .snapshot()
        .candidates
        .iter()
        .any(|candidate| candidate.id == candidate_id)
        .then_some(candidate_id)
}

fn selected_candidate(active: &ActiveSession, context: &KeyContext) -> Option<u32> {
    if !active.session.candidates_current() {
        return None;
    }
    let Some(viewport) = &context.viewport else {
        return active
            .session
            .snapshot()
            .candidates
            .first()
            .map(|candidate| candidate.id);
    };
    let id = viewport
        .selected_id
        .or_else(|| viewport.visible_ids.first().copied())?;
    active
        .session
        .snapshot()
        .candidates
        .iter()
        .any(|candidate| candidate.id == id)
        .then_some(id)
}

fn commit_candidate(active: &mut ActiveSession, id: u32) -> EngineResponse {
    match active.session.commit_candidate(id) {
        Ok(result) => key_decision(
            KeyDisposition::Consume,
            None,
            Some(view::session_view(
                &result.snapshot,
                active.session.candidates_current(),
            )),
        ),
        Err(failure) => error(failure.code().as_u32()),
    }
}

fn navigate(active: &ActiveSession, nav: ConfigCandidateNav) -> EngineResponse {
    if !is_composing(active) || active.session.snapshot().candidates.is_empty() {
        return key_decision(KeyDisposition::PassThrough, None, None);
    }
    key_decision(
        KeyDisposition::Consume,
        Some(KeyEffect::Navigate {
            nav: match nav {
                ConfigCandidateNav::Move { delta } => yivacy_ipc::CandidateNav::Move { delta },
                ConfigCandidateNav::Page { delta } => yivacy_ipc::CandidateNav::Page { delta },
            },
        }),
        None,
    )
}

fn pass_through(_active: &mut ActiveSession) -> EngineResponse {
    key_decision(KeyDisposition::PassThrough, None, None)
}

/// Lets text reach the host only after the current pre-edit has been committed
/// literally. Non-text keys and host shortcuts leave the composition alone.
fn pass_key_to_host(
    active: &mut ActiveSession,
    stroke: yivacy_ipc::engine::KeyStrokeView,
) -> EngineResponse {
    if !is_composing(active) || !is_text_key(stroke) {
        return pass_through(active);
    }
    let raw = active.session.snapshot().preedit.clone();
    match active.session.handle(Action::CommitText(raw)) {
        Ok(result) => key_decision(
            KeyDisposition::PassThrough,
            None,
            Some(view::session_view(
                &result.snapshot,
                active.session.candidates_current(),
            )),
        ),
        Err(failure) => error(failure.code().as_u32()),
    }
}

fn key_decision(
    disposition: KeyDisposition,
    effect: Option<KeyEffect>,
    view: Option<yivacy_ipc::engine::SessionView>,
) -> EngineResponse {
    EngineResponse::KeyDecision(KeyDecisionResponse {
        disposition,
        effect,
        view,
    })
}

fn error(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
