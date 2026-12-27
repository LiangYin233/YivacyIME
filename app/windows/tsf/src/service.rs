mod candidate_navigation;
mod candidate_presenter;
mod com_server;
mod composition;
mod context;
mod display_attributes;
mod edit_session;
mod key_preflight;
mod key_routing;
mod language_bar;
mod runtime;
mod service_interfaces;

use candidate_presenter::CandidatePresenter;
use com_server::spawn_background_task;
pub(crate) use com_server::track_background_worker;
pub use com_server::{DllCanUnloadNow, DllGetClassObject};
use context::ContextDisabledWatch;
use key_preflight::{KeyPreflightAction, classify_preflight};
use key_routing::{is_modifier_key, key_identity, normalize_key, own_modifier_mask};
use runtime::request_settings_window;

use super::engine_client::EngineClient;
use super::notify::{ThreadNotifier, ThreadWaker};
use language_bar::{LanguageBarItem, LanguageBarRegistration, LanguageBarState, compartment_value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_NOINTERFACE, E_POINTER,
    RECT, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_PROP_ATTRIBUTE,
    IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl, ITfCategoryMgr,
    ITfCompartmentMgr, ITfComposition, ITfContext, ITfContextComposition, ITfContextView,
    ITfDisplayAttributeInfo, ITfDisplayAttributeInfo_Impl, ITfDisplayAttributeProvider,
    ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfEditRecord, ITfEditSession,
    ITfEditSession_Impl, ITfInsertAtSelection, ITfKeyEventSink, ITfKeyEventSink_Impl,
    ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemMgr, ITfProperty,
    ITfRange, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl, ITfTextInputProcessor_Impl,
    ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadFocusSink, ITfThreadFocusSink_Impl,
    ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl, TF_AE_NONE, TF_ANCHOR_END,
    TF_ANCHOR_START, TF_CT_COLORREF, TF_DA_COLOR, TF_DA_COLOR_0, TF_DEFAULT_SELECTION,
    TF_DISPLAYATTRIBUTE, TF_ES_ASYNC, TF_ES_ASYNCDONTCARE, TF_ES_READ, TF_ES_READWRITE,
    TF_IAS_QUERYONLY, TF_LC_DESTROY, TF_LS_SOLID, TF_S_ASYNC, TF_SELECTION, TF_SELECTIONSTYLE,
    TfLayoutCode,
};
use windows::core::{BSTR, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, Ref, implement};
use yivacy_ipc::ScreenRect;
use yivacy_ipc::engine::KeyIdentity;
use yivacy_ipc::engine::KeyPreflightRule;
use yivacy_ipc::engine::TextEdit;

/// Stable CLSID used by the installer, registry, and COM class factory.
pub const CLSID_YIVACY_IME: GUID = GUID::from_u128(yivacy_ipc::tsf_ids::CLSID_YIVACY_IME_U128);
/// Stable display-attribute GUID for the active pre-edit composition.
const GUID_YIVACY_COMPOSITION_ATTRIBUTE: GUID =
    GUID::from_u128(0x7b4f0ec9_7aa2_4f1e_9f6f_7d7c53a65e11);
use crate::debug::tsf_log;

fn tsf_error(stage: &str, error: &windows::core::Error) {
    tsf_log!(
        Debug,
        "{stage} failed (HRESULT 0x{:08x})",
        error.code().0 as u32
    );
}
fn tsf_result<T>(stage: &str, result: windows::core::Result<T>) -> windows::core::Result<T> {
    result.inspect_err(|error| tsf_error(stage, error))
}
pub(super) fn guard_com<T>(
    stage: &str,
    work: impl FnOnce() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => result,
        Err(_) => {
            tsf_log!(Error, "panic in {stage}");
            Err(windows::core::Error::from_hresult(E_FAIL))
        }
    }
}

/// Replaces a `RefCell` slot and drops the previous value after releasing the borrow.
pub(super) fn replace_slot<T>(cell: &RefCell<T>, value: T) {
    drop(cell.replace(value));
}

/// Clears an `Option` slot inside a `RefCell` and drops any previous value after releasing the borrow.
pub(super) fn clear_slot<T>(cell: &RefCell<Option<T>>) {
    drop(cell.take());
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

struct PreparedKey {
    identity: KeyIdentity,
    context_key: usize,
    action: Option<PreparedAction>,
}

enum PreparedAction {
    Engine {
        stroke: yivacy_ipc::engine::KeyStroke,
        symbol: Option<char>,
    },
    DeletePair(edit_session::EmptyPair),
}

#[derive(Default)]
struct CompositionSlot {
    composition: Option<ITfComposition>,
    /// Invalidates deferred edits when the host terminates this composition.
    generation: u64,
    in_own_edit: bool,
    anchor_session_pending: bool,
    anchor: RECT,
    cursor_utf16: u32,
}

#[implement(
    windows::Win32::UI::TextServices::ITfTextInputProcessorEx,
    ITfKeyEventSink,
    ITfDisplayAttributeProvider,
    ITfThreadMgrEventSink,
    ITfThreadFocusSink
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
    action_waker: Cell<Option<ThreadWaker>>,
    self_weak: Weak<SharedState>,
    engine: RefCell<Option<EngineClient>>,
    generation: Cell<u64>,
    active_context: RefCell<Option<ContextState>>,
    disabled_watch: RefCell<Option<ContextDisabledWatch>>,
    wake_pending: Cell<bool>,
    thread_manager: RefCell<Option<ITfThreadMgr>>,
    thread_manager_event_cookie: Cell<Option<u32>>,
    thread_focus_cookie: Cell<Option<u32>>,
    thread_id: Cell<u32>,
    mode: Rc<LanguageBarState>,
    observed_mode_generation: Cell<u64>,
    language_bar: RefCell<Option<LanguageBarRegistration>>,
    /// True while this thread is inside one of our callbacks, so a message
    /// the host dispatches from inside a key callback cannot start a second
    /// edit session.
    busy: Cell<bool>,
    /// Set when input is disabled during a callback and consumed as soon as
    /// the outermost callback returns.
    pending_disabled_cancellation: Cell<bool>,
    /// Local key-down preflight rules answering whether the engine consumes a key.
    preflight: RefCell<Arc<[KeyPreflightRule]>>,
    /// True while the backend reports no dictionary sources and has not shown the guide yet.
    needs_dictionary_guide: Cell<bool>,
    /// Key-down already classified by `OnTestKeyDown`, so `OnKeyDown` reuses
    /// the decision and normalized stroke instead of routing a key the host kept.
    prepared_key: Cell<Option<PreparedKey>>,
    /// The key whose release completes an armed local toggle.
    tap_release: Cell<Option<KeyIdentity>>,
    ctrl_mouse: Cell<Option<service_interfaces::CtrlMouseWatch>>,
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
        if !self.was_busy {
            if self.state.pending_disabled_cancellation.replace(false) {
                self.state.cancel_disabled_input();
            }
            if self.state.wake_pending.replace(false) {
                self.state.wake_candidate_actions();
            }
        }
    }
}

struct ContextState {
    key: usize,
    _context: ITfContext,
    document_manager: Option<ITfDocumentMgr>,
    /// True while the backend holds a live session for this context.
    attached: bool,
    /// Last composition edit applied on this TSF context.
    session: Option<TextEdit>,
    /// Last caret and renderer notification sent for this context.
    last_presentation: Option<(ScreenRect, yivacy_ipc::CandidatePresentation)>,
    composition: Rc<RefCell<CompositionSlot>>,
    layout_source: ITfSource,
    layout_sink_cookie: u32,
    edit_sink_cookie: Option<u32>,
}

impl ContextState {
    fn composing(&self) -> bool {
        self.session.as_ref().is_some_and(|edit| edit.composing)
    }
}

impl Drop for ContextState {
    fn drop(&mut self) {
        if let Some(cookie) = self.edit_sink_cookie.take() {
            let _ = unsafe { self.layout_source.UnadviseSink(cookie) };
        }
        let _ = unsafe { self.layout_source.UnadviseSink(self.layout_sink_cookie) };
    }
}

impl SharedState {
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|self_weak| Self {
            presenter: CandidatePresenter::new(),
            action_waker: Cell::new(None),
            self_weak: self_weak.clone(),
            engine: RefCell::new(None),
            generation: Cell::new(0),
            active_context: RefCell::new(None),
            disabled_watch: RefCell::new(None),
            wake_pending: Cell::new(false),
            thread_manager: RefCell::new(None),
            thread_manager_event_cookie: Cell::new(None),
            thread_focus_cookie: Cell::new(None),
            thread_id: Cell::new(0),
            mode: Rc::new(LanguageBarState::default()),
            observed_mode_generation: Cell::new(0),
            language_bar: RefCell::new(None),
            busy: Cell::new(false),
            pending_disabled_cancellation: Cell::new(false),
            preflight: RefCell::new(Arc::from([])),
            needs_dictionary_guide: Cell::new(false),
            prepared_key: Cell::new(None),
            tap_release: Cell::new(None),
            ctrl_mouse: Cell::new(None),
            last_key_was_digit: Cell::new(false),
            pending_edit_sessions: Cell::new(0),
        })
    }

    pub(super) fn note_unclaimed_key_down(
        &self,
        stroke: &yivacy_ipc::engine::KeyStroke,
        composing: bool,
    ) {
        if is_modifier_key(stroke.virtual_key) {
            return;
        }
        let is_plain_digit = !composing
            && stroke.modifiers.0 == 0
            && matches!(stroke.unicode, Some(ch) if ch.is_ascii_digit())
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
                .filter(|state| state.key == context_key && state.attached)
                .is_some_and(|state| Rc::ptr_eq(&state.composition, composition));
        slot_is_current && active_slot_is_current
    }

    fn set_action_waker(&self, waker: Option<ThreadWaker>) {
        self.action_waker.set(waker);
        if let Some(client) = self.engine.borrow().as_ref() {
            client.set_action_waker(waker);
        }
        self.presenter.set_waker(waker);
    }

    fn wake_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
        } else if let Some(waker) = self.action_waker.get() {
            let _ = waker.wake();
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
        if compartment_value(&open_compartment).is_none_or(|value| value == 0) {
            let open_value = variant_i4(1);
            let _ = unsafe { open_compartment.SetValue(thread_id, &open_value) };
        }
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
        tsf_log!(Info, "language bar item registered");
        replace_slot(
            &self.language_bar,
            Some(LanguageBarRegistration { manager, item }),
        );
        Ok(())
    }

    fn remove_language_bar(&self) {
        let registration = self.language_bar.borrow_mut().take();
        if let Some(registration) = registration
            && let Err(error) = unsafe { registration.manager.RemoveItem(&registration.item) }
        {
            tsf_error("language bar RemoveItem", &error);
        }
        self.mode.clear();
    }
}

/// Called by the native regsvr32 process, outside the text service lifecycle.
#[cfg(target_pointer_width = "64")]
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> windows::core::HRESULT {
    let Some(dll) = runtime::current_module_path() else {
        return windows::Win32::Foundation::E_FAIL;
    };
    yivacy_registration::register_privileged(dll, &dll.with_file_name("yivacy_tsf_x86.dll")).into()
}

#[cfg(target_pointer_width = "64")]
#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> windows::core::HRESULT {
    yivacy_registration::unregister_privileged().into()
}

/// regsvr32 /n /i changes only the calling user's enabled profile.
#[cfg(target_pointer_width = "64")]
#[unsafe(no_mangle)]
pub extern "system" fn DllInstall(
    install: windows::core::BOOL,
    _: windows::core::PCWSTR,
) -> windows::core::HRESULT {
    if install.as_bool() {
        yivacy_registration::enable_current_user()
    } else {
        yivacy_registration::disable_current_user()
    }
    .into()
}

#[cfg(test)]
mod tests {
    include!("service/tests.rs");
    yivacy_tests!(service);
}
