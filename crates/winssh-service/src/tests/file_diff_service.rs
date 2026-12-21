use gpui_kit::component::diff::DiffFile;

use super::*;

#[test]
fn detects_binary_only_when_nul_appears_in_probe_window() {
    assert!(!is_binary(b"worker_processes auto;\n"));
    assert!(is_binary(b"ELF\x00binary"));
    let mut after_window = vec![b'a'; BINARY_PROBE_BYTES + 16];
    after_window[BINARY_PROBE_BYTES + 4] = 0;
    assert!(!is_binary(&after_window));
}

#[test]
fn computes_sha256_and_short_display() {
    let hex = sha256_hex(b"hello");
    assert_eq!(
        hex,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(sha256_short(&hex), "2cf24dba…938b9824");
}

#[test]
fn detects_line_ending_variants() {
    assert_eq!(detect_line_ending(""), LineEnding::None);
    assert_eq!(detect_line_ending("single line"), LineEnding::None);
    assert_eq!(detect_line_ending("a\nb\n"), LineEnding::Lf);
    assert_eq!(detect_line_ending("a\r\nb\r\n"), LineEnding::Crlf);
    assert_eq!(detect_line_ending("a\r\nb\n"), LineEnding::Mixed);
}

#[test]
fn identical_files_produce_empty_patch_and_zero_changes() {
    let text = "line 1\nline 2\n";
    let result = compute_text_diff("/etc/nginx/nginx.conf", text, text, DiffOptions::default());
    assert!(result.identical);
    assert!(result.changes.is_empty());
    assert!(result.unified_patch.is_empty());
    assert_eq!(result.additions, 0);
    assert_eq!(result.deletions, 0);
}

#[test]
fn ignore_trailing_whitespace_hides_crlf_and_trailing_space_noise() {
    let left = "a = 1  \r\nb = 2\r\n";
    let right = "a = 1\nb = 2\n";
    let ignored = compute_text_diff(
        "app.conf",
        left,
        right,
        DiffOptions {
            ignore_trailing_whitespace: true,
        },
    );
    assert!(ignored.identical);

    let strict = compute_text_diff(
        "app.conf",
        left,
        right,
        DiffOptions {
            ignore_trailing_whitespace: false,
        },
    );
    assert!(!strict.identical);
    assert_eq!(strict.changes.len(), 1);
}

#[test]
fn full_context_patch_parses_with_gpui_kit_and_maps_change_groups() {
    let left = "worker_processes auto;\nworker_connections 4096;\nerror_log warn;\npid /run/nginx.pid;\n";
    let right = "worker_processes auto;\nworker_connections 8192;\nerror_log warn;\nworker_rlimit_nofile 65535;\npid /run/nginx.pid;\n";

    let result = compute_text_diff("/etc/nginx/nginx.conf", left, right, DiffOptions::default());
    assert!(!result.identical);
    assert_eq!(result.changes.len(), 2);

    // 第一块是修改（左 2 行 <-> 右 2 行），第二块是右侧纯新增（右 4 行）。
    let c0 = &result.changes[0];
    assert_eq!(c0.kind(), DiffChangeKind::Modified);
    assert_eq!(c0.first_left_line, Some(2));
    assert_eq!(c0.first_right_line, Some(2));
    assert!(c0.matches_split_first_row(Some(2), Some(2)));
    assert!(!c0.matches_split_first_row(Some(3), Some(3)));

    let c1 = &result.changes[1];
    assert_eq!(c1.kind(), DiffChangeKind::PureAddition);
    assert_eq!(c1.first_left_line, None);
    assert_eq!(c1.first_right_line, Some(4));
    assert!(c1.matches_split_first_row(None, Some(4)));

    // 生成的补丁必须能被 gpui-kit 的 DiffFile::parse 严格解析，且统计完全一致。
    let parsed = DiffFile::parse(&result.unified_patch).expect("valid unified diff");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].additions(), result.additions);
    assert_eq!(parsed[0].deletions(), result.deletions);
}

#[test]
fn empty_side_patch_parses_cleanly_for_add_and_delete() {
    let added = compute_text_diff("new.txt", "", "alpha\nbeta\n", DiffOptions::default());
    assert!(!added.identical);
    assert_eq!(added.changes.len(), 1);
    assert_eq!(added.changes[0].kind(), DiffChangeKind::PureAddition);
    let parsed_add = DiffFile::parse(&added.unified_patch).expect("empty left parses");
    assert_eq!(parsed_add[0].additions(), 2);

    let deleted = compute_text_diff("old.txt", "alpha\nbeta\n", "", DiffOptions::default());
    assert!(!deleted.identical);
    assert_eq!(deleted.changes.len(), 1);
    assert_eq!(deleted.changes[0].kind(), DiffChangeKind::PureDeletion);
    let parsed_del = DiffFile::parse(&deleted.unified_patch).expect("empty right parses");
    assert_eq!(parsed_del[0].deletions(), 2);
}

#[test]
fn apply_change_left_to_right_and_right_to_left_resolves_hunks_cleanly() {
    let left = "a\nold_1\nc\nold_tail\n";
    let right = "a\nnew_1\nc\nextra\nold_tail\n";

    let diff = compute_text_diff("cfg.conf", left, right, DiffOptions::default());
    assert_eq!(diff.changes.len(), 2);

    // 1. 把变更块 0（修改）从左应用到右：右侧变为 old_1。
    let (l1, r1) = apply_change(left, right, &diff.changes[0], ApplyDirection::LeftToRight);
    assert_eq!(l1, left);
    assert_eq!(r1, "a\nold_1\nc\nextra\nold_tail\n");

    // 2. 重算后只剩纯新增块 extra；点「A -> B」应从右侧移除 extra 使两侧一致。
    let diff2 = compute_text_diff("cfg.conf", &l1, &r1, DiffOptions::default());
    assert_eq!(diff2.changes.len(), 1);
    assert_eq!(diff2.changes[0].kind(), DiffChangeKind::PureAddition);

    let (l2, r2) = apply_change(&l1, &r1, &diff2.changes[0], ApplyDirection::LeftToRight);
    assert_eq!(l2, r2);
    assert!(compute_text_diff("cfg.conf", &l2, &r2, DiffOptions::default()).identical);

    // 3. 反方向把纯新增块从右应用到左：左侧也获得 extra，两侧一致。
    let (l3, r3) = apply_change(&l1, &r1, &diff2.changes[0], ApplyDirection::RightToLeft);
    assert_eq!(l3, "a\nold_1\nc\nextra\nold_tail\n");
    assert_eq!(l3, r3);
}

#[test]
fn apply_change_preserves_target_line_ending_style() {
    // 左侧是 Windows CRLF，右侧是 Linux LF；把左侧变更应用到右侧时不能往 Linux 文件里混入 \r。
    let left = "k1 = v1_new\r\nk2 = v2\r\n";
    let right = "k1 = v1_old\nk2 = v2\n";
    let diff = compute_text_diff("nginx.conf", left, right, DiffOptions::default());
    assert_eq!(diff.changes.len(), 1);

    let (_, next_right) = apply_change(left, right, &diff.changes[0], ApplyDirection::LeftToRight);
    assert_eq!(next_right, "k1 = v1_new\nk2 = v2\n");
    assert_eq!(detect_line_ending(&next_right), LineEnding::Lf);
}

#[test]
fn compact_unified_patch_export_has_headers_and_hunk() {
    let patch = export_compact_unified_patch(
        "prod-web-01:/etc/nginx/nginx.conf",
        "staging-web-01:/etc/nginx/nginx.conf",
        "a\nb\nc\n",
        "a\nB\nc\n",
        3,
    );
    assert!(patch.contains("--- prod-web-01:/etc/nginx/nginx.conf"));
    assert!(patch.contains("+++ staging-web-01:/etc/nginx/nginx.conf"));
    assert!(patch.contains("-b\n+B\n"));
}
