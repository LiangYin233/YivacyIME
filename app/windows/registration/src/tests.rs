macro_rules! yivacy_tests {
    (tsf_registration) => {
        use super::*;

        #[test]
        fn tsf_registry_helpers_format_clsid_and_parse_terminated_reg_sz() {
            assert_eq!(
                guid_registry_text(&CLSID_YIVACY_IME),
                "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
            );
            assert_eq!(parse_reg_sz(&[b'C' as u16, 0]).unwrap(), &[b'C' as u16]);
            assert_eq!(parse_reg_sz(&[]).unwrap_err().code(), E_INVALIDARG);
            assert_eq!(parse_reg_sz(&[0]).unwrap_err().code(), E_POINTER);
            assert_eq!(
                parse_reg_sz(&[b'C' as u16, 0, b'R' as u16])
                    .unwrap_err()
                    .code(),
                E_INVALIDARG
            );
            assert_eq!(
                parse_reg_sz(&[b'C' as u16]).unwrap_err().code(),
                E_INVALIDARG
            );
        }
    };
}

yivacy_tests!(tsf_registration);
