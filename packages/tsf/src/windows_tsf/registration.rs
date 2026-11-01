use super::*;

/// Adds the registered Yivacy profile to the current user's enabled input methods.
pub fn enable_current_user() -> windows::core::Result<()> {
    with_ole(|| set_current_user_profile_enabled(true))
}

/// Activates the registered Yivacy profile for the current TSF session.
pub fn activate_current_user() -> windows::core::Result<()> {
    with_ole(|| {
        // RegisterProfile installs the service. InstallLayoutOrTip also adds it
        // to the interactive user's enabled input methods on modern Windows.
        set_current_user_profile_enabled(true)?;
        let profiles: ITfInputProcessorProfileMgr =
            registration_step("create activation ITfInputProcessorProfileMgr", unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
            })?;
        registration_step("activate current-user profile for session", unsafe {
            profiles.ActivateProfile(
                windows::Win32::UI::TextServices::TF_PROFILETYPE_INPUTPROCESSOR,
                LANG_CHINESE_SIMPLIFIED,
                &CLSID_YIVACY_IME,
                &GUID_YIVACY_PINYIN_PROFILE,
                HKL::default(),
                TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE
                    | windows::Win32::UI::TextServices::TF_IPPMF_ENABLEPROFILE
                    | TF_IPPMF_FORSESSION,
            )
        })
    })
}

fn current_user_profile_list() -> Vec<u16> {
    format!(
        "0x{LANG_CHINESE_SIMPLIFIED:04X}:{}{}",
        guid_registry_text(&CLSID_YIVACY_IME),
        guid_registry_text(&GUID_YIVACY_PINYIN_PROFILE)
    )
    .encode_utf16()
    .chain(Some(0))
    .collect()
}

fn set_current_user_profile_enabled(enabled: bool) -> windows::core::Result<()> {
    use windows::core::{s, w, BOOL, PCWSTR};
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    // Input.dll has no import library for InstallLayoutOrTip.
    let module = registration_step("load system Input.dll", unsafe {
        LoadLibraryExW(w!("input.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
    })?;
    let result = (|| {
        let address = registration_step(
            "resolve InstallLayoutOrTip",
            unsafe { GetProcAddress(module, s!("InstallLayoutOrTip")) }
                .ok_or_else(windows::core::Error::from_thread),
        )?;
        // SAFETY: the system export has this documented signature and remains
        // loaded until after the call below.
        let install: unsafe extern "system" fn(PCWSTR, u32) -> BOOL =
            unsafe { std::mem::transmute(address) };
        let list = current_user_profile_list();
        const ILOT_UNINSTALL: u32 = 0x00000001;
        let flags = if enabled { 0 } else { ILOT_UNINSTALL };
        // The API documents FALSE as unspecified failure, not a last-error code.
        let result = if unsafe { install(PCWSTR(list.as_ptr()), flags) }.as_bool() {
            Ok(())
        } else {
            Err(windows::core::Error::from_hresult(E_FAIL))
        };
        registration_step(
            if enabled {
                "InstallLayoutOrTip enable current-user profile"
            } else {
                "InstallLayoutOrTip remove current-user profile"
            },
            result,
        )
    })();
    // SAFETY: this call releases the reference acquired by LoadLibraryExW.
    let _ = unsafe { FreeLibrary(module) };
    result
}
/// Categories registered for the Yivacy text service in both directions.
const TSF_CATEGORIES: [windows::core::GUID; 10] = [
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
];

/// Registers this DLL and a simplified Chinese keyboard profile for the current user.
pub fn register_current_user() -> windows::core::Result<()> {
    let explicit_path = std::env::var_os("YIVACY_TSF_DLL").map(std::path::PathBuf::from);
    with_ole(|| register_current_user_inner(explicit_path.as_deref()))
}

/// Registers a specific TSF DLL path, useful when the caller is a separate
/// CLI process rather than the DLL itself.
pub fn register_current_user_at(dll_path: &std::path::Path) -> windows::core::Result<()> {
    with_ole(|| register_current_user_inner(Some(dll_path)))
}

fn register_current_user_inner(
    explicit_path: Option<&std::path::Path>,
) -> windows::core::Result<()> {
    let dll_path = resolve_dll_path(explicit_path)?;
    register_user_class_inner(&dll_path)?;
    register_privileged_profile_and_categories_inner(&dll_path)
}

/// Writes the product COM class mapping in the calling user's registry hive.
///
/// The installer calls this from the unelevated user process, including when
/// UAC was approved with a different administrator account.
pub fn register_user_class(dll_path: &std::path::Path) -> windows::core::Result<()> {
    with_ole(|| register_user_class_inner(dll_path))
}

fn register_user_class_inner(dll_path: &std::path::Path) -> windows::core::Result<()> {
    let dll_path = dll_path.to_string_lossy().into_owned();
    let clsid = guid_registry_text(&CLSID_YIVACY_IME);
    let root = format!(r"{CTF_CLSID_PATH}\{clsid}");
    let inproc = format!(r"{root}\InprocServer32");

    registration_step("write CLSID", set_registry_string(&root, "", "Yivacy IME"))?;
    registration_step(
        "write InprocServer32",
        set_registry_string(&inproc, "", &dll_path),
    )?;
    registration_step(
        "write ThreadingModel",
        set_registry_string(&inproc, "ThreadingModel", "Apartment"),
    )
}

/// Reads the DLL path in the calling user's COM class mapping.
pub fn registered_dll() -> windows::core::Result<Option<std::path::PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let subkey: Vec<u16> = format!(
        r"{CTF_CLSID_PATH}\{}\InprocServer32",
        guid_registry_text(&CLSID_YIVACY_IME)
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let mut byte_count = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_count),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    let mut value = vec![0u16; (byte_count as usize).div_ceil(size_of::<u16>())];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut byte_count),
        )
    }
    .ok()?;
    let length = value
        .iter()
        .position(|unit| *unit == 0)
        .expect("RegGetValueW terminates REG_SZ values");
    if length == 0 {
        return Err(windows::core::Error::from_hresult(E_POINTER));
    }
    Ok(Some(std::path::PathBuf::from(
        std::ffi::OsString::from_wide(&value[..length]),
    )))
}

fn resolve_dll_path(
    explicit_path: Option<&std::path::Path>,
) -> windows::core::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    if let Some(path) = explicit_path {
        Ok(path.to_path_buf())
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
        Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(
            &path[..length],
        )))
    }
}

/// Registers the TSF language profile and categories from the privileged worker.
pub fn register_privileged_profile_and_categories(
    dll_path: &std::path::Path,
) -> windows::core::Result<()> {
    with_ole(|| register_privileged_profile_and_categories_inner(dll_path))
}

fn register_privileged_profile_and_categories_inner(
    dll_path: &std::path::Path,
) -> windows::core::Result<()> {
    let dll_path = dll_path.to_string_lossy().into_owned();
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
    for category in TSF_CATEGORIES {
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
    result.map_err(|error| {
        windows::core::Error::new(error.code(), format!("{name} failed: {}", error.message()))
    })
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
    status.ok()?;
    let name = if value_name.len() == 1 {
        PCWSTR::null()
    } else {
        PCWSTR(value_name.as_ptr())
    };
    let status = unsafe { RegSetValueExW(key, name, None, REG_SZ, Some(value_bytes)) };
    let _ = unsafe { RegCloseKey(key) };
    status.ok()
}

/// Removes the product-owned COM class and TSF TIP data from the calling user's hive.
pub fn unregister_user_class() -> windows::core::Result<()> {
    with_ole(unregister_user_class_inner)
}

fn unregister_user_class_inner() -> windows::core::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

    set_current_user_profile_enabled(false)?;
    let clsid = guid_registry_text(&CLSID_YIVACY_IME);
    for subkey in [
        format!(r"Software\Microsoft\CTF\TIP\{clsid}"),
        format!(r"{CTF_CLSID_PATH}\{clsid}"),
    ] {
        let key: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
        if status != ERROR_FILE_NOT_FOUND && status != ERROR_PATH_NOT_FOUND {
            status.ok()?;
        }
    }
    Ok(())
}

/// Removes the TSF language profile and categories from the privileged worker.
pub fn unregister_privileged_profile_and_categories() -> windows::core::Result<()> {
    with_ole(unregister_privileged_profile_and_categories_inner)
}

fn unregister_privileged_profile_and_categories_inner() -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

    let profiles: ITfInputProcessorProfileMgr =
        unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)? };
    let registered = unsafe { profiles.EnumProfiles(LANG_CHINESE_SIMPLIFIED)? };
    loop {
        let mut profile = [windows::Win32::UI::TextServices::TF_INPUTPROCESSORPROFILE::default()];
        let mut fetched = 0;
        unsafe { registered.Next(&mut profile, &mut fetched)? };
        if fetched == 0 {
            break;
        }
        if profile[0].clsid == CLSID_YIVACY_IME
            && profile[0].guidProfile == GUID_YIVACY_PINYIN_PROFILE
        {
            unsafe {
                profiles.UnregisterProfile(
                    &CLSID_YIVACY_IME,
                    LANG_CHINESE_SIMPLIFIED,
                    &GUID_YIVACY_PINYIN_PROFILE,
                    0,
                )?;
            }
            break;
        }
    }
    let categories: ITfCategoryMgr =
        unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
    let registered = unsafe { categories.EnumCategoriesInItem(&CLSID_YIVACY_IME)? };
    let mut owned_categories = Vec::new();
    loop {
        let mut category = [windows::core::GUID::zeroed()];
        let mut fetched = 0;
        unsafe { registered.Next(&mut category, Some(&mut fetched)).ok()? };
        if fetched == 0 {
            break;
        }
        if TSF_CATEGORIES.contains(&category[0]) {
            owned_categories.push(category[0]);
        }
    }
    for category in owned_categories {
        unsafe { categories.UnregisterCategory(&CLSID_YIVACY_IME, &category, &CLSID_YIVACY_IME)? };
    }
    Ok(())
}

/// Unregisters the TSF profile and removes the product-owned HKCU class keys.
pub fn unregister_current_user() -> windows::core::Result<()> {
    with_ole(|| {
        unregister_privileged_profile_and_categories_inner()?;
        unregister_user_class_inner()
    })
}

fn with_ole<T>(action: impl FnOnce() -> windows::core::Result<T>) -> windows::core::Result<T> {
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
    registration_step("OleInitialize", unsafe { OleInitialize(None) })?;
    let result = action();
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(registration);
}
