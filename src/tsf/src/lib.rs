//! Minimal TSF COM service and current-user registration helpers.
//!
//! This boundary implements TSF profile registration, COM class activation,
//! apartment-threaded service lifetime, key routing, and UTF-16 composition
//! updates. It owns no algorithm state: every session lives in the backend
//! process reached over the engine channel, and candidate-window rendering lives
//! in the separate Tauri/WebView2 process. This crate therefore compiles against
//! `yivacy-ipc` only, which is what keeps a backend change from forcing a TSF
//! host restart.

mod bridge;
#[cfg(windows)]
mod data;
mod debug;

#[cfg(windows)]
pub mod engine_client;

#[cfg(windows)]
mod notify;

#[cfg(windows)]
mod transport;

pub use bridge::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, route_for_key, route_for_mode, virtual_key, CompositionState,
    InputMode, KeyRoute, TsfAction, TsfKeyEvent,
};
pub use yivacy_ipc::CandidateNav;

#[cfg(not(windows))]
/// Portable placeholder retained so `cargo test --workspace` can run on CI hosts.
pub fn platform_available() -> bool {
    false
}

#[cfg(windows)]
mod windows_tsf {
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
        ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr,
        ITfEditSession, ITfEditSession_Impl, ITfInputProcessorProfileMgr, ITfKeyEventSink,
        ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfLangBarItem, ITfLangBarItemButton,
        ITfLangBarItemMgr, ITfProperty, ITfRange, ITfSource, ITfTextInputProcessor,
        ITfTextInputProcessor_Impl, ITfThreadMgr, ITfThreadMgrEventSink,
        ITfThreadMgrEventSink_Impl, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
        GUID_PROP_ATTRIBUTE, GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
        GUID_TFCAT_TIPCAP_COMLESS, GUID_TFCAT_TIPCAP_DUALMODE,
        GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT, GUID_TFCAT_TIPCAP_SECUREMODE,
        GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD, TF_AE_NONE, TF_ANCHOR_END,
        TF_CT_COLORREF, TF_DA_COLOR, TF_DA_COLOR_0, TF_DISPLAYATTRIBUTE, TF_ES_READWRITE,
        TF_ES_SYNC, TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_FORSESSION, TF_LS_SOLID,
        TF_SELECTION, TF_SELECTIONSTYLE,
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

    #[implement(ITfDisplayAttributeInfo)]
    struct CompositionAttributeInfo;

    impl ITfDisplayAttributeInfo_Impl for CompositionAttributeInfo_Impl {
        fn GetGUID(&self) -> windows::core::Result<GUID> {
            Ok(GUID_YIVACY_COMPOSITION_ATTRIBUTE)
        }

        fn GetDescription(&self) -> windows::core::Result<BSTR> {
            Ok(BSTR::from("Yivacy composition"))
        }

        fn GetAttributeInfo(
            &self,
            attribute: *mut TF_DISPLAYATTRIBUTE,
        ) -> windows::core::Result<()> {
            if attribute.is_null() {
                return Err(E_POINTER.into());
            }
            let mut value = TF_DISPLAYATTRIBUTE::default();
            value.crText = TF_DA_COLOR {
                r#type: TF_CT_COLORREF,
                Anonymous: TF_DA_COLOR_0 {
                    cr: COLORREF(0x00000000),
                },
            };
            value.lsStyle = TF_LS_SOLID;
            value.crLine = TF_DA_COLOR {
                r#type: TF_CT_COLORREF,
                Anonymous: TF_DA_COLOR_0 {
                    cr: COLORREF(0x00a05a00),
                },
            };
            // SAFETY: the caller supplied a non-null output pointer for this COM method.
            unsafe { *attribute = value };
            Ok(())
        }

        fn SetAttributeInfo(
            &self,
            _attribute: *const TF_DISPLAYATTRIBUTE,
        ) -> windows::core::Result<()> {
            Ok(())
        }

        fn Reset(&self) -> windows::core::Result<()> {
            Ok(())
        }
    }

    #[implement(IEnumTfDisplayAttributeInfo)]
    struct CompositionAttributeEnumerator {
        yielded: Cell<bool>,
    }

    impl IEnumTfDisplayAttributeInfo_Impl for CompositionAttributeEnumerator_Impl {
        fn Clone(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
            Ok(CompositionAttributeEnumerator {
                yielded: Cell::new(self.yielded.get()),
            }
            .into())
        }

        fn Next(
            &self,
            count: u32,
            values: *mut Option<ITfDisplayAttributeInfo>,
            fetched: *mut u32,
        ) -> windows::core::Result<()> {
            if values.is_null() || fetched.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: COM supplies an output array with at least `count` entries.
            unsafe { *fetched = 0 };
            if count == 0 || self.yielded.replace(true) {
                return Ok(());
            }
            // SAFETY: the output array and fetched pointer were validated above.
            unsafe {
                *values = Some(CompositionAttributeInfo.into());
                *fetched = 1;
            }
            Ok(())
        }

        fn Reset(&self) -> windows::core::Result<()> {
            self.yielded.set(false);
            Ok(())
        }

        fn Skip(&self, count: u32) -> windows::core::Result<()> {
            if count > 0 {
                self.yielded.set(true);
            }
            Ok(())
        }
    }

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

    impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
        fn EnumDisplayAttributeInfo(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
            Ok(CompositionAttributeEnumerator {
                yielded: Cell::new(false),
            }
            .into())
        }

        fn GetDisplayAttributeInfo(
            &self,
            guid: *const GUID,
        ) -> windows::core::Result<ITfDisplayAttributeInfo> {
            if guid.is_null() {
                return Err(E_POINTER.into());
            }
            if unsafe { *guid } == GUID_YIVACY_COMPOSITION_ATTRIBUTE {
                Ok(CompositionAttributeInfo.into())
            } else {
                Err(E_NOINTERFACE.into())
            }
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
        /// Last contents associated with this context, reused on focus return.
        last_candidate_snapshot: Option<CandidateSnapshot>,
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
            if self.candidate_owner.get() == Some(key) {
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
            for key in live {
                let revision = self.cached_revision(key);
                self.commit_preedit_literally(key);
                self.publish_ended_view(key, revision);
            }
            for (_, state) in self.contexts.borrow_mut().iter_mut() {
                state.attached = false;
                state.view = None;
            }
            let mut visibility = self.candidate_visibility.get();
            let visible = visibility.on_service_focus_lost();
            self.candidate_visibility.set(visibility);
            self.publish_owner_visibility(visible);
        }

        /// Ends one composition by inserting the pending pre-edit text verbatim.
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
            if let Err(error) = request_update(
                &context,
                self.thread_id.get(),
                &update,
                composition,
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

        /// Publishes one ended view so the candidate window hides with its
        /// composition.
        ///
        /// Every path that ends a composition publishes this: the window layer
        /// derives show and hide from `visible`, so a path that only clears
        /// bridge state would leave the candidates on screen.
        fn publish_ended_view(&self, key: usize, revision: u64) {
            let (context_id, anchor, is_owner) = {
                let contexts = self.contexts.borrow();
                let Some(state) = contexts.get(&key) else {
                    return;
                };
                (
                    state.context_id.clone(),
                    state
                        .last_candidate_snapshot
                        .as_ref()
                        .map_or(ScreenRect::default(), |snapshot| snapshot.anchor),
                    self.candidate_owner.get() == Some(key),
                )
            };
            let Ok(mut snapshot) = candidate_snapshot(&ended_view(revision), &context_id, anchor)
            else {
                return;
            };
            if is_owner {
                let mut visibility = self.candidate_visibility.get();
                snapshot.visible = visibility.on_view_update(false);
                self.candidate_visibility.set(visibility);
            }
            if let Some(state) = self.contexts.borrow_mut().get_mut(&key) {
                state.last_candidate_snapshot = Some(snapshot.clone());
            }
            if is_owner {
                self.send_candidate_snapshot(snapshot);
            }
        }

        fn send_candidate_snapshot(&self, snapshot: CandidateSnapshot) {
            if let Some(transport) = self.transport.borrow().as_ref() {
                let _ = transport.send_snapshot(snapshot);
            }
        }

        fn publish_owner_visibility(&self, visible: bool) {
            let Some(key) = self.candidate_owner.get() else {
                return;
            };
            let snapshot = {
                let mut contexts = self.contexts.borrow_mut();
                let Some(state) = contexts.get_mut(&key) else {
                    return;
                };
                let Some(mut snapshot) = state.last_candidate_snapshot.clone() else {
                    return;
                };
                snapshot.visible = visible;
                state.last_candidate_snapshot = Some(snapshot.clone());
                snapshot
            };
            self.send_candidate_snapshot(snapshot);
        }

        fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
            let matches_candidate_document = self
                .candidate_owner
                .get()
                .and_then(|key| {
                    let contexts = self.contexts.borrow();
                    contexts
                        .get(&key)
                        .and_then(|state| state.document_manager.as_ref())
                        .zip(focus)
                        .map(|(candidate, focused)| {
                            Interface::as_raw(candidate) == Interface::as_raw(focused)
                        })
                })
                .unwrap_or(false);
            let mut visibility = self.candidate_visibility.get();
            let visible = visibility.on_document_focus(matches_candidate_document);
            self.candidate_visibility.set(visibility);
            self.publish_owner_visibility(visible);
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
                    let viewport = state.viewport.as_ref().filter(|viewport| {
                        view.is_some_and(|view| view.revision == viewport.revision)
                    });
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
                last_candidate_snapshot: None,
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
            let anchor = match request_update(
                &context,
                self.thread_id.get(),
                &view,
                composition,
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
                if let Some(state) = self.contexts.borrow_mut().get_mut(&key) {
                    state.last_candidate_snapshot = Some(snapshot.clone());
                }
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
            for key in keys {
                let revision = self.cached_revision(key);
                let composing = self.composing(key);
                self.detach_context(key);
                if composing {
                    self.publish_ended_view(key, revision);
                }
            }
            let mut visibility = self.candidate_visibility.get();
            let visible = visibility.hide();
            self.candidate_visibility.set(visibility);
            self.publish_owner_visibility(visible);
            self.candidate_owner.set(None);
        }

        fn install_language_bar(
            &self,
            manager: &ITfThreadMgr,
            thread_id: u32,
        ) -> windows::core::Result<()> {
            let compartment_manager: ITfCompartmentMgr = manager.cast()?;
            let compartment = unsafe {
                compartment_manager
                    .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)?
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

    impl ITfTextInputProcessor_Impl for TextService_Impl {
        fn Activate(
            &self,
            thread_manager: Ref<ITfThreadMgr>,
            thread_id: u32,
        ) -> windows::core::Result<()> {
            tsf_debug("Activate entered");
            runtime_log(&format!("Activate entered thread_id={thread_id}"));
            self.remove_language_bar();
            self.notifier.borrow_mut().take();
            self.transport.borrow_mut().take();
            self.engine.borrow_mut().take();
            self.thread_manager.borrow_mut().take();
            self.contexts.borrow_mut().clear();
            self.generation.set(0);
            self.thread_id.set(thread_id);
            self.busy.set(false);
            self.candidate_owner.set(None);
            self.candidate_visibility
                .set(CandidateVisibility::default());
            self.thread_manager_event_cookie.set(None);
            ensure_runtime_processes();

            let manager = thread_manager.ok()?.clone();
            let event_source: ITfSource = manager.cast()?;
            if let Err(error) = self.install_language_bar(&manager, thread_id) {
                runtime_log(&format!(
                    "language bar install failed hresult=0x{:08x}",
                    error.code().0 as u32
                ));
                tsf_error("language bar AddItem", &error);
            } else {
                runtime_log("language bar item registered");
            }
            let key_sink: ITfKeyEventSink = self.to_interface();
            let keystroke_manager: ITfKeystrokeMgr =
                tsf_result("QueryInterface(ITfKeystrokeMgr)", manager.cast())?;
            let focus_sink: ITfThreadMgrEventSink = self.to_interface();
            let focus_sink_unknown: IUnknown = focus_sink.cast()?;
            tsf_result("AdviseKeyEventSink", unsafe {
                keystroke_manager.AdviseKeyEventSink(thread_id, &key_sink, true)
            })?;
            let focus_cookie = match unsafe {
                event_source.AdviseSink(&ITfThreadMgrEventSink::IID, &focus_sink_unknown)
            } {
                Ok(cookie) => cookie,
                Err(error) => {
                    let _ = unsafe { keystroke_manager.UnadviseKeyEventSink(thread_id) };
                    return Err(error);
                }
            };
            self.thread_manager_event_cookie.set(Some(focus_cookie));
            self.thread_manager.borrow_mut().replace(manager);
            match CandidateTransport::start() {
                Ok(transport) => {
                    runtime_log("candidate transport started");
                    self.transport.borrow_mut().replace(transport);
                }
                Err(error) => {
                    runtime_log(&format!(
                        "candidate transport startup failed error={}",
                        error
                    ));
                    tsf_debug(&format!(
                        "candidate transport startup failed (error {})",
                        error.raw_os_error().unwrap_or_default()
                    ));
                }
            }
            // The wake window is what makes a candidate click apply at once: the
            // UI pipe worker posts it, and the host's message pump dispatches the
            // callback on this thread, the only thread allowed to edit the
            // contexts this service owns. Without it a click still applies, but
            // only when the next key event drains the queue.
            let state = Rc::clone(&self.state);
            match ThreadNotifier::create(move || state.apply_woken_candidate_actions()) {
                Some(notifier) => {
                    let waker = notifier.waker();
                    if let Some(transport) = self.transport.borrow().as_ref() {
                        transport.set_action_waker(move || {
                            if !waker.wake() {
                                tsf_debug("candidate wake lost; the click waits for the next key");
                            }
                        });
                    }
                    self.notifier.borrow_mut().replace(notifier);
                    tsf_debug("candidate wake window ready");
                }
                None => tsf_debug("candidate wake window unavailable; clicks wait for a key"),
            }
            match EngineClient::start(self.client_id.clone()) {
                Ok(client) => {
                    tsf_debug(&format!(
                        "engine client started for client {}",
                        client.client_id()
                    ));
                    let connected = client.wait_connected(Duration::from_secs(2));
                    tsf_debug(&format!(
                        "engine initial connection {}",
                        if connected { "ready" } else { "pending" }
                    ));
                    self.engine.borrow_mut().replace(client);
                }
                Err(error) => {
                    tsf_debug(&format!(
                        "engine client startup failed (error {})",
                        error.raw_os_error().unwrap_or_default()
                    ));
                }
            }
            self.thread_id.set(thread_id);
            tsf_debug("Activate completed");
            runtime_log("Activate completed");
            Ok(())
        }

        fn Deactivate(&self) -> windows::core::Result<()> {
            tsf_debug("Deactivate entered");
            // Drop the wake window first, so a message that is already queued
            // cannot apply an action while the transport is being torn down.
            self.notifier.borrow_mut().take();
            self.busy.set(false);
            self.detach_all();
            self.remove_language_bar();
            self.transport.borrow_mut().take();
            self.engine.borrow_mut().take();
            let manager = self.thread_manager.borrow_mut().take();
            let thread_id = self.thread_id.replace(0);
            self.contexts.borrow_mut().clear();
            if let Some(manager) = manager {
                let event_unadvise = if let Some(cookie) = self.thread_manager_event_cookie.take() {
                    manager
                        .cast::<ITfSource>()
                        .and_then(|event_source| unsafe { event_source.UnadviseSink(cookie) })
                } else {
                    Ok(())
                };
                let key_unadvise =
                    manager
                        .cast::<ITfKeystrokeMgr>()
                        .and_then(|keystroke_manager| unsafe {
                            keystroke_manager.UnadviseKeyEventSink(thread_id)
                        });
                event_unadvise?;
                key_unadvise?;
            }
            Ok(())
        }
    }

    impl ITfKeyEventSink_Impl for TextService_Impl {
        fn OnSetFocus(&self, foreground: windows::core::BOOL) -> windows::core::Result<()> {
            if !foreground.as_bool() {
                self.on_service_focus_lost();
            }
            Ok(())
        }

        fn OnTestKeyDown(
            &self,
            context: Ref<ITfContext>,
            wparam: windows::Win32::Foundation::WPARAM,
            lparam: windows::Win32::Foundation::LPARAM,
        ) -> windows::core::Result<windows::core::BOOL> {
            // The answer comes from the cached composition state, never from an
            // inter-process round trip. The reconciliation pass only reacts to a
            // backend that went away.
            let _busy = self.enter_callback();
            self.reconcile();
            let Ok(context) = context.ok() else {
                return Ok(false.into());
            };
            let event = normalize_key(wparam, lparam);
            let key = context_key(context);
            match route_for_mode(self.mode.mode(), event, self.key_state(key)) {
                KeyRoute::PassThrough => Ok(false.into()),
                KeyRoute::Action(_) if !self.engine_connected() => {
                    tsf_debug("engine unavailable; key passed through");
                    Ok(false.into())
                }
                KeyRoute::Action(_) => Ok(true.into()),
                KeyRoute::ToggleMode => Ok(true.into()),
                KeyRoute::EndComposition => {
                    // A key the profile cannot accept must not leave its
                    // composition behind, and only here is the document still
                    // ours to end: the TSF contract routes a key refused by
                    // `OnTestKeyDown` straight to the host, so `OnKeyDown` is
                    // not asked again and the host would otherwise type the
                    // character into a live composition. Ending is idempotent -
                    // a second call sees no composition - so a host that does
                    // re-ask (or never asks here at all) lands on the same
                    // state through `OnKeyDown`.
                    self.end_composition_for_host(key);
                    Ok(false.into())
                }
            }
        }

        fn OnTestKeyUp(
            &self,
            _context: Ref<ITfContext>,
            _wparam: windows::Win32::Foundation::WPARAM,
            _lparam: windows::Win32::Foundation::LPARAM,
        ) -> windows::core::Result<windows::core::BOOL> {
            Ok(false.into())
        }

        fn OnKeyDown(
            &self,
            context: Ref<ITfContext>,
            wparam: windows::Win32::Foundation::WPARAM,
            lparam: windows::Win32::Foundation::LPARAM,
        ) -> windows::core::Result<windows::core::BOOL> {
            let _busy = self.enter_callback();
            self.reconcile();
            self.apply_pending_candidate_actions();
            let event = normalize_key(wparam, lparam);
            let context = context.ok()?.clone();
            let key = context_key(&context);
            match route_for_mode(self.mode.mode(), event, self.key_state(key)) {
                KeyRoute::PassThrough => Ok(false.into()),
                KeyRoute::ToggleMode => {
                    if let Err(error) = self.mode.toggle() {
                        tsf_debug(&format!("Shift input mode toggle failed: {error}"));
                    } else {
                        self.reconcile_input_mode();
                    }
                    Ok(true.into())
                }
                KeyRoute::EndComposition => {
                    // Hosts that never call `OnTestKeyDown` (wordpad, for one)
                    // route the key straight here, and a host that does re-ask
                    // after refusing it lands here too; ending an already ended
                    // composition is a no-op.
                    self.end_composition_for_host(key);
                    Ok(false.into())
                }
                KeyRoute::Action(action) => {
                    Ok(self.apply_host_action(&context, key, action).into())
                }
            }
        }

        fn OnKeyUp(
            &self,
            _context: Ref<ITfContext>,
            _wparam: windows::Win32::Foundation::WPARAM,
            _lparam: windows::Win32::Foundation::LPARAM,
        ) -> windows::core::Result<windows::core::BOOL> {
            Ok(false.into())
        }

        fn OnPreservedKey(
            &self,
            _context: Ref<ITfContext>,
            _guid: *const GUID,
        ) -> windows::core::Result<windows::core::BOOL> {
            Ok(false.into())
        }
    }

    impl ITfThreadMgrEventSink_Impl for TextService_Impl {
        fn OnInitDocumentMgr(&self, _document: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
            Ok(())
        }

        fn OnUninitDocumentMgr(&self, _document: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
            Ok(())
        }

        fn OnSetFocus(
            &self,
            focused_document: Ref<ITfDocumentMgr>,
            _previous_document: Ref<ITfDocumentMgr>,
        ) -> windows::core::Result<()> {
            self.on_document_focus(focused_document.ok().ok());
            Ok(())
        }

        fn OnPushContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
            Ok(())
        }

        fn OnPopContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
            Ok(())
        }
    }

    #[implement(windows::Win32::UI::TextServices::ITfCompositionSink)]
    struct CompositionSink {
        composition: std::rc::Weak<RefCell<CompositionSlot>>,
        state: Weak<SharedState>,
        context_key: usize,
    }

    impl windows::Win32::UI::TextServices::ITfCompositionSink_Impl for CompositionSink_Impl {
        fn OnCompositionTerminated(
            &self,
            _ec: u32,
            composition: Ref<ITfComposition>,
        ) -> windows::core::Result<()> {
            let Ok(terminated) = composition.ok() else {
                return Ok(());
            };
            let is_current = if let Some(slot) = self.composition.upgrade() {
                let mut slot = slot.borrow_mut();
                let is_current = slot.composition.as_ref().is_some_and(|current| {
                    Interface::as_raw(current) == Interface::as_raw(terminated)
                });
                if is_current {
                    slot.composition = None;
                }
                is_current
            } else {
                false
            };
            if is_current {
                if let Some(state) = self.state.upgrade() {
                    state.on_composition_terminated(self.context_key);
                }
            }
            Ok(())
        }
    }

    #[implement(ITfEditSession)]
    struct EditSession {
        context: ITfContext,
        update: SessionView,
        composition: Rc<RefCell<CompositionSlot>>,
        anchor: Rc<RefCell<RECT>>,
        state: Weak<SharedState>,
        context_key: usize,
    }

    impl ITfEditSession_Impl for EditSession_Impl {
        fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
            tsf_debug("DoEditSession entered");
            apply_update(
                &self.context,
                ec,
                &self.update,
                &self.composition,
                &self.anchor,
                self.state.clone(),
                self.context_key,
            )
        }
    }

    fn request_update(
        context: &ITfContext,
        thread_id: u32,
        update: &SessionView,
        composition: Rc<RefCell<CompositionSlot>>,
        state: Weak<SharedState>,
        context_key: usize,
    ) -> windows::core::Result<RECT> {
        let anchor = Rc::new(RefCell::new(RECT::default()));
        let edit_session: ITfEditSession = EditSession {
            context: context.clone(),
            update: update.clone(),
            composition,
            anchor: Rc::clone(&anchor),
            state,
            context_key,
        }
        .into();
        unsafe {
            let request_result =
                context.RequestEditSession(thread_id, &edit_session, TF_ES_SYNC | TF_ES_READWRITE);
            let session_result = request_result?;
            if session_result.is_err() {
                tsf_error(
                    "RequestEditSession edit session",
                    &windows::core::Error::from_hresult(session_result),
                );
                session_result.ok()?;
            }
        }
        let rect = *anchor.borrow();
        Ok(rect)
    }

    fn context_key(context: &ITfContext) -> usize {
        Interface::as_raw(context) as usize
    }

    fn apply_display_attribute(
        context: &ITfContext,
        ec: u32,
        range: &ITfRange,
    ) -> windows::core::Result<()> {
        use std::mem::ManuallyDrop;
        use windows::Win32::System::Variant::{
            VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4,
        };

        let category: ITfCategoryMgr =
            unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
        let atom = unsafe { category.RegisterGUID(&GUID_YIVACY_COMPOSITION_ATTRIBUTE)? };
        let property: ITfProperty = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE)? };
        let value = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_I4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { lVal: atom as i32 },
                }),
            },
        };
        unsafe { property.SetValue(ec, range, &value)? };
        Ok(())
    }
    fn apply_update(
        context: &ITfContext,
        ec: u32,
        update: &SessionView,
        composition: &Rc<RefCell<CompositionSlot>>,
        anchor: &Rc<RefCell<RECT>>,
        state: Weak<SharedState>,
        context_key: usize,
    ) -> windows::core::Result<()> {
        let existing = composition.borrow().composition.clone();
        let current = if let Some(current) = existing {
            current
        } else if update.preedit_utf16.is_empty() && update.commit_utf16.is_none() {
            return Ok(());
        } else {
            let mut selections = [TF_SELECTION {
                range: std::mem::ManuallyDrop::new(None),
                style: TF_SELECTIONSTYLE {
                    ase: TF_AE_NONE,
                    fInterimChar: false.into(),
                },
            }];
            let mut fetched = 0;
            tsf_result("GetSelection", unsafe {
                context.GetSelection(ec, 0, &mut selections, &mut fetched)
            })?;
            if fetched == 0 {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            let range = unsafe { std::mem::ManuallyDrop::take(&mut selections[0].range) }
                .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
            let composition_context: ITfContextComposition = context.cast()?;
            let sink: windows::Win32::UI::TextServices::ITfCompositionSink = CompositionSink {
                composition: Rc::downgrade(composition),
                state,
                context_key,
            }
            .into();
            let started = tsf_result("StartComposition", unsafe {
                composition_context.StartComposition(ec, &range, &sink)
            })?;
            composition.borrow_mut().composition = Some(started.clone());
            started
        };

        let range: ITfRange = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
        if let Some(commit) = &update.commit_utf16 {
            unsafe { range.SetText(ec, 0, commit)? };
            unsafe { current.EndComposition(ec)? };
            composition.borrow_mut().composition = None;
            tsf_result("Range.Collapse(commit)", unsafe {
                range.Collapse(ec, TF_ANCHOR_END)
            })?;
            let selection = TF_SELECTION {
                range: std::mem::ManuallyDrop::new(Some(range)),
                style: TF_SELECTIONSTYLE {
                    ase: TF_AE_NONE,
                    fInterimChar: false.into(),
                },
            };
            tsf_result("Context.SetSelection(commit)", unsafe {
                context.SetSelection(ec, &[selection])
            })?;
        } else if update.end_composition {
            unsafe {
                range.SetText(ec, 0, &[])?;
                current.EndComposition(ec)?;
            }
            composition.borrow_mut().composition = None;
        } else {
            tsf_result("Range.SetText(preedit)", unsafe {
                range.SetText(ec, 0, &update.preedit_utf16)
            })?;
            tsf_result(
                "Range.SetCompositionAttribute",
                apply_display_attribute(context, ec, &range),
            )?;
            tsf_result("Range.Collapse", unsafe {
                range.Collapse(ec, TF_ANCHOR_END)
            })?;
            let selection = TF_SELECTION {
                range: std::mem::ManuallyDrop::new(Some(range)),
                style: TF_SELECTIONSTYLE {
                    ase: TF_AE_NONE,
                    fInterimChar: false.into(),
                },
            };
            tsf_result("Context.SetSelection", unsafe {
                context.SetSelection(ec, &[selection])
            })?;
        }
        if !update.end_composition && update.commit_utf16.is_none() {
            if let Ok(view) = unsafe { context.GetActiveView() } {
                // GetTextExt must use a range fetched after SetText; the range
                // captured before the update can be empty for the first key.
                let text_ext_range = unsafe { current.GetRange() }?;
                let mut rect = RECT::default();
                let mut clipped = false.into();
                if unsafe { view.GetTextExt(ec, &text_ext_range, &mut rect, &mut clipped) }.is_ok()
                {
                    *anchor.borrow_mut() = rect;
                }
            }
        }
        Ok(())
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

    #[implement(IClassFactory)]
    struct ClassFactory {
        _lifetime: ObjectLifetime,
    }

    impl ClassFactory {
        fn new() -> Self {
            Self {
                _lifetime: ObjectLifetime::new(),
            }
        }
    }

    impl IClassFactory_Impl for ClassFactory_Impl {
        fn CreateInstance(
            &self,
            outer: Ref<windows::core::IUnknown>,
            iid: *const GUID,
            output: *mut *mut std::ffi::c_void,
        ) -> windows::core::Result<()> {
            if output.is_null() || iid.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: the output pointer was validated above and belongs to COM.
            unsafe { *output = std::ptr::null_mut() };
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let state = Rc::new_cyclic(|self_weak| SharedState {
                self_weak: self_weak.clone(),
                client_id: SharedState::client_id(),
                engine: RefCell::new(None),
                generation: Cell::new(0),
                contexts: RefCell::new(HashMap::new()),
                candidate_owner: Cell::new(None),
                candidate_visibility: Cell::new(CandidateVisibility::default()),
                thread_manager: RefCell::new(None),
                thread_manager_event_cookie: Cell::new(None),
                thread_id: Cell::new(0),
                transport: RefCell::new(None),
                context_serial: Cell::new(0),
                mode: Rc::new(LanguageBarState::default()),
                observed_mode_generation: Cell::new(0),
                language_bar: RefCell::new(None),
                busy: Cell::new(false),
            });
            let service: ITfTextInputProcessor = TextService {
                _lifetime: ObjectLifetime::new(),
                state,
                notifier: RefCell::new(None),
            }
            .into();
            // SAFETY: the caller supplies a valid COM IID and output slot.
            unsafe { service.query(iid, output).ok() }
        }

        fn LockServer(&self, lock: windows::core::BOOL) -> windows::core::Result<()> {
            if lock.as_bool() {
                SERVER_LOCKS.fetch_add(1, Ordering::SeqCst);
            } else {
                let _ = SERVER_LOCKS.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    Some(count.saturating_sub(1))
                });
            }
            Ok(())
        }
    }

    /// Standard COM class-factory entry point.
    ///
    /// # Safety
    ///
    /// COM callers must pass valid pointers to a class id, interface id, and
    /// writable output slot for the duration of this call.
    #[no_mangle]
    pub unsafe extern "system" fn DllGetClassObject(
        class_id: *const GUID,
        interface_id: *const GUID,
        output: *mut *mut std::ffi::c_void,
    ) -> HRESULT {
        if class_id.is_null() || interface_id.is_null() || output.is_null() {
            return E_POINTER;
        }
        // SAFETY: all ABI pointer parameters have been checked before dereferencing.
        let requested_class = unsafe { *class_id };
        let requested_interface = unsafe { *interface_id };
        if requested_class != CLSID_YIVACY_IME {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ClassFactory::new().into();
        // SAFETY: the IID and output slot are valid COM call parameters.
        unsafe { factory.query(&requested_interface, output) }
    }

    /// Standard COM unloadability probe.
    #[no_mangle]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        if LIVE_COM_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0
        {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn request_settings_window() {
        let sent = PipeStream::connect(UI_PIPE_NAME, Duration::from_millis(120))
            .ok()
            .and_then(|mut stream| {
                let hello = UiMessage::Hello {
                    protocol_version: UI_PROTOCOL_VERSION,
                    client_id: "tsf-control".to_owned(),
                };
                let payload = encode_ui_message(&hello).ok()?;
                write_frame_timeout(&mut stream, &payload, Duration::from_millis(120)).ok()?;
                let message =
                    encode_ui_message(&UiMessage::Candidate(CandidateMessage::SettingsOpen))
                        .ok()?;
                write_frame_timeout(&mut stream, &message, Duration::from_millis(120)).ok()?;
                Some(())
            })
            .is_some();
        if sent {
            return;
        }

        let Some(module_path) = current_module_path() else {
            tsf_debug("settings launch skipped: module path unavailable");
            return;
        };
        let Some(directory) = module_path.parent() else {
            tsf_debug("settings launch skipped: module directory unavailable");
            return;
        };
        let window_path = directory.join("yivacy-ui.exe");
        if !window_path.is_file() {
            tsf_debug("settings launch skipped: UI executable missing");
            return;
        }
        match Command::new(&window_path)
            .arg("--settings")
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
        {
            Ok(child) => tsf_debug(&format!("settings UI started pid={}", child.id())),
            Err(error) => tsf_debug(&format!("settings UI start failed: {error}")),
        }
    }
    fn current_module_path() -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        };

        let mut module = windows::Win32::Foundation::HMODULE::default();
        let address = DllGetClassObject as *const () as *const u16;
        unsafe {
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(address),
                &mut module,
            )
            .is_err()
            {
                return None;
            }
        }
        let mut path = [0u16; 32768];
        let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
        if length == 0 || length >= path.len() {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(
            &path[..length],
        )))
    }

    fn engine_pipe_ready() -> bool {
        let Ok(mut stream) = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(100))
        else {
            return false;
        };
        let hello = EngineRequest::Hello(HelloRequest {
            protocol_version: yivacy_ipc::engine::ENGINE_PROTOCOL_VERSION,
            client_id: "runtime-supervisor".to_owned(),
            client_build: env!("CARGO_PKG_VERSION").to_owned(),
        });
        let Ok(payload) = encode_engine_request(&hello) else {
            return false;
        };
        if write_frame_timeout(&mut stream, &payload, Duration::from_millis(100)).is_err() {
            return false;
        }
        let Ok(Some(frame)) = read_frame_timeout(&mut stream, Duration::from_millis(100)) else {
            return false;
        };
        matches!(
            decode_engine_response(&frame),
            Ok(EngineResponse::Hello(response))
                if response.protocol_version == yivacy_ipc::engine::ENGINE_PROTOCOL_VERSION
        )
    }

    fn runtime_pipe_ready(name: &str) -> bool {
        PipeStream::connect(name, Duration::from_millis(50)).is_ok()
    }

    /// Writes startup diagnostics even when opt-in TSF tracing is disabled.
    ///
    /// This path is deliberately separate from the input trace: it records only
    /// paths, process ids, endpoint state, and OS errors, never user text.
    fn runtime_log(message: &str) {
        use std::io::Write;
        let root = crate::data::root();
        let _ = crate::data::ensure_layout(&root);
        let path = crate::data::logs_dir(&root).join("tsf-runtime.log");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "Yivacy runtime pid={} {message}", std::process::id());
        }
    }

    fn candidate_ui_running() -> bool {
        let mutex_name: Vec<u16> = "Local\\YivacyIME-UI-v1\0".encode_utf16().collect();
        let mutex =
            unsafe { CreateMutexW(None, false, windows::core::PCWSTR(mutex_name.as_ptr())) };
        let Ok(mutex) = mutex else {
            return false;
        };
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        unsafe {
            let _ = CloseHandle(mutex);
        }
        exists
    }

    fn ensure_runtime_processes() {
        let Some(module_path) = current_module_path() else {
            runtime_log("launch skipped: module path unavailable");
            tsf_debug("runtime launch skipped: module path unavailable");
            return;
        };
        let Some(directory) = module_path.parent() else {
            runtime_log("launch skipped: module directory unavailable");
            tsf_debug("runtime launch skipped: module directory unavailable");
            return;
        };
        runtime_log(&format!(
            "module={} directory={}",
            module_path.display(),
            directory.display()
        ));
        let mutex_name: Vec<u16> = "Local\\YivacyIME-Runtime-v1\0".encode_utf16().collect();
        let mutex = unsafe { CreateMutexW(None, true, windows::core::PCWSTR(mutex_name.as_ptr())) };
        let Ok(mutex) = mutex else {
            runtime_log("launch skipped: mutex creation failed");
            tsf_debug("runtime launch skipped: mutex creation failed");
            return;
        };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            runtime_log("launch skipped: another runtime supervisor is active");
            unsafe {
                let _ = CloseHandle(mutex);
            }
            return;
        }
        let _ = RUNTIME_MUTEX.set(mutex.0 as isize);

        let logs_dir = crate::data::root();
        let _ = crate::data::ensure_layout(&logs_dir);
        let engine_ready = engine_pipe_ready();
        let server_path = directory.join("yivacy-server.exe");
        runtime_log(&format!(
            "server path={} exists={} endpoint_ready={}",
            server_path.display(),
            server_path.is_file(),
            engine_ready
        ));
        if !engine_ready && server_path.is_file() {
            let log_path = crate::data::logs_dir(&logs_dir).join("server.log");
            let stdout = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path);
            let stderr = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path);
            let result = match (stdout, stderr) {
                (Ok(stdout), Ok(stderr)) => {
                    let mut command = Command::new(&server_path);
                    command
                        .arg("--log")
                        .arg(&log_path)
                        .arg("--data-dir")
                        .arg(logs_dir.as_path());
                    command
                        .current_dir(directory)
                        .stdin(Stdio::null())
                        .stdout(Stdio::from(stdout))
                        .stderr(Stdio::from(stderr))
                        .creation_flags(0x0800_0000)
                        .spawn()
                }
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
            match result {
                Ok(child) => {
                    runtime_log(&format!(
                        "engine started pid={} log={}",
                        child.id(),
                        log_path.display()
                    ));
                    tsf_debug("runtime engine started");
                }
                Err(error) => {
                    runtime_log(&format!("engine start failed error={error}"));
                    tsf_debug(&format!("runtime engine start failed: {error}"));
                }
            }
        } else if !engine_ready {
            runtime_log("engine start skipped: executable missing");
        }

        let candidate_ready = runtime_pipe_ready(UI_PIPE_NAME);
        let window_path = directory.join("yivacy-ui.exe");
        runtime_log(&format!(
            "ui path={} exists={} endpoint_ready={}",
            window_path.display(),
            window_path.is_file(),
            candidate_ready
        ));
        if !candidate_ready {
            if candidate_ui_running() {
                runtime_log("ui endpoint unavailable while UI process is running");
                tsf_debug("runtime UI process exists but its Named Pipe is unavailable");
            } else if window_path.is_file() {
                let log_path = crate::data::logs_dir(&logs_dir).join("ui.log");
                let stdout = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path);
                let stderr = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path);
                let result = match (stdout, stderr) {
                    (Ok(stdout), Ok(stderr)) => Command::new(&window_path)
                        .current_dir(directory)
                        .stdin(Stdio::null())
                        .stdout(Stdio::from(stdout))
                        .stderr(Stdio::from(stderr))
                        .creation_flags(0x0800_0000)
                        .spawn(),
                    (Err(error), _) | (_, Err(error)) => Err(error),
                };
                match result {
                    Ok(child) => {
                        runtime_log(&format!(
                            "ui started pid={} log={}",
                            child.id(),
                            log_path.display()
                        ));
                        tsf_debug("runtime candidate window started");
                    }
                    Err(error) => {
                        runtime_log(&format!("ui start failed error={error}"));
                        tsf_debug(&format!("runtime candidate window start failed: {error}"));
                    }
                }
            } else {
                runtime_log("ui start skipped: executable missing");
                tsf_debug("runtime UI start skipped: executable missing");
            }
        }
        unsafe {
            let _ = CloseHandle(mutex);
        }
    }

    /// Activates the registered Yivacy profile for the current TSF session.
    pub fn activate_current_user() -> windows::core::Result<()> {
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
        unsafe { OleInitialize(None)? };
        let result = (|| {
            let profiles: ITfInputProcessorProfileMgr = unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?
            };
            unsafe {
                profiles.ActivateProfile(
                    windows::Win32::UI::TextServices::TF_PROFILETYPE_INPUTPROCESSOR,
                    LANG_CHINESE_SIMPLIFIED,
                    &CLSID_YIVACY_IME,
                    &GUID_YIVACY_PINYIN_PROFILE,
                    HKL::default(),
                    TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE | TF_IPPMF_FORSESSION,
                )
            }
        })();
        unsafe { OleUninitialize() };
        result
    }
    /// Registers this DLL and a simplified Chinese keyboard profile for the current user.
    pub fn register_current_user() -> windows::core::Result<()> {
        unsafe { windows::Win32::System::Ole::OleInitialize(None)? };
        let explicit_path = std::env::var_os("YIVACY_TSF_DLL").map(std::path::PathBuf::from);
        let result = register_current_user_inner(explicit_path.as_deref());
        unsafe { windows::Win32::System::Ole::OleUninitialize() };
        result
    }

    /// Registers a specific TSF DLL path, useful when the caller is a separate
    /// CLI process rather than the DLL itself.
    pub fn register_current_user_at(dll_path: &std::path::Path) -> windows::core::Result<()> {
        unsafe { windows::Win32::System::Ole::OleInitialize(None)? };
        let result = register_current_user_inner(Some(dll_path));
        unsafe { windows::Win32::System::Ole::OleUninitialize() };
        result
    }

    fn register_current_user_inner(
        explicit_path: Option<&std::path::Path>,
    ) -> windows::core::Result<()> {
        use std::os::windows::ffi::OsStringExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        };

        let dll_path = if let Some(path) = explicit_path {
            path.to_string_lossy().into_owned()
        } else {
            let mut module = windows::Win32::Foundation::HMODULE::default();
            let address = DllGetClassObject as *const () as *const u16;
            // SAFETY: the function address belongs to this DLL and identifies its module.
            unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR(address),
                    &mut module,
                )?;
            }
            let mut path = [0u16; 32768];
            // SAFETY: `path` is a writable UTF-16 buffer owned by this call.
            let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
            if length == 0 || length >= path.len() {
                return Err(windows::core::Error::from_hresult(E_POINTER));
            }
            std::ffi::OsString::from_wide(&path[..length])
                .to_string_lossy()
                .into_owned()
        };
        let clsid = guid_registry_text(&CLSID_YIVACY_IME);
        let root = format!(r"{CTF_CLSID_PATH}\{clsid}");
        let inproc = format!(r"{root}\InprocServer32");

        // Write only the application-owned registration subtree in HKCU.
        registration_step("write CLSID", set_registry_string(&root, "", "Yivacy IME"))?;
        registration_step(
            "write InprocServer32",
            set_registry_string(&inproc, "", &dll_path),
        )?;
        registration_step(
            "write ThreadingModel",
            set_registry_string(&inproc, "ThreadingModel", "Apartment"),
        )?;

        let profiles: ITfInputProcessorProfileMgr =
            registration_step("create ITfInputProcessorProfileMgr", unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
            })?;
        let description: Vec<u16> = "Yivacy Pinyin".encode_utf16().collect();
        let icon_file = std::path::Path::new(&dll_path)
            .with_file_name("assets")
            .join("logo.ico");
        let icon_path = if icon_file.is_file() {
            icon_file.to_string_lossy().into_owned()
        } else {
            dll_path.clone()
        };
        let icon_path: Vec<u16> = icon_path.encode_utf16().collect();
        registration_step(
            "register language profile",
            ignore_already_exists(unsafe {
                profiles.RegisterProfile(
                    &CLSID_YIVACY_IME,
                    LANG_CHINESE_SIMPLIFIED,
                    &GUID_YIVACY_PINYIN_PROFILE,
                    &description,
                    &icon_path,
                    0,
                    HKL::default(),
                    0,
                    true,
                    0,
                )
            }),
        )?;

        let categories: ITfCategoryMgr = registration_step("create ITfCategoryMgr", unsafe {
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
        })?;
        for category in [
            GUID_TFCAT_CATEGORY_OF_TIP,
            GUID_TFCAT_TIP_KEYBOARD,
            GUID_TFCAT_TIPCAP_SECUREMODE,
            GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
            GUID_TFCAT_TIPCAP_COMLESS,
            GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
            GUID_TFCAT_TIPCAP_DUALMODE,
            GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
            GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
            GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
        ] {
            registration_step(
                "register TSF category",
                ignore_already_exists(unsafe {
                    categories.RegisterCategory(&CLSID_YIVACY_IME, &category, &CLSID_YIVACY_IME)
                }),
            )?;
        }
        Ok(())
    }

    fn registration_step<T>(
        name: &str,
        result: windows::core::Result<T>,
    ) -> windows::core::Result<T> {
        if let Err(error) = &result {
            if std::env::var_os("YIVACY_TSF_DEBUG_REGISTRATION").is_some() {
                eprintln!(
                    "Yivacy TSF registration step {name} failed (HRESULT 0x{:08x})",
                    error.code().0 as u32
                );
            }
        }
        result
    }

    fn ignore_already_exists(result: windows::core::Result<()>) -> windows::core::Result<()> {
        match result {
            Ok(()) => Ok(()),
            Err(error) if error.code().0 == TF_E_ALREADY_EXISTS => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn set_registry_string(
        subkey: &str,
        value_name: &str,
        value: &str,
    ) -> windows::core::Result<()> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ,
        };

        let subkey: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        let value_name: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
        let value: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
        let value_bytes = unsafe {
            std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len() * size_of::<u16>())
        };
        let mut key = HKEY::default();
        let status = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), &mut key) };
        if status.0 != 0 {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                status.0,
            )));
        }
        let name = if value_name.len() == 1 {
            PCWSTR::null()
        } else {
            PCWSTR(value_name.as_ptr())
        };
        let status = unsafe { RegSetValueExW(key, name, None, REG_SZ, Some(value_bytes)) };
        let _ = unsafe { RegCloseKey(key) };
        if status.0 != 0 {
            return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                status.0,
            )));
        }
        Ok(())
    }

    /// Unregisters this profile and deletes only the product-owned HKCU class key.
    pub fn unregister_current_user() -> windows::core::Result<()> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
        use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

        unsafe { OleInitialize(None)? };
        let result = (|| {
            let profiles: ITfInputProcessorProfileMgr = unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?
            };
            let _ = unsafe {
                profiles.UnregisterProfile(
                    &CLSID_YIVACY_IME,
                    LANG_CHINESE_SIMPLIFIED,
                    &GUID_YIVACY_PINYIN_PROFILE,
                    0,
                )
            };
            let categories: ITfCategoryMgr =
                unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
            for category in [
                GUID_TFCAT_CATEGORY_OF_TIP,
                GUID_TFCAT_TIP_KEYBOARD,
                GUID_TFCAT_TIPCAP_SECUREMODE,
                GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
                GUID_TFCAT_TIPCAP_COMLESS,
                GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
                GUID_TFCAT_TIPCAP_DUALMODE,
                GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
                GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
                GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
            ] {
                let _ = unsafe {
                    categories.UnregisterCategory(&CLSID_YIVACY_IME, &category, &CLSID_YIVACY_IME)
                };
            }
            let tip_key = format!(
                r"Software\Microsoft\CTF\TIP\{}",
                guid_registry_text(&CLSID_YIVACY_IME)
            )
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
            let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(tip_key.as_ptr())) };
            if status.0 != 0 && status.0 != 2 && status.0 != 3 {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    status.0,
                )));
            }
            let key = format!(
                r"{CTF_CLSID_PATH}\{}",
                guid_registry_text(&CLSID_YIVACY_IME)
            )
            .encode_utf16()
            .chain(Some(0))
            .collect::<Vec<_>>();
            let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
            if status.0 != 0 && status.0 != 2 && status.0 != 3 {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    status.0,
                )));
            }
            Ok(())
        })();
        unsafe { OleUninitialize() };
        result
    }

    fn guid_registry_text(guid: &GUID) -> String {
        format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            guid.data1,
            guid.data2,
            guid.data3,
            guid.data4[0],
            guid.data4[1],
            guid.data4[2],
            guid.data4[3],
            guid.data4[4],
            guid.data4[5],
            guid.data4[6],
            guid.data4[7]
        )
    }

    #[cfg(test)]
    mod tests {
        include!("tests.rs");
        yivacy_tests!(windows_tsf);
    }
}

#[cfg(windows)]
pub use windows_tsf::{
    activate_current_user, register_current_user, register_current_user_at,
    unregister_current_user, DllCanUnloadNow, DllGetClassObject,
};

/// Reports whether this target was built with the Windows TSF host.
pub fn platform_available_for_build() -> bool {
    cfg!(windows)
}
