use super::*;
use gpui_kit::Keystroke;

fn key(name: &str, key_char: Option<&str>) -> PaneInput {
    PaneInput::KeyDown(Keystroke {
        key: name.to_owned(),
        key_char: key_char.map(str::to_owned),
        modifiers: Default::default(),
    })
}

fn ctrl_key(name: &str) -> PaneInput {
    let mut modifiers = gpui_kit::Modifiers::default();
    modifiers.control = true;
    PaneInput::KeyDown(Keystroke {
        key: name.to_owned(),
        key_char: None,
        modifiers,
    })
}

#[test]
fn dangerous_commands_are_detected() {
    for cmd in [
        "rm -rf /tmp/cache/*",
        "rm -fr ./dist",
        "sudo rm -rf /var/log/old",
        "sudo -u root rm --recursive --force /opt/tmp",
        "rm /",
        "reboot",
        "sudo shutdown -h now",
        "poweroff",
        "halt",
        "init 0",
        "systemctl reboot",
        "mkfs.ext4 /dev/sdb1",
        "wipefs -a /dev/nvme0n1",
        "dd if=/dev/zero of=/dev/sda bs=1M",
        "uptime && rm -rf /tmp/a",
        "ls; reboot",
        "chmod -R 777 /",
    ] {
        assert!(is_dangerous_command(cmd), "应当把高危指令识别出来：{cmd}");
    }
}

#[test]
fn safe_commands_are_not_flagged() {
    for cmd in [
        "uptime",
        "nginx -t",
        "systemctl reload nginx",
        "df -h /",
        "rm temp.log",
        "rm -f /tmp/test.log",
        "rm -r ./build",
        "dd if=in.bin of=out.bin",
        "chmod -R 755 /var/www/html",
        "echo reboot",
    ] {
        assert!(!is_dangerous_command(cmd), "普通指令不该误报为高危：{cmd}");
    }
}

#[test]
fn line_tracker_tracks_typing_backspace_ctrl_c_and_enter() {
    let mut tracker = CommandLineTracker::default();
    for ch in "rm -rf /tmp".chars() {
        let s = ch.to_string();
        tracker.observe(&key(&s, Some(&s)));
    }
    assert_eq!(tracker.current(), "rm -rf /tmp");

    // 退格删掉最后一个字符
    tracker.observe(&key("backspace", None));
    assert_eq!(tracker.current(), "rm -rf /tm");

    // 回车前预览能拿到完整命令并命中高危判定
    let enter = key("enter", None);
    let preview = tracker
        .preview_submitted_command(&enter)
        .expect("回车前应给出待执行命令行");
    assert_eq!(preview, "rm -rf /tm");
    assert!(is_dangerous_command(&preview));

    // Ctrl+C 清空缓冲
    tracker.observe(&ctrl_key("c"));
    assert_eq!(tracker.current(), "");
    assert_eq!(tracker.preview_submitted_command(&enter), None);
}

#[test]
fn line_tracker_previews_multiline_paste() {
    let mut tracker = CommandLineTracker::default();
    tracker.observe(&key("s", Some("s")));
    tracker.observe(&key("u", Some("u")));
    tracker.observe(&key("d", Some("d")));
    tracker.observe(&key("o", Some("o")));
    tracker.observe(&key("space", Some(" ")));

    let paste = PaneInput::Paste("reboot\n".into());
    let preview = tracker
        .preview_submitted_command(&paste)
        .expect("含换行的粘贴应拼出待提交命令");
    assert_eq!(preview, "sudo reboot");
    assert!(is_dangerous_command(&preview));
}

#[test]
fn default_group_name_handles_zero_one_and_many_hosts() {
    assert!(!default_group_name(&[]).is_empty());
    let one = default_group_name(&["web-01".into()]);
    assert!(one.contains("web-01"));
    let many = default_group_name(&["web-01".into(), "web-02".into(), "web-03".into()]);
    assert!(many.contains("web-01"));
}
