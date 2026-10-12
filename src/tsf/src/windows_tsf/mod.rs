mod com_server;
mod display_attributes;
mod edit_session;
mod registration;
mod runtime;
mod service_interfaces;

pub use com_server::{DllCanUnloadNow, DllGetClassObject};
pub use registration::{
    activate_current_user, register_current_user, register_current_user_at, unregister_current_user,
};
use runtime::{current_module_path, request_settings_window};

#[allow(dead_code)]
#[path = "../language_bar.rs"]
mod language_bar;
use super::bridge::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, literal_commit_view, route_for_mode, CandidateVisibility,
    CompositionState, InputMode, KeyRoute, TsfAction, TsfKeyEvent,
};
use super::debug;
use super::engine_client::{EngineClient, EngineClientError};
use super::notify::ThreadNotifier;
use super::transport::CandidateTransport;
use language_bar::{LanguageBarItem, LanguageBarRegistration, LanguageBarState};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::{implement, IUnknown, IUnknownImpl, Interface, Ref, BSTR, GUID, HRESULT};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF,
    ERROR_ALREADY_EXISTS, E_FAIL, E_NOINTERFACE, E_POINTER, RECT, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IClassFactory, IClassFactory_Impl, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HKL, VK_CAPITAL, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, IEnumTfDisplayAttributeInfo,
    IEnumTfDisplayAttributeInfo_Impl, ITfCategoryMgr, ITfCompartmentMgr, ITfComposition,
    ITfContext, ITfContextComposition, ITfDisplayAttributeInfo, ITfDisplayAttributeInfo_Impl,
    ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfEditSession,
    ITfEditSession_Impl, ITfInputProcessorProfileMgr, ITfKeyEventSink, ITfKeyEventSink_Impl,
    ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemMgr, ITfProperty,
    ITfRange, ITfSource, ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr,
    ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_PROP_ATTRIBUTE,
    GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER, GUID_TFCAT_TIPCAP_COMLESS,
    GUID_TFCAT_TIPCAP_DUALMODE, GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_SECUREMODE, GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD,
    TF_AE_NONE, TF_ANCHOR_END, TF_CT_COLORREF, TF_DA_COLOR, TF_DA_COLOR_0, TF_DISPLAYATTRIBUTE,
    TF_ES_READWRITE, TF_ES_SYNC, TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_FORSESSION,
    TF_LS_SOLID, TF_SELECTION, TF_SELECTIONSTYLE,
};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, AttachRequest, DetachRequest, EngineAction,
    EngineRequest, EngineResponse, HelloRequest, InputRequest, KeyModifiers, SessionView,
    ENGINE_PIPE_NAME,
};
use yivacy_ipc::{
    encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage, CandidateNav,
    CandidateSnapshot, CandidateViewport, ScreenRect, UiMessage, UI_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream, UI_PIPE_NAME};

/// Stable CLSID used by the installer, registry, and COM class factory.
pub const CLSID_YIVACY_IME: GUID = GUID::from_u128(0x81071ad1_bcf4_4ee4_a598_93cc8954dc01);
/// Stable TSF language-profile GUID.
pub const GUID_YIVACY_PINYIN_PROFILE: GUID =
    GUID::from_u128(0xd2a68c89_6cc1_4cff_b287_3824632b346a);
/// Stable display-attribute GUID for the active pre-edit composition.
const GUID_YIVACY_COMPOSITION_ATTRIBUTE: GUID =
    GUID::from_u128(0x7b4f0ec9_7aa2_4f1e_9f6f_7d7c53a65e11);
/// Simplified Chinese language id.
pub const LANG_CHINESE_SIMPLIFIED: u16 = 0x0804;
/// Windows 8+ capability category: the TIP supplies an immersive input UI.
const GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT: GUID =
    GUID::from_u128(0x13a016df_560b_46cd_947a_4c3af1e0e35d);
/// Windows 8+ capability category: the TIP participates in the system tray input indicator.
const GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT: GUID =
    GUID::from_u128(0x25504fb4_7bab_4bc1_9c69_cf81890f0ef5);
/// Built-in profile requested from the backend for every document context.
const PROFILE_ID: &str = "pinyin";
const TF_E_ALREADY_EXISTS: i32 = 0x8004_0506u32 as i32;
const CTF_CLSID_PATH: &str = "Software\\Classes\\CLSID";
fn tsf_debug(message: &str) {
    debug::log_debug("TSF", message);
}
fn tsf_error(stage: &str, error: &windows::core::Error) {
    tsf_debug(&format!(
        "{stage} failed (HRESULT 0x{:08x})",
        error.code().0 as u32
    ));
}
fn tsf_result<T>(stage: &str, result: windows::core::Result<T>) -> windows::core::Result<T> {
    result.map_err(|e| {
        tsf_error(stage, &e);
        e
    })
}
static LIVE_COM_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
static CLIENT_SERIAL: AtomicU32 = AtomicU32::new(1);
/// Keeps the cross-process runtime supervisor mutex alive after the first
/// activation, preventing concurrent TSF hosts from starting duplicate
/// engine and UI processes.
static RUNTIME_MUTEX: OnceLock<isize> = OnceLock::new();
const MAX_CONTEXT_SESSIONS: usize = 128;

struct ObjectLifetime;

impl ObjectLifetime {
    fn new() -> Self {
        LIVE_COM_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ObjectLifetime {
    fn drop(&mut self) {
        let _ = LIVE_COM_OBJECTS.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
            Some(count.saturating_sub(1))
        });
    }
}

#[derive(Default)]
struct CompositionSlot {
    composition: Option<ITfComposition>,
}

#[implement(
    ITfTextInputProcessor,
    ITfKeyEventSink,
    ITfDisplayAttributeProvider,
    ITfThreadMgrEventSink
)]
struct TextService {
    _lifetime: ObjectLifetime,
    /// Session state shared with the wake window, so a candidate action can
    /// be applied on the thread that owns the contexts.
    state: Rc<SharedState>,
    notifier: RefCell<Option<ThreadNotifier>>,
}

impl core::ops::Deref for TextService {
    type Target = SharedState;

    fn deref(&self) -> &SharedState {
        &self.state
    }
}

/// Everything one text service owns on its TSF thread.
struct SharedState {
    self_weak: Weak<SharedState>,
    client_id: String,
    engine: RefCell<Option<EngineClient>>,
    generation: Cell<u64>,
    contexts: RefCell<HashMap<usize, ContextState>>,
    candidate_owner: Cell<Option<usize>>,
    candidate_visibility: Cell<CandidateVisibility>,
    thread_manager: RefCell<Option<ITfThreadMgr>>,
    thread_manager_event_cookie: Cell<Option<u32>>,
    thread_id: Cell<u32>,
    transport: RefCell<Option<CandidateTransport>>,
    context_serial: Cell<u32>,
    mode: Rc<LanguageBarState>,
    observed_mode_generation: Cell<u64>,
    language_bar: RefCell<Option<LanguageBarRegistration>>,
    /// True while this thread is inside one of our callbacks, so a message
    /// the host dispatches from inside a key callback cannot start a second
    /// edit session.
    busy: Cell<bool>,
}

/// Clears the busy flag when the callback that set it returns.
struct CallbackGuard<'a>(&'a Cell<bool>);

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

struct ContextState {
    _context: ITfContext,
    document_manager: Option<ITfDocumentMgr>,
    context_id: String,
    /// True while the backend holds a live session for this context.
    attached: bool,
    /// Last view reported by the backend.
    view: Option<SessionView>,
    /// Last viewport the candidate window reported for the view revision.
    ///
    /// The window owns the page and the highlight; this is only the cached
    /// copy the key path resolves numbered and Enter commits against.
    viewport: Option<CandidateViewport>,
    composition: Rc<RefCell<CompositionSlot>>,
}

impl ContextState {
    fn composing(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.composing)
    }
}

impl SharedState {
    fn client_id() -> String {
        format!(
            "{:x}{:x}",
            std::process::id(),
            CLIENT_SERIAL.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn reconcile_input_mode(&self) {
        let generation = self.mode.generation();
        if generation == self.observed_mode_generation.get() {
            return;
        }
        self.observed_mode_generation.set(generation);
        self.degrade_all();
        tsf_debug(&format!(
            "input mode changed to {}",
            match self.mode.mode() {
                InputMode::Chinese => "chinese",
                InputMode::English => "english",
            }
        ));
    }

    /// Reconciles cached context state with the backend.
    fn reconcile(&self) {
        self.reconcile_input_mode();
        let engine = self.engine.borrow();
        let Some(client) = engine.as_ref() else {
            return;
        };
        let health = client.health();
        if connection_changed(self.generation.get(), health.generation, health.connected) {
            if health.connected {
                tsf_debug(&format!(
                    "engine connection changed (generation {} -> {})",
                    self.generation.get(),
                    health.generation
                ));
            }
            self.degrade_all();
            self.generation.set(health.generation);
        }
    }

    /// Matches the reference behavior when the host terminates a TSF
    /// composition: a live backend composition keeps its candidate state;
    /// an ended view hides the surface immediately.
    fn on_composition_terminated(&self, key: usize) {
        let composing = self.composing(key);
        let is_owner = self.candidate_owner.get() == Some(key);
        if is_owner {
            let mut visibility = self.candidate_visibility.get();
            visibility.on_composition_terminated(composing);
            self.candidate_visibility.set(visibility);
        }
        if composing {
            return;
        }
        let revision = self.cached_revision(key);
        self.publish_ended_view(key, revision);
        self.detach_context(key);
        if is_owner {
            self.candidate_owner.set(None);
        }
        tsf_debug("host terminated an inactive composition; session detached");
    }

    /// Ends every live composition with its current pre-edit text and forgets
    /// the backend sessions, so the next key starts from a clean session.
    fn degrade_all(&self) {
        let live: Vec<usize> = self
            .contexts
            .borrow()
            .iter()
            .filter(|(_, state)| state.composing())
            .map(|(key, _)| *key)
            .collect();
        let owner = self
            .candidate_owner
            .get()
            .map(|key| (key, self.cached_revision(key)));
        for key in live {
            self.commit_preedit_literally(key);
        }
        for (_, state) in self.contexts.borrow_mut().iter_mut() {
            state.attached = false;
            state.view = None;
            state.viewport = None;
        }
        if let Some((key, revision)) = owner {
            self.publish_ended_view(key, revision);
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.on_service_focus_lost();
        self.candidate_visibility.set(visibility);
        self.candidate_owner.set(None);
    }

    /// Ends one TSF-owned composition by inserting its pending pre-edit verbatim.
    ///
    /// The edit session must reuse the existing composition. If the host has
    /// already terminated it, replaying the cached pre-edit at the caret can
    /// insert the same text a second time.
    fn commit_preedit_literally(&self, key: usize) {
        let prepared = {
            let contexts = self.contexts.borrow();
            let Some(state) = contexts.get(&key) else {
                return;
            };
            let Some(view) = state.view.as_ref() else {
                return;
            };
            if !view.composing {
                return;
            }
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                view.preedit_utf16.clone(),
                view.cursor_utf16,
            )
        };
        let (context, composition, preedit, cursor) = prepared;
        let update = literal_commit_view(preedit, cursor);
        if let Err(error) = edit_session::request_update(
            &context,
            self.thread_id.get(),
            &update,
            composition,
            true,
            self.self_weak.clone(),
            key,
        ) {
            tsf_error("degradation edit session", &error);
        }
    }

    /// Ends one live composition because the profile cannot accept a key.
    ///
    /// The pending pre-edit is inserted verbatim, so the document never loses
    /// what the user typed; the backend session is forgotten without a round
    /// trip; and the ended view is published so the candidate window
    /// disappears with the composition. The key itself stays with the host,
    /// which types the character it produced.
    fn end_composition_for_host(&self, key: usize) {
        if !self.composing(key) {
            return;
        }
        let revision = self.cached_revision(key);
        self.commit_preedit_literally(key);
        self.publish_ended_view(key, revision);
        self.forget_context(key);
        tsf_debug("key ended the composition; the host keeps the key");
    }

    /// Publishes the owning context's ended view so the candidate window
    /// hides with its composition.
    fn publish_ended_view(&self, key: usize, revision: u64) {
        let (context_id, is_owner) = {
            let contexts = self.contexts.borrow();
            let Some(state) = contexts.get(&key) else {
                return;
            };
            (
                state.context_id.clone(),
                self.candidate_owner.get() == Some(key),
            )
        };
        let Ok(mut snapshot) =
            candidate_snapshot(&ended_view(revision), &context_id, ScreenRect::default())
        else {
            return;
        };
        if is_owner {
            let mut visibility = self.candidate_visibility.get();
            snapshot.visible = visibility.on_view_update(false);
            self.candidate_visibility.set(visibility);
            self.send_candidate_snapshot(snapshot);
        }
    }

    fn send_candidate_snapshot(&self, snapshot: CandidateSnapshot) {
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_snapshot(snapshot);
        }
    }

    fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        let Some(key) = self.candidate_owner.get() else {
            return;
        };
        let matches_candidate_document = self
            .contexts
            .borrow()
            .get(&key)
            .and_then(|state| state.document_manager.as_ref())
            .zip(focus)
            .is_some_and(|(candidate, focused)| {
                Interface::as_raw(candidate) == Interface::as_raw(focused)
            });
        let mut visibility = self.candidate_visibility.get();
        visibility.on_document_focus(matches_candidate_document);
        self.candidate_visibility.set(visibility);
        if matches_candidate_document {
            return;
        }

        let revision = self.cached_revision(key);
        self.commit_preedit_literally(key);
        self.publish_ended_view(key, revision);
        self.detach_context(key);
        self.candidate_owner.set(None);
    }

    fn on_service_focus_lost(&self) {
        self.degrade_all();
    }

    /// Forgets one backend session without a round trip.
    ///
    /// `Attach` is idempotent and resets a context to an idle session, so the
    /// next key attaches a clean one and no request has to run on the key
    /// path just to end a composition.
    fn forget_context(&self, key: usize) {
        if let Some(state) = self.contexts.borrow_mut().get_mut(&key) {
            state.attached = false;
            state.view = None;
            state.viewport = None;
        }
    }

    /// Cached policy state for one context.
    ///
    /// The page and the highlight come from the viewport the window reported.
    /// While that report is still arriving for a new revision, the engine's
    /// full candidate list is the fallback, so navigation keys stay claimed
    /// and a numbered key still resolves.
    fn key_state(&self, key: usize) -> CompositionState {
        self.contexts
            .borrow()
            .get(&key)
            .map_or(CompositionState::default(), |state| {
                let composing = state.composing();
                let view = state.view.as_ref();
                let viewport = state
                    .viewport
                    .as_ref()
                    .filter(|viewport| view.is_some_and(|view| view.revision == viewport.revision));
                match viewport {
                    Some(viewport) => CompositionState {
                        composing,
                        page_ordinals: u16::try_from(viewport.visible_ids.len())
                            .unwrap_or(u16::MAX),
                        selected_ordinal: viewport
                            .selected_id
                            .and_then(|selected| {
                                viewport.visible_ids.iter().position(|id| *id == selected)
                            })
                            .map_or(0, |index| u16::try_from(index + 1).unwrap_or(u16::MAX)),
                    },
                    None => CompositionState {
                        composing,
                        page_ordinals: view.map_or(0, |view| {
                            u16::try_from(view.candidates.len()).unwrap_or(u16::MAX)
                        }),
                        selected_ordinal: 0,
                    },
                }
            })
    }

    /// Resolves one numbered candidate against the page the window shows.
    fn candidate_id_at_ordinal(&self, key: usize, ordinal: u16) -> Option<u32> {
        self.contexts.borrow().get(&key).and_then(|state| {
            let index = usize::from(ordinal).checked_sub(1)?;
            let view = state.view.as_ref()?;
            let viewport = state
                .viewport
                .as_ref()
                .filter(|viewport| view.revision == viewport.revision);
            match viewport {
                Some(viewport) => viewport.visible_ids.get(index).copied(),
                None => view.candidates.get(index).map(|candidate| candidate.id),
            }
        })
    }

    /// Applies one claimed host key.
    fn apply_host_action(&self, context: &ITfContext, key: usize, action: TsfAction) -> bool {
        let engine_action = match action {
            // Navigation belongs to the window, which owns the page breaks and
            // the highlight; the bridge only forwards the direction.
            TsfAction::Navigate { nav } => {
                self.forward_intent(key, nav);
                return true;
            }
            TsfAction::CommitCandidate { ordinal } => {
                let Some(candidate_id) = self.candidate_id_at_ordinal(key, ordinal) else {
                    // The page no longer numbers that candidate, so the key
                    // is one the profile cannot accept after all.
                    self.end_composition_for_host(key);
                    return false;
                };
                EngineAction::CommitCandidateId { candidate_id }
            }
            TsfAction::Key(stroke) => EngineAction::Key(stroke),
            TsfAction::Backspace => EngineAction::Backspace,
            TsfAction::Delete => EngineAction::Delete,
            TsfAction::Commit => EngineAction::Commit,
            TsfAction::Cancel => EngineAction::Cancel,
        };
        self.handle_action(context, key, engine_action)
    }

    /// Pushes one navigation intent to the candidate window.
    fn forward_intent(&self, key: usize, nav: CandidateNav) {
        let target = self.contexts.borrow().get(&key).map(|state| {
            (
                state.context_id.clone(),
                state.view.as_ref().map_or(0, |view| view.revision),
            )
        });
        let Some((context_id, revision)) = target else {
            return;
        };
        if revision == 0 {
            return;
        }
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_intent(CandidateIntent::new(context_id, revision, nav));
        }
    }

    /// Drops one backend session and clears the cached view.
    fn detach_context(&self, key: usize) {
        let context_id = self
            .contexts
            .borrow()
            .get(&key)
            .filter(|state| state.attached)
            .map(|state| state.context_id.clone());
        if let Some(context_id) = context_id {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request(&EngineRequest::Detach(DetachRequest { context_id }));
            }
        }
        if let Some(state) = self.contexts.borrow_mut().get_mut(&key) {
            state.attached = false;
            state.view = None;
        }
    }

    /// Returns the backend context id, attaching a session on first use.
    fn attach_context(&self, context: &ITfContext, key: usize) -> Option<String> {
        if let Some(state) = self.contexts.borrow().get(&key) {
            if state.attached {
                return Some(state.context_id.clone());
            }
        }
        let context_id = match self.ensure_context(context, key) {
            Some(context_id) => context_id,
            None => return None,
        };
        let response = {
            let engine = self.engine.borrow();
            let client = engine.as_ref()?;
            client.request(&EngineRequest::Attach(AttachRequest {
                context_id: context_id.clone(),
                profile_id: PROFILE_ID.to_owned(),
            }))
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                self.store_view(key, update.view);
                Some(context_id)
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("attach rejected ({})", error.code));
                None
            }
            Ok(_) => None,
            Err(error) => {
                tsf_debug(&format!("attach failed: {error}"));
                None
            }
        }
    }

    /// Inserts a pristine context entry when the context is new.
    fn ensure_context(&self, context: &ITfContext, key: usize) -> Option<String> {
        let mut contexts = self.contexts.borrow_mut();
        if let Some(state) = contexts.get(&key) {
            return Some(state.context_id.clone());
        }
        if contexts.len() >= MAX_CONTEXT_SESSIONS {
            return None;
        }
        let serial = self.context_serial.get().wrapping_add(1);
        self.context_serial.set(serial);
        let state = ContextState {
            _context: context.clone(),
            document_manager: unsafe { context.GetDocumentMgr() }.ok(),
            context_id: format!("{}-{:08x}", self.client_id, serial),
            attached: false,
            view: None,
            viewport: None,
            composition: Rc::new(RefCell::new(CompositionSlot::default())),
        };
        let context_id = state.context_id.clone();
        contexts.insert(key, state);
        Some(context_id)
    }

    fn store_view(&self, key: usize, view: SessionView) {
        if let Some(state) = self.contexts.borrow_mut().get_mut(&key) {
            state.attached = true;
            state.view = Some(view);
        }
    }

    fn cached_revision(&self, key: usize) -> u64 {
        self.contexts
            .borrow()
            .get(&key)
            .and_then(|state| state.view.as_ref())
            .map(|view| view.revision)
            .unwrap_or(0)
    }

    fn composing(&self, key: usize) -> bool {
        self.contexts
            .borrow()
            .get(&key)
            .is_some_and(ContextState::composing)
    }

    /// Sends one input action and applies the resulting view.
    fn handle_action(&self, context: &ITfContext, key: usize, action: EngineAction) -> bool {
        let Some(context_id) = self.attach_context(context, key) else {
            return false;
        };
        let revision = self.cached_revision(key);
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return false;
            };
            client.request(&EngineRequest::Input(InputRequest {
                context_id,
                revision,
                action,
            }))
        };
        match response {
            Ok(EngineResponse::Update(update)) => self.apply_view(key, update.view),
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("input rejected ({})", error.code));
                false
            }
            Ok(_) => false,
            Err(error) => {
                tsf_debug(&format!("input failed: {error}"));
                false
            }
        }
    }

    /// Applies one backend view to the host composition and the candidate window.
    fn apply_view(&self, key: usize, view: SessionView) -> bool {
        let prepared = {
            let contexts = self.contexts.borrow();
            let Some(state) = contexts.get(&key) else {
                return false;
            };
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                state.context_id.clone(),
            )
        };
        let (context, composition, context_id) = prepared;
        let anchor = match edit_session::request_update(
            &context,
            self.thread_id.get(),
            &view,
            composition,
            false,
            self.self_weak.clone(),
            key,
        ) {
            Ok(anchor) => anchor,
            Err(error) => {
                tsf_error("RequestEditSession", &error);
                let revision = view.revision;
                self.store_view(key, view);
                self.commit_preedit_literally(key);
                self.publish_ended_view(key, revision);
                self.detach_context(key);
                return false;
            }
        };
        let anchor = ScreenRect {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        let composing = view.composing;
        let snapshot = candidate_snapshot(&view, &context_id, anchor).ok();
        self.store_view(key, view);
        if let Some(mut snapshot) = snapshot {
            let mut visibility = self.candidate_visibility.get();
            snapshot.visible = visibility.on_view_update(composing);
            self.candidate_visibility.set(visibility);
            self.candidate_owner.set(Some(key));
            self.send_candidate_snapshot(snapshot);
            if !composing && self.candidate_owner.get() == Some(key) {
                self.candidate_owner.set(None);
            }
        }
        true
    }

    /// Applies candidate-window actions on the TSF thread that owns the
    /// composition, so the host document is only touched from its own thread.
    ///
    /// Runs both from the key callbacks and from the wake window, so a click
    /// lands immediately instead of waiting for the next key press.
    fn apply_pending_candidate_actions(&self) {
        let (actions, viewports) = {
            let transport = self.transport.borrow();
            match transport.as_ref() {
                Some(transport) => (transport.drain_actions(), transport.drain_viewports()),
                None => (Vec::new(), Vec::new()),
            }
        };
        for action in actions {
            self.apply_candidate_action(action);
        }
        for viewport in viewports {
            self.apply_viewport(viewport);
        }
    }

    /// Caches the viewport the window reported for the revision on screen.
    ///
    /// A viewport for an older revision is dropped: the window reports the
    /// page it shows, and only that page can resolve a key.
    fn apply_viewport(&self, viewport: CandidateViewport) {
        let mut contexts = self.contexts.borrow_mut();
        let Some(state) = contexts
            .values_mut()
            .find(|state| state.context_id == viewport.context_id)
        else {
            return;
        };
        if state
            .view
            .as_ref()
            .is_some_and(|view| view.revision == viewport.revision)
        {
            state.viewport = Some(viewport);
        }
    }

    /// Marks this thread as inside one of our callbacks.
    fn enter_callback(&self) -> CallbackGuard<'_> {
        self.busy.set(true);
        CallbackGuard(&self.busy)
    }

    /// Applies queued candidate actions for the wake window.
    ///
    /// Work is skipped while this thread is already inside a callback: a
    /// message the host dispatches from inside a key callback must not start
    /// a second edit session. Those actions stay queued for the next drain.
    fn apply_woken_candidate_actions(&self) {
        if self.busy.replace(true) {
            return;
        }
        let _busy = CallbackGuard(&self.busy);
        self.apply_pending_candidate_actions();
    }

    fn apply_candidate_action(&self, action: CandidateAction) {
        let (context_id, revision, engine_action) = match action {
            CandidateAction::Select {
                context_id,
                revision,
                candidate_id,
            } => (
                context_id,
                revision,
                EngineAction::CommitCandidateId { candidate_id },
            ),
            CandidateAction::Cancel {
                context_id,
                revision,
            } => (context_id, revision, EngineAction::Cancel),
        };
        // The action names the revision the window rendered, so it applies
        // only while that revision is still the one this context shows. A
        // click that lost the race with a key event arrives after the
        // composition is gone and would otherwise revive it.
        let key = self.contexts.borrow().iter().find_map(|(key, state)| {
            let current = state.attached
                && state
                    .view
                    .as_ref()
                    .is_some_and(|view| view.revision == revision && view.composing);
            (state.context_id == context_id && current).then_some(*key)
        });
        let Some(key) = key else {
            tsf_debug("candidate action dropped; the context no longer shows it");
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            client.request(&EngineRequest::Input(InputRequest {
                context_id,
                revision,
                action: engine_action,
            }))
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                let _ = self.apply_view(key, update.view);
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("candidate action rejected ({})", error.code));
            }
            Ok(_) => {}
            Err(EngineClientError::NotConnected) => {}
            Err(error) => tsf_debug(&format!("candidate action failed: {error}")),
        }
    }

    /// Drops every backend session and takes the candidate surface off
    /// screen, so a stopped text service cannot leave a window behind.
    fn detach_all(&self) {
        let keys: Vec<usize> = self.contexts.borrow().keys().copied().collect();
        let owner = self
            .candidate_owner
            .get()
            .map(|key| (key, self.cached_revision(key)));
        for key in keys {
            self.detach_context(key);
        }
        if let Some((key, revision)) = owner {
            self.publish_ended_view(key, revision);
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.hide();
        self.candidate_visibility.set(visibility);
        self.candidate_owner.set(None);
    }

    fn install_language_bar(
        &self,
        manager: &ITfThreadMgr,
        thread_id: u32,
    ) -> windows::core::Result<()> {
        let compartment_manager: ITfCompartmentMgr = manager.cast()?;
        let compartment = unsafe {
            compartment_manager.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)?
        };
        self.mode.reset(thread_id, compartment);
        let button: ITfLangBarItemButton = LanguageBarItem {
            state: Rc::clone(&self.mode),
        }
        .into();
        let item: ITfLangBarItem = button.cast()?;
        let manager: ITfLangBarItemMgr = manager.cast()?;
        unsafe { manager.AddItem(&item)? };
        unsafe { item.Show(true.into())? };
        tsf_debug("language bar item registered");
        self.language_bar
            .borrow_mut()
            .replace(LanguageBarRegistration { manager, item });
        Ok(())
    }

    fn remove_language_bar(&self) {
        if let Some(registration) = self.language_bar.borrow_mut().take() {
            if let Err(error) = unsafe { registration.manager.RemoveItem(&registration.item) } {
                tsf_error("language bar RemoveItem", &error);
            }
        }
        self.mode.clear();
    }

    /// True while a greeted backend connection is published.
    fn engine_connected(&self) -> bool {
        self.engine
            .borrow()
            .as_ref()
            .is_some_and(|client| client.health().connected)
    }
}

fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    _lparam: windows::Win32::Foundation::LPARAM,
) -> TsfKeyEvent {
    let virtual_key = u16::try_from(wparam.0).unwrap_or_default();
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    // The low-order bit of VK_CAPITAL is the toggle state, not the key state.
    let capital = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
    // The event reports the character the key actually types: only a
    // lowercase letter is a code character, and CapsLock alone decides
    // whether a letter starts a composition at all.
    let unicode = letter_from_virtual_key(virtual_key, shift, capital)
        .or_else(|| ascii_from_virtual_key(virtual_key));
    let mut modifiers = 0u16;
    if shift {
        modifiers |= KeyModifiers::SHIFT;
    }
    if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if unsafe { GetKeyState(VK_LWIN.0 as i32) } < 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    TsfKeyEvent {
        virtual_key,
        unicode,
        modifiers: KeyModifiers(modifiers),
        caps_lock: capital,
        timestamp_ms: 0,
    }
}

#[cfg(test)]
mod tests {
    include!("../tests.rs");
    yivacy_tests!(windows_tsf);
}
