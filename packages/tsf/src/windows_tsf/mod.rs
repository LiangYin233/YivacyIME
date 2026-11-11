use yivacy_ipc::UI_PIPE_NAME;
mod candidate_navigation;
mod candidate_refresh;
mod candidate_surface;
mod candidate_ui;
mod com_server;
mod composition;
mod context;
mod display_attributes;
mod edit_session;
mod input_context;
mod key_routing;
mod registration;
mod runtime;
mod service_interfaces;

use candidate_refresh::RefreshMailbox;
use com_server::spawn_background_task;
pub use com_server::{DllCanUnloadNow, DllGetClassObject};
use key_routing::normalize_key;
pub use registration::{
    activate_current_user, enable_current_user, register_current_user, register_current_user_at,
    register_privileged_profile_and_categories, register_user_class, registered_dll,
    unregister_current_user, unregister_privileged_profile_and_categories, unregister_user_class,
};
use runtime::{current_module_path, request_settings_window};

#[path = "../language_bar.rs"]
mod language_bar;
use super::bridge::{ended_view, CandidateRefresh, CandidateVisibility};
use super::debug;
use super::engine_client::EngineClient;
use super::notify::{ThreadNotifier, ThreadWaker};
use super::transport::CandidateTransport;
use language_bar::{LanguageBarItem, LanguageBarRegistration, LanguageBarState};
use std::cell::{Cell, RefCell};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{implement, IUnknown, IUnknownImpl, Interface, Ref, BSTR, GUID, HRESULT};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_NOINTERFACE, E_POINTER,
    RECT, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, IClassFactory, IClassFactory_Impl, CLSCTX_INPROC_SERVER,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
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
#[cfg(test)]
use yivacy_ipc::engine::KeyEventPhase;
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, HelloRequest,
    SessionView, ENGINE_PIPE_NAME,
};
use yivacy_ipc::{
    encode_ui_message, CandidateAction, CandidateMessage, CandidateNav, CandidateSnapshot,
    CandidateViewport, ScreenRect, UiMessage,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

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
    debug::log("TSF", message);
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

/// Wraps one `VT_I4` value for a TSF compartment or property write.
fn variant_i4(value: i32) -> windows::Win32::System::Variant::VARIANT {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};

    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: value },
            }),
        },
    }
}

static LIVE_COM_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
static CLIENT_SERIAL: AtomicU32 = AtomicU32::new(1);
#[cfg(test)]
static COM_TEST_LOCK: Mutex<()> = Mutex::new(());
/// Keeps the COM DLL loaded while an implementation object is alive.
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
    /// Invalidates deferred edits when the host terminates this composition.
    generation: u64,
}

#[implement(
    windows::Win32::UI::TextServices::ITfTextInputProcessorEx,
    ITfKeyEventSink,
    ITfDisplayAttributeProvider,
    ITfThreadMgrEventSink
)]
struct TextService {
    /// Session state shared with the wake window, so a candidate action can
    /// be applied on the thread that owns the active context.
    state: Rc<SharedState>,
    notifier: RefCell<Option<ThreadNotifier>>,
    _lifetime: ObjectLifetime,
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
    key_deadline: Cell<Option<std::time::Instant>>,
    /// Number of asynchronous edit sessions still ordered ahead of new writes.
    pending_edit_sessions: Cell<u32>,
}

/// Clears the busy flag when the callback that set it returns.
struct CallbackGuard<'a> {
    state: &'a SharedState,
    was_busy: bool,
    previous_deadline: Option<std::time::Instant>,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.state.busy.set(self.was_busy);
        self.state.key_deadline.set(self.previous_deadline);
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
    composition: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
    layout_source: ITfSource,
    layout_sink_cookie: u32,
}

enum ViewApplyResult {
    Applied,
    StaleContext,
    RequestEditSessionFailed,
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
            key_deadline: Cell::new(None),
            pending_edit_sessions: Cell::new(0),
        })
    }

    pub(super) fn begin_pending_edit(&self) {
        self.pending_edit_sessions
            .set(self.pending_edit_sessions.get() + 1);
    }

    pub(super) fn finish_pending_edit(&self) {
        self.pending_edit_sessions
            .set(self.pending_edit_sessions.get().saturating_sub(1));
    }

    pub(super) fn has_pending_edits(&self) -> bool {
        self.pending_edit_sessions.get() != 0
    }

    pub(super) fn should_run_async_edit(
        &self,
        context_key: usize,
        composition: &Rc<RefCell<CompositionSlot>>,
        generation: u64,
        require_existing_composition: bool,
    ) -> bool {
        let slot_is_current = composition.borrow().generation == generation;
        let active_slot_is_current = require_existing_composition
            || self
                .active_context
                .borrow()
                .as_ref()
                .filter(|state| state.key == context_key)
                .is_none_or(|state| Rc::ptr_eq(&state.composition, composition));
        slot_is_current && active_slot_is_current
    }

    fn set_action_waker(&self, waker: Option<ThreadWaker>) {
        let completed = if let Ok(mut mailbox) = self.refresh_mailbox.lock() {
            mailbox.waker = waker;
            !mailbox.completions.is_empty()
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

    fn client_id() -> String {
        format!(
            "{:x}{:x}",
            std::process::id(),
            CLIENT_SERIAL.fetch_add(1, Ordering::SeqCst)
        )
    }

    /// Marks this thread as inside one of our callbacks.
    fn enter_callback(&self) -> CallbackGuard<'_> {
        let was_busy = self.busy.replace(true);
        CallbackGuard {
            state: self,
            was_busy,
            previous_deadline: self.key_deadline.get(),
        }
    }

    fn key_request_deadline(&self) -> std::time::Instant {
        self.key_deadline
            .get()
            .unwrap_or_else(|| std::time::Instant::now() + super::engine_client::KEY_ROUTE_TIMEOUT)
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
        let open_compartment = unsafe {
            compartment_manager.GetCompartment(
                &windows::Win32::UI::TextServices::GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
            )?
        };
        self.mode.reset(thread_id, compartment, open_compartment);
        let button: ITfLangBarItemButton = LanguageBarItem {
            state: Rc::clone(&self.mode),
            _lifetime: ObjectLifetime::new(),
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(windows_tsf);
}
