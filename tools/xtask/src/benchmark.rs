use yivacy_dict::MemoryDictionary;

fn parse_sizes(input: &str) -> Result<Vec<(&str, i32)>, String> {
    input
        .split(',')
        .map(|size| {
            let count = match size {
                "100k" | "100000" => 100_000,
                "500k" | "500000" => 500_000,
                "1m" | "1000000" => 1_000_000,
                _ => {
                    return Err(format!(
                        "invalid benchmark size {size:?}, expected 100k, 500k or 1m"
                    ));
                }
            };
            Ok((size, count))
        })
        .collect()
}

pub(super) fn run(sizes: &str) -> Result<i32, String> {
    for (size, count) in parse_sizes(sizes)? {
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
        let mut candidates = dictionary.lookup("ci", 64);
        let lookup_us = lookup_start.elapsed().as_secs_f64() * 1_000_000.0;
        let top_text = candidates
            .next()
            .map(|candidate| candidate.text())
            .unwrap_or("");
        println!(
            "{{\"benchmark_size\":\"{size}\",\"entries\":{},\"build_ms\":{build_ms:.3},\"lookup_us\":{lookup_us:.3},\"top_text\":{}}}",
            dictionary.candidate_count(),
            serde_json::to_string(top_text).expect("synthetic text is JSON-safe")
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(benchmark);
}
