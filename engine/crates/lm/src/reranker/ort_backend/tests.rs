macro_rules! yivacy_tests {
    (kv) => {
        use super::*;

        #[test]
        fn eviction_removes_only_the_required_number_of_oldest_prefixes() {
            let mut cache = Cache::reusable();
            let entry = |i: usize, used| {
                (Box::<[i64]>::from([2, i as i64]), Prefix {
                    kv: Arc::from([0]), logits: Arc::from([0]), used,
                })
            };
            cache.remember((0..CAPACITY).map(|i| entry(i, 1)).collect());
            cache.entries.get_mut(&[2, 0][..]).unwrap().used = 2;
            cache.remember(vec![entry(CAPACITY, 3)]);
            assert_eq!(cache.entries.len(), CAPACITY);
            assert!(cache.entries.contains_key(&[2, 0][..]));
            assert!(cache.entries.contains_key(&[2, CAPACITY as i64][..]));
        }
    };
    (cache) => {
        use super::*;

        #[test]
        fn overlapping_prefixes_do_not_evict_unrelated_entries_at_capacity() {
            let mut cache = PrefixNormalizers::default();
            let keys: Vec<_> = (0..=PrefixNormalizers::CAPACITY)
                .map(|i| [2, i as i64])
                .collect();
            fn batch(keys: &[[i64; 2]]) -> FxHashMap<&[i64], (f64, usize)> {
                keys.iter().map(|key| (key.as_slice(), (key[1] as f64, 0))).collect()
            }
            cache.remember(batch(&keys[..PrefixNormalizers::CAPACITY]));
            cache.remember(batch(&keys[..16]));
            assert_eq!(cache.stats().0, PrefixNormalizers::CAPACITY);
            assert_eq!(cache.get(&keys[17]), Some(17.0));
            cache.remember(batch(&keys[PrefixNormalizers::CAPACITY - 1..]));
            assert_eq!(cache.stats().0, PrefixNormalizers::CAPACITY);
            for key in &keys[PrefixNormalizers::CAPACITY - 1..] {
                assert_eq!(cache.get(key), Some(key[1] as f64));
            }
        }

        #[test]
        fn prefix_normalizers_bound_oversized_batches_and_distinguish_contexts() {
            let mut cache = PrefixNormalizers::default();
            let keys: Vec<_> = (0..=PrefixNormalizers::CAPACITY)
                .map(|i| [2, i as i64, 9])
                .collect();
            cache.remember(keys.iter().map(|k| (k.as_slice(), (1.0, 0))).collect());
            assert_eq!(cache.stats().0, PrefixNormalizers::CAPACITY);
            cache.remember(FxHashMap::from_iter([(&[3, 7, 9][..], (3.0, 0))]));
            assert_eq!(cache.get(&[3, 7, 9]), Some(3.0));
            assert_eq!(cache.get(&[3, 8, 9]), None);
            assert_eq!(cache.get(&[3, 7]), None);
        }
    };
    (math) => {
        use super::*;

        #[test]
        fn quantized_logsumexp_requires_finite_ordered_levels() {
            let values = std::array::from_fn(|i| (i as f32 - 128.0) * 0.143_527_31);
            let mut invalid = values;
            invalid.swap(17, 18);
            assert!(Levels::new(invalid).is_none());
            invalid = values;
            invalid[255] = f32::INFINITY;
            assert!(Levels::new(invalid).is_none());
            invalid[255] = f32::NAN;
            assert!(Levels::new(invalid).is_none());
            let levels = Levels::new(values).unwrap();
            for peak in 0..=u8::MAX {
                let codes: Vec<_> = (0..=peak).rev().collect();
                let dense: Vec<_> = codes.iter().map(|&i| values[usize::from(i)]).collect();
                assert_eq!(levels.logsumexp(&codes), row_logsumexp(&dense));
            }
        }

        #[test]
        fn blocked_logsumexp_matches_scalar_grouping_bit_for_bit() {
            let values: Vec<_> = (0..7320)
                .map(|i| ((i * 53 % 1031) as f32 - 700.0) * 0.125)
                .collect();
            for len in [1, 7, 8, 9, 127, 128, 129, 255, 256, 257, 7317, 7320] {
                let row = &values[..len];
                let peak = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let mut total = 0.0;
                for group in row.chunks(8) {
                    let mut sum = 0.0f32;
                    for &logit in group {
                        sum += fast_exp_nonpositive_f32(logit - peak);
                    }
                    total += f64::from(sum);
                }
                let reference = f64::from(peak) + total.ln();
                assert_eq!(row_logsumexp(row).unwrap().to_bits(), reference.to_bits(), "{len}");
            }
            for index in [0, 7, 8, 127, 128] {
                let mut row = [0.0; 129];
                row[index] = f32::NEG_INFINITY;
                assert!(row_logsumexp(&row).is_none());
            }
        }
    };
}
