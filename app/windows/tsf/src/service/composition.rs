//! Engine document edits, async server push draining, and composition teardown.

use super::super::engine_client::{EngineClientError, TsfPush};
use super::candidate_presenter::LocalCandidateAction;
use super::edit_session;
use super::{SharedState, TextEdit, tsf_error, tsf_log};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::ITfContext;
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
use yivacy_ipc::ScreenRect;
use yivacy_ipc::engine::{EngineRequest, EngineResponse};

pub(super) enum EndSessionDisposition {
    None,
    TeardownCached,
    CancelComposition,
    ExplicitTeardown(TextEdit),
}

fn candidate_owner(context: &ITfContext) -> Option<u32> {
    // SAFETY: on the owning TSF thread, both APIs return borrowed HWNDs.
    // Only a top-level window can own a popup.
    unsafe {
        let owner = context
            .GetActiveView()
            .and_then(|view| view.GetWnd())
            .ok()
            .map(|hwnd| GetAncestor(hwnd, GA_ROOT))
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or_else(|| GetAncestor(GetFocus(), GA_ROOT));
        (!owner.0.is_null()).then_some(owner.0 as u32)
    }
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// Chooses the composition text to preserve if applying an engine edit fails.
pub(super) fn failed_update_teardown(
    previous: Option<&TextEdit>,
    incoming: &TextEdit,
) -> Option<TextEdit> {
    if let Some(commit) = &incoming.commit {
        return Some(TextEdit::literal_commit(
            commit.clone(),
            incoming.cursor_utf16,
        ));
    }
    if incoming.composing {
        Some(incoming.teardown())
    } else {
        previous.map(TextEdit::teardown)
    }
}

impl SharedState {
    pub(super) fn end_session(
        &self,
        key: Option<usize>,
        disposition: EndSessionDisposition,
        clear_context: bool,
        reason: &'static str,
    ) {
        if key.is_some_and(|expected| !self.is_active_context(expected)) {
            return;
        }

        self.tap_release.set(None);
        self.prepared_key.set(None);
        self.last_key_was_digit.set(false);

        let (cleared_state, target) = {
            let mut active = self.active_context.borrow_mut();
            let extracted = active.as_mut().map(|state| {
                let attached = state.attached;
                let session = state.session.take();
                state.attached = false;
                state.last_presentation = None;
                (
                    state.key,
                    attached,
                    session,
                    state._context.clone(),
                    Rc::clone(&state.composition),
                )
            });
            let cleared = if clear_context && extracted.is_some() {
                active.take()
            } else {
                None
            };
            (cleared, extracted)
        };
        drop(cleared_state);

        if let Some((_, true, ..)) = &target
            && let Some(client) = self.engine.borrow().as_ref()
        {
            let _ = client.send_notification(&EngineRequest::Detach);
        }
        self.presenter.clear();
        if clear_context {
            self.presenter.set_active_context(None);
        }

        let Some((target_key, attached, cached_session, context, composition)) = target else {
            return;
        };

        tsf_log!(
            Debug,
            "session ended reason={reason} context={target_key:#x} attached={attached} composing={} preedit_utf16_len={} clear_context={clear_context}",
            cached_session.as_ref().is_some_and(|edit| edit.composing),
            cached_session
                .as_ref()
                .map_or(0, |edit| edit.preedit.encode_utf16().count())
        );

        composition.borrow_mut().anchor = RECT::default();

        let kind = if matches!(disposition, EndSessionDisposition::CancelComposition) {
            edit_session::EditKind::CancelDisabled
        } else {
            edit_session::EditKind::Teardown
        };
        let teardown_edit = match disposition {
            EndSessionDisposition::None => None,
            EndSessionDisposition::CancelComposition => composition
                .borrow()
                .composition
                .is_some()
                .then(TextEdit::ended),
            EndSessionDisposition::TeardownCached => cached_session
                .as_ref()
                .filter(|edit| edit.composing)
                .map(TextEdit::teardown),
            EndSessionDisposition::ExplicitTeardown(edit) => Some(edit),
        };
        if let Some(edit) = teardown_edit {
            if kind != edit_session::EditKind::CancelDisabled {
                tsf_log!(
                    Debug,
                    "{} reason={reason} context={target_key:#x} preedit_utf16_len={}",
                    if edit.commit.is_some() {
                        "committing literal preedit"
                    } else {
                        "cancelling composition"
                    },
                    edit.preedit.encode_utf16().count()
                );
            }
            if let Err(error) = edit_session::request_update(edit_session::EditRequest {
                context,
                edit,
                composition,
                kind,
                state: self.self_weak.clone(),
                context_key: target_key,
            }) {
                let stage = if kind == edit_session::EditKind::CancelDisabled {
                    "disabled context cancelling composition"
                } else {
                    "composition teardown edit session"
                };
                tsf_error(stage, &error);
            }
        }
    }

    pub(super) fn complete_async_edit(
        &self,
        key: usize,
        composition: &Rc<RefCell<super::CompositionSlot>>,
        generation: u64,
        edit: &TextEdit,
        anchor: RECT,
        succeeded: bool,
    ) {
        let disposition = {
            let active = self.active_context.borrow();
            let Some(current) = active
                .as_ref()
                .filter(|state| state.key == key && Rc::ptr_eq(&state.composition, composition))
                .filter(|_| composition.borrow().generation == generation)
                .and_then(|state| state.session.as_ref())
                .filter(|session| session.same_text(edit))
            else {
                return;
            };
            (!succeeded).then(|| {
                failed_update_teardown(Some(current), edit).map_or(
                    EndSessionDisposition::None,
                    EndSessionDisposition::ExplicitTeardown,
                )
            })
        };

        if let Some(disposition) = disposition {
            self.end_session(
                Some(key),
                disposition,
                false,
                "asynchronous_edit_session_failed",
            );
        } else if edit.composing {
            self.send_candidate_anchor_if_current(key, anchor);
        }
    }

    pub(super) fn store_edit(&self, key: usize, edit: TextEdit) -> bool {
        let mut active = self.active_context.borrow_mut();
        let Some(state) = active.as_mut().filter(|state| state.key == key) else {
            return false;
        };
        state.attached = true;
        state.session = Some(edit);
        true
    }

    /// Applies one minimal `TextEdit` to the host document and reports presentation changes.
    pub(super) fn apply_edit(&self, key: usize, edit: TextEdit, force_async: bool) -> bool {
        let prepared = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return false;
            };
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                state.session.as_ref().is_none_or(|previous| {
                    previous.composing != edit.composing
                        || previous.preedit != edit.preedit
                        || previous.cursor_utf16 != edit.cursor_utf16
                }),
            )
        };
        let (context, composition, input_changed) = prepared;
        let needs_edit = input_changed || edit.commit.is_some() || edit.end_composition;
        let outcome = match if needs_edit {
            edit_session::request_update(edit_session::EditRequest {
                context,
                edit: edit.clone(),
                composition: Rc::clone(&composition),
                kind: edit_session::EditKind::Update { force_async },
                state: self.self_weak.clone(),
                context_key: key,
            })
        } else {
            Ok(edit_session::UpdateOutcome::Applied(
                composition.borrow().anchor,
            ))
        } {
            Ok(outcome) => outcome,
            Err(error) => {
                tsf_error("RequestEditSession", &error);
                let teardown = {
                    let active = self.active_context.borrow();
                    let previous = active
                        .as_ref()
                        .filter(|state| state.key == key)
                        .and_then(|state| state.session.as_ref());
                    failed_update_teardown(previous, &edit)
                };
                self.end_session(
                    Some(key),
                    teardown.map_or(
                        EndSessionDisposition::None,
                        EndSessionDisposition::ExplicitTeardown,
                    ),
                    false,
                    "request_edit_session_failed",
                );
                return false;
            }
        };

        let composing = edit.composing;
        let preedit_utf16_len = if crate::debug::enabled(log::Level::Debug) {
            edit.preedit.encode_utf16().count()
        } else {
            0
        };
        if !self.store_edit(key, edit) {
            return false;
        }
        if composing {
            self.presenter.ensure_negotiated();
            if let edit_session::UpdateOutcome::Applied(anchor_rect) = outcome {
                self.send_presentation_update(key, screen_rect(anchor_rect));
            }
        } else {
            composition.borrow_mut().anchor = RECT::default();
            self.presenter.clear();
            if let Some(state) = self
                .active_context
                .borrow_mut()
                .as_mut()
                .filter(|state| state.key == key)
            {
                state.last_presentation = None;
            }
        }
        tsf_log!(
            Debug,
            "text edit applied context={key:#x} composing={composing} preedit_utf16_len={preedit_utf16_len}"
        );
        true
    }

    pub(super) fn send_candidate_anchor_if_current(&self, key: usize, anchor: RECT) {
        let is_current = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.composing());
        if is_current {
            self.send_presentation_update(key, screen_rect(anchor));
        }
    }

    pub(super) fn send_presentation_update(&self, key: usize, anchor: ScreenRect) {
        let presentation = self.presenter.presentation(|| {
            let context = self
                .active_context
                .borrow()
                .as_ref()
                .filter(|state| state.key == key)?
                ._context
                .clone();
            candidate_owner(&context)
        });
        let _ = self.presenter.take_presentation_dirty();
        let changed = {
            let mut active = self.active_context.borrow_mut();
            let Some(state) = active
                .as_mut()
                .filter(|state| state.key == key && state.attached && state.composing())
            else {
                return;
            };
            let next = (anchor, presentation);
            if state.last_presentation == Some(next) {
                false
            } else {
                state.last_presentation = Some(next);
                true
            }
        };
        if changed && let Some(client) = self.engine.borrow().as_ref() {
            let _ = client.send_notification(&EngineRequest::UpdatePresentation {
                anchor,
                presentation,
            });
        }
    }

    pub(super) fn drain_engine_pushes(&self) {
        let pushes = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            client.drain_pushes()
        };
        for push in pushes {
            match push {
                TsfPush::Edit(edit) => {
                    let key = self
                        .active_context
                        .borrow()
                        .as_ref()
                        .filter(|state| state.attached && state.session.is_some())
                        .map(|state| state.key);
                    if let Some(key) = key {
                        self.apply_edit(key, edit, true);
                    }
                }
                TsfPush::HostCandidates(batch) => {
                    let accept = batch.candidates.is_empty()
                        || self
                            .active_context
                            .borrow()
                            .as_ref()
                            .is_some_and(|state| state.attached && state.composing());
                    if accept {
                        self.presenter.apply_host_candidates(batch);
                    }
                }
            }
        }
    }

    pub(super) fn apply_pending_candidate_actions(&self) {
        self.drain_engine_pushes();
        if self.presenter.take_presentation_dirty() {
            let current = self
                .active_context
                .borrow()
                .as_ref()
                .filter(|state| state.attached && state.composing())
                .map(|state| (state.key, screen_rect(state.composition.borrow().anchor)));
            if let Some((key, anchor)) = current {
                self.send_presentation_update(key, anchor);
            }
        }
        for action in self.presenter.collect_pending_actions() {
            self.apply_host_candidate_action(&action);
        }
    }

    pub(super) fn apply_woken_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
            return;
        }
        let _busy = self.enter_callback();
        self.presenter.finish_hidden();
        self.reconcile();
        if !self.allow_input_context(self.focused_context().as_ref()) {
            self.drain_engine_pushes();
            return;
        }
        self.apply_pending_candidate_actions();
    }

    fn apply_host_candidate_action(&self, action: &LocalCandidateAction) {
        let selected_id = match *action {
            LocalCandidateAction::Select { candidate_id } => Some(candidate_id),
            LocalCandidateAction::Cancel => None,
        };
        let target = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| {
                state.attached
                    && state.composing()
                    && selected_id.is_none_or(|id| self.presenter.contains_host_candidate(id))
            })
            .map(|state| state.key);
        let Some(key) = target else {
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            let request = match selected_id {
                Some(candidate_id) => EngineRequest::CommitCandidate { candidate_id },
                None => EngineRequest::Cancel,
            };
            client.request(&request)
        };
        match response {
            Ok(EngineResponse::Update(edit)) => {
                self.apply_edit(key, edit, true);
            }
            Ok(EngineResponse::Error { code }) => {
                tsf_log!(Warn, "engine rejected candidate action code={code}");
            }
            Ok(_) | Err(EngineClientError::NotConnected) => {}
            Err(error) => tsf_log!(Warn, "host candidate action failed: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(composition);
}
