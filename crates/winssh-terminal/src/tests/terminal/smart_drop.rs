    use super::*;

    #[test]
    fn encode_and_decode_round_trip() {
        assert_eq!(encode(true), "true");
        assert_eq!(encode(false), "false");
        assert!(decode("true"));
        assert!(!decode("false"));
        assert!(!decode(" false "));
        assert!(decode(""));
        assert!(decode("unexpected"));
    }

    #[test]
    fn global_defaults_to_enabled_and_restores_on_guard_drop() {
        {
            let _guard = exclusive_for_test();
            assert!(global());
            set_global(false);
            assert!(!global());
        }
        assert!(global());
    }
