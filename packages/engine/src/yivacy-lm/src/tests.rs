macro_rules! yivacy_tests {
    (octagram) => {
        use super::*;
        use yivacy_types::ErrorCode;

        struct TempGram(std::path::PathBuf);
        impl TempGram {
            fn write(bytes: &[u8]) -> Self {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let module = module_path!().replace("::", "_");
                let path = std::env::temp_dir().join(format!(
                    "yivacy-gram-{module}-{}-{}.gram",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                std::fs::write(&path, bytes).unwrap();
                Self(path)
            }
            fn path(&self) -> &std::path::Path { &self.0 }
        }
        impl Drop for TempGram {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }

        #[derive(Default)]
        struct Trie {
            value: Option<u32>,
            children: std::collections::BTreeMap<u8, Trie>,
        }
        impl Trie {
            fn insert(&mut self, key: &[u8], value: u32) {
                let mut cur = self;
                for &b in key {
                    cur = cur.children.entry(b).or_default();
                }
                cur.value = Some(value);
            }
        }

        fn build_gram_bytes(entries: &[(&[u8], u32)]) -> Vec<u8> {
            let mut root = Trie::default();
            for (k, v) in entries {
                root.insert(k, *v);
            }
            let mut array = vec![0u32; 512];
            let mut used = std::collections::HashSet::<u32>::from([0u32]);
            let mut used_bases = std::collections::HashSet::<u32>::new();

            fn place(
                node: &Trie,
                node_idx: u32,
                label_bits: u32,
                array: &mut Vec<u32>,
                used: &mut std::collections::HashSet<u32>,
                used_bases: &mut std::collections::HashSet<u32>,
            ) {
                let has_leaf = node.value.is_some();
                let mut base = 1u32;
                loop {
                    let off = node_idx ^ base;
                    let off_ok = off < 512 || (off & 0xff) == 0;
                    let leaf_ok = !has_leaf || !used.contains(&base);
                    let base_ok = !used_bases.contains(&base);
                    let children_ok = node.children.keys().all(|&b| {
                        let target = base ^ u32::from(b);
                        target != 0 && !used.contains(&target) && !(has_leaf && target == base)
                    });
                    if off_ok && leaf_ok && base_ok && children_ok {
                        break;
                    }
                    base += 1;
                }
                used_bases.insert(base);
                if let Some(val) = node.value {
                    used.insert(base);
                    let needed_leaf = base as usize + 1;
                    if array.len() < needed_leaf {
                        array.resize(needed_leaf, 0);
                    }
                    array[base as usize] = val | (1 << 31);
                }
                for &b in node.children.keys() {
                    used.insert(base ^ u32::from(b));
                }
                let needed = used.iter().copied().max().unwrap_or(0).max(node_idx) as usize + 1;
                if array.len() < needed {
                    array.resize(needed, 0);
                }
                let off = node_idx ^ base;
                let off_bits = if off < 512 { off << 10 } else { ((off >> 8) << 10) | (1 << 9) };
                let leaf_flag = if has_leaf { 1 << 8 } else { 0 };
                array[node_idx as usize] = off_bits | leaf_flag | label_bits;
                for (&b, child) in &node.children {
                    place(
                        child,
                        base ^ u32::from(b),
                        u32::from(b),
                        array,
                        used,
                        used_bases,
                    );
                }
            }

            let mut root_base = 1u32;
            loop {
                let off_ok = root_base < 512 || (root_base & 0xff) == 0;
                if off_ok && root.children.keys().all(|&b| (root_base ^ u32::from(b)) != 0) {
                    break;
                }
                root_base += 1;
            }
            used_bases.insert(root_base);
            for &b in root.children.keys() {
                used.insert(root_base ^ u32::from(b));
            }
            let off_bits = if root_base < 512 { root_base << 10 } else { ((root_base >> 8) << 10) | (1 << 9) };
            array[0] = off_bits;
            for (&b, child) in &root.children {
                place(
                    child,
                    root_base ^ u32::from(b),
                    u32::from(b),
                    &mut array,
                    &mut used,
                    &mut used_bases,
                );
            }
            let len = (used.iter().copied().max().unwrap_or(1) as usize + 1).max(2);
            array.truncate(len);

            let mut out = vec![0u8; 44];
            let format = b"Rime::Grammar/1.0";
            out[..format.len()].copy_from_slice(format);
            out[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
            out[40..44].copy_from_slice(&4i32.to_le_bytes());
            for unit in array {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }

        #[test]
        fn open_and_validate_reject_bad_headers_and_invalid_darts_bounds() {
            let mut minimal = vec![0u8; 52];
            minimal[..FORMAT.len()].copy_from_slice(FORMAT);
            minimal[36..52].copy_from_slice(&[2u32.to_le_bytes(), 4i32.to_le_bytes(), 0u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
            let valid = TempGram::write(&minimal);
            assert!(validate_octagram_file(valid.path()).is_ok());

            let mut bad_magic = minimal.clone();
            bad_magic[0] = b'X';
            assert_eq!(OctagramModel::open(TempGram::write(&bad_magic).path()).unwrap_err().code(), ErrorCode::UnsupportedPack);

            for mutate in [
                |b: &mut Vec<u8>| b.truncate(40),
                |b: &mut Vec<u8>| b[FORMAT.len() + 2] = 1,
                |b: &mut Vec<u8>| b[36..40].copy_from_slice(&0u32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&0i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&6i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[44..48].copy_from_slice(&(1u32 << 8).to_le_bytes()),
                |b: &mut Vec<u8>| b[48..52].copy_from_slice(&0u32.to_le_bytes()),
            ] {
                let mut corrupted = minimal.clone();
                mutate(&mut corrupted);
                assert_eq!(
                    validate_octagram_file(TempGram::write(&corrupted).path()).unwrap_err().code(),
                    ErrorCode::CorruptPack
                );
            }
        }

        #[test]
        fn collocation_weak_collocation_and_rear_penalties_match_darts_trie() {
            let mut ab_key = encode_unicode("一二");
            ab_key.extend_from_slice(&encode_unicode("三四"));
            let mut weak_key = encode_unicode("甲");
            weak_key.extend_from_slice(&encode_unicode("乙"));
            let mut rear_key = encode_unicode("尾词");
            rear_key.push(b'$');

            assert_ne!(encode_unicode("\u{4E00}"), encode_unicode("\u{4E01}"));
            assert!(!encode_unicode("A\u{4E00}🚀").contains(&0));

            let bytes = build_gram_bytes(&[
                (&ab_key, 20_000),
                (&weak_key, 150_000),
                (&rear_key, 100_000),
            ]);
            let gram = TempGram::write(&bytes);
            let model = OctagramModel::open(gram.path()).unwrap();

            let strong_ctx = model.prepare_context_parts("一二", "");
            let strong_word = model.prepare_word("三四");
            let strong_score = model.score_prepared_word(&strong_ctx, &strong_word, false);
            assert!(
                (strong_score - (2.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            let weak_ctx = model.prepare_context_parts("", "甲");
            let weak_word = model.prepare_word("乙丙");
            let weak_score = model.score_prepared_word(&weak_ctx, &weak_word, false);
            assert!(
                (weak_score
                    - (15.0 + yivacy_rules::octagram_defaults::WEAK_COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            let rear_ctx = model.prepare_context_parts("", "无关");
            let rear_word = model.prepare_word("尾词");
            let rear_score = model.score_prepared_word(&rear_ctx, &rear_word, true);
            assert!(
                (rear_score - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY)).abs() < 1e-9
            );
            assert!(
                (model.score_prepared_word(&rear_ctx, &rear_word, false)
                    - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY)
                    .abs()
                    < 1e-9
            );

            // Empty context with is_rear=true still evaluates `$` rear penalty,
            // and up to 5-char context matches long collocations.
            let empty_ctx = model.prepare_context_parts("", "");
            assert!(empty_ctx.constant_score(false).is_some());
            assert!(empty_ctx.constant_score(true).is_none());
            assert!(
                (model.score_prepared_word(&empty_ctx, &rear_word, true)
                    - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );

            let mut long_key = encode_unicode("一二三四五");
            long_key.extend_from_slice(&encode_unicode("六"));
            let mut four_rear = encode_unicode("四字成语");
            four_rear.push(b'$');
            let long_gram = TempGram::write(&build_gram_bytes(&[
                (&long_key, 40_000),
                (&four_rear, 120_000),
            ]));
            let long_model = OctagramModel::open(long_gram.path()).unwrap();
            let long_ctx = long_model.prepare_context_parts("零一二", "三四五");
            let long_word = long_model.prepare_word("六");
            assert!(
                (long_model.score_prepared_word(&long_ctx, &long_word, false)
                    - (4.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );
            let idiom_word = long_model.prepare_word("四字成语");
            assert!(
                (long_model.score_prepared_word(&empty_ctx, &idiom_word, true)
                    - (12.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );
        }

        #[test]
        fn canonical_live_suffix_key_and_full_cache_hits_remain_exact() {
            let mut zhong_guo = encode_unicode("中");
            zhong_guo.extend_from_slice(&encode_unicode("国"));
            let mut guo_rear = encode_unicode("国");
            guo_rear.push(b'$');
            let gram = TempGram::write(&build_gram_bytes(&[
                (&zhong_guo, 100_000),
                (&guo_rear, 50_000),
            ]));
            let model = OctagramModel::open(gram.path()).expect("gram fixture should open");
            let word = model.prepare_word("国");

            let dead_a = model.prepare_context_parts("", "丙中");
            let dead_b = model.prepare_context_parts("", "丁中");
            assert_eq!(dead_a.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(
                model.score_prepared_word(&dead_a, &word, false),
                model.score_prepared_word(&dead_b, &word, false)
            );

            // Entire context `"中"` is live (`first_live_is_full_context = true`), whereas `"丙中"`
            // trims dead leading `'丙'` (`first_live_is_full_context = false`). Keep their keys distinct.
            let full_live = model.prepare_context_parts("", "中");
            assert_ne!(full_live.scoring_suffix_key(), dead_a.scoring_suffix_key());

            let mut cache = OctagramContextCache::new(4);
            let cached_z = cache.prepare_parts_cached(&model, "", "中");
            assert_eq!(cache.contexts.len(), 1);
            let cached_a = cache.prepare_parts_cached(&model, "", "丙中");
            let cached_b = cache.prepare_parts_cached(&model, "", "丁中");
            let cached_c = cache.prepare_parts_cached(&model, "", "甲中");
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(cached_a.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cached_b.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(cached_c.scoring_suffix_key(), cached_a.scoring_suffix_key());

            // At max_entries, further misses still compute exact results without overflowing
            // while existing cached entries keep serving identical keys.
            let uncached_d = cache.prepare_parts_cached(&model, "", "乙中");
            assert_eq!(uncached_d.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(
                cache.prepare_parts_cached(&model, "", "中").scoring_suffix_key(),
                cached_z.scoring_suffix_key()
            );

            // Over 3/4 capacity (4 * 3 / 4 = 3), trim_between_refreshes clears contexts.
            cache.trim_between_refreshes();
            assert!(cache.contexts.is_empty());
        }

        #[test]
        fn multi_char_context_ignores_single_char_prefix_on_multi_char_word() {
            let mut key_single = encode_unicode("我们");
            key_single.extend_from_slice(&encode_unicode("小"));
            let mut key_two_prefix = encode_unicode("长城");
            key_two_prefix.extend_from_slice(&encode_unicode("文物"));
            let mut key_one_ctx_word = encode_unicode("吃");
            key_one_ctx_word.extend_from_slice(&encode_unicode("宵夜"));
            let mut key_one_char_word = encode_unicode("去吃");
            key_one_char_word.extend_from_slice(&encode_unicode("饭"));

            let bytes = build_gram_bytes(&[
                (&key_single, 137_013),
                (&key_two_prefix, 150_000),
                (&key_one_ctx_word, 136_740),
                (&key_one_char_word, 158_640),
            ]);
            let gram = TempGram::write(&bytes);
            let model = OctagramModel::open(gram.path()).unwrap();

            // 2-char context + 1st char of multi-char word should NOT grant collocation bonus.
            let women_ctx = model.prepare_context_parts("", "我们");
            let xiao_yinger = model.prepare_word("小婴儿");
            let women_score = model.score_prepared_word(&women_ctx, &xiao_yinger, false);
            assert!(
                (women_score - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY).abs()
                    < 1e-9,
                "got={women_score}"
            );

            // 2-char context + 1-char whole word still scores full collocation.
            let quchi_ctx = model.prepare_context_parts("", "去吃");
            let fan_word = model.prepare_word("饭");
            assert!(
                (model.score_prepared_word(&quchi_ctx, &fan_word, false)
                    - (15.864 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 2-char context + 2-char prefix of longer word ("文物展") still scores full collocation.
            let changcheng_ctx = model.prepare_context_parts("", "长城");
            let wenwuzhan = model.prepare_word("文物展");
            assert!(
                (model.score_prepared_word(&changcheng_ctx, &wenwuzhan, false)
                    - (15.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 1-char context + 2-char word ("吃" + "宵夜") still scores full collocation.
            let chi_ctx = model.prepare_context_parts("", "吃");
            let xiaoye = model.prepare_word("宵夜");
            assert!(
                (model.score_prepared_word(&chi_ctx, &xiaoye, false)
                    - (13.674 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );
        }
    };
}
