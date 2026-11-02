macro_rules! dictionary_tests {
    (dictionary) => {
use super::{
    new_entry_owner_id, DictionaryBacking, DictionaryEntry, EntryIdentity, MemoryDictionary,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_pinyin::{PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16};
use yivacy_types::ErrorCode;

#[test]
fn duplicate_entries_merge_by_max_and_sort_deterministically() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("词", ["ci"], 1),
        DictionaryEntry::from_syllables("字", ["ci"], 3),
        DictionaryEntry::from_syllables("词", ["ci"], 5),
    ]);
    let mut rows = dictionary.lookup("ci", 10);
    let first = rows.next().unwrap();
    assert_eq!(first.text(), "词");
    assert_eq!(first.weight(), 5);
    assert_eq!(dictionary.candidate_count(), 2);
}

#[test]
fn dictionary_compilation_rejects_text_over_the_utf16_commit_limit() {
    assert_eq!(
        MemoryDictionary::try_new([DictionaryEntry::from_literal_code(
            "a".repeat(yivacy_types::MAX_COMMIT_UTF16 + 1),
            "ci",
            1,
        )])
        .err()
        .map(|error| error.code()),
        Some(ErrorCode::Parse)
    );
}

#[test]
fn spelling_index_matches_arbitrary_mixes_and_both_retroflex_initial_forms() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 20),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
        DictionaryEntry::from_syllables("吃饭", ["chi", "fan"], 40),
        DictionaryEntry::from_syllables("城市", ["cheng", "shi"], 50),
    ]);

    let mixed = dictionary.codes_matching_spelling("jtchishenme", 4_096, 64);
    assert!(mixed
        .iter()
        .any(|matched| { matched.code == "jintianchishenme" && matched.omitted_letters == 5 }));
    let initials = dictionary.codes_matching_spelling("dnys", 4_096, 64);
    assert!(initials
        .iter()
        .any(|matched| matched.code == "dangnianyeshi"));

    let single_letter = dictionary.codes_matching_spelling("zh", 4_096, 64);
    let digraph = dictionary.codes_matching_spelling("zhh", 4_096, 64);
    let ch_digraph = dictionary.codes_matching_spelling("chf", 4_096, 64);
    let retroflex_initials = dictionary.codes_matching_spelling("chsh", 4_096, 64);
    assert!(single_letter.iter().any(|matched| matched.code == "zhihui"));
    assert!(digraph.iter().any(|matched| matched.code == "zhihui"));
    assert!(ch_digraph.iter().any(|matched| matched.code == "chifan"));
    assert!(digraph.iter().all(|matched| matched.code != "chifan"));
    assert!(retroflex_initials
        .iter()
        .any(|matched| matched.code == "chengshi"));
}

#[test]
fn configured_abbreviations_control_both_index_and_graph_matches() {
    use yivacy_rules::{AbbreviationConfig, EngineParameters};
    for first_letter in [false, true] {
        for retroflex in [false, true] {
            let mut parameters = EngineParameters::default();
            parameters.pinyin.abbreviations.clear();
            if first_letter {
                parameters
                    .pinyin
                    .abbreviations
                    .push(AbbreviationConfig::FirstLetter);
            }
            if retroflex {
                parameters
                    .pinyin
                    .abbreviations
                    .push(AbbreviationConfig::InitialPrefixes {
                        prefixes: ["zh", "ch", "sh"].map(str::to_owned).to_vec(),
                    });
            }
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("招商", ["zhao", "shang"], 10),
            ])
            .with_parameters(Arc::new(parameters));
            for (input, expected, enabled) in [
                ("nihao", "nihao", true),
                ("nh", "nihao", first_letter),
                ("zhsh", "zhaoshang", retroflex),
            ] {
                assert_eq!(
                    if input == expected {
                        !dictionary.lookup(input, 64).is_empty()
                    } else {
                        dictionary
                            .codes_matching_spelling(input, 4096, 64)
                            .iter()
                            .any(|matched| matched.code == expected)
                    },
                    enabled,
                    "index: {input}, first={first_letter}, retroflex={retroflex}",
                );
                let graph = PinyinGraph::new_incremental_with_rules(
                    input,
                    0,
                    None,
                    dictionary.spelling_rules(),
                );
                assert_eq!(
                    dictionary
                        .codes_matching_pinyin_graph(&graph, 0, 512, 64)
                        .iter()
                        .any(|matched| matched.code == expected && matched.end == input.len()),
                    enabled,
                    "graph: {input}, first={first_letter}, retroflex={retroflex}",
                );
            }
        }
    }
}

#[test]
fn spelling_index_reports_fixed_abbreviation_costs_matching_graph_paths() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("智", ["zhi"], 20),
        DictionaryEntry::from_syllables("庄", ["zhuang"], 15),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
    ]);

    let mixed = dictionary
        .codes_matching_spelling("jtchishenme", 4_096, 64)
        .into_iter()
        .find(|matched| matched.code == "jintianchishenme")
        .expect("mixed full and abbreviated spelling should match");
    assert_eq!(mixed.omitted_letters, 5);
    assert_eq!(mixed.match_penalty, 2 * SPELLING_ABBREVIATION_PENALTY_Q16);

    let graph = PinyinGraph::new("jtchishenme", 0);
    let graph_match = dictionary
        .codes_matching_pinyin_graph(&graph, 0, 512, 64)
        .into_iter()
        .find(|matched| matched.code == mixed.code && matched.start == 0)
        .expect("the graph should reach the same reading");
    assert_eq!(graph_match.match_penalty, mixed.match_penalty);

    let short = dictionary
        .codes_matching_spelling("z", 4_096, 64)
        .into_iter()
        .filter(|matched| matched.code == "zhi" || matched.code == "zhuang")
        .collect::<Vec<_>>();
    assert_eq!(short.len(), 2);
    assert!(short
        .iter()
        .all(|matched| { matched.match_penalty == SPELLING_ABBREVIATION_PENALTY_Q16 }));

    let retroflex = dictionary
        .codes_matching_spelling("zhh", 4_096, 64)
        .into_iter()
        .find(|matched| matched.code == "zhihui")
        .expect("zh and h should remain valid abbreviated initials");
    assert_eq!(retroflex.omitted_letters, 3);
    assert_eq!(
        retroflex.match_penalty,
        2 * SPELLING_ABBREVIATION_PENALTY_Q16
    );
}

#[test]
fn high_weight_deep_spelling_survives_the_bounded_initial_search() {
    let initials_j = [
        "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan",
        "jue", "jun",
    ];
    let initials_n = [
        "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang",
        "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu",
    ];
    let initials_h = [
        "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hng", "hong", "hou", "hu",
        "hua", "huai", "huan", "huang", "hui", "hun", "huo",
    ];
    let mut entries = Vec::with_capacity(14 * 20 * 20);
    for (j_index, j) in initials_j.iter().enumerate() {
        for (n_index, n) in initials_n.iter().enumerate() {
            for (h_index, h) in initials_h.iter().enumerate() {
                let is_target = (*j, *n, *h) == ("ji", "na", "ha");
                let weight = if is_target { 1_000_000 } else { 100 };
                entries.push(DictionaryEntry::from_syllables(
                    format!("候选{j_index}-{n_index}-{h_index}"),
                    [*j, *n, *h, "shi"],
                    weight,
                ));
            }
        }
    }
    let dictionary = MemoryDictionary::new(entries);
    assert_eq!(dictionary.candidate_count(), 14 * 20 * 20);

    let spelling_matches = dictionary.codes_matching_spelling("jnhs", 4_096, 10_000);
    let target = spelling_matches
        .iter()
        .find(|matched| matched.code == "jinahashi")
        .expect("the highest-weight full spelling path should survive the state budget");
    assert_eq!(spelling_matches[0].code, target.code);
    assert_eq!(target.syllables, ["ji", "na", "ha", "shi"]);
    assert_eq!(target.match_penalty, 4 * SPELLING_ABBREVIATION_PENALTY_Q16);

    let graph = PinyinGraph::new("jnhs", 0);
    let graph_matches = dictionary.codes_matching_pinyin_graph(&graph, 0, 4_096, 10_000);
    let graph_target = graph_matches
        .iter()
        .find(|matched| {
            matched.start == 0
                && matched.end == graph.input_len()
                && matched.code == target.code
                && !matched.is_partial
        })
        .expect("the complete graph path should also survive the state budget");
    assert_eq!(graph_target.syllables, target.syllables);
    assert_eq!(graph_target.match_penalty, target.match_penalty);
}

#[test]
fn ambiguous_full_pinyin_codes_are_indexed_for_each_abbreviation_split() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("西安", ["xi", "an"], 10)]);

    for spelling in ["xa", "xan"] {
        assert!(
            dictionary
                .codes_matching_spelling(spelling, 4_096, 64)
                .iter()
                .any(|matched| matched.code == "xian"),
            "{spelling}"
        );
    }
}

#[test]
fn rime_erased_codes_are_omitted_and_u_v_alias_rows_are_canonicalized() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("噷", "hm", 100),
        DictionaryEntry::from_literal_code("呣", "m", 100),
        DictionaryEntry::from_literal_code("嗯", "n", 100),
        DictionaryEntry::from_literal_code("嗯", "ng", 100),
        DictionaryEntry::from_syllables("去", ["qu"], 20),
        DictionaryEntry::from_syllables("女", ["nve"], 10),
        DictionaryEntry::from_syllables("剧女", ["ju", "nve"], 5),
    ]);

    for code in ["hm", "m", "n", "ng"] {
        assert!(dictionary.lookup(code, 8).is_empty(), "{code}");
    }
    assert_eq!(dictionary.lookup("qu", 8).next().unwrap().text(), "去");
    assert_eq!(dictionary.lookup("nve", 8).next().unwrap().text(), "女");
    assert_eq!(dictionary.lookup("junve", 8).next().unwrap().text(), "剧女");
}

#[test]
fn spelling_index_respects_query_state_budget() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 20),
    ]);
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 0, 64)
        .is_empty());
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 1, 64)
        .is_empty());
}

#[test]
fn incremental_pinyin_reuses_a_closed_start_and_remerges_global_top_k() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 10),
        DictionaryEntry::from_syllables("好", ["hao"], 10_000),
    ]);
    let before = "ni".repeat(12);
    let after = format!("{before}hao");
    let old_graph = PinyinGraph::new(&before, 0);
    let (old_matches, old_cache) = dictionary
        .codes_matching_pinyin_graph_incremental(&old_graph, 0, 128, 1, None, None)
        .unwrap();
    let new_graph = PinyinGraph::new_incremental(&after, 0, Some(&old_graph));
    let (incremental, new_cache) = dictionary
        .codes_matching_pinyin_graph_incremental(&new_graph, 0, 128, 1, Some(&old_cache), None)
        .unwrap();
    let cold_graph = PinyinGraph::new(&after, 0);
    let cold = dictionary.codes_matching_pinyin_graph(&cold_graph, 0, 128, 1);

    assert_eq!(incremental, cold);
    assert_eq!(old_matches[0].code, "ni");
    assert_eq!(incremental[0].code, "hao");
    assert_eq!(incremental[0].start, before.len());
    assert!(old_cache.shares_start_with(&new_cache, 0));
}

#[test]
fn abbreviation_code_limit_retains_high_frequency_long_spellings() {
    let mut entries = Vec::new();
    for first in [
        "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zi",
    ] {
        for second in ["ga", "gai", "gan", "gang", "gao", "ge", "gen", "gu"] {
            let code = format!("{first}{second}");
            entries.push(DictionaryEntry::from_syllables(
                code.clone(),
                [first, second],
                1,
            ));
        }
    }
    entries.push(DictionaryEntry::from_syllables(
        "中国",
        ["zhong", "guo"],
        10_000,
    ));
    let dictionary = MemoryDictionary::new(entries);

    let matches = dictionary.codes_matching_spelling("zg", 4_096, 64);
    assert_eq!(matches.len(), 64);
    assert_eq!(matches[0].code, "zhongguo");
}

#[test]
fn frozen_code_edges_preserve_sorted_branches_and_terminal_paths() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("甲", "a", 10),
        DictionaryEntry::from_literal_code("乙", "ab", 20),
        DictionaryEntry::from_literal_code("庚", "abz", 20),
        DictionaryEntry::from_literal_code("丙", "ac", 20),
        DictionaryEntry::from_literal_code("丁", "b", 30),
        DictionaryEntry::from_literal_code("戊", "ba", 30),
        DictionaryEntry::from_literal_code("己", "猫", 40),
    ]);

    let codes = dictionary.codes().collect::<Vec<_>>();
    assert_eq!(codes, ["a", "ab", "abz", "ac", "b", "ba", "猫"]);
}

#[test]
fn pinyin_graph_intersects_dictionary_codes_and_preserves_raw_ranges() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 20),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 10),
        DictionaryEntry::from_syllables("是", ["shi"], 20),
        DictionaryEntry::from_syllables("智", ["zhi"], 30),
    ]);
    let exact_graph = PinyinGraph::new("xian", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&exact_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 4
            && matched.code == "xian"
            && matched.syllables == ["xian"]
            && matched.correction_edits == 0));

    let separated_graph = PinyinGraph::new("xi'an", 0);
    let separated_matches = dictionary.codes_matching_pinyin_graph(&separated_graph, 0, 128, 32);
    assert!(separated_matches.iter().any(|matched| matched.start == 0
        && matched.end == 5
        && matched.code == "xian"
        && matched.syllables == ["xi", "an"]
        && matched.correction_edits == 0));
    assert!(!separated_matches.iter().any(|matched| matched.start == 0
        && matched.end == separated_graph.input_len()
        && matched.code == "xian"
        && matched.syllables == ["xian"]));
    assert_eq!(
        dictionary
            .lookup_edge("xian", Some(&["xi".to_owned(), "an".to_owned()]), 8)
            .map(|entry| entry.text())
            .collect::<Vec<_>>(),
        vec!["西安"]
    );

    let trailing_separator = PinyinGraph::new("xian'", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&trailing_separator, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 5 && matched.code == "xian"));

    let correction_graph = PinyinGraph::new("sji", 1);
    assert!(dictionary
        .codes_matching_pinyin_graph(&correction_graph, 1, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 3
            && matched.code == "shi"
            && matched.correction_edits == 1));
    assert!(!dictionary
        .codes_matching_pinyin_graph(&correction_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == correction_graph.input_len()
            && matched.code == "shi"));

    let derived_graph = PinyinGraph::new("hzi", 1);
    assert!(dictionary
        .codes_matching_pinyin_graph(&derived_graph, 1, 128, 32)
        .iter()
        .any(|matched| matched.code == "zhi" && matched.correction_edits == 1));
}

#[test]
fn pinyin_graph_match_uses_the_maximum_weight_for_each_reading() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 900),
    ]);
    let graph = PinyinGraph::new("xian", 0);

    let matches = dictionary.codes_matching_pinyin_graph(&graph, 0, 128, 16);
    assert_eq!(matches[0].syllables, ["xi", "an"]);
    assert_eq!(matches[0].code, "xian");
    assert_eq!(matches[0].end, graph.input_len());
}

#[test]
fn authoritative_syllable_boundaries_are_not_rewritten_as_uv_aliases() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("卢尔", ["lu", "er"], 10)]);

    assert_eq!(dictionary.candidate_count(), 1);
    let graph = PinyinGraph::new("lu'er", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&graph, 0, 128, 16)
        .iter()
        .any(|matched| matched.code == "luer"
            && matched.syllables == ["lu", "er"]
            && matched.end == graph.input_len()));
}

#[test]
fn empty_fixture_uses_the_same_image_schema_and_has_stable_bytes() {
    let first = MemoryDictionary::try_new([]).expect("empty dictionary compiles");
    let second = MemoryDictionary::try_new([]).expect("second empty dictionary compiles");

    assert_eq!(first.to_image_bytes(), second.to_image_bytes());
    assert_eq!(first.candidate_count(), 0);
    assert!(first.entries().is_empty());
    assert!(first.lookup("ni", 8).is_empty());
    assert!(first.codes_matching_spelling("n", 64, 8).is_empty());
}

#[derive(Debug)]
struct DropBacking {
    bytes: Vec<u8>,
    dropped: Arc<AtomicBool>,
}

impl DictionaryBacking for DropBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for DropBacking {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

#[test]
fn cloned_images_share_owner_identity_and_retain_the_backing() {
    let fixture =
        MemoryDictionary::new([DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9)]);
    let dropped = Arc::new(AtomicBool::new(false));
    let backing = Arc::new(DropBacking {
        bytes: fixture.to_image_bytes().to_vec(),
        dropped: Arc::clone(&dropped),
    });
    let dictionary = MemoryDictionary::from_backing(backing.clone()).expect("valid image backing");
    let clone = dictionary.clone();
    let independent = MemoryDictionary::from_bytes(dictionary.to_image_bytes().to_vec())
        .expect("the same bytes can have a distinct image owner");

    assert_eq!(dictionary.owner_id(), clone.owner_id());
    assert_ne!(dictionary.owner_id(), independent.owner_id());
    let identity = dictionary.lookup("nihao", 1).next().unwrap().identity();
    assert_eq!(
        identity,
        clone.lookup("nihao", 1).next().unwrap().identity()
    );
    assert_ne!(
        identity,
        independent.lookup("nihao", 1).next().unwrap().identity()
    );
    drop(backing);
    assert!(!dropped.load(Ordering::Acquire));
    drop(dictionary);
    assert!(!dropped.load(Ordering::Acquire));
    drop(clone);
    assert!(dropped.load(Ordering::Acquire));
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_i32(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u24(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 3].copy_from_slice(&value.to_le_bytes()[..3]);
}

fn section_range(bytes: &[u8], section_index: usize) -> (usize, usize) {
    const DIRECTORY_START: usize = 64;
    const DIRECTORY_ENTRY_SIZE: usize = 16;
    let entry = DIRECTORY_START + section_index * DIRECTORY_ENTRY_SIZE;
    (
        read_u32(bytes, entry + 4) as usize,
        read_u32(bytes, entry + 8) as usize,
    )
}

fn refresh_payload_crc(bytes: &mut [u8]) {
    const PAYLOAD_START: usize = 288;
    let checksum = crc32fast::hash(&bytes[PAYLOAD_START..]);
    write_u32(bytes, 32, checksum);
}

fn assert_corrupt_image(bytes: Vec<u8>) {
    assert_eq!(
        MemoryDictionary::from_bytes(bytes)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

fn corruption_fixture() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
        DictionaryEntry::from_literal_code("快捷", "@shortcut", 2),
    ])
}

#[test]
fn image_payload_crc_and_referenced_ranges_reject_corruption() {
    use super::image::section;

    let image = corruption_fixture().to_image_bytes().to_vec();
    for section_index in 0..14 {
        let (start, length) = section_range(&image, section_index);
        assert!(length > 0, "every fixture section carries data");
        let mut corrupted = image.clone();
        corrupted[start] ^= 0x80;
        assert_corrupt_image(corrupted);
    }

    for section_index in [
        section::KEY_ROW_OFFSETS,
        section::KEY_SYLLABLE_OFFSETS,
        section::SYLLABLE_OFFSETS,
        section::KEY_CODE_OFFSETS,
        section::ROW_TEXT_OFFSETS,
    ] {
        let mut corrupted = image.clone();
        let (start, _) = section_range(&image, section_index);
        write_u32(&mut corrupted, start, u32::MAX);
        refresh_payload_crc(&mut corrupted);
        assert_corrupt_image(corrupted);
    }

    let mut invalid_key_order = image.clone();
    let (key_ids, _) = section_range(&image, section::KEY_IDS_BY_CODE);
    write_u32(&mut invalid_key_order, key_ids, u32::MAX);
    refresh_payload_crc(&mut invalid_key_order);
    assert_corrupt_image(invalid_key_order);

    let mut invalid_syllable_id = image.clone();
    let (syllable_ids, _) = section_range(&image, section::KEY_SYLLABLE_IDS);
    write_u16(&mut invalid_syllable_id, syllable_ids, u16::MAX);
    refresh_payload_crc(&mut invalid_syllable_id);
    assert_corrupt_image(invalid_syllable_id);

    let mut invalid_child_range = image.clone();
    let (nodes, _) = section_range(&image, section::SPELLING_NODES);
    write_u24(&mut invalid_child_range, nodes, 0x00ff_ffff);
    refresh_payload_crc(&mut invalid_child_range);
    assert_corrupt_image(invalid_child_range);

    let mut invalid_spelling_label = image.clone();
    let (labels, _) = section_range(&image, section::SPELLING_LABELS);
    write_u16(&mut invalid_spelling_label, labels, u16::MAX);
    refresh_payload_crc(&mut invalid_spelling_label);
    assert_corrupt_image(invalid_spelling_label);
}

#[test]
fn image_rejects_valid_crc_reading_and_terminal_cross_reference_mismatches() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("好", ["hao"], 10),
    ]);
    let image = dictionary.to_image_bytes().to_vec();

    let mut reading_code_mismatch = image.clone();
    let (code_pool, _) = section_range(&reading_code_mismatch, section::CODE_POOL);
    reading_code_mismatch[code_pool] = b'x';
    refresh_payload_crc(&mut reading_code_mismatch);
    assert_eq!(
        MemoryDictionary::from_bytes(reading_code_mismatch)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack),
        "reading code must match its syllable sequence"
    );

    let mut duplicate_terminal = image.clone();
    let (nodes, _) = section_range(&duplicate_terminal, section::SPELLING_NODES);
    write_u24(&mut duplicate_terminal, nodes + 9, 0);
    refresh_payload_crc(&mut duplicate_terminal);
    assert_eq!(
        MemoryDictionary::from_bytes(duplicate_terminal)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack),
        "each reading must have exactly one trie terminal"
    );
}

#[test]
fn image_rejects_valid_crc_trie_weight_and_code_order_mismatches() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("好", ["hao"], 10),
    ]);
    let image = dictionary.to_image_bytes().to_vec();

    let mut invalid_weight = image.clone();
    let (nodes, _) = section_range(&invalid_weight, section::SPELLING_NODES);
    write_i32(&mut invalid_weight, nodes + 12, 19);
    refresh_payload_crc(&mut invalid_weight);
    assert_corrupt_image(invalid_weight);

    let mut duplicate_key = image;
    let (key_ids, _) = section_range(&duplicate_key, section::KEY_IDS_BY_CODE);
    write_u32(&mut duplicate_key, key_ids + 4, 0);
    refresh_payload_crc(&mut duplicate_key);
    assert_corrupt_image(duplicate_key);
}

#[test]
fn image_rejects_duplicate_canonical_rows_even_with_valid_section_crc() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("a", "ci", 10),
        DictionaryEntry::from_literal_code("b", "ci", 10),
    ]);
    let mut corrupted = dictionary.to_image_bytes().to_vec();
    let (text_pool, text_length) = section_range(&corrupted, section::TEXT_POOL);
    assert_eq!(text_length, 2);
    corrupted[text_pool + 1] = b'a';
    refresh_payload_crc(&mut corrupted);

    assert_corrupt_image(corrupted);
}

#[test]
fn image_validation_rejects_overlong_text_when_import_is_bypassed() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([DictionaryEntry::from_literal_code(
        "a".repeat(yivacy_types::MAX_COMMIT_UTF16),
        "ci",
        1,
    )]);
    let original = dictionary.to_image_bytes();
    let (text_start, text_length) = section_range(original, section::TEXT_POOL);
    let replacement = format!("{}😀", "a".repeat(yivacy_types::MAX_COMMIT_UTF16 - 1));
    assert_eq!(
        replacement.encode_utf16().count(),
        yivacy_types::MAX_COMMIT_UTF16 + 1
    );
    assert_eq!(replacement.len(), text_length + 3);

    let text_end = text_start + text_length;
    let mut invalid = Vec::with_capacity(original.len() + 8);
    invalid.extend_from_slice(&original[..text_start]);
    invalid.extend_from_slice(replacement.as_bytes());
    invalid.extend_from_slice(&[0; 5]);
    invalid.extend_from_slice(&original[text_end..]);

    const DIRECTORY_START: usize = 64;
    const DIRECTORY_ENTRY_SIZE: usize = 16;
    let text_entry = DIRECTORY_START + section::TEXT_POOL * DIRECTORY_ENTRY_SIZE;
    write_u32(&mut invalid, text_entry + 8, (text_length + 3) as u32);
    write_u32(&mut invalid, text_entry + 12, (text_length + 3) as u32);
    for index in section::TEXT_POOL + 1..14 {
        let entry = DIRECTORY_START + index * DIRECTORY_ENTRY_SIZE;
        let offset = read_u32(&invalid, entry + 4) as usize;
        write_u32(&mut invalid, entry + 4, (offset + 8) as u32);
    }
    let (row_offsets, _) = section_range(&invalid, section::ROW_TEXT_OFFSETS);
    write_u32(&mut invalid, row_offsets + 4, replacement.len() as u32);
    let image_length = read_u32(&invalid, 56) as usize;
    write_u32(&mut invalid, 56, (image_length + 8) as u32);
    refresh_payload_crc(&mut invalid);

    assert_corrupt_image(invalid);
}

#[test]
fn owned_row_view_preserves_the_explicit_owner_and_row_identity() {
    let owner_id = new_entry_owner_id();
    let entry = DictionaryEntry::from_literal_code("快捷", "@shortcut", 4);
    let view = entry.view(EntryIdentity {
        owner_id,
        row_id: 17,
    });

    assert_eq!(
        view.identity(),
        EntryIdentity {
            owner_id,
            row_id: 17
        }
    );
    assert_eq!(view.text(), "快捷");
    assert_eq!(view.code(), "@shortcut");
    assert_eq!(view.to_owned(), entry);
}

    };
    (pack) => {
use super::{decode, encode, encode_with_manifest, load_file, validate, HEADER_SIZE};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use crate::{DictionaryEntry, MemoryDictionary};
use yivacy_types::ErrorCode;

fn test_dictionary() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("数", ["shu"], 90),
    ])
}

fn temporary_path(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-pack-{label}-{}-{}.yvp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn encoded_pack_has_a_v1_header_and_compiled_image() {
    let dictionary = test_dictionary();
    let bytes = encode(&dictionary);
    assert_eq!(&bytes[..4], b"YVP\0");
    assert_eq!(u16::from_le_bytes(bytes[4..6].try_into().unwrap()), 1);
    assert_eq!(
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()) as usize,
        HEADER_SIZE
    );
    let image_length = u64::from_le_bytes(bytes[12..20].try_into().unwrap()) as usize;
    assert_eq!(image_length, dictionary.to_image_bytes().len());
    assert_eq!(&bytes[HEADER_SIZE..HEADER_SIZE + 4], b"YDI1");

    let decoded = decode(&bytes).expect("pack should decode");
    assert_eq!(validate(&bytes).unwrap(), dictionary.candidate_count());
    assert_eq!(decoded.candidate_count(), dictionary.candidate_count());
    assert_eq!(decoded.to_image_bytes(), dictionary.to_image_bytes());
}

#[test]
fn image_length_must_match_the_pack_size() {
    let mut bytes = encode(&test_dictionary());
    bytes[12..20].copy_from_slice(&3u64.to_le_bytes());
    assert_eq!(
        decode(&bytes).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn encoded_pack_round_trips_and_rejects_corruption() {
    let bytes = encode(&test_dictionary());
    let mut corrupt_payload = bytes.clone();
    corrupt_payload[HEADER_SIZE] ^= 0x40;
    assert_eq!(validate(&corrupt_payload).unwrap_err().code(), ErrorCode::CorruptPack);
    assert_eq!(
        decode(&corrupt_payload).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );

    let mut corrupt_header = bytes.clone();
    corrupt_header[52] = 1;
    assert_eq!(
        decode(&corrupt_header).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
    assert_eq!(
        decode(&bytes[..bytes.len() - 1])
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn entries_keep_two_readings_with_the_same_flat_code() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 7),
    ]);
    let decoded = decode(&encode(&dictionary)).expect("compiled image should decode");
    assert_eq!(
        decoded
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>(),
        dictionary
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>()
    );
}

#[test]
fn entries_round_trip_literal_codes_that_look_like_syllables() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_literal_code("蛙声两岸", "wa", 9)]);
    let decoded = decode(&encode(&dictionary)).expect("literal image row should decode");
    let entries: Vec<_> = decoded.entries().map(|entry| entry.to_owned()).collect();
    assert_eq!(
        entries,
        dictionary
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>()
    );
    assert!(entries[0].syllables.is_empty());
    assert!(!entries[0].reading_is_authoritative);
}

#[test]
fn packs_with_unsupported_versions_are_rejected_as_unsupported() {
    for version in [2u16, 3] {
        let mut unsupported = encode(&test_dictionary());
        unsupported[4..6].copy_from_slice(&version.to_le_bytes());
        assert_eq!(validate(&unsupported).unwrap_err().code(), ErrorCode::UnsupportedPack);
        assert_eq!(
            decode(&unsupported).err().map(|error| error.code()),
            Some(ErrorCode::UnsupportedPack)
        );
    }
}

#[test]
fn source_manifest_hash_metadata_does_not_gate_pack_loading() {
    let dictionary = test_dictionary();
    let mut bytes = encode_with_manifest([7u8; 32], &dictionary);
    bytes[20..52].copy_from_slice(&[8u8; 32]);
    let decoded = decode(&bytes).expect("source metadata should not gate pack loading");
    assert_eq!(decoded.to_image_bytes(), dictionary.to_image_bytes());
}

#[test]
fn mapped_file_loader_keeps_the_compiled_image_readable() {
    let path = temporary_path("mapped");
    let dictionary = test_dictionary();
    std::fs::write(&path, encode(&dictionary)).expect("fixture pack should write");
    let mapped = load_file(&path).expect("mapped pack should load");
    assert_eq!(mapped.candidate_count(), dictionary.candidate_count());
    assert_eq!(mapped.to_image_bytes(), dictionary.to_image_bytes());
    drop(mapped);
    let _ = std::fs::remove_file(path);
}

    };
}
