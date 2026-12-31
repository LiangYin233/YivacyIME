macro_rules! yivacy_tests {
    (analysis) => {
        use super::*;
        use crate::tests::make_dict;
        use std::sync::Arc;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::EngineParameters;

        #[test]
        fn edge_budget_pruning_enforces_full_spelling_and_mixed_route_limits() {
            let dict = make_dict(&[
                ("xi", "西", 1, &["xi"]),
                ("xia", "下", 1, &["xia"]),
                ("xian", "先", 1, &["xian"]),
                ("xianan", "下难", 1, &["xia", "nan"]),
                ("xianan", "西安", 1, &["xian", "an"]),
                ("xiananai", "下难哀", 1, &["xia", "nan", "ai"]),
                ("xiananai", "西安爱", 1, &["xian", "an", "ai"]),
                ("anan", "安安", 1, &["an", "an"]),
                ("ananai", "安安哀", 1, &["an", "an", "ai"]),
                ("nan", "难", 1, &["nan"]),
                ("nanai", "难哀", 1, &["nan", "ai"]),
                ("an", "安", 1, &["an"]),
                ("anai", "安哀", 1, &["an", "ai"]),
                ("ai", "哀", 1, &["ai"]),
                ("shiyi", "试一", 1, &["shi", "yi"]),
                ("shi", "是", 50_000, &["shi"]),
                ("yi", "一", 50_000, &["yi"]),
            ]);
            let code = "xiananaishiyi";
            // Budget of 20 edges is smaller than the full exact edge set.
            let analysis = SegmentationAnalysis::new_incremental_with_max_edges(
                &dict,
                code,
                0,
                None,
                Arc::new(EngineParameters::default()),
                code.len() + 7,
                None,
            )
            .unwrap();

            assert!(analysis.spelling.is_full());
            assert!(has_zero_penalty_full_spelling_path(&dict, code.len(), &analysis.edges));
            assert!(
                analysis
                    .edges
                    .iter()
                    .any(|edge| edge.start == 8 && edge.end == 11 && edge.code_str(&dict) == "shi"),
                "high-weight exact edge in second half should survive budget pruning"
            );
            assert!(
                analysis
                    .edges
                    .iter()
                    .any(|edge| edge.start == 11 && edge.end == 13 && edge.code_str(&dict) == "yi"),
                "high-weight trailing exact edge should survive budget pruning"
            );

            // Mixed-segment pruning enforces zero and complete route limits.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_literal_code("a", "a", 1),
                DictionaryEntry::from_literal_code("b", "b", 1),
            ]);
            let edges = vec![
                SegmentEdge::dictionary_literal(
                    0,
                    1,
                    dict.resolve_edge_key_id("a", None)
                        .expect("literal edge key should exist"),
                ),
                SegmentEdge::dictionary_literal(
                    1,
                    2,
                    dict.resolve_edge_key_id("b", None)
                        .expect("literal edge key should exist"),
                ),
            ];

            assert!(
                prune_mixed_segment_edges(&dict, edges.clone(), 2, 0, None)
                    .expect("uncancelled pruning should complete")
                    .is_empty()
            );
            let limited = prune_mixed_segment_edges(&dict, edges, 2, 1, None)
                .expect("uncancelled pruning should complete");
            assert_eq!(limited.len(), 1);
        }

        #[test]
        fn mixed_pruning_scores_non_ascii_rows_after_a_penalized_ascii_head() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_literal_code("X", "x", 100),
                DictionaryEntry::from_literal_code("西", "x", 80),
                DictionaryEntry::from_literal_code("一", "y", 60),
            ]);
            let literal = |code| SegmentEdge::dictionary_literal(
                0, 1, dict.resolve_edge_key_id(code, None).unwrap(),
            );
            let mut x = literal("x");
            x.penalize_embedded_ascii = true;
            let selected = prune_mixed_segment_edges(&dict, vec![literal("y"), x], 1, 1, None).unwrap();
            assert_eq!(selected[0].code_str(&dict), "x");
        }

        #[test]
        fn analysis_flags_gate_correction_graph_and_literal_ascii_coverage() {
            let dict = make_dict(&[
                ("bei", "北", 50_000, &["bei"]),
                ("jing", "京", 50_000, &["jing"]),
                ("beijing", "北京", 100_000, &["bei", "jing"]),
                ("be", "波", 500, &["be"]),
                ("ji", "几", 500, &["ji"]),
                ("ing", "嗯", 100, &["ng"]),
                ("wo", "我", 80_000, &["wo"]),
                ("men", "们", 80_000, &["men"]),
                ("xia", "下", 40_000, &["xia"]),
                ("wu", "午", 40_000, &["wu"]),
                ("qu", "去", 75_000, &["qu"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // "bejiing" (len 7 <= 10) has accidental full-spelling coverage in full dicts or
            // partial coverage; even if covered by full syllables, correction_graph stays active.
            let short_analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "bejiing",
                1,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            assert!(short_analysis.correction_graph.is_some());
            assert!(!short_analysis.correction_edges.is_empty());

            // Long valid full-spelling sentence (len 12 > 10) skips correction_graph completely.
            let long_analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "womenxiawuqu",
                1,
                None,
                params,
                None,
            )
            .unwrap();
            assert!(long_analysis.spelling.is_full());
            assert!(long_analysis.correction_graph.is_none());
            assert!(long_analysis.correction_edges.is_empty());

            // Short literal edges must not forge full-spelling coverage; subword fragments
            // inside a covering literal are marked for penalization.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("看", ["kan"], 50_000),
                DictionaryEntry::from_syllables("一下", ["yi", "xia"], 50_000),
                DictionaryEntry::from_syllables("哦", ["o"], 50_000),
                DictionaryEntry::from_syllables("中", ["zhong"], 50_000),
                DictionaryEntry::from_syllables("终端窗口", ["zhong", "duan", "chuang", "kou"], 50_000),
                DictionaryEntry::from_literal_code("dc", "dc", 1_000),
                DictionaryEntry::from_literal_code("word", "word", 5_000),
                DictionaryEntry::from_literal_code("rd", "rd", 1_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Short literal edge `dc` must not flip abbreviated Chinese query to full_spelling_coverage.
            let abbr = SegmentationAnalysis::new_incremental(&dict, "zhongdckou", 1, None, Arc::clone(&params), None).unwrap();
            assert!(!abbr.spelling.is_full());

            // Sub-word literal fragment `rd` inside valid covering literal `word` gets penalized.
            let subword = SegmentationAnalysis::new_incremental(&dict, "kanyixiaword", 0, None, params, None).unwrap();
            assert!(subword
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "rd" && e.penalize_embedded_ascii));
            assert!(subword
                .edges
                .iter()
                .any(|e| e.code_str(&dict) == "word" && !e.penalize_embedded_ascii));
        }
    };
}
