mod candidate_ui;
mod com_server;
mod display_attributes;
mod edit_session;
mod input_context;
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
    letter_from_virtual_key, literal_commit_view, CandidateNavigation, CandidateRefresh,
    CandidateVisibility, InputMode, TsfKeyEvent,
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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::thread;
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
    GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, HKL, VK_CAPITAL, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, IEnumTfDisplayAttributeInfo,
    IEnumTfDisplayAttributeInfo_Impl, ITfCategoryMgr, ITfCompartmentMgr, ITfComposition,
    ITfContext, ITfContextComposition, ITfContextView, ITfDisplayAttributeInfo,
    ITfDisplayAttributeInfo_Impl, ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl,
    ITfDocumentMgr, ITfEditSession, ITfEditSession_Impl, ITfInputProcessorProfileMgr,
    ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton,
    ITfLangBarItemMgr, ITfProperty, ITfRange, ITfSource, ITfTextInputProcessor_Impl,
    ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadMgr, ITfThreadMgrEventSink,
    ITfThreadMgrEventSink_Impl, TfLayoutCode, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    GUID_PROP_ATTRIBUTE, GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_COMLESS, GUID_TFCAT_TIPCAP_DUALMODE, GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_SECUREMODE, GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD,
    TF_AE_NONE, TF_ANCHOR_END, TF_ANCHOR_START, TF_CT_COLORREF, TF_DA_COLOR, TF_DA_COLOR_0,
    TF_DISPLAYATTRIBUTE, TF_ES_ASYNC, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC,
    TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_FORSESSION, TF_LS_SOLID, TF_SELECTION,
    TF_SELECTIONSTYLE,
};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, AttachRequest, EngineAction, EngineRequest,
    EngineResponse, HelloRequest, InputMode as IpcInputMode, InputRequest, KeyContext,
    KeyDecisionResponse, KeyDisposition, KeyEventPhase, KeyModifiers, KeyRouteRequest,
    KeyStrokeView, SessionView, ENGINE_PIPE_NAME,
};
use yivacy_ipc::{
    encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage, CandidateNav,
    CandidateSnapshot, CandidateViewport, ScreenRect, UiMessage,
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
    result.inspect_err(|error| tsf_error(stage, error))
}
static LIVE_COM_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
static CLIENT_SERIAL: AtomicU32 = AtomicU32::new(1);
#[cfg(test)]
static COM_TEST_LOCK: Mutex<()> = Mutex::new(());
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
    windows::Win32::UI::TextServices::ITfTextInputProcessorEx,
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
    candidate_ui: candidate_ui::CandidateUi,
    self_weak: Weak<SharedState>,
    client_id: String,
    engine: RefCell<Option<EngineClient>>,
    generation: Cell<u64>,
    active_context: RefCell<Option<ContextState>>,
    refresh_mailbox: Arc<Mutex<RefreshMailbox>>,
    candidate_refresh: Cell<CandidateRefresh>,
    refresh_cancellation: RefCell<Option<Arc<AtomicBool>>>,
    candidate_visibility: Cell<CandidateVisibility>,
    wake_pending: Cell<bool>,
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
struct CallbackGuard<'a> {
    state: &'a SharedState,
    was_busy: bool,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.state.busy.set(self.was_busy);
        if !self.was_busy && self.state.wake_pending.replace(false) {
            self.state.wake_candidate_actions();
        }
    }
}

struct ContextState {
    key: usize,
    _context: ITfContext,
    document_manager: Option<ITfDocumentMgr>,
    /// True while the backend holds a live session for this context.
    attached: bool,
    /// Last view reported by the backend.
    view: Option<SessionView>,
    /// Last viewport the candidate window reported for the current view.
    ///
    /// Supplied by the custom window or the TSF host's candidate model; the
    /// key path resolves numbered and Enter commits against this copy.
    viewport: Option<CandidateViewport>,
    navigation: CandidateNavigation,
    composition: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
    layout_source: ITfSource,
    layout_sink_cookie: u32,
}

struct RefreshTarget {
    id: u64,
    preedit_utf16: Vec<u16>,
    cursor_utf16: u32,
}

struct RefreshCompletion {
    key: usize,
    refresh: RefreshTarget,
    result: Option<Result<EngineResponse, EngineClientError>>,
}

#[derive(Default)]
struct RefreshMailbox {
    completion: Option<RefreshCompletion>,
    waker: Option<ThreadWaker>,
}

fn publish_refresh_completion(mailbox: &Mutex<RefreshMailbox>, completion: RefreshCompletion) {
    let waker = if let Ok(mut mailbox) = mailbox.lock() {
        mailbox.completion = Some(completion);
        mailbox.waker
    } else {
        return;
    };
    if let Some(waker) = waker {
        let _ = waker.wake();
    }
}

enum ViewApplyResult {
    Applied,
    StaleContext,
    RequestEditSessionFailed,
}

fn refresh_result_is_current(
    key: usize,
    refresh: &RefreshTarget,
    attached: bool,
    current_key: usize,
    refresh_state: &CandidateRefresh,
    view: Option<&SessionView>,
) -> bool {
    attached
        && key == current_key
        && refresh_state.matches(refresh.id)
        && view.is_some_and(|view| {
            view.composing
                && view.preedit_utf16 == refresh.preedit_utf16
                && view.cursor_utf16 == refresh.cursor_utf16
        })
}

impl ContextState {
    fn composing(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.composing)
    }
}

impl Drop for ContextState {
    fn drop(&mut self) {
        let _ = unsafe { self.layout_source.UnadviseSink(self.layout_sink_cookie) };
    }
}

impl SharedState {
    fn new(client_id: String) -> Rc<Self> {
        Rc::new_cyclic(|self_weak| Self {
            candidate_ui: candidate_ui::CandidateUi::default(),
            self_weak: self_weak.clone(),
            client_id,
            engine: RefCell::new(None),
            generation: Cell::new(0),
            active_context: RefCell::new(None),
            refresh_mailbox: Arc::default(),
            candidate_refresh: Cell::new(CandidateRefresh::default()),
            refresh_cancellation: RefCell::new(None),
            candidate_visibility: Cell::new(CandidateVisibility::default()),
            wake_pending: Cell::new(false),
            thread_manager: RefCell::new(None),
            thread_manager_event_cookie: Cell::new(None),
            thread_id: Cell::new(0),
            transport: RefCell::new(None),
            mode: Rc::new(LanguageBarState::default()),
            observed_mode_generation: Cell::new(0),
            language_bar: RefCell::new(None),
            busy: Cell::new(false),
        })
    }

    fn allow_input_context(&self, context: Option<&ITfContext>) -> bool {
        let Some(context) = context else {
            return false;
        };
        if !input_context::is_disabled(context) {
            return true;
        }
        self.cancel_disabled_input();
        false
    }

    fn focused_context(&self) -> Option<ITfContext> {
        let manager = self.thread_manager.borrow().clone()?;
        unsafe { manager.GetFocus().and_then(|document| document.GetTop()) }.ok()
    }

    /// Cancels rather than committing pre-edit when the host disables input.
    fn cancel_disabled_input(&self) {
        // Forget ownership before any COM/IPC call can dispatch a callback.
        let active = self.active_context.borrow_mut().take();
        self.clear_candidate_refresh();
        if let Some(transport) = self.transport.borrow().as_ref() {
            transport.drain_actions();
            transport.drain_viewports();
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.on_service_focus_lost();
        self.candidate_visibility.set(visibility);
        let Some(state) = active else {
            return;
        };
        self.send_candidate_snapshot(candidate_snapshot(&ended_view(), ScreenRect::default()));
        if state.attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request_key_path(&EngineRequest::Detach);
            }
        }
        if let Err(error) = edit_session::request_cancellation(
            &state._context,
            self.thread_id.get(),
            state.composition.clone(),
        ) {
            tsf_error("disabled context composition cancellation", &error);
        }
    }

    fn set_action_waker(&self, waker: Option<ThreadWaker>) {
        let completed = if let Ok(mut mailbox) = self.refresh_mailbox.lock() {
            mailbox.waker = waker;
            mailbox.completion.is_some()
        } else {
            false
        };
        if completed && waker.is_some() {
            self.wake_candidate_actions();
        }
    }

    fn action_waker(&self) -> Option<ThreadWaker> {
        self.refresh_mailbox.lock().ok()?.waker
    }

    fn wake_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
        } else if let Some(waker) = self.action_waker() {
            let _ = waker.wake();
        } else {
            self.start_candidate_refresh();
        }
    }

    fn clear_candidate_refresh(&self) {
        let mut refresh = self.candidate_refresh.get();
        refresh.cancel();
        self.candidate_refresh.set(refresh);
        if let Some(cancellation) = self.refresh_cancellation.borrow().as_ref() {
            cancellation.store(true, Ordering::Release);
        }
    }

    fn cancel_candidate_refresh(&self, key: usize) {
        if self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key)
        {
            self.clear_candidate_refresh();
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

    fn reconcile_input_mode(&self) {
        let generation = self.mode.generation();
        if generation == self.observed_mode_generation.get() {
            return;
        }
        self.observed_mode_generation.set(generation);
        self.degrade_all("input_mode_changed", false);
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
            self.degrade_all("navigation_expired", false);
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
            self.degrade_all("engine_connection_changed", false);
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
        self.publish_ended_view(key, "host_composition_terminated");
        self.detach_context(key);
        tsf_debug("host terminated an inactive composition; session detached");
    }

    /// Ends every live composition with its current pre-edit text and forgets
    /// the backend sessions, so the next key starts from a clean session.
    fn degrade_all(&self, reason: &'static str, clear_context: bool) {
        let (key, attached, composing, preedit_utf16_len, refresh_id) = self
            .active_context
            .borrow()
            .as_ref()
            .map(|state| {
                (
                    Some(state.key),
                    state.attached,
                    state.view.as_ref().is_some_and(|view| view.composing),
                    state
                        .view
                        .as_ref()
                        .map_or(0, |view| view.preedit_utf16.len()),
                    self.candidate_refresh.get().running(),
                )
            })
            .unwrap_or((None, false, false, 0, None));
        tsf_debug(&format!(
            "composition degraded reason={reason} context={key:?} attached={attached} composing={composing} preedit_utf16_len={preedit_utf16_len} refresh_id={refresh_id:?} clear_context={clear_context}"
        ));
        if let Some(key) = key {
            if self.composing(key) {
                self.commit_preedit_literally(key, reason);
            }
            self.publish_ended_view(key, reason);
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
    fn commit_preedit_literally(&self, key: usize, reason: &'static str) {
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
                Rc::clone(&state.anchor),
                Rc::clone(&state.cursor_utf16),
                preedit,
                view.cursor_utf16,
            )
        };
        let (context, composition, anchor, caret, preedit, cursor) = prepared;
        tsf_debug(&format!(
            "literal preedit commit reason={reason} context={key:#x} preedit_utf16_len={}",
            preedit.len()
        ));
        let update = literal_commit_view(preedit, cursor);
        if let Err(error) = edit_session::request_update(
            &context,
            self.thread_id.get(),
            &update,
            composition,
            anchor,
            caret,
            true,
            self.self_weak.clone(),
            key,
        ) {
            tsf_error("degradation edit session", &error);
        }
    }

    /// Publishes the owning context's ended view so the candidate window
    /// hides with its composition.
    fn publish_ended_view(&self, key: usize, reason: &'static str) {
        if !self.is_active_context(key) {
            return;
        }
        let mut snapshot = candidate_snapshot(&ended_view(), ScreenRect::default());
        let mut visibility = self.candidate_visibility.get();
        snapshot.visible = visibility.on_view_update(false);
        self.candidate_visibility.set(visibility);
        tsf_debug(&format!(
            "candidate view hidden reason={reason} context={key:#x} visible={}",
            snapshot.visible
        ));
        self.send_candidate_snapshot(snapshot);
    }

    fn send_candidate_snapshot(&self, snapshot: CandidateSnapshot) {
        self.update_candidate_ui(snapshot);
        self.send_custom_candidate_snapshot();
    }

    fn send_candidate_snapshot_raw(&self, snapshot: CandidateSnapshot) {
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_snapshot(snapshot);
        }
    }

    fn send_candidate_anchor_if_current(&self, key: usize, anchor: RECT) {
        let active = self.active_context.borrow();
        if !active
            .as_ref()
            .is_some_and(|state| state.key == key && state.composing())
            || !self.candidate_visibility.get().is_visible()
        {
            return;
        }
        let anchor = ScreenRect {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        self.update_candidate_anchor(anchor);
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_anchor(anchor);
        }
    }

    fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        let context = focus.and_then(|document| unsafe { document.GetTop() }.ok());
        if context.is_some() && !self.allow_input_context(context.as_ref()) {
            return;
        }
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
        if let Some((key, matches_active_document)) = active {
            tsf_debug(&format!(
                "document focus changed active_context={key:#x} matches_active_document={matches_active_document}"
            ));
            if !matches_active_document {
                self.degrade_all("document_focus_left", true);
            }
        }
    }

    fn on_service_focus_lost(&self) {
        self.degrade_all("service_focus_lost", true);
    }

    /// Pushes one navigation intent to the candidate window.
    fn forward_intent(&self, key: usize, nav: CandidateNav) {
        if self.navigate_host_candidates(nav) {
            return;
        }
        let navigation_id = {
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
            navigation_id
        };
        if let Some(transport) = self.transport.borrow().as_ref() {
            if transport.send_intent(CandidateIntent::new(navigation_id, nav)) {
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
        self.detach_context_with_budget(key, false);
    }

    fn detach_context_for_key(&self, key: usize) {
        self.detach_context_with_budget(key, true);
    }

    fn detach_context_with_budget(&self, key: usize, key_path: bool) {
        self.cancel_candidate_refresh(key);
        let attached = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.attached);
        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                if key_path {
                    let _ = client.request_key_path(&EngineRequest::Detach);
                } else {
                    let _ = client.request(&EngineRequest::Detach);
                }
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
    fn attach_context_for_key(&self, context: &ITfContext, key: usize) -> bool {
        self.attach_context_with_budget(context, key, true)
    }

    fn attach_context_with_budget(&self, context: &ITfContext, key: usize, key_path: bool) -> bool {
        if let Err(error) = self.ensure_context(context, key) {
            tsf_error("AdviseSink(ITfTextLayoutSink)", &error);
            return false;
        }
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
            let request = EngineRequest::Attach(AttachRequest {});
            if key_path {
                client.request_key_path(&request)
            } else {
                client.request(&request)
            }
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
    fn ensure_context(&self, context: &ITfContext, key: usize) -> windows::core::Result<()> {
        if self.is_active_context(key) {
            return Ok(());
        }
        if self.active_context.borrow().is_some() {
            self.degrade_all("context_identity_changed", true);
        }
        let composition = Rc::new(RefCell::new(CompositionSlot::default()));
        let anchor = Rc::new(RefCell::new(RECT::default()));
        let cursor_utf16 = Rc::new(Cell::new(0));
        let (layout_source, layout_sink_cookie) = edit_session::advise_layout_sink(
            context,
            Rc::clone(&composition),
            Rc::clone(&anchor),
            Rc::clone(&cursor_utf16),
            self.self_weak.clone(),
            key,
            self.thread_id.get(),
        )?;
        let state = ContextState {
            key,
            _context: context.clone(),
            document_manager: unsafe { context.GetDocumentMgr() }.ok(),
            attached: false,
            view: None,
            viewport: None,
            navigation: CandidateNavigation::default(),
            composition,
            anchor,
            cursor_utf16,
            layout_source,
            layout_sink_cookie,
        };
        self.active_context.borrow_mut().replace(state);
        Ok(())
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

    fn composing(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(ContextState::composing)
    }

    /// Applies one backend view to the host composition and the candidate window.
    fn apply_view(&self, key: usize, view: SessionView) -> ViewApplyResult {
        let prepared = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return ViewApplyResult::StaleContext;
            };
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                Rc::clone(&state.anchor),
                Rc::clone(&state.cursor_utf16),
                state.view.as_ref().map(|previous| {
                    (
                        previous.composing,
                        previous.preedit_utf16.clone(),
                        previous.cursor_utf16,
                    )
                }),
            )
        };
        let (context, composition, anchor, cursor, previous_input) = prepared;
        let anchor = match edit_session::request_update(
            &context,
            self.thread_id.get(),
            &view,
            composition,
            anchor,
            cursor,
            false,
            self.self_weak.clone(),
            key,
        ) {
            Ok(anchor) => anchor,
            Err(error) => {
                tsf_error("RequestEditSession", &error);
                tsf_debug(&format!(
                    "candidate view apply failed context={key:#x} composing={} selectable={} candidates={} preedit_utf16_len={} reason=request_edit_session_failed",
                    view.composing,
                    view.candidates_selectable,
                    view.candidates.len(),
                    view.preedit_utf16.len()
                ));
                self.store_view(key, view);
                self.commit_preedit_literally(key, "request_edit_session_failed");
                self.publish_ended_view(key, "request_edit_session_failed");
                self.detach_context_for_key(key);
                return ViewApplyResult::RequestEditSessionFailed;
            }
        };
        let anchor = ScreenRect {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        let composing = view.composing;
        let preedit_utf16 = view.preedit_utf16.clone();
        let cursor_utf16 = view.cursor_utf16;
        let candidate_refresh_pending = composing && !view.candidates_selectable;
        let mut snapshot = candidate_snapshot(&view, anchor);
        let input_changed = previous_input.as_ref().is_none_or(
            |(was_composing, previous_preedit, previous_cursor)| {
                *was_composing != composing
                    || *previous_preedit != preedit_utf16
                    || *previous_cursor != cursor_utf16
            },
        );
        self.store_view(key, view);
        let mut refresh = self.candidate_refresh.get();
        if candidate_refresh_pending {
            if input_changed || !refresh.pending() {
                refresh.schedule();
            }
        } else {
            refresh.cancel();
        }
        self.candidate_refresh.set(refresh);
        if input_changed || !candidate_refresh_pending {
            if let Some(cancellation) = self.refresh_cancellation.borrow().as_ref() {
                cancellation.store(true, Ordering::Release);
            }
        }
        let mut visibility = self.candidate_visibility.get();
        snapshot.visible = visibility.on_view_update(composing);
        self.candidate_visibility.set(visibility);
        tsf_debug(&format!(
            "candidate view update context={key:#x} visible={} composing={composing} selectable={} candidates={} preedit_utf16_len={}",
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len(),
            preedit_utf16.len()
        ));
        self.send_candidate_snapshot(snapshot);
        if candidate_refresh_pending {
            self.wake_candidate_actions();
        }
        ViewApplyResult::Applied
    }

    /// Applies candidate-window actions on the TSF thread that owns the
    /// composition, so the host document is only touched from its own thread.
    ///
    /// Runs both from the key callbacks and from the wake window, so a click
    /// lands immediately instead of waiting for the next key press.
    fn apply_pending_candidate_actions(&self) {
        self.apply_host_actions();
        self.apply_refresh_completion();
        let (actions, viewports) = {
            let transport = self.transport.borrow();
            match transport.as_ref() {
                Some(transport) => (transport.drain_actions(), transport.drain_viewports()),
                None => (Vec::new(), Vec::new()),
            }
        };
        if self.custom_candidate_ui() {
            for action in actions {
                self.apply_candidate_action(action);
            }
            for viewport in viewports {
                self.apply_viewport(viewport);
            }
        }
        self.apply_deferred_keys();
    }

    fn start_candidate_refresh(&self) {
        let mut refresh_state = self.candidate_refresh.get();
        if refresh_state.running().is_some() || !refresh_state.pending() {
            return;
        }
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let view = state.view.as_ref()?;
                (state.attached && view.composing && !view.candidates_selectable).then_some((
                    state.key,
                    view.preedit_utf16.clone(),
                    view.cursor_utf16,
                ))
            })
        };
        let Some((key, preedit_utf16, cursor_utf16)) = target else {
            self.clear_candidate_refresh();
            return;
        };
        let handle = self
            .engine
            .borrow()
            .as_ref()
            .map(EngineClient::request_handle);
        let Some(handle) = handle else {
            self.degrade_all("candidate_refresh_client_missing", false);
            return;
        };
        let Some(refresh_id) = refresh_state.start() else {
            return;
        };
        self.candidate_refresh.set(refresh_state);
        let refresh = RefreshTarget {
            id: refresh_id,
            preedit_utf16,
            cursor_utf16,
        };
        tsf_debug(&format!(
            "candidate refresh started refresh_id={refresh_id} context={key:#x} preedit_utf16_len={}",
            refresh.preedit_utf16.len()
        ));
        let cancellation = Arc::new(AtomicBool::new(false));
        self.refresh_cancellation
            .replace(Some(Arc::clone(&cancellation)));
        let mailbox = Arc::clone(&self.refresh_mailbox);
        let spawned = thread::Builder::new()
            .name("yivacy-candidate-refresh".to_owned())
            .spawn(move || {
                let result = (!cancellation.load(Ordering::Acquire)).then(|| {
                    handle.request(&EngineRequest::RefreshCandidates {
                        refresh_id: refresh.id,
                    })
                });
                publish_refresh_completion(
                    &mailbox,
                    RefreshCompletion {
                        key,
                        refresh,
                        result,
                    },
                );
            });
        if let Err(error) = spawned {
            tsf_debug(&format!(
                "candidate refresh worker failed to start: {error}"
            ));
            refresh_state.complete(refresh_id);
            self.candidate_refresh.set(refresh_state);
            self.refresh_cancellation.borrow_mut().take();
            self.degrade_all("candidate_refresh_worker_failed", false);
        }
    }

    fn take_refresh_completion(&self) -> Option<RefreshCompletion> {
        let completion = self.refresh_mailbox.lock().ok()?.completion.take()?;
        let mut refresh_state = self.candidate_refresh.get();
        if !refresh_state.complete(completion.refresh.id) {
            return None;
        }
        self.candidate_refresh.set(refresh_state);
        self.refresh_cancellation.borrow_mut().take();
        Some(completion)
    }

    fn apply_refresh_completion(&self) {
        let Some(completion) = self.take_refresh_completion() else {
            return;
        };
        let mut refresh_state = self.candidate_refresh.get();
        let current = self.active_context.borrow().as_ref().is_some_and(|state| {
            refresh_result_is_current(
                completion.key,
                &completion.refresh,
                state.attached,
                state.key,
                &refresh_state,
                state.view.as_ref(),
            )
        });
        if !current {
            tsf_debug(&format!(
                    "candidate refresh completion discarded as stale refresh_id={} context={:#x} preedit_utf16_len={}",
                    completion.refresh.id,
                    completion.key,
                    completion.refresh.preedit_utf16.len()
                ));
            return;
        }
        refresh_state.cancel();
        self.candidate_refresh.set(refresh_state);
        match completion.result {
            Some(Ok(EngineResponse::Update(update))) if update.view.candidates_selectable => {
                tsf_debug(&format!(
                        "candidate refresh completed refresh_id={} context={:#x} composing={} selectable={} candidates={} preedit_utf16_len={}",
                        completion.refresh.id,
                        completion.key,
                        update.view.composing,
                        update.view.candidates_selectable,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
                let _ = self.apply_view(completion.key, update.view);
            }
            Some(Ok(EngineResponse::Update(update))) => {
                tsf_debug(&format!(
                        "candidate refresh returned nonselectable view refresh_id={} context={:#x} composing={} candidates={} preedit_utf16_len={}",
                        completion.refresh.id,
                        completion.key,
                        update.view.composing,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
            }
            Some(Ok(EngineResponse::Error(error))) => {
                tsf_debug(&format!(
                    "candidate refresh rejected refresh_id={} context={:#x} code={}",
                    completion.refresh.id, completion.key, error.code
                ));
                self.degrade_all("candidate_refresh_rejected", false);
            }
            Some(Ok(_)) => {
                tsf_debug(&format!(
                    "candidate refresh returned unexpected response refresh_id={} context={:#x}",
                    completion.refresh.id, completion.key
                ));
                self.degrade_all("candidate_refresh_unexpected_response", false);
            }
            Some(Err(error)) => {
                tsf_debug(&format!(
                    "candidate refresh failed refresh_id={} context={:#x}: {error}",
                    completion.refresh.id, completion.key
                ));
                self.degrade_all("candidate_refresh_transport_failed", false);
            }
            None => {}
        }
    }

    /// Caches the viewport the window reported for the current view.
    ///
    /// A viewport with an old navigation id or candidate id is dropped: the
    /// window reports the page it shows, and only that page can resolve a key.
    fn apply_viewport(&self, viewport: CandidateViewport) {
        let mut accepted = false;
        if let Some(state) = self.active_context.borrow_mut().as_mut() {
            if state.view.is_some()
                && state.navigation.navigation_id == viewport.navigation_id
                && self.accept_custom_viewport(&viewport)
            {
                state.navigation.acknowledge(viewport.navigation_id);
                state.viewport = Some(viewport);
                accepted = true;
            }
        }
        if accepted {
            self.notify_candidate_ui(candidate_ui::VIEWPORT_UPDATED);
        }
    }

    fn navigation_pending(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.navigation.pending())
    }

    fn defer_navigation_key(&self, key: usize, event: TsfKeyEvent) -> bool {
        if !self.navigation_pending(key) {
            return false;
        }
        let should_defer = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(|state| {
                safe_to_defer_text_key(event)
                    || (event.phase == KeyEventPhase::Up
                        && (state.navigation.has_queued_key_down(event)
                            || (matches!(event.virtual_key, 0x10 | 0xa0 | 0xa1)
                                && state.navigation.has_queued_shifted_key_down())))
            });
        if !should_defer {
            return false;
        }
        let queued = self
            .active_context
            .borrow_mut()
            .as_mut()
            .is_some_and(|state| state.navigation.push(event));
        if queued {
            true
        } else {
            self.degrade_all("navigation_key_queue_failed", false);
            false
        }
    }

    fn interrupt_candidate_refresh(
        &self,
        key: usize,
        event: TsfKeyEvent,
        stroke: KeyStrokeView,
        input_mode: IpcInputMode,
    ) {
        let refresh_id = self.candidate_refresh.get().running();
        let Some(refresh_id) = refresh_id else {
            return;
        };
        let interrupt = self.engine.borrow().as_ref().map(|client| {
            client.interrupt_input(
                refresh_id,
                stroke,
                input_mode,
                event.phase,
                self.composing(key),
            )
        });
        match interrupt {
            Some(Ok(response)) if response.invalidates_refresh => {
                if let Some(cancellation) = self.refresh_cancellation.borrow().as_ref() {
                    cancellation.store(true, Ordering::Release);
                }
                // Tap mappings can be suppressed by a chord. Even when no edit
                // follows, a cancelled query still needs a current result.
                let mut refresh = self.candidate_refresh.get();
                if refresh.pending() {
                    refresh.schedule();
                }
                self.candidate_refresh.set(refresh);
                self.wake_candidate_actions();
            }
            Some(Err(error)) => tsf_debug(&format!(
                "input interrupt failed refresh_id={refresh_id} context={key:#x}; route continues: {error}"
            )),
            _ => {}
        }
    }

    fn apply_engine_key(&self, context: &ITfContext, key: usize, event: TsfKeyEvent) -> bool {
        if self.defer_navigation_key(key, event) {
            return true;
        }
        if !self.attach_context_for_key(context, key) {
            self.fail_key_event_to_host(key, event.phase, "attach_failed");
            return false;
        }
        let (viewport, navigation_pending) = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .map(|state| {
                let navigation_pending = state.navigation.pending();
                if state.navigation.pending() {
                    // This is still the last viewport the UI acknowledged.
                    (state.viewport.clone(), navigation_pending)
                } else {
                    (
                        state
                            .navigation
                            .current_viewport(state.viewport.as_ref())
                            .cloned(),
                        navigation_pending,
                    )
                }
            })
            .unwrap_or((None, false));
        let input_mode = match self.mode.mode() {
            InputMode::Chinese => IpcInputMode::Chinese,
            InputMode::English => IpcInputMode::English,
        };
        let stroke = KeyStrokeView {
            virtual_key: event.virtual_key,
            scan_code: event.scan_code,
            extended: event.extended,
            repeat: event.repeat,
            caps_lock: event.caps_lock,
            unicode: event.unicode,
            modifiers: event.modifiers,
        };
        self.interrupt_candidate_refresh(key, event, stroke, input_mode);
        let request = EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke,
            phase: event.phase,
            context: KeyContext {
                input_mode,
                viewport,
                navigation_pending,
            },
        });
        self.route_key_event(key, event, request)
    }

    fn route_key_event(&self, key: usize, event: TsfKeyEvent, request: EngineRequest) -> bool {
        let response = self
            .engine
            .borrow()
            .as_ref()
            .map(|client| client.route_key(&request));
        match response {
            Some(Ok(EngineResponse::KeyDecision(decision))) => {
                self.apply_key_decision(key, decision)
            }
            Some(Ok(EngineResponse::Error(error))) => {
                tsf_debug(&format!(
                    "key routing rejected context={key:#x} phase={:?} virtual_key={} code={}",
                    event.phase, event.virtual_key, error.code
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_rejected");
                false
            }
            Some(Ok(_)) => {
                tsf_debug(&format!(
                    "key routing returned unexpected response context={key:#x} phase={:?} virtual_key={}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_unexpected_response");
                false
            }
            Some(Err(error)) => {
                tsf_debug(&format!(
                    "key routing failed context={key:#x} phase={:?} virtual_key={}: {error}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_transport_failed");
                false
            }
            None => {
                tsf_debug(&format!(
                    "key routing skipped without engine client context={key:#x} phase={:?} virtual_key={}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "engine_client_unavailable");
                false
            }
        }
    }

    fn apply_key_decision(&self, key: usize, decision: KeyDecisionResponse) -> bool {
        if let Some(view) = decision.view {
            match self.apply_view(key, view) {
                ViewApplyResult::Applied => {}
                ViewApplyResult::StaleContext => {
                    self.fail_key_to_host(key, "key_view_apply_failed");
                    return false;
                }
                // apply_view already committed the literal preedit, published
                // the ended view, and detached after RequestEditSession failed.
                ViewApplyResult::RequestEditSessionFailed => return false,
            }
        }
        match decision.effect {
            Some(yivacy_ipc::engine::KeyEffect::ToggleInputMode) => {
                if let Err(error) = self.mode.toggle() {
                    tsf_error("engine input mode toggle", &error);
                } else {
                    self.reconcile_input_mode();
                }
            }
            Some(yivacy_ipc::engine::KeyEffect::Navigate { nav }) => {
                self.forward_intent(key, nav);
            }
            None => {}
        }
        decision.disposition == KeyDisposition::Consume
    }

    fn fail_key_to_host(&self, key: usize, reason: &'static str) {
        let composing = self.composing(key);
        let preedit_utf16_len = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| state.view.as_ref())
            .map_or(0, |view| view.preedit_utf16.len());
        tsf_debug(&format!(
            "key passed through to host reason={reason} context={key:#x} composing={composing} preedit_utf16_len={preedit_utf16_len}"
        ));
        if composing {
            self.commit_preedit_literally(key, reason);
        }
        self.publish_ended_view(key, reason);
        self.detach_context_for_key(key);
    }

    fn fail_key_event_to_host(&self, key: usize, phase: KeyEventPhase, reason: &'static str) {
        tsf_debug(&format!(
            "key event fallback reason={reason} phase={phase:?} context={key:#x}"
        ));
        match phase {
            KeyEventPhase::Down => self.fail_key_to_host(key, reason),
            KeyEventPhase::Up => {
                if let Some(client) = self.engine.borrow().as_ref() {
                    match client.request_key_path(&EngineRequest::ResetKeyState) {
                        Ok(EngineResponse::Ack) => {}
                        Ok(EngineResponse::Error(error)) => {
                            tsf_debug(&format!("key state reset rejected ({})", error.code))
                        }
                        Ok(_) => tsf_debug("key state reset returned an unexpected response"),
                        Err(error) => tsf_debug(&format!("key state reset failed: {error}")),
                    }
                }
            }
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
            if !self.apply_engine_key(&context, key, event) {
                // Only unmodified text keys are deferred. If the engine passes
                // one through after acknowledgement, its normalized Unicode is
                // the exact text Windows would have inserted for this key-down.
                if let Some(ch) = (event.phase == KeyEventPhase::Down)
                    .then_some(event.unicode)
                    .flatten()
                    .filter(|ch| !ch.is_control() && !event.modifiers.has_host_shortcut())
                {
                    let update = literal_commit_view(ch.encode_utf16(&mut [0; 2]).to_vec(), 0);
                    let composition = self.active_context.borrow().as_ref().map(|state| {
                        (
                            Rc::clone(&state.composition),
                            Rc::clone(&state.anchor),
                            Rc::clone(&state.cursor_utf16),
                        )
                    });
                    if let Some((composition, anchor, caret)) = composition {
                        if let Err(error) = edit_session::request_update(
                            &context,
                            self.thread_id.get(),
                            &update,
                            composition,
                            anchor,
                            caret,
                            false,
                            self.self_weak.clone(),
                            key,
                        ) {
                            tsf_error("deferred host text", &error);
                        }
                    }
                }
            }
        }
    }

    /// Marks this thread as inside one of our callbacks.
    fn enter_callback(&self) -> CallbackGuard<'_> {
        let was_busy = self.busy.replace(true);
        CallbackGuard {
            state: self,
            was_busy,
        }
    }

    /// Applies queued candidate actions for the wake window.
    ///
    /// Work is skipped while this thread is already inside a callback: a
    /// message the host dispatches from inside a key callback must not start
    /// a second edit session. Those actions stay queued for the next drain.
    fn apply_woken_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
            return;
        }
        let _busy = self.enter_callback();
        if !self.allow_input_context(self.focused_context().as_ref()) {
            let _ = self.take_refresh_completion();
            return;
        }
        self.apply_pending_candidate_actions();
        self.start_candidate_refresh();
    }

    fn apply_candidate_action(&self, action: CandidateAction) {
        let is_select = matches!(&action, CandidateAction::Select { .. });
        let engine_action = match action {
            CandidateAction::Select { candidate_id } => {
                EngineAction::CommitCandidateId { candidate_id }
            }
            CandidateAction::Cancel => EngineAction::Cancel,
        };
        // Actions from the active pipe apply to the current composition. A
        // select still has to name a candidate in its current selectable list.
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let current = state.attached
                    && state.view.as_ref().is_some_and(|view| {
                        view.composing
                            && (!is_select
                                || (view.candidates_selectable
                                    && match engine_action {
                                        EngineAction::CommitCandidateId { candidate_id } => view
                                            .candidates
                                            .iter()
                                            .any(|candidate| candidate.id == candidate_id),
                                        _ => false,
                                    }))
                    });
                current.then_some(state.key)
            })
        };
        let Some(key) = target else {
            tsf_debug("candidate action dropped; it is not valid for the current composition");
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            client.request_key_path(&EngineRequest::Input(InputRequest {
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
        self.degrade_all("text_service_detached", true);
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
        unsafe { item.Show(true)? };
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
}

fn safe_to_defer_text_key(event: TsfKeyEvent) -> bool {
    event.phase == KeyEventPhase::Down
        && event
            .unicode
            .is_some_and(|character| !character.is_control())
        && !event.modifiers.has_host_shortcut()
}

fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> TsfKeyEvent {
    let virtual_key = u16::try_from(wparam.0).unwrap_or_default();
    let message_bits = lparam.0 as u32;
    let scan_code = ((message_bits >> 16) & 0xff) as u16;
    let extended = message_bits & (1 << 24) != 0;
    let repeat = message_bits & (1 << 30) != 0;
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    // The low-order bit of VK_CAPITAL is the toggle state, not the key state.
    let capital = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
    // The event reports the character the key actually types: only a
    // lowercase letter is a code character, and CapsLock alone decides
    // whether a letter starts a composition at all.
    let unicode = layout_character(virtual_key, scan_code, extended)
        .or_else(|| letter_from_virtual_key(virtual_key, shift, capital))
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
        phase: KeyEventPhase::Down,
        virtual_key,
        scan_code,
        extended,
        repeat,
        unicode,
        modifiers: KeyModifiers(modifiers),
        caps_lock: capital,
    }
}

fn layout_character(virtual_key: u16, scan_code: u16, extended: bool) -> Option<char> {
    let mut keyboard_state = [0u8; 256];
    unsafe { GetKeyboardState(&mut keyboard_state) }.ok()?;
    let mut output = [0u16; 8];
    let scan = u32::from(scan_code) | (u32::from(extended) << 8);
    // Flag 0x4 asks Windows 10 and later to translate without mutating the
    // keyboard's dead-key state.
    let count = unsafe {
        ToUnicodeEx(
            u32::from(virtual_key),
            scan,
            &keyboard_state,
            &mut output,
            0x4,
            Some(GetKeyboardLayout(0)),
        )
    };
    if count <= 0 {
        return None;
    }
    char::decode_utf16(output[..usize::try_from(count).ok()?].iter().copied()).find_map(Result::ok)
}

#[cfg(test)]
mod tests {
    include!("../tests.rs");
    yivacy_tests!(windows_tsf);
}
