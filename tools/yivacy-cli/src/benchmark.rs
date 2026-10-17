use yivacy_dict::MemoryDictionary;

pub(super) fn benchmark(sizes: &str) -> i32 {
    let sizes: Vec<&str> = sizes.split(',').collect();
    if sizes.iter().any(|size| {
        !matches!(
            *size,
            "100k" | "500k" | "1m" | "100000" | "500000" | "1000000"
        )
    }) {
        eprintln!("benchmark sizes must use 100k,500k,1m aliases");
        return 2;
    }
    for size in sizes {
        let count = match size {
            "100k" | "100000" => 100_000,
            "500k" | "500000" => 500_000,
            "1m" | "1000000" => 1_000_000,
            _ => unreachable!("size was validated above"),
        };
        let build_start = std::time::Instant::now();
        let dictionary = MemoryDictionary::new((0..count).map(|index| {
            yivacy_dict::DictionaryEntry::from_syllables(
                format!("词{index}"),
                ["ci"],
                index % 10_000,
            )
        }));
        let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;
        let lookup_start = std::time::Instant::now();
        let candidates = dictionary.lookup("ci", 64);
        let lookup_us = lookup_start.elapsed().as_secs_f64() * 1_000_000.0;
        let top_text = candidates
            .first()
            .map(|candidate| candidate.text.as_str())
            .unwrap_or("");
        println!(
            "{{\"benchmark_size\":\"{size}\",\"entries\":{},\"build_ms\":{build_ms:.3},\"lookup_us\":{lookup_us:.3},\"top_text\":{}}}",
            dictionary.candidate_count(),
            serde_json::to_string(top_text).expect("synthetic text is JSON-safe")
        );
    }
    0
}
