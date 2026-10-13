use super::*;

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

fn registration_step<T>(name: &str, result: windows::core::Result<T>) -> windows::core::Result<T> {
    if let Err(error) = &result {
        if std::env::var_os("YIVACY_TSF_DEBUG_REGISTRATION").is_some() {
            eprintln!(
                "{}",
                crate::log_timestamp::timestamped(&format!(
                    "Yivacy TSF registration step {name} failed (HRESULT 0x{:08x})",
                    error.code().0 as u32
                ))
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

fn set_registry_string(subkey: &str, value_name: &str, value: &str) -> windows::core::Result<()> {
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

pub(super) fn guid_registry_text(guid: &GUID) -> String {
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
