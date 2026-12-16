use super::*;

#[test]
fn missing_or_unknown_logo_keeps_the_classic_style() {
    for raw in ["", "  ", "unknown"] {
        assert_eq!(LogoStyle::decode(raw), LogoStyle::Classic);
    }
}

#[test]
fn logo_ids_round_trip_independently_of_display_language() {
    for style in LogoStyle::ALL {
        assert_eq!(LogoStyle::decode(style.as_str()), style);
    }
    assert_eq!(LogoStyle::decode(" porcelain\n"), LogoStyle::Porcelain);
    assert_eq!(LogoStyle::decode("prompt"), LogoStyle::Prompt);
    assert_eq!(LogoStyle::decode("echo"), LogoStyle::Echo);
}
