mod candidate_navigation;
mod candidate_presenter;
mod candidate_refresh;
mod com_server;
mod composition;
mod context;
mod display_attributes;
mod edit_session;
mod key_preflight;
mod key_routing;
mod language_bar;
mod registration;
mod runtime;
mod service_interfaces;

use candidate_presenter::CandidatePresenter;
use candidate_refresh::CandidateRefreshCoordinator;
use com_server::spawn_background_task;
pub use com_server::{DllCanUnloadNow, DllGetClassObject};
use context::ContextDisabledWatch;
use key_preflight::KeyPreflight;
use key_routing::{is_modifier_key, key_identity, normalize_key, KeyIdentity};
pub use registration::{
    activate_current_user, disable_current_user, enable_current_user, register_current_user_at,
    register_privileged, registered_dll, unregister_current_user, unregister_privileged,
};
use runtime::{current_module_path, request_settings_window};

use super::engine_client::EngineClient;
use super::notify::{ThreadNotifier, ThreadWaker};
use language_bar::{LanguageBarItem, LanguageBarRegistration, LanguageBarState};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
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
    TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_FORSESSION, TF_LC_DESTROY, TF_LS_SOLID,
    TF_SELECTION, TF_SELECTIONSTYLE,
};
use yivacy_ipc::engine::{SessionView, TeardownPolicy};
use yivacy_ipc::{CandidateSnapshot, ScreenRect};

pub(super) const fn connection_changed(
    cached_generation: u64,
    current_generation: u64,
    connected: bool,
) -> bool {
    let effective = if connected { current_generation } else { 0 };
    cached_generation != effective
}

/// Minimal document edit payload carried into TSF edit sessions without candidate arrays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TextEdit {
    pub(super) composing: bool,
    pub(super) preedit: String,
    pub(super) cursor_utf16: u32,
    pub(super) commit: Option<String>,
    pub(super) end_composition: bool,
    pub(super) teardown_policy: TeardownPolicy,
}

impl TextEdit {
    pub(super) fn from_view(view: &SessionView) -> Self {
        Self {
            composing: view.composing,
            preedit: view.preedit.clone(),
            cursor_utf16: view.cursor_utf16,
            commit: view.commit.clone(),
            end_composition: view.end_composition,
            teardown_policy: view.teardown_policy,
        }
    }

    pub(super) fn ended() -> Self {
        Self {
            composing: false,
            preedit: String::new(),
            cursor_utf16: 0,
            commit: None,
            end_composition: true,
            teardown_policy: TeardownPolicy::CommitPreedit,
        }
    }

    pub(super) fn literal_commit(preedit: String, cursor_utf16: u32) -> Self {
        let utf16_len = preedit.encode_utf16().count() as u32;
        Self {
            composing: false,
            cursor_utf16: cursor_utf16.min(utf16_len),
            commit: Some(preedit.clone()),
            preedit,
            end_composition: true,
            teardown_policy: TeardownPolicy::CommitPreedit,
        }
    }

    pub(super) fn same_text(&self, other: &Self) -> bool {
        self.composing == other.composing
            && self.preedit == other.preedit
            && self.cursor_utf16 == other.cursor_utf16
            && self.commit == other.commit
            && self.end_composition == other.end_composition
    }

    pub(super) fn teardown(&self) -> Self {
        match self.teardown_policy {
            TeardownPolicy::CommitPreedit => {
                Self::literal_commit(self.preedit.clone(), self.cursor_utf16)
            }
            TeardownPolicy::CancelComposition => Self::ended(),
        }
    }
}

/// Session composition and generation metadata kept on the active TSF context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SessionMeta {
    pub(super) text: TextEdit,
    pub(super) candidates_selectable: bool,
    pub(super) generation: u64,
}

pub(super) fn candidate_snapshot_from(
    view: &mut SessionView,
    anchor: ScreenRect,
) -> CandidateSnapshot {
    CandidateSnapshot {
        revision: 0,
        generation: view.generation,
        selected_id: None,
        visible: view.composing,
        selectable: view.candidates_selectable,
        anchor,
        candidates: std::mem::take(&mut view.candidates),
    }
}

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
macro_rules! tsf_debug {
    ($($arg:tt)+) => {{
        $crate::debug::debug_log!("TSF", $($arg)+);
    }};
}
pub(super) use tsf_debug;

fn tsf_error(stage: &str, error: &windows::core::Error) {
    tsf_debug!("{stage} failed (HRESULT 0x{:08x})", error.code().0 as u32);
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PreparedKey {
    identity: KeyIdentity,
    context_key: usize,
    stroke: Option<(
        yivacy_ipc::engine::KeyStrokeView,
        yivacy_ipc::engine::KeyEventPhase,
    )>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TapRelease {
    identity: KeyIdentity,
    chorded: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum OwnEditPhase {
    #[default]
    Idle,
    Applying,
    PostSyncWithAnchor,
}

#[derive(Default)]
struct CompositionSlot {
    composition: Option<ITfComposition>,
    /// Invalidates deferred edits when the host terminates this composition.
    generation: u64,
    own_edit_phase: OwnEditPhase,
    anchor_session_pending: bool,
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
    presenter: Rc<CandidatePresenter>,
    refresh: CandidateRefreshCoordinator,
    action_waker: Cell<Option<ThreadWaker>>,
    self_weak: Weak<SharedState>,
    client_id: String,
    engine: RefCell<Option<EngineClient>>,
    generation: Cell<u64>,
    active_context: RefCell<Option<ContextState>>,
    disabled_watch: RefCell<Option<ContextDisabledWatch>>,
    wake_pending: Cell<bool>,
    thread_manager: RefCell<Option<ITfThreadMgr>>,
    thread_manager_event_cookie: Cell<Option<u32>>,
    thread_id: Cell<u32>,
    mode: Rc<LanguageBarState>,
    observed_mode_generation: Cell<u64>,
    language_bar: RefCell<Option<LanguageBarRegistration>>,
    /// True while this thread is inside one of our callbacks, so a message
    /// the host dispatches from inside a key callback cannot start a second
    /// edit session.
    busy: Cell<bool>,
    /// Local key-down preflight answering whether the engine consumes a key.
    preflight: RefCell<KeyPreflight>,
    /// Key-down already classified by `OnTestKeyDown`, so `OnKeyDown` reuses
    /// the decision and normalized stroke instead of routing a key the host kept.
    prepared_key: Cell<Option<PreparedKey>>,
    /// The key whose release the engine awaits to finish a tap gesture.
    tap_release: Cell<Option<TapRelease>>,
    /// True when the immediately preceding non-modifier host key-down was an
    /// unmodified ASCII digit while not composing.
    last_key_was_digit: Cell<bool>,
    /// Number of asynchronous edit sessions still ordered ahead of new writes.
    pending_edit_sessions: Cell<u32>,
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
    /// Last composition and generation metadata reported by the backend.
    session: Option<SessionMeta>,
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
        self.session
            .as_ref()
            .is_some_and(|session| session.text.composing)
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
            presenter: CandidatePresenter::new(),
            refresh: CandidateRefreshCoordinator::default(),
            action_waker: Cell::new(None),
            self_weak: self_weak.clone(),
            client_id,
            engine: RefCell::new(None),
            generation: Cell::new(0),
            active_context: RefCell::new(None),
            disabled_watch: RefCell::new(None),
            wake_pending: Cell::new(false),
            thread_manager: RefCell::new(None),
            thread_manager_event_cookie: Cell::new(None),
            thread_id: Cell::new(0),
            mode: Rc::new(LanguageBarState::default()),
            observed_mode_generation: Cell::new(0),
            language_bar: RefCell::new(None),
            busy: Cell::new(false),
            preflight: RefCell::new(KeyPreflight::default()),
            prepared_key: Cell::new(None),
            tap_release: Cell::new(None),
            last_key_was_digit: Cell::new(false),
            pending_edit_sessions: Cell::new(0),
        })
    }

    pub(super) fn note_unclaimed_key_down(
        &self,
        stroke: &yivacy_ipc::engine::KeyStrokeView,
        composing: bool,
    ) {
        if is_modifier_key(stroke.virtual_key) {
            return;
        }
        let is_plain_digit = !composing
            && stroke.modifiers.0 == 0
            && matches!(
                stroke.virtual_key,
                yivacy_ipc::engine::key_codes::VK_0..=yivacy_ipc::engine::key_codes::VK_9
                    | yivacy_ipc::engine::key_codes::VK_NUMPAD0
                        ..=yivacy_ipc::engine::key_codes::VK_NUMPAD9
            );
        self.last_key_was_digit.set(is_plain_digit);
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
        is_teardown: bool,
    ) -> bool {
        let slot_is_current = composition.borrow().generation == generation;
        let active_slot_is_current = is_teardown
            || self
                .active_context
                .borrow()
                .as_ref()
                .filter(|state| state.key == context_key)
                .is_some_and(|state| Rc::ptr_eq(&state.composition, composition));
        slot_is_current && active_slot_is_current
    }

    fn set_action_waker(&self, waker: Option<ThreadWaker>) {
        self.action_waker.set(waker);
        if let Some(client) = self.engine.borrow().as_ref() {
            client.set_connection_waker(waker);
        }
        self.presenter.set_waker(waker);
        if self.refresh.set_waker(waker) {
            self.wake_candidate_actions();
        }
    }

    fn wake_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
        } else if let Some(waker) = self.action_waker.get() {
            let _ = waker.wake();
        } else {
            self.start_candidate_refresh();
        }
    }

    fn client_id() -> String {
        format!(
            "tsf-{:x}-{:x}",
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
        }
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
        self.mode.reset(
            thread_id,
            compartment,
            open_compartment,
            self.self_weak.clone(),
        );
        let button: ITfLangBarItemButton = LanguageBarItem {
            state: Rc::clone(&self.mode),
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        let item: ITfLangBarItem = button.cast()?;
        let manager: ITfLangBarItemMgr = manager.cast()?;
        unsafe { manager.AddItem(&item)? };
        unsafe { item.Show(true)? };
        tsf_debug!("language bar item registered");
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
    yivacy_tests!(mod);
}
