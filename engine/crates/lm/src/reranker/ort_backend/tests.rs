macro_rules! yivacy_tests {
    (kv) => {
        use super::*;

        #[test]
        fn eviction_removes_only_the_required_number_of_oldest_prefixes() {
            let mut cache = Cache::reusable();
            let entry = |i: usize, used| {
                (Arc::<[i64]>::from([2, i as i64]), Prefix {
                    kv: Arc::from([0]), logits: Arc::from([0]), normalizer: Cell::new(Some(i as f64)), used,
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
