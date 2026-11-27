use super::*;
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;

static BACKGROUND_WORKERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

fn retain_running_workers(workers: &mut Vec<JoinHandle<()>>) {
    // A closure can finish before its thread-local destructors and OS thread exit.
    workers.retain(|worker| {
        // SAFETY: the JoinHandle owns a valid thread handle throughout this check.
        unsafe { WaitForSingleObject(HANDLE(worker.as_raw_handle()), 0) != WAIT_OBJECT_0 }
    });
}

pub(crate) fn track_background_worker(worker: JoinHandle<()>) {
    let mut workers = BACKGROUND_WORKERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    retain_running_workers(&mut workers);
    workers.push(worker);
}

pub(super) fn spawn_background_task(
    name: &str,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    track_background_worker(thread::Builder::new().name(name.to_owned()).spawn(work)?);
    Ok(())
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
        guard_com("ClassFactory::CreateInstance", || {
            if output.is_null() || iid.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: the output pointer was validated above and belongs to COM.
            unsafe { *output = std::ptr::null_mut() };
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let state = SharedState::new(SharedState::client_id());
            let service: windows::Win32::UI::TextServices::ITfTextInputProcessorEx = TextService {
                _lifetime: ObjectLifetime::new(),
                state,
                notifier: RefCell::new(None),
            }
            .into();
            // SAFETY: the caller supplies a valid COM IID and output slot.
            unsafe { service.query(iid, output).ok() }
        })
    }

    fn LockServer(&self, lock: windows::core::BOOL) -> windows::core::Result<()> {
        guard_com("ClassFactory::LockServer", || {
            if lock.as_bool() {
                SERVER_LOCKS.fetch_add(1, Ordering::SeqCst);
            } else {
                let _ = SERVER_LOCKS.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    Some(count.saturating_sub(1))
                });
            }
            Ok(())
        })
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
    guard_com("DllGetClassObject", || {
        if class_id.is_null() || interface_id.is_null() || output.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: all ABI pointer parameters have been checked before dereferencing.
        let requested_class = unsafe { *class_id };
        let requested_interface = unsafe { *interface_id };
        if requested_class != CLSID_YIVACY_IME {
            return Err(CLASS_E_CLASSNOTAVAILABLE.into());
        }
        let factory: IClassFactory = ClassFactory::new().into();
        // SAFETY: the IID and output slot are valid COM call parameters.
        unsafe { factory.query(&requested_interface, output).ok() }
    })
    .into()
}

/// Standard COM unloadability probe.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut workers = BACKGROUND_WORKERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        retain_running_workers(&mut workers);
        if workers.is_empty()
            && LIVE_COM_OBJECTS.load(Ordering::SeqCst) == 0
            && SERVER_LOCKS.load(Ordering::SeqCst) == 0
        {
            S_OK
        } else {
            S_FALSE
        }
    }));
    match result {
        Ok(hr) => hr,
        Err(_) => {
            crate::debug::runtime_log("panic in DllCanUnloadNow");
            S_FALSE
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(com_server);
}
