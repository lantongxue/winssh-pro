
use super::*;

#[test]
fn should_record_rejects_blank_control_and_oversized_commands() {
    assert!(!should_record(""));
    assert!(!should_record("   \t  "));
    assert!(!should_record("ls\x1b[31m"));
    assert!(!should_record("ls\nwhoami"));
    assert!(!should_record("ls\0foo"));
    assert!(!should_record(&"a".repeat(MAX_COMMAND_BYTES + 1)));

    assert!(should_record("ls -al"));
    assert!(should_record("  awk -F'\t' '{print $1}' file.tsv  "));
    assert!(should_record(&"a".repeat(MAX_COMMAND_BYTES)));
}
