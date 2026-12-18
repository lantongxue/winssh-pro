use super::*;

#[test]
fn defaults_to_disabled_and_decodes_bool_strings() {
    assert!(!decode(""));
    assert!(!decode("false"));
    assert!(!decode("invalid"));
    assert!(decode("true"));
    assert!(decode("  true \n"));
}

#[test]
fn encode_and_decode_round_trip() {
    for value in [false, true] {
        assert_eq!(decode(&encode(value)), value);
    }
}

#[test]
fn global_cache_updates_and_resets_under_test_guard() {
    {
        let _guard = exclusive_for_test();
        assert!(!global());
        set_global(true);
        assert!(global());
    }
    let _guard = exclusive_for_test();
    assert!(!global(), "守卫掉地之后应还原为出厂档（关闭）");
}
