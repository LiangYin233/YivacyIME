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

#[path = "../language_bar.rs"]
mod language_bar;
use super::bridge::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, literal_commit_view, route_for_mode, CandidateDebounce,
    CandidateNavigation, CandidateVisibility, CompositionState, InputMode, KeyRoute, TsfAction,
    TsfKeyEvent, CANDIDATE_REFRESH_DEBOUNCE_MS,
};
use super::debug;
use super::engine_client::{EngineClient, EngineClientError};
use super::notify::{ThreadNotifier, ThreadWaker};
use super::transport::CandidateTransport;
use language_bar::{LanguageBarItem, LanguageBarRegistration, LanguageBarState};
use std::cell::{Cell, RefCell};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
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
    GetFocus, GetKeyState, MapVirtualKeyW, HKL, MAPVK_VK_TO_VSC, VK_CAPITAL, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_SHIFT,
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
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_KEYDOWN, WM_KEYUP};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, AttachRequest, EditAction, EditRequest,
    EngineAction, EngineRequest, EngineResponse, HelloRequest, InputRequest, KeyModifiers,
    RevisionRequest, SessionView, ENGINE_PIPE_NAME,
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
/// Built-in profile requested from the backend for the active document.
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
    /// be applied on the thread that owns the active context.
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
    active_context: RefCell<Option<ContextState>>,
    candidate_revision: Cell<u64>,
    candidate_visibility: Cell<CandidateVisibility>,
    debounce_waker: Cell<Option<ThreadWaker>>,
    thread_manager: RefCell<Option<ITfThreadMgr>>,
    thread_manager_event_cookie: Cell<Option<u32>>,
    thread_id: Cell<u32>,
    transport: RefCell<Option<CandidateTransport>>,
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
    key: usize,
    _context: ITfContext,
    document_manager: Option<ITfDocumentMgr>,
    /// Monotonic candidate-window revision, independent of the engine
    /// session's per-attach revision.
    candidate_revision: u64,
    /// True while the backend holds a live session for this context.
    attached: bool,
    /// Last view reported by the backend.
    view: Option<SessionView>,
    /// Last viewport the candidate window reported for the view revision.
    ///
    /// The window owns the page and the highlight; this is only the cached
    /// copy the key path resolves numbered and Enter commits against.
    viewport: Option<CandidateViewport>,
    navigation: CandidateNavigation,
    candidate_refresh: CandidateDebounce,
    composition: Rc<RefCell<CompositionSlot>>,
}

impl ContextState {
    fn composing(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.composing)
    }
}

impl SharedState {
    fn set_debounce_waker(&self, waker: Option<ThreadWaker>) {
        self.debounce_waker.set(waker);
    }

    fn cancel_candidate_refresh(&self, key: usize) {
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.candidate_refresh.cancel();
        }
        if let Some(waker) = self.debounce_waker.get() {
            waker.cancel_debounce_timer();
        }
    }

    fn client_id() -> String {
        format!(
            "{:x}{:x}",
            std::process::id(),
            CLIENT_SERIAL.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn is_active_context(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key)
    }

    fn next_candidate_revision(&self) -> u64 {
        let revision = self.candidate_revision.get().saturating_add(1);
        self.candidate_revision.set(revision);
        revision
    }

    fn reconcile_input_mode(&self) {
        let generation = self.mode.generation();
        if generation == self.observed_mode_generation.get() {
            return;
        }
        self.observed_mode_generation.set(generation);
        self.degrade_all(false);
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
        let expired = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.navigation.expired());
        if expired {
            self.degrade_all(false);
        }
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
            self.degrade_all(false);
            self.generation.set(health.generation);
        }
    }

    /// Matches the reference behavior when the host terminates a TSF
    /// composition: a live backend composition keeps its candidate state;
    /// an ended view hides the surface immediately.
    fn on_composition_terminated(&self, key: usize) {
        if !self.is_active_context(key) {
            return;
        }
        let composing = self.composing(key);
        let mut visibility = self.candidate_visibility.get();
        visibility.on_composition_terminated(composing);
        self.candidate_visibility.set(visibility);
        if composing {
            return;
        }
        self.publish_ended_view(key);
        self.detach_context(key);
        tsf_debug("host terminated an inactive composition; session detached");
    }

    /// Ends every live composition with its current pre-edit text and forgets
    /// the backend sessions, so the next key starts from a clean session.
    fn degrade_all(&self, clear_context: bool) {
        let key = self.active_context.borrow().as_ref().map(|state| state.key);
        if let Some(key) = key {
            if self.composing(key) {
                self.commit_preedit_literally(key);
            }
            self.publish_ended_view(key);
            self.detach_context(key);
            if clear_context {
                self.active_context.borrow_mut().take();
            }
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.on_service_focus_lost();
        self.candidate_visibility.set(visibility);
    }

    /// Ends one TSF-owned composition by inserting its pending pre-edit verbatim.
    ///
    /// The edit session must reuse the existing composition. If the host has
    /// already terminated it, replaying the cached pre-edit at the caret can
    /// insert the same text a second time.
    fn commit_preedit_literally(&self, key: usize) {
        let prepared = {
            let mut active = self.active_context.borrow_mut();
            let Some(state) = active.as_mut().filter(|state| state.key == key) else {
                return;
            };
            let Some(view) = state.view.as_ref() else {
                return;
            };
            if !view.composing {
                return;
            }
            let mut preedit = view.preedit_utf16.clone();
            state.navigation.append_fallback_text(&mut preedit);
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                preedit,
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
        self.commit_preedit_literally(key);
        self.publish_ended_view(key);
        self.forget_context(key);
        tsf_debug("key ended the composition; the host keeps the key");
    }

    /// Publishes the owning context's ended view so the candidate window
    /// hides with its composition.
    fn publish_ended_view(&self, key: usize) {
        let revision = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return;
            };
            state.candidate_revision
        };
        let Ok(mut snapshot) =
            candidate_snapshot(&ended_view(revision), revision, ScreenRect::default())
        else {
            return;
        };
        let mut visibility = self.candidate_visibility.get();
        snapshot.visible = visibility.on_view_update(false);
        self.candidate_visibility.set(visibility);
        self.send_candidate_snapshot(snapshot);
    }

    fn send_candidate_snapshot(&self, snapshot: CandidateSnapshot) {
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_snapshot(snapshot);
        }
    }

    fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        let active =
            self.active_context.borrow().as_ref().map(|state| {
                (
                    state.key,
                    state.document_manager.as_ref().zip(focus).is_some_and(
                        |(candidate, focused)| {
                            Interface::as_raw(candidate) == Interface::as_raw(focused)
                        },
                    ),
                )
            });
        let matches_active_document = active.is_some_and(|(_, matches)| matches);
        let mut visibility = self.candidate_visibility.get();
        visibility.on_document_focus(matches_active_document);
        self.candidate_visibility.set(visibility);
        if let Some((key, false)) = active {
            self.degrade_all(true);
            tsf_debug(&format!("document focus left active context {key:#x}"));
        }
    }

    fn on_service_focus_lost(&self) {
        self.degrade_all(true);
    }

    /// Forgets one backend session without a round trip.
    ///
    /// `Attach` is idempotent and resets a context to an idle session, so the
    /// next key attaches a clean one and no request has to run on the key
    /// path just to end a composition.
    fn forget_context(&self, key: usize) {
        self.cancel_candidate_refresh(key);
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = false;
            state.view = None;
            state.viewport = None;
            state.navigation.clear();
        }
    }

    /// Cached policy state for one context.
    ///
    /// The page and the highlight come from the viewport the window reported.
    /// While that report is still arriving for a new revision, the engine's
    /// full candidate list is the fallback, so navigation keys stay claimed
    /// and a numbered key still resolves.
    fn key_state(&self, key: usize) -> CompositionState {
        let active = self.active_context.borrow();
        let Some(state) = active.as_ref().filter(|state| state.key == key) else {
            return CompositionState::default();
        };
        state
            .view
            .as_ref()
            .map_or_else(CompositionState::default, |view| {
                state
                    .navigation
                    .key_state(view, state.candidate_revision, state.viewport.as_ref())
            })
    }

    /// Resolves one numbered candidate against the page the window shows.
    fn candidate_id_at_ordinal(&self, key: usize, ordinal: u16) -> Option<u32> {
        let active = self.active_context.borrow();
        let state = active.as_ref().filter(|state| state.key == key)?;
        state.navigation.candidate_id(
            state.view.as_ref()?,
            state.candidate_revision,
            state.viewport.as_ref(),
            ordinal,
        )
    }

    /// Applies one claimed host key.
    fn apply_host_action(&self, context: &ITfContext, key: usize, action: TsfAction) -> bool {
        if self.candidate_refresh_pending(key)
            && matches!(action, TsfAction::Commit | TsfAction::CommitCandidate { .. })
        {
            // Keep the previous rows visible for reference, but never commit
            // a candidate that belongs to the composition before the latest edit.
            return true;
        }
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
            TsfAction::Key(stroke) => {
                return self.handle_edit_action(context, key, EditAction::Key(stroke));
            }
            TsfAction::Backspace => {
                return self.handle_edit_action(context, key, EditAction::Backspace);
            }
            TsfAction::Delete => return self.handle_edit_action(context, key, EditAction::Delete),
            TsfAction::Commit => EngineAction::Commit,
            TsfAction::Cancel => {
                self.cancel_candidate_refresh(key);
                EngineAction::Cancel
            }
        };
        self.handle_action(context, key, engine_action)
    }

    fn candidate_refresh_pending(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(|state| state.candidate_refresh.pending())
    }

    fn handle_edit_action(&self, context: &ITfContext, key: usize, action: EditAction) -> bool {
        if !self.attach_context(context, key) {
            return false;
        }
        let revision = self.engine_revision(key);
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return false;
            };
            client.request(&EngineRequest::Edit(EditRequest { revision, action }))
        };
        match response {
            Ok(EngineResponse::Update(update)) => self.apply_view(key, update.view),
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("composition edit rejected ({})", error.code));
                false
            }
            Ok(_) => false,
            Err(error) => {
                tsf_debug(&format!("composition edit failed: {error}"));
                false
            }
        }
    }

    /// Pushes one navigation intent to the candidate window.
    fn forward_intent(&self, key: usize, nav: CandidateNav) {
        let (revision, navigation_id) = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return;
            };
            if state.view.is_none() {
                return;
            }
            let Some(navigation_id) = state.navigation.navigation_id.checked_add(1) else {
                return;
            };
            (state.candidate_revision, navigation_id)
        };
        if revision == 0 {
            return;
        }
        if let Some(transport) = self.transport.borrow().as_ref() {
            if transport.send_intent(CandidateIntent::new(revision, navigation_id, nav)) {
                if let Some(state) = self
                    .active_context
                    .borrow_mut()
                    .as_mut()
                    .filter(|state| state.key == key)
                {
                    state.viewport = None;
                    state.navigation.begin(navigation_id);
                }
            }
        }
    }

    /// Drops one backend session and clears the cached view.
    fn detach_context(&self, key: usize) {
        self.cancel_candidate_refresh(key);
        let attached = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.attached);
        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request(&EngineRequest::Detach);
            }
        }
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = false;
            state.view = None;
            state.viewport = None;
            state.navigation.clear();
        }
    }

    /// Attaches the one engine session on first use.
    fn attach_context(&self, context: &ITfContext, key: usize) -> bool {
        self.ensure_context(context, key);
        if self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.attached)
        {
            return true;
        }
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return false;
            };
            client.request(&EngineRequest::Attach(AttachRequest {
                profile_id: PROFILE_ID.to_owned(),
            }))
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                self.store_view(key, update.view);
                true
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("attach rejected ({})", error.code));
                false
            }
            Ok(_) => false,
            Err(error) => {
                tsf_debug(&format!("attach failed: {error}"));
                false
            }
        }
    }

    /// Replaces the prior TSF context before lazily activating a new one.
    fn ensure_context(&self, context: &ITfContext, key: usize) {
        if self.is_active_context(key) {
            return;
        }
        if self.active_context.borrow().is_some() {
            self.degrade_all(true);
        }
        let state = ContextState {
            key,
            _context: context.clone(),
            document_manager: unsafe { context.GetDocumentMgr() }.ok(),
            candidate_revision: self.next_candidate_revision(),
            attached: false,
            view: None,
            viewport: None,
            navigation: CandidateNavigation::default(),
            candidate_refresh: CandidateDebounce::default(),
            composition: Rc::new(RefCell::new(CompositionSlot::default())),
        };
        self.active_context.borrow_mut().replace(state);
    }

    fn store_view(&self, key: usize, view: SessionView) {
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = true;
            state.view = Some(view);
            state.viewport = None;
            state.navigation.reset_view();
        }
    }

    fn engine_revision(&self, key: usize) -> u64 {
        self.active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| state.view.as_ref())
            .map(|view| view.revision)
            .unwrap_or(0)
    }

    fn composing(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(ContextState::composing)
    }

    /// Sends one input action and applies the resulting view.
    fn handle_action(&self, context: &ITfContext, key: usize, action: EngineAction) -> bool {
        if !self.attach_context(context, key) {
            return false;
        }
        let revision = self.engine_revision(key);
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return false;
            };
            client.request(&EngineRequest::Input(InputRequest { revision, action }))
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
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return false;
            };
            (state._context.clone(), Rc::clone(&state.composition))
        };
        let (context, composition) = prepared;
        let candidate_revision = self.next_candidate_revision();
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
                self.store_view(key, view);
                if let Some(state) = self
                    .active_context
                    .borrow_mut()
                    .as_mut()
                    .filter(|state| state.key == key)
                {
                    state.candidate_revision = candidate_revision;
                }
                self.commit_preedit_literally(key);
                self.publish_ended_view(key);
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
        let candidate_refresh_pending = composing && !view.candidates_selectable;
        let engine_revision = view.revision;
        let snapshot = candidate_snapshot(&view, candidate_revision, anchor).ok();
        self.store_view(key, view);
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.candidate_revision = candidate_revision;
            if candidate_refresh_pending {
                state
                    .candidate_refresh
                    .schedule(engine_revision, Instant::now());
            } else {
                state.candidate_refresh.cancel();
            }
        }
        if let Some(waker) = self.debounce_waker.get() {
            if candidate_refresh_pending {
                if !waker.arm_debounce_timer(CANDIDATE_REFRESH_DEBOUNCE_MS) {
                    tsf_debug("candidate debounce timer could not be armed");
                }
            } else {
                waker.cancel_debounce_timer();
            }
        }
        if let Some(mut snapshot) = snapshot {
            let mut visibility = self.candidate_visibility.get();
            snapshot.visible = visibility.on_view_update(composing);
            self.candidate_visibility.set(visibility);
            self.send_candidate_snapshot(snapshot);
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
        self.apply_deferred_keys();
        self.apply_debounced_candidate_refresh();
    }

    fn apply_debounced_candidate_refresh(&self) {
        let now = Instant::now();
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let view = state.view.as_ref()?;
                let deadline = state
                    .candidate_refresh
                    .due_deadline(view.revision, now)?;
                (state.attached && view.composing).then_some((state.key, view.revision, deadline))
            })
        };
        let Some((key, revision, deadline)) = target else {
            return;
        };
        let response = self.engine.borrow().as_ref().map(|client| {
            client.request(&EngineRequest::RefreshCandidates(RevisionRequest { revision }))
        });
        let Some(response) = response else {
            self.degrade_all(false);
            return;
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                let still_current = self.active_context.borrow().as_ref().is_some_and(|state| {
                    state.key == key
                        && state.candidate_refresh.matches(revision, deadline)
                        && state.view.as_ref().is_some_and(|view| view.revision == revision)
                });
                if still_current
                    && update.view.candidates_selectable
                    && update.view.revision > revision
                {
                    let _ = self.apply_view(key, update.view);
                } else if still_current {
                    tsf_debug("candidate refresh response did not match the pending revision");
                    self.degrade_all(false);
                }
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("candidate refresh rejected ({})", error.code));
                self.degrade_all(false);
            }
            Ok(_) => {
                tsf_debug("candidate refresh returned an unexpected response");
                self.degrade_all(false);
            }
            Err(error) => {
                tsf_debug(&format!("candidate refresh failed: {error}"));
                self.degrade_all(false);
            }
        }
    }

    /// Caches the viewport the window reported for the revision on screen.
    ///
    /// A viewport for an older revision is dropped: the window reports the
    /// page it shows, and only that page can resolve a key.
    fn apply_viewport(&self, viewport: CandidateViewport) {
        if let Some(state) = self.active_context.borrow_mut().as_mut() {
            if state.candidate_revision == viewport.revision
                && state.view.is_some()
                && state.navigation.acknowledge(viewport.navigation_id)
            {
                state.viewport = Some(viewport);
            }
        }
    }

    fn navigation_pending(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.navigation.pending())
    }

    fn apply_host_key(&self, context: &ITfContext, key: usize, event: TsfKeyEvent) -> bool {
        if self.navigation_pending(key) {
            let queued = self
                .active_context
                .borrow_mut()
                .as_mut()
                .is_some_and(|state| state.navigation.push(event));
            if queued {
                return true;
            }
            self.degrade_all(false);
        }
        match route_for_mode(self.mode.mode(), event, self.key_state(key)) {
            KeyRoute::PassThrough => false,
            KeyRoute::Drop => true,
            KeyRoute::ToggleMode => {
                if let Err(error) = self.mode.toggle() {
                    tsf_error("Shift input mode toggle", &error);
                } else {
                    self.reconcile_input_mode();
                }
                true
            }
            KeyRoute::EndComposition => {
                self.end_composition_for_host(key);
                false
            }
            KeyRoute::Action(action) => self.apply_host_action(context, key, action),
        }
    }

    fn apply_deferred_keys(&self) {
        let prepared = {
            let mut active = self.active_context.borrow_mut();
            active.as_mut().map(|state| {
                (
                    state._context.clone(),
                    state.key,
                    state.navigation.take_ready_keys(),
                )
            })
        };
        let Some((context, key, events)) = prepared else {
            return;
        };
        for event in events {
            if !self.is_active_context(key) {
                break;
            }
            if !self.apply_host_key(&context, key, event) {
                // A deferred digit may fall outside the newly reported page; its
                // host text must be inserted here because the key was already claimed.
                let text = event
                    .unicode
                    .or_else(|| ascii_from_virtual_key(event.virtual_key))
                    .filter(|ch| !ch.is_control());
                if let Some(ch) = text {
                    let update = literal_commit_view(ch.encode_utf16(&mut [0; 2]).to_vec(), 0);
                    let composition = self
                        .active_context
                        .borrow()
                        .as_ref()
                        .map(|state| Rc::clone(&state.composition));
                    if let Some(composition) = composition {
                        if let Err(error) = edit_session::request_update(
                            &context,
                            self.thread_id.get(),
                            &update,
                            composition,
                            false,
                            self.self_weak.clone(),
                            key,
                        ) {
                            tsf_error("deferred host text", &error);
                        }
                    }
                } else if event.virtual_key != 0 {
                    // These keys now belong to the host (for example Backspace
                    // after a deferred Enter commit). Dispatch on this thread's
                    // focused control in order, before replaying the next key.
                    let window = unsafe { GetFocus() };
                    if !window.is_invalid() {
                        let scan = unsafe {
                            MapVirtualKeyW(u32::from(event.virtual_key), MAPVK_VK_TO_VSC)
                        };
                        let extended = u32::from((0x21..=0x2e).contains(&event.virtual_key)) << 24;
                        let data = 1 | (scan << 16) | extended;
                        let wparam =
                            windows::Win32::Foundation::WPARAM(usize::from(event.virtual_key));
                        // SAFETY: GetFocus identifies a control owned by this TSF
                        // thread; the messages carry only integer key parameters.
                        unsafe {
                            SendMessageW(
                                window,
                                WM_KEYDOWN,
                                Some(wparam),
                                Some(windows::Win32::Foundation::LPARAM(data as isize)),
                            );
                            SendMessageW(
                                window,
                                WM_KEYUP,
                                Some(wparam),
                                Some(windows::Win32::Foundation::LPARAM(
                                    (data | 0xc000_0000) as isize,
                                )),
                            );
                        }
                    }
                }
            }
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
        let is_select = matches!(&action, CandidateAction::Select { .. });
        let (revision, engine_action) = match action {
            CandidateAction::Select {
                revision,
                candidate_id,
            } => (revision, EngineAction::CommitCandidateId { candidate_id }),
            CandidateAction::Cancel { revision } => (revision, EngineAction::Cancel),
        };
        // The action names the candidate snapshot the window rendered. Its
        // revision must still be current, even though only one context exists:
        // UI messages can arrive after a later key has replaced the view.
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let current = state.attached
                    && state.candidate_revision == revision
                    && state.view.as_ref().is_some_and(|view| {
                        view.composing && (!is_select || view.candidates_selectable)
                    });
                current.then(|| (state.key, state.view.as_ref().map(|view| view.revision)))
            })
        };
        let Some((key, Some(engine_revision))) = target else {
            tsf_debug("candidate action dropped; the active view has changed");
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            client.request(&EngineRequest::Input(InputRequest {
                revision: engine_revision,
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
        self.degrade_all(true);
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
