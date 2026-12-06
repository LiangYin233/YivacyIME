//! Windows TSF COM class, language-profile, and category registration helpers.

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use windows::core::{s, w, Error, Result, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    FreeLibrary, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, E_FAIL, E_INVALIDARG, E_POINTER,
};
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW, HKEY,
    HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_READ, KEY_WOW64_32KEY,
    KEY_WOW64_64KEY, KEY_WRITE, REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
    GUID_TFCAT_TIPCAP_COMLESS, GUID_TFCAT_TIPCAP_DUALMODE, GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_SECUREMODE, GUID_TFCAT_TIPCAP_UIELEMENTENABLED, GUID_TFCAT_TIP_KEYBOARD,
    TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_ENABLEPROFILE, TF_IPPMF_FORSESSION,
    TF_PROFILETYPE_INPUTPROCESSOR,
};
use yivacy_ipc::tsf_ids::{
    CLSID_YIVACY_IME_U128, GUID_YIVACY_PINYIN_PROFILE_U128, LANG_CHINESE_SIMPLIFIED,
};

const CLSID_YIVACY_IME: GUID = GUID::from_u128(CLSID_YIVACY_IME_U128);
const GUID_YIVACY_PINYIN_PROFILE: GUID = GUID::from_u128(GUID_YIVACY_PINYIN_PROFILE_U128);
const GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT: GUID =
    GUID::from_u128(0x13a016df_560b_46cd_947a_4c3af1e0e35d);
const GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT: GUID =
    GUID::from_u128(0x25504fb4_7bab_4bc1_9c69_cf81890f0ef5);
const TF_E_ALREADY_EXISTS: i32 = 0x8004_0506u32 as i32;
const CTF_CLSID_PATH: &str = r"Software\Classes\CLSID";

const TSF_CATEGORIES: [GUID; 10] = [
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

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Adds the registered Yivacy profile to the current user's enabled input methods.
pub fn enable_current_user() -> Result<()> {
    with_ole(|| set_current_user_profile_enabled(true))
}

/// Removes the registered Yivacy profile from the current user's enabled input methods.
pub fn disable_current_user() -> Result<()> {
    with_ole(|| set_current_user_profile_enabled(false))
}

/// Activates the registered Yivacy profile for the current TSF session.
pub fn activate_current_user() -> Result<()> {
    with_ole(|| {
        set_current_user_profile_enabled(true)?;
        let profiles: ITfInputProcessorProfileMgr =
            step("create activation ITfInputProcessorProfileMgr", unsafe {
                CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
            })?;
        step("activate current-user profile for session", unsafe {
            profiles.ActivateProfile(
                TF_PROFILETYPE_INPUTPROCESSOR,
                LANG_CHINESE_SIMPLIFIED,
                &CLSID_YIVACY_IME,
                &GUID_YIVACY_PINYIN_PROFILE,
                HKL::default(),
                TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE
                    | TF_IPPMF_ENABLEPROFILE
                    | TF_IPPMF_FORSESSION,
            )
        })
    })
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned registry handle opened by `RegOpenKeyExW`.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn open_clsid_root(access: REG_SAM_FLAGS) -> Result<Option<RegistryKey>> {
    let subkey = wide(CTF_CLSID_PATH);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            access,
            &mut handle,
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    Ok(Some(RegistryKey(handle)))
}

/// Registers the machine COM class (64-bit and 32-bit views), TSF language profile, and categories.
pub fn register_privileged(dll_x64: &Path, dll_x86: &Path) -> Result<()> {
    with_ole(|| {
        register_class_inner(dll_x64, KEY_WOW64_64KEY)?;
        register_class_inner(dll_x86, KEY_WOW64_32KEY)?;
        register_profile_and_categories_inner(dll_x64)
    })
}

/// Reads the 64-bit DLL path in the machine COM class mapping.
pub fn registered_dll() -> Result<Option<PathBuf>> {
    registered_dll_for_view(KEY_WOW64_64KEY)
}

/// Reads the 32-bit DLL path in the WOW64 machine COM class mapping.
pub fn registered_dll_x86() -> Result<Option<PathBuf>> {
    registered_dll_for_view(KEY_WOW64_32KEY)
}

fn registered_dll_for_view(view: REG_SAM_FLAGS) -> Result<Option<PathBuf>> {
    let Some(root) = open_clsid_root(KEY_READ | view)? else {
        return Ok(None);
    };
    let subkey = wide(&format!(
        r"{}\InprocServer32",
        guid_registry_text(&CLSID_YIVACY_IME)
    ));
    let mut byte_count = 0;
    let status = unsafe {
        RegGetValueW(
            root.0,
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
            root.0,
            PCWSTR(subkey.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut byte_count),
        )
    }
    .ok()?;
    if !(byte_count as usize).is_multiple_of(size_of::<u16>()) {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let value_len = (byte_count as usize) / size_of::<u16>();
    let value = value
        .get(..value_len)
        .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
    let value = parse_reg_sz(value)?;
    Ok(Some(PathBuf::from(OsString::from_wide(value))))
}

fn parse_reg_sz(value: &[u16]) -> Result<&[u16]> {
    let Some(length) = value.iter().position(|unit| *unit == 0) else {
        return Err(Error::from_hresult(E_INVALIDARG));
    };
    if length == 0 {
        return Err(Error::from_hresult(E_POINTER));
    }
    if value[length + 1..].iter().any(|unit| *unit != 0) {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    Ok(&value[..length])
}

/// Removes the TSF language profile, categories, and machine COM class keys.
pub fn unregister_privileged() -> Result<()> {
    with_ole(unregister_privileged_inner)
}

/// Disables the current user's profile and removes the machine TSF and COM registration.
pub fn unregister_current_user() -> Result<()> {
    with_ole(|| {
        set_current_user_profile_enabled(false)?;
        unregister_privileged_inner()
    })
}

fn set_current_user_profile_enabled(enabled: bool) -> Result<()> {
    let module = step("load system Input.dll", unsafe {
        LoadLibraryExW(w!("input.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
    })?;
    let result = (|| {
        let address = step(
            "resolve InstallLayoutOrTip",
            unsafe { GetProcAddress(module, s!("InstallLayoutOrTip")) }
                .ok_or_else(Error::from_thread),
        )?;
        // SAFETY: `InstallLayoutOrTip` has this documented signature and `module` remains loaded.
        let install: unsafe extern "system" fn(PCWSTR, u32) -> BOOL =
            unsafe { std::mem::transmute(address) };
        let list = wide(&format!(
            "0x{LANG_CHINESE_SIMPLIFIED:04X}:{}{}",
            guid_registry_text(&CLSID_YIVACY_IME),
            guid_registry_text(&GUID_YIVACY_PINYIN_PROFILE)
        ));
        const ILOT_UNINSTALL: u32 = 0x0000_0001;
        let flags = if enabled { 0 } else { ILOT_UNINSTALL };
        let ok = unsafe { install(PCWSTR(list.as_ptr()), flags) }.as_bool();
        step(
            if enabled {
                "InstallLayoutOrTip enable current-user profile"
            } else {
                "InstallLayoutOrTip remove current-user profile"
            },
            ok.then_some(()).ok_or_else(|| Error::from_hresult(E_FAIL)),
        )
    })();
    let _ = unsafe { FreeLibrary(module) };
    result
}

fn register_class_inner(dll_path: &Path, view: REG_SAM_FLAGS) -> Result<()> {
    let clsid_root = step(
        "open CLSID registry root",
        open_clsid_root(KEY_WRITE | view),
    )?
    .ok_or_else(|| Error::from_hresult(E_FAIL))?;
    let dll_path = dll_path.to_string_lossy();
    let root = guid_registry_text(&CLSID_YIVACY_IME);
    let inproc = format!(r"{root}\InprocServer32");

    step(
        "write CLSID",
        set_registry_string(clsid_root.0, &root, "", "Yivacy IME"),
    )?;
    step(
        "write InprocServer32",
        set_registry_string(clsid_root.0, &inproc, "", &dll_path),
    )?;
    step(
        "write ThreadingModel",
        set_registry_string(clsid_root.0, &inproc, "ThreadingModel", "Apartment"),
    )
}

fn register_profile_and_categories_inner(dll_path: &Path) -> Result<()> {
    let dll_path_str = dll_path.to_string_lossy();
    let profiles: ITfInputProcessorProfileMgr =
        step("create ITfInputProcessorProfileMgr", unsafe {
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
        })?;
    let description: Vec<u16> = "Yivacy Pinyin".encode_utf16().collect();
    let icon_file = dll_path.with_file_name("assets").join("logo.ico");
    let icon_path = if icon_file.is_file() {
        icon_file.to_string_lossy().into_owned()
    } else {
        dll_path_str.into_owned()
    };
    let icon_path: Vec<u16> = icon_path.encode_utf16().collect();
    step(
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

    let categories: ITfCategoryMgr = step("create ITfCategoryMgr", unsafe {
        CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
    })?;
    for category in TSF_CATEGORIES {
        step(
            "register TSF category",
            ignore_already_exists(unsafe {
                categories.RegisterCategory(&CLSID_YIVACY_IME, &category, &CLSID_YIVACY_IME)
            }),
        )?;
    }
    Ok(())
}

fn unregister_privileged_inner() -> Result<()> {
    unregister_profile_and_categories_inner()?;
    delete_clsid_tree(KEY_WOW64_64KEY)?;
    delete_clsid_tree(KEY_WOW64_32KEY)
}

fn delete_clsid_tree(view: REG_SAM_FLAGS) -> Result<()> {
    let Some(root) =
        open_clsid_root(KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE | REG_SAM_FLAGS(DELETE.0) | view)?
    else {
        return Ok(());
    };
    let key = wide(&guid_registry_text(&CLSID_YIVACY_IME));
    let status = unsafe { RegDeleteTreeW(root.0, PCWSTR(key.as_ptr())) };
    if status != ERROR_FILE_NOT_FOUND && status != ERROR_PATH_NOT_FOUND {
        status.ok()?;
    }
    Ok(())
}

fn unregister_profile_and_categories_inner() -> Result<()> {
    let profiles: ITfInputProcessorProfileMgr =
        unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)? };
    ignore_missing(unsafe {
        profiles.UnregisterProfile(
            &CLSID_YIVACY_IME,
            LANG_CHINESE_SIMPLIFIED,
            &GUID_YIVACY_PINYIN_PROFILE,
            0,
        )
    })?;
    let categories: ITfCategoryMgr =
        unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
    for category in TSF_CATEGORIES {
        ignore_missing(unsafe {
            categories.UnregisterCategory(&CLSID_YIVACY_IME, &category, &CLSID_YIVACY_IME)
        })?;
    }
    Ok(())
}

fn set_registry_string(root: HKEY, subkey: &str, value_name: &str, value: &str) -> Result<()> {
    let subkey = wide(subkey);
    let value_name = wide(value_name);
    let value = wide(value);
    let name = if value_name.len() == 1 {
        PCWSTR::null()
    } else {
        PCWSTR(value_name.as_ptr())
    };
    let byte_len = (value.len() * size_of::<u16>()) as u32;
    unsafe {
        RegSetKeyValueW(
            root,
            PCWSTR(subkey.as_ptr()),
            name,
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            byte_len,
        )
    }
    .ok()
}

fn step<T>(name: &str, result: Result<T>) -> Result<T> {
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
    result.map_err(|error| Error::new(error.code(), format!("{name} failed: {}", error.message())))
}

fn ignore_already_exists(result: Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.code().0 == TF_E_ALREADY_EXISTS => Ok(()),
        Err(error) => Err(error),
    }
}

fn ignore_missing(result: Result<()>) -> Result<()> {
    const ERROR_FILE_NOT_FOUND_HR: HRESULT = HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0);
    const ERROR_PATH_NOT_FOUND_HR: HRESULT = HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0);
    match result {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.code(),
                E_INVALIDARG | E_FAIL | ERROR_FILE_NOT_FOUND_HR | ERROR_PATH_NOT_FOUND_HR
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn with_ole<T>(action: impl FnOnce() -> Result<T>) -> Result<T> {
    step("OleInitialize", unsafe { OleInitialize(None) })?;
    let result = action();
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
    yivacy_tests!(tsf_registration);
}
