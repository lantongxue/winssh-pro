use super::*;

fn file() -> FileEntry {
    FileEntry {
        name: "app.yml".into(),
        path: SharedString::from("/opt/www/app.yml"),
        kind: crate::sftp::FileKind::File,
        size: 10,
        mode: None,
        uid: None,
        owner: None,
        modified: None,
    }
}

fn second_file() -> FileEntry {
    FileEntry {
        name: "app.yml.bak".into(),
        path: SharedString::from("/opt/www/app.yml.bak"),
        kind: crate::sftp::FileKind::File,
        size: 12,
        mode: None,
        uid: None,
        owner: None,
        modified: None,
    }
}

fn folder() -> FileEntry {
    FileEntry {
        name: "www".into(),
        path: SharedString::from("/opt/www"),
        kind: crate::sftp::FileKind::Dir,
        size: 0,
        mode: None,
        uid: None,
        owner: None,
        modified: None,
    }
}

fn actions(
    entries: &[FileEntry],
    copy_to_session: bool,
    copy_to_directory: bool,
) -> Vec<SftpEntryAction> {
    actions_with_compare(
        entries,
        copy_to_session,
        copy_to_directory,
        &SftpCompareMenuContext::default(),
    )
}

fn actions_with_compare(
    entries: &[FileEntry],
    copy_to_session: bool,
    copy_to_directory: bool,
    compare: &SftpCompareMenuContext,
) -> Vec<SftpEntryAction> {
    SftpEntryAction::ALL
        .into_iter()
        .filter(|action| action.applies_to(entries, copy_to_session, copy_to_directory, compare))
        .collect()
}

#[test]
fn both_copy_entries_follow_their_own_capability() {
    assert!(actions(&[file()], false, true).contains(&SftpEntryAction::CopyToDirectory));
    assert!(!actions(&[file()], false, true).contains(&SftpEntryAction::CopyToSession));
    assert!(actions(&[file()], true, false).contains(&SftpEntryAction::CopyToSession));
    assert!(!actions(&[file()], true, false).contains(&SftpEntryAction::CopyToDirectory));
}

#[test]
fn ftp_s3_and_webdav_get_no_copy_entry() {
    let actions = actions(&[file()], false, false);
    assert!(!actions.contains(&SftpEntryAction::CopyToSession));
    assert!(!actions.contains(&SftpEntryAction::CopyToDirectory));
    assert!(!actions.contains(&SftpEntryAction::MoveToDirectory));
    assert!(actions.contains(&SftpEntryAction::Download));
    // 所有文件协议都支持差异对比。
    assert!(actions.contains(&SftpEntryAction::CompareDiff));
    assert!(actions.contains(&SftpEntryAction::SelectForCompare));
}

#[test]
fn compare_entries_appear_according_to_selection_and_context() {
    let ctx = SftpCompareMenuContext {
        has_local_match: true,
        baseline_name: Some("nginx.conf".into()),
    };
    let single = actions_with_compare(&[file()], true, true, &ctx);
    assert!(single.contains(&SftpEntryAction::CompareDiff));
    assert!(single.contains(&SftpEntryAction::CompareLocalSameName));
    assert!(single.contains(&SftpEntryAction::CompareWithBaseline));
    assert!(single.contains(&SftpEntryAction::SelectForCompare));
    assert!(!single.contains(&SftpEntryAction::CompareSelected));

    // 目录不支持文件差异对比。
    let dir_actions = actions_with_compare(&[folder()], true, true, &ctx);
    assert!(!dir_actions.contains(&SftpEntryAction::CompareDiff));
    assert!(!dir_actions.contains(&SftpEntryAction::CompareLocalSameName));
    assert!(!dir_actions.contains(&SftpEntryAction::CompareWithBaseline));
    assert!(!dir_actions.contains(&SftpEntryAction::SelectForCompare));

    // 恰好选中 2 个文件时显示「对比选中的两个文件」。
    let pair = actions_with_compare(&[file(), second_file()], true, true, &ctx);
    assert!(pair.contains(&SftpEntryAction::CompareSelected));
    assert!(!pair.contains(&SftpEntryAction::CompareDiff));

    // 1 文件 + 1 目录不显示对比。
    let mixed = actions_with_compare(&[file(), folder()], true, true, &ctx);
    assert!(!mixed.contains(&SftpEntryAction::CompareSelected));
}

#[test]
fn move_follows_the_same_gate_as_copy_to_directory() {
    assert!(actions(&[file()], false, true).contains(&SftpEntryAction::MoveToDirectory));
    assert!(!actions(&[file()], true, false).contains(&SftpEntryAction::MoveToDirectory));
    assert!(actions(&[file(), folder()], true, true).contains(&SftpEntryAction::MoveToDirectory));
}

#[test]
fn multi_selection_keeps_both_copy_entries() {
    let actions = actions(&[file(), folder()], true, true);
    assert!(actions.contains(&SftpEntryAction::CopyToSession));
    assert!(actions.contains(&SftpEntryAction::CopyToDirectory));
    assert!(!actions.contains(&SftpEntryAction::Rename));
    assert!(!actions.contains(&SftpEntryAction::Edit));
}

#[test]
fn the_parent_row_only_opens_the_folder() {
    let parent = FileEntry {
        name: "..".into(),
        path: "..".into(),
        kind: crate::sftp::FileKind::Dir,
        size: 0,
        mode: None,
        uid: None,
        owner: None,
        modified: None,
    };
    assert_eq!(
        actions(&[parent], true, true),
        vec![SftpEntryAction::OpenFolder]
    );
}
