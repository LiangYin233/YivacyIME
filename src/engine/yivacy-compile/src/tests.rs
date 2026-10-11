use super::{compile, compile_for_profile};
use yivacy_dict::built_in_entries;

#[test]
fn identical_inputs_produce_identical_packs() {
    let first = compile(&built_in_entries()).expect("pack should compile");
    let second = compile(&built_in_entries()).expect("pack should compile");
    assert_eq!(first, second);
}

#[test]
fn profile_tag_is_deterministic_and_rejects_unknown_profiles() {
    let dictionary = built_in_entries();
    let first = compile_for_profile("pinyin", &dictionary).expect("pinyin profile should work");
    let second =
        compile_for_profile("pinyin", &dictionary).expect("pinyin profile should work");
    assert_eq!(first, second);
    assert!(compile_for_profile("missing", &dictionary).is_err());
}
