//! Windows key-down policy. TSF owns tap gestures and key releases.
use std::sync::Arc;
use yivacy_engine::{Action, EditResult, ErrorCode, Session, Snapshot, YivacyError};
use yivacy_ipc::CandidateNav;
use yivacy_ipc::engine::{
    InputMode, KeyCandidateViewport, KeyDisposition, KeyEffect, KeyMapping, KeyMappingTrigger,
    KeyOutput, KeyRouteRequest, KeyRoutingContext, KeyStroke, key_codes::*,
};

pub(super) struct KeyRoutingDecision {
    pub disposition: KeyDisposition,
    pub effect: Option<KeyEffect>,
    pub snapshot: Option<Arc<Snapshot>>,
    pub candidates_changed: bool,
    pub candidates_current: bool,
}

/// The table is shared across attachments. Quote alternation belongs to one session.
#[derive(Default)]
pub(super) struct KeyRouter {
    mappings: Arc<[KeyMapping]>,
    use_second: Vec<bool>,
}

impl KeyRouter {
    pub(super) fn new(mappings: impl Into<Arc<[KeyMapping]>>) -> Self {
        let mappings = mappings.into();
        Self {
            use_second: vec![false; mappings.len()],
            mappings,
        }
    }

    fn mapping(&self, session: &Session, stroke: KeyStroke, mode: InputMode) -> Option<usize> {
        let composing = session.is_composing();
        self.mappings
            .iter()
            .position(|mapping| mapping.key.matches(stroke, mode, composing))
    }

    pub(super) fn should_defer(&self, session: &Session, route: &KeyRouteRequest) -> bool {
        session.composing_with_stale_candidates()
            && num_mode_numpad_text(session, route.stroke).is_none()
            && self
                .mapping(session, route.stroke, route.context.input_mode)
                .is_some_and(|index| {
                    let mapping = &self.mappings[index];
                    mapping.trigger == KeyMappingTrigger::Down
                        && output_requires_candidates(&mapping.output)
                })
    }

    pub(super) fn route(
        &mut self,
        session: &mut Session,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        session.ensure_owner_thread()?;
        let mut routing = Routing { session, context };
        let decision = if let Some(ch) = num_mode_numpad_text(routing.session, stroke) {
            let result = routing.session.edit(Action::InsertChar(ch));
            routing.finish(result.map(Some))
        } else if let Some(index) = self.mapping(routing.session, stroke, context.input_mode) {
            let mapping = &self.mappings[index];
            if mapping.trigger == KeyMappingTrigger::Tap
                || (!routing.session.is_composing()
                    && !mapping.output.consumes_key_down_when_idle())
            {
                Ok(routing.pass_through())
            } else {
                routing.execute(&mapping.output, stroke, &mut self.use_second[index])
            }
        } else if routing.session.is_extension() {
            routing.pass_key_to_host(stroke)
        } else {
            Ok(routing.pass_through())
        };
        if decision
            .as_ref()
            .is_ok_and(|reply| reply.disposition == KeyDisposition::PassThrough)
            && !is_non_editing_key(stroke.virtual_key)
        {
            session.clear_committed_contexts();
        } else {
            session.expire_host_context_if_idle();
        }
        decision
    }
}

struct Routing<'a> {
    session: &'a mut Session,
    context: &'a KeyRoutingContext,
}

impl Routing<'_> {
    fn execute(
        &mut self,
        output: &KeyOutput,
        stroke: KeyStroke,
        use_second: &mut bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        // A failed background query may leave the page stale on replay.
        if self.session.composing_with_stale_candidates() && output_requires_candidates(output) {
            let _ = self.session.refresh_candidates()?;
        }
        let result = match output {
            KeyOutput::Symbol {
                symbol,
                paired,
                page_delta,
            } => {
                if let Some(&delta) = page_delta.as_ref()
                    && self.context.candidate_page_visible
                    && self.session.is_composing()
                    && self.context.viewport.as_ref().is_some_and(|page| {
                        page.generation == self.session.snapshot().generation
                            && page.page_len != 0
                            && (page.page_start as usize) < self.session.snapshot().candidates.len()
                    })
                    && self.active_candidate().is_some()
                {
                    return Ok(self.navigate(CandidateNav::Page { delta }));
                }
                if *paired && stroke.repeat {
                    Ok(None)
                } else {
                    self.symbol(symbol.to_string())
                }
            }
            KeyOutput::CommitTextAfterComposition { text } => self.symbol(text.clone()),
            KeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    Ok(None)
                } else {
                    let text = if *use_second { second } else { first };
                    let result = self.symbol(text.clone());
                    if result.is_ok() {
                        *use_second = !*use_second;
                    }
                    result
                }
            }
            KeyOutput::InsertCode { text } => {
                self.session.edit(Action::InsertChar(*text)).map(Some)
            }
            KeyOutput::CommitText { text } => {
                let composing = self.session.is_composing();
                self.session
                    .handle(Action::CommitText(text.clone()))
                    .map(|edit| Some(edit.with_changed(composing)))
            }
            KeyOutput::Backspace => self.session.edit(Action::Backspace).map(Some),
            KeyOutput::Delete => self.session.edit(Action::Delete).map(Some),
            KeyOutput::Cancel => self
                .session
                .handle(Action::Cancel)
                .map(|edit| Some(edit.with_changed(true))),
            KeyOutput::Commit => self
                .session
                .commit_with_suffix(self.selected_candidate(), ""),
            KeyOutput::SelectCandidate => match self.active_candidate() {
                Some(id) => self.select(id),
                None => self.session.commit_with_suffix(None, ""),
            },
            KeyOutput::SelectCandidateAt { ordinal } => {
                let id = ordinal
                    .checked_sub(1)
                    .and_then(|offset| self.candidate_id_at(usize::from(offset)));
                let Some(id) = id else {
                    // An unavailable numbered slot leaves the digit to the host.
                    let edit = self.session.handle(Action::Cancel)?;
                    return Ok(self.decision(
                        KeyDisposition::PassThrough,
                        None,
                        Some(edit.snapshot),
                        true,
                    ));
                };
                self.select(id)
            }
            KeyOutput::MoveCursor { delta } => self
                .session
                .edit(Action::MoveCursor { delta: *delta })
                .map(Some),
            KeyOutput::Navigate { nav } => return Ok(self.navigate(*nav)),
            KeyOutput::ToggleInputMode => {
                let snapshot = if self.session.is_extension() {
                    Some(self.session.handle(Action::Cancel)?.snapshot)
                } else {
                    None
                };
                let changed = snapshot.is_some();
                return Ok(self.decision(
                    KeyDisposition::Consume,
                    Some(KeyEffect::ToggleInputMode),
                    snapshot,
                    changed,
                ));
            }
            KeyOutput::PassThrough => return self.pass_key_to_host(stroke),
            KeyOutput::Consume => Ok(None),
        };
        self.finish(result)
    }

    fn symbol(&mut self, text: String) -> Result<Option<EditResult>, YivacyError> {
        self.session.input_symbol(
            text,
            self.selected_candidate(),
            self.context.preceded_by_digit,
        )
    }

    fn select(&mut self, id: u32) -> Result<Option<EditResult>, YivacyError> {
        self.session
            .select_candidate_deferred(id)
            .map(|edit| Some(edit.with_changed(true)))
    }

    fn navigate(&self, nav: CandidateNav) -> KeyRoutingDecision {
        self.decision(
            KeyDisposition::Consume,
            Some(KeyEffect::Navigate { nav }),
            None,
            false,
        )
    }

    fn finish(
        &self,
        result: Result<Option<EditResult>, YivacyError>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let (snapshot, changed) = match result {
            Ok(Some(edit)) => (Some(edit.snapshot), edit.candidates_changed),
            Ok(None) => (None, false),
            Err(error)
                if matches!(
                    error.code(),
                    ErrorCode::InputTooLong | ErrorCode::ResourceLimit
                ) =>
            {
                (Some(self.session.shared_snapshot()), false)
            }
            Err(error) => return Err(error),
        };
        Ok(self.decision(KeyDisposition::Consume, None, snapshot, changed))
    }

    fn pass_key_to_host(&mut self, stroke: KeyStroke) -> Result<KeyRoutingDecision, YivacyError> {
        let snapshot = if self.session.is_extension() {
            Some(self.session.handle(Action::Cancel)?.snapshot)
        } else if self.session.is_composing() && is_text_key(stroke) {
            Some(self.session.commit_preedit()?.snapshot)
        } else {
            None
        };
        let candidates_changed = snapshot.is_some();
        Ok(self.decision(
            KeyDisposition::PassThrough,
            None,
            snapshot,
            candidates_changed,
        ))
    }

    fn active_candidate(&self) -> Option<u32> {
        self.selected_candidate()
            .or_else(|| self.session.first_selectable_id())
    }

    fn viewport_seat(viewport: &KeyCandidateViewport, offset: usize) -> Option<usize> {
        (offset < usize::from(viewport.page_len))
            .then_some(viewport.page_start as usize)?
            .checked_add(offset)
    }

    fn selected_candidate(&self) -> Option<u32> {
        let viewport = self
            .context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.session.snapshot().generation)?;
        let offset = usize::try_from(viewport.selected_index?).ok()?;
        let seat = Self::viewport_seat(viewport, offset)?;
        self.session
            .snapshot()
            .candidates
            .get(seat)
            .map(|candidate| candidate.id)
    }

    /// Candidate-table index of the candidate the host shows at `offset`.
    ///
    /// A page from the current generation is resolved through its page slice;
    /// a page from an older generation is ignored and the same offset is used
    /// against the fresh table, because the host still shows replaced candidates.
    fn seat_at(&self, offset: usize) -> Option<usize> {
        let Some(viewport) = self
            .context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.session.snapshot().generation)
        else {
            return Some(offset);
        };
        Self::viewport_seat(viewport, offset)
    }

    fn candidate_id_at(&self, offset: usize) -> Option<u32> {
        self.session
            .snapshot()
            .candidates
            .get(self.seat_at(offset)?)
            .map(|candidate| candidate.id)
    }

    fn pass_through(&self) -> KeyRoutingDecision {
        self.decision(KeyDisposition::PassThrough, None, None, false)
    }

    fn decision(
        &self,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Arc<Snapshot>>,
        candidates_changed: bool,
    ) -> KeyRoutingDecision {
        KeyRoutingDecision {
            disposition,
            effect,
            snapshot,
            candidates_current: self.session.candidates_current(),
            candidates_changed,
        }
    }
}

fn num_mode_numpad_text(session: &Session, stroke: KeyStroke) -> Option<char> {
    if !session.is_num_extension_mode() || stroke.modifiers.0 != 0 {
        return None;
    }
    let virtual_key = stroke.virtual_key;
    match virtual_key {
        VK_NUMPAD0..=VK_NUMPAD9 => char::from_digit(u32::from(virtual_key - VK_NUMPAD0), 10),
        VK_DECIMAL => Some('.'),
        VK_SUBTRACT => Some('-'),
        _ => None,
    }
}

fn output_requires_candidates(output: &KeyOutput) -> bool {
    matches!(
        output,
        KeyOutput::Commit
            | KeyOutput::SelectCandidate
            | KeyOutput::SelectCandidateAt { .. }
            | KeyOutput::Symbol { .. }
            | KeyOutput::CommitTextAfterComposition { .. }
            | KeyOutput::AlternateTextAfterComposition { .. }
    )
}

fn is_non_editing_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_CAPITAL
            | VK_SNAPSHOT
    )
}

fn is_text_key(stroke: KeyStroke) -> bool {
    stroke
        .unicode
        .is_some_and(|character| !character.is_control())
        || is_printable_key(stroke.virtual_key)
}

fn is_printable_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        VK_SPACE
            | VK_0..=VK_9
            | VK_A..=VK_Z
            | VK_NUMPAD0..=VK_DIVIDE
            | VK_OEM_1..=VK_OEM_3
            | VK_OEM_4..=VK_OEM_7
            | VK_OEM_102
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(routing);
}
