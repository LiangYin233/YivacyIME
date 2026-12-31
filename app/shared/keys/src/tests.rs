macro_rules! yivacy_tests {
    (key_mapping) => {
        use super::*;

        #[test]
        fn key_patterns_match_modifiers_and_navigation_requires_nonzero_delta() {
            for (generic, side, scan_code, extended) in [
                (VK_SHIFT, VK_LSHIFT, SC_LSHIFT, false),
                (VK_SHIFT, VK_RSHIFT, SC_RSHIFT, false),
                (VK_CONTROL, VK_LCONTROL, SC_CONTROL, false),
                (VK_CONTROL, VK_RCONTROL, SC_CONTROL, true),
                (VK_MENU, VK_LMENU, SC_ALT, false),
                (VK_MENU, VK_RMENU, SC_ALT, true),
            ] {
                assert!(virtual_key_matches(side, generic, scan_code, extended));
                assert!(virtual_key_matches(generic, side, scan_code, extended));
                assert!(!virtual_key_matches(side, generic, scan_code, !extended));
                assert!(!virtual_key_matches(side, generic, scan_code ^ 1, extended));
            }

            assert!(CandidateNav::Move { delta: 1 }.is_valid());
            assert!(CandidateNav::Page { delta: -1 }.is_valid());
            assert!(!CandidateNav::Move { delta: 0 }.is_valid());
            assert!(!CandidateNav::Page { delta: 0 }.is_valid());

            let pattern = KeyPattern {
                virtual_key: VK_A,
                scan_code: None,
                extended: None,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                input_mode: Some(InputMode::Chinese),
                when_composing: Some(false),
            };
            let stroke = KeyStroke {
                virtual_key: VK_A,
                scan_code: 0x1e,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                ..KeyStroke::default()
            };
            assert!(pattern.matches(stroke, InputMode::Chinese, false));
            assert!(!pattern.matches(stroke, InputMode::English, false));
            assert!(!pattern.matches(stroke, InputMode::Chinese, true));
            assert!(!pattern.matches(KeyStroke { unicode: Some('A'),..stroke }, InputMode::Chinese, false));
        }

        #[test]
        fn preflight_rule_classifies_tap_toggle_as_non_consuming() {
            let key = KeyPattern {
                virtual_key: VK_A,
                scan_code: None,
                extended: None,
                unicode: None,
                modifiers: KeyModifiers(0),
                input_mode: None,
                when_composing: None,
            };
            let toggle_rule = KeyMapping {
                key,
                output: KeyOutput::TapToggle,
            }
            .preflight_rule();
            assert_eq!(toggle_rule.consume, KeyPreflightConsume::TapToggle);
            assert!(!toggle_rule.consume.consumes(false) && !toggle_rule.consume.consumes(true));
        }
    };
}
