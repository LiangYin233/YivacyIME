use super::*;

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
            candidate_ui: candidate_ui::CandidateUi::default(),
            self_weak: self_weak.clone(),
            client_id: SharedState::client_id(),
            engine: RefCell::new(None),
            generation: Cell::new(0),
            active_context: RefCell::new(None),
            refresh_completions: Arc::new(Mutex::new(VecDeque::new())),
            next_refresh_id: Cell::new(0),
            candidate_visibility: Cell::new(CandidateVisibility::default()),
            debounce_waker: Cell::new(None),
            thread_manager: RefCell::new(None),
            thread_manager_event_cookie: Cell::new(None),
            thread_id: Cell::new(0),
            transport: RefCell::new(None),
            mode: Rc::new(LanguageBarState::default()),
            observed_mode_generation: Cell::new(0),
            language_bar: RefCell::new(None),
            busy: Cell::new(false),
        });
        let service: windows::Win32::UI::TextServices::ITfTextInputProcessorEx = TextService {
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
    if LIVE_COM_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
