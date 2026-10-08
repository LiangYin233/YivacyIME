//! Minimal TSF COM service and current-user registration helpers.
//!
//! This M0 boundary implements TSF profile registration, COM class activation,
//! apartment-threaded service lifetime, and unregistration of product-owned keys.
//! Key sinks, composition updates, and the candidate-window UI remain later milestones.

mod bridge;

pub use bridge::{virtual_key, TsfAction, TsfKeyEvent, TsfSessionBridge};

#[cfg(not(windows))]
/// Portable placeholder retained so `cargo test --workspace` can run on CI hosts.
pub fn platform_available() -> bool {
    false
}

#[cfg(windows)]
mod windows_tsf {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::{implement, Interface, Ref, GUID, HRESULT};
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, IClassFactory, IClassFactory_Impl, CLSCTX_INPROC_SERVER,
    };
    use windows::Win32::UI::TextServices::{
        CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
        ITfInputProcessorProfiles, ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr,
        GUID_TFCAT_TIP_KEYBOARD,
    };

    /// Stable CLSID used by the installer, registry, and COM class factory.
    pub const CLSID_YIVACY_IME: GUID = GUID::from_u128(0x81071ad1_bcf4_4ee4_a598_93cc8954dc01);
    /// Stable TSF language-profile GUID.
    pub const GUID_YIVACY_PINYIN_PROFILE: GUID =
        GUID::from_u128(0xd2a68c89_6cc1_4cff_b287_3824632b346a);
    /// Simplified Chinese language id.
    pub const LANG_CHINESE_SIMPLIFIED: u16 = 0x0804;
    const TF_E_ALREADY_EXISTS: i32 = 0x8004_0506u32 as i32;
    const CTF_CLSID_PATH: &str = "Software\\Classes\\CLSID";
    static LIVE_COM_OBJECTS: AtomicU32 = AtomicU32::new(0);
    static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);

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

    #[implement(ITfTextInputProcessor)]
    struct TextService {
        _lifetime: ObjectLifetime,
    }

    impl ITfTextInputProcessor_Impl for TextService_Impl {
        fn Activate(
            &self,
            thread_manager: Ref<ITfThreadMgr>,
            _thread_id: u32,
        ) -> windows::core::Result<()> {
            // M0 verifies TSF activation has a valid thread manager. The per-document
            // Session and key sink are connected in the next host milestone.
            let _manager = thread_manager.ok()?;
            Ok(())
        }

        fn Deactivate(&self) -> windows::core::Result<()> {
            Ok(())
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
            let service: ITfTextInputProcessor = TextService {
                _lifetime: ObjectLifetime::new(),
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

    /// Registers this DLL and a simplified Chinese keyboard profile for the current user.
    pub fn register_current_user() -> windows::core::Result<()> {
        unsafe { windows::Win32::System::Ole::OleInitialize(None)? };
        let result = register_current_user_inner();
        unsafe { windows::Win32::System::Ole::OleUninitialize() };
        result
    }

    fn register_current_user_inner() -> windows::core::Result<()> {
        use std::os::windows::ffi::OsStringExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        };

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
        let dll_path = std::ffi::OsString::from_wide(&path[..length])
            .to_string_lossy()
            .into_owned();
        let clsid = guid_registry_text(&CLSID_YIVACY_IME);
        let root = format!(r"{CTF_CLSID_PATH}\{clsid}");
        let inproc = format!(r"{root}\InprocServer32");

        // Write only the application-owned registration subtree in HKCU.
        set_registry_string(&root, "", "Yivacy IME")?;
        set_registry_string(&inproc, "", &dll_path)?;
        set_registry_string(&inproc, "ThreadingModel", "Apartment")?;

        let profiles: ITfInputProcessorProfiles = unsafe {
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?
        };
        ignore_already_exists(unsafe { profiles.Register(&CLSID_YIVACY_IME) })?;
        let description: Vec<u16> = "Yivacy Pinyin".encode_utf16().chain(Some(0)).collect();
        let icon_path: Vec<u16> = dll_path.encode_utf16().chain(Some(0)).collect();
        ignore_already_exists(unsafe {
            profiles.AddLanguageProfile(
                &CLSID_YIVACY_IME,
                LANG_CHINESE_SIMPLIFIED,
                &GUID_YIVACY_PINYIN_PROFILE,
                &description,
                &icon_path,
                0,
            )
        })?;
        unsafe {
            profiles.EnableLanguageProfile(
                &CLSID_YIVACY_IME,
                LANG_CHINESE_SIMPLIFIED,
                &GUID_YIVACY_PINYIN_PROFILE,
                true,
            )?;
        }

        let categories: ITfCategoryMgr =
            unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
        ignore_already_exists(unsafe {
            categories.RegisterCategory(
                &CLSID_YIVACY_IME,
                &GUID_TFCAT_TIP_KEYBOARD,
                &CLSID_YIVACY_IME,
            )
        })?;
        Ok(())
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
            let profiles: ITfInputProcessorProfiles = unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?
            };
            let _ = unsafe {
                profiles.EnableLanguageProfile(
                    &CLSID_YIVACY_IME,
                    LANG_CHINESE_SIMPLIFIED,
                    &GUID_YIVACY_PINYIN_PROFILE,
                    false,
                )
            };
            let _ = unsafe {
                profiles.RemoveLanguageProfile(
                    &CLSID_YIVACY_IME,
                    LANG_CHINESE_SIMPLIFIED,
                    &GUID_YIVACY_PINYIN_PROFILE,
                )
            };
            let _ = unsafe { profiles.Unregister(&CLSID_YIVACY_IME) };
            let categories: ITfCategoryMgr =
                unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
            let _ = unsafe {
                categories.UnregisterCategory(
                    &CLSID_YIVACY_IME,
                    &GUID_TFCAT_TIP_KEYBOARD,
                    &CLSID_YIVACY_IME,
                )
            };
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
        use super::{
            guid_registry_text, DllCanUnloadNow, CLSID_YIVACY_IME, GUID_YIVACY_PINYIN_PROFILE,
        };
        use windows::Win32::Foundation::{S_FALSE, S_OK};

        #[test]
        fn clsid_and_profile_are_stable_and_empty_server_unloads() {
            assert_eq!(CLSID_YIVACY_IME.data1, 0x81071ad1);
            assert_eq!(GUID_YIVACY_PINYIN_PROFILE.data1, 0xd2a68c89);
            assert_eq!(
                guid_registry_text(&CLSID_YIVACY_IME),
                "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
            );
            assert_eq!(DllCanUnloadNow(), S_OK);
            assert_ne!(DllCanUnloadNow(), S_FALSE);
        }
    }
}

#[cfg(windows)]
pub use windows_tsf::{
    register_current_user, unregister_current_user, DllCanUnloadNow, DllGetClassObject,
};

/// Reports whether this target was built with the Windows TSF host.
pub fn platform_available_for_build() -> bool {
    cfg!(windows)
}
