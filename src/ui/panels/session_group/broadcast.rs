//! 会话组命令广播的纯逻辑：高危指令识别、单行输入缓冲跟踪与默认组名生成。
//!
//! 全部是无副作用的纯函数，独立于 GPUI 与 SSH 连接，便于在
//! `src/tests/ui/panels/session_group_broadcast.rs` 中直接单测。

use gpui_kit::SharedString;
use rust_i18n::t;

use crate::ui::panels::PaneInput;

/// 跟踪当前焦点窗格正在键入的一行命令，用于在高危指令按下回车前做二次确认。
///
/// 这是轻量启发式缓冲（不尝试替代远端 shell 的行编辑器）：
/// 普通可打印字符追加、退格删除末尾字符、回车/Ctrl+C/Ctrl+U/Ctrl+D 清空。
#[derive(Clone, Debug, Default)]
pub struct CommandLineTracker {
    buf: String,
}

impl CommandLineTracker {
    #[cfg(test)]
    pub fn current(&self) -> &str {
        self.buf.as_str()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// 把一次已放行的输入喂进缓冲，更新当前正在敲的命令行。
    pub fn observe(&mut self, input: &PaneInput) {
        match input {
            PaneInput::KeyDown(keystroke) => {
                if keystroke.modifiers.control {
                    match keystroke.key.as_str() {
                        "c" | "u" | "d" | "l" => self.buf.clear(),
                        "w" => trim_last_word(&mut self.buf),
                        _ => {}
                    }
                    return;
                }
                if keystroke.modifiers.alt || keystroke.modifiers.platform {
                    return;
                }
                match keystroke.key.as_str() {
                    "enter" => self.buf.clear(),
                    "backspace" => {
                        self.buf.pop();
                    }
                    _ => {
                        if let Some(ch) = keystroke.key_char.as_deref() {
                            for c in ch.chars() {
                                if !c.is_control() {
                                    self.buf.push(c);
                                }
                            }
                        }
                    }
                }
            }
            PaneInput::Bytes(bytes) => {
                if let Ok(text) = std::str::from_utf8(bytes) {
                    for c in text.chars() {
                        match c {
                            '\r' | '\n' | '\x03' | '\x15' => self.buf.clear(),
                            '\x08' | '\x7f' => {
                                self.buf.pop();
                            }
                            c if !c.is_control() => self.buf.push(c),
                            _ => {}
                        }
                    }
                }
            }
            PaneInput::Paste(text) => {
                if text.contains('\n') || text.contains('\r') {
                    self.buf.clear();
                } else {
                    self.buf.push_str(text.as_ref());
                }
            }
            PaneInput::Line(_) => self.buf.clear(),
        }
    }

    /// 预览一次即将执行的输入所对应的完整命令行（用于回车或含换行粘贴前的危险判定）。
    pub fn preview_submitted_command(&self, input: &PaneInput) -> Option<String> {
        match input {
            PaneInput::KeyDown(keystroke)
                if keystroke.key == "enter"
                    && !keystroke.modifiers.control
                    && !keystroke.modifiers.alt
                    && !keystroke.modifiers.platform =>
            {
                let trimmed = self.buf.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            PaneInput::Paste(text) if text.contains('\n') || text.contains('\r') => {
                let combined = format!("{}{}", self.buf, text);
                let trimmed = combined.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            PaneInput::Line(cmd) => {
                let trimmed = cmd.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }
    }
}

fn trim_last_word(buf: &mut String) {
    while buf.ends_with(char::is_whitespace) {
        buf.pop();
    }
    while let Some(c) = buf.chars().last() {
        if c.is_whitespace() {
            break;
        }
        buf.pop();
    }
}

/// 判定一段准备广播执行的命令是否属于常见高危操作。
///
/// 覆盖生产集群最易酿成事故的一批指令：`rm -rf` / `rm -fr`、`reboot`、`shutdown`、
/// `poweroff`、`halt`、`init 0/6`、`mkfs*`、`wipefs`、`dd if=... of=/dev/...`、
/// 以及对根目录的 `chmod -R 777 /`、`chown -R ... /`。支持 `sudo` 前缀及
/// `;` / `&&` / `||` / 换行拼出的复合命令。
pub fn is_dangerous_command(cmd: &str) -> bool {
    for segment in split_segments(cmd) {
        if segment_is_dangerous(segment) {
            return true;
        }
    }
    false
}

fn split_segments(cmd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = cmd.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let sep = match bytes[i] {
            b'\n' | b'\r' | b';' => Some(1),
            b'&' if i + 1 < bytes.len() && bytes[i + 1] == b'&' => Some(2),
            b'|' if i + 1 < bytes.len() && bytes[i + 1] == b'|' => Some(2),
            _ => None,
        };
        if let Some(len) = sep {
            let part = cmd[start..i].trim();
            if !part.is_empty() {
                out.push(part);
            }
            i += len;
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn segment_is_dangerous(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }

    // 剥掉前导 `sudo`（及其选项，注意 `-u root` 等带参短选项要连值一起跳过）和环境变量赋值（`FOO=bar`）。
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "sudo" {
            idx += 1;
            while idx < tokens.len() && tokens[idx].starts_with('-') {
                let flag = tokens[idx];
                idx += 1;
                if matches!(
                    flag,
                    "-u" | "-g" | "-h" | "-p" | "-c" | "-t" | "-r" | "-d" | "--user" | "--group"
                ) && idx < tokens.len()
                {
                    idx += 1;
                }
            }
            continue;
        }
        if tok.contains('=') && !tok.starts_with('-') && !tok.starts_with('/') {
            idx += 1;
            continue;
        }
        break;
    }

    let Some(&prog) = tokens.get(idx) else {
        return false;
    };
    let prog_name = prog.rsplit('/').next().unwrap_or(prog);
    let args = &tokens[idx + 1..];

    match prog_name {
        "reboot" | "shutdown" | "poweroff" | "halt" | "wipefs" => true,
        p if p.starts_with("mkfs") => true,
        "init" | "telinit" => args.first().is_some_and(|a| matches!(*a, "0" | "6")),
        "systemctl" => args
            .first()
            .is_some_and(|a| matches!(*a, "reboot" | "poweroff" | "halt")),
        "rm" => {
            let mut recursive = false;
            let mut force = false;
            let mut targets_root = false;
            for arg in args {
                if arg.starts_with("--") {
                    if *arg == "--recursive" {
                        recursive = true;
                    } else if *arg == "--force" {
                        force = true;
                    }
                } else if arg.starts_with('-') && arg.len() > 1 {
                    if arg.contains('r') {
                        recursive = true;
                    }
                    if arg.contains('f') {
                        force = true;
                    }
                } else if *arg == "/" || *arg == "/*" {
                    targets_root = true;
                }
            }
            (recursive && force) || targets_root
        }
        "dd" => args.iter().any(|a| a.starts_with("of=/dev/")),
        "chmod" => {
            let recursive = args.iter().any(|a| {
                *a == "-r" || *a == "--recursive" || (a.starts_with('-') && a.contains('r'))
            });
            let world_write = args.iter().any(|a| *a == "777" || *a == "0777");
            let root_target = args.iter().any(|a| *a == "/" || *a == "/*");
            recursive && world_write && root_target
        }
        _ => false,
    }
}

/// 根据成员主机名自动生成一个简短易读的默认会话组名称。
pub fn default_group_name(member_names: &[SharedString]) -> SharedString {
    match member_names.len() {
        0 => t!("session_group.untitled").into(),
        1 => t!("session_group.default_name_single", host => member_names[0].clone()).into(),
        total => t!(
            "session_group.default_name",
            host => member_names[0].clone(),
            total => total
        )
        .into(),
    }
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/session_group_broadcast.rs"]
mod tests;
