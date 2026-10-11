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
