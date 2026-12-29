//! 终端当前工作目录（CWD）识别与本地路径转义。
//!
//! 交互式 shell 告诉终端"我现在在哪儿"有三条常见通道，准确度依次递减：
//!
//! 1. **OSC 7 / OSC 9;9**（`ESC ] 7 ; file://host/path ST`、`ESC ] 9 ; 9 ; path ST`）：
//!    现代 bash（VTE）、zsh、fish、macOS Terminal/iTerm2、starship、Windows Terminal
//!    均会主动上报，带百分号编码，不受前台程序改窗口标题影响，最权威。
//! 2. **窗口标题（OSC 0 / OSC 2）**：
//!    Debian/Ubuntu 默认 `user@host: /path`，RHEL/CentOS/Alpine 默认 `user@host:/path`，
//!    部分配置直接写 `/path` 或 `~/path`。前台跑 `vim` / `htop` 时标题不是目录，
//!    这里只提取确实像绝对路径或 `~` 路径的部分，绝不把程序名当目录。
//! 3. **提示符兜底**：
//!    在 tmux 未透传 OSC、或极简容器镜像未配标题的场合，从光标所在提示符行
//!    （以及两行提示符的上一行）提取显式以 `/` 或 `~` 开头的路径候选。
//!
//! 本模块全为无副作用纯函数；上层拿到候选路径后还会再经远端文件服务做一次
//! `canonicalize + is_dir` 校验，因此即使启发式偶尔失手也不会误上传到错误路径。

use std::path::{Path, PathBuf};

/// 解析 `OSC 7 ; file://[host]/path` 里的工作目录。
///
/// `vte::Parser` 会按 `;` 拆参数，因此把 `params[1..]` 用 `;` 拼回以兼容路径中含 `;`
/// 的极端情形。返回百分号解码后的路径，除根目录 `/` 外去掉尾随 `/`。
pub fn parse_osc7(params: &[&[u8]]) -> Option<String> {
    if params.first().copied() != Some(b"7".as_slice()) || params.len() < 2 {
        return None;
    }
    let joined = join_params(&params[1..]);
    let raw = std::str::from_utf8(&joined).ok()?.trim();
    // OSC 内容来自终端字节流，第七个字节未必是 UTF-8 字符边界。
    if !raw.get(..7)?.eq_ignore_ascii_case("file://") {
        return None;
    }
    let after_scheme = &raw[7..];
    // `file://host/path` 或 `file:///path`：第一个 `/` 之前是主机名，从 `/` 起才是路径。
    let slash = after_scheme.find('/')?;
    let encoded_path = &after_scheme[slash..];
    let decoded = percent_decode(encoded_path)?;
    normalize_reported_dir(&decoded)
}

/// 解析 `OSC 9 ; 9 ; <path>`（Windows Terminal / ConEmu 工作目录上报）。
pub fn parse_osc9_9(params: &[&[u8]]) -> Option<String> {
    if params.first().copied() != Some(b"9".as_slice())
        || params.get(1).copied() != Some(b"9".as_slice())
        || params.len() < 3
    {
        return None;
    }
    let joined = join_params(&params[2..]);
    let raw = std::str::from_utf8(&joined).ok()?.trim().trim_matches('"');
    normalize_reported_dir(raw)
}

/// 从窗口标题（OSC 0 / 2）里提取看起来像目录路径的那一段。
///
/// 支持常见 shell 标题写法：
/// - `user@host: /var/log`、`user@host: ~/projects`（Debian / Ubuntu）
/// - `user@host:/etc/nginx`、`root@srv:~`（RHEL / CentOS / Rocky / Alpine）
/// - `[user@host /etc/nginx]`
/// - `/var/log`、`~`、`~/app`、`C:\Users\alice`
///
/// 刻意**拒绝** `vim /etc/hosts`、`less /var/log/syslog` 这类"命令 + 路径"的标题，
/// 避免把正在查看的文件路径当成当前目录。
pub fn parse_title_directory(title: &str) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed == "—" || trimmed.contains("://") {
        return None;
    }
    // 1. 标题本身就是路径（`/var/log`、`~/app`、`C:\Users\me`）。
    if let Some(dir) = normalize_title_directory(trimmed) {
        return Some(dir);
    }
    // 2. `[user@host /path]`（部分 CentOS/Fedora 风格标题）。
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Some((prefix, rest)) = inner.split_once(' ')
        && looks_like_host_prefix(prefix)
        && let Some(dir) = normalize_title_directory(rest)
    {
        return Some(dir);
    }
    // 3. `user@host: /path` 或 `host: ~/path`（冒号后带空格）。
    if let Some((prefix, rest)) = trimmed.split_once(": ")
        && looks_like_host_prefix(prefix.trim())
        && let Some(dir) = normalize_title_directory(rest)
    {
        return Some(dir);
    }
    // 4. `user@host:/path` 或 `root@srv:~`（冒号后不带空格，RHEL/CentOS/Alpine 默认）。
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && prefix.len() > 1
        && looks_like_host_prefix(prefix.trim())
        && let Some(dir) = normalize_title_directory(rest)
    {
        return Some(dir);
    }
    None
}

/// 从带主机前缀的标题里取目录。Oh My Zsh / p10k 等常把 Git 分支拼成
/// `user@host: /repo (main)` 或 `user@host: /repo on main`，不剥掉时
/// 相对路径会被解析到根本不存在的 `/repo (main)` 下。
fn normalize_title_directory(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let branch_start = [trimmed.find(" ("), trimmed.find(" on ")]
        .into_iter()
        .flatten()
        .min();
    if let Some(end) = branch_start
        && let Some(dir) = normalize_reported_dir(trimmed[..end].trim_end())
    {
        return Some(dir);
    }
    normalize_reported_dir(trimmed)
}

/// 供信息栏与拖放浮层展示的目录文本。
///
/// 优先用 OSC 7 / 9;9 报来的精确目录；否则尝试从标题解析出目录；
/// 再退回旧有的 `split_once(": ")` / 原始标题展示。
pub fn display_directory(cwd: Option<&str>, title: Option<&str>) -> Option<String> {
    if let Some(cwd) = cwd.and_then(normalize_reported_dir) {
        return Some(cwd);
    }
    let title = title?;
    if let Some(dir) = parse_title_directory(title) {
        return Some(dir);
    }
    let fallback = match title.split_once(": ") {
        Some((_, directory)) => directory.trim(),
        None => title.trim(),
    };
    (!fallback.is_empty()).then(|| fallback.to_owned())
}

/// 从终端当前提示符文本（光标所在行及可选的上一行）提取可能的绝对或 `~` 目录候选。
///
/// `lines` 按屏幕自上而下排列，最后一项是光标所在行。返回零个或多个候选路径
/// （已去重，按可信度从高到低排），调用方还需向远端验证目录确实存在。
pub fn parse_prompt_directories(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(&cursor_line) = lines.last() else {
        return out;
    };

    if let Some(prefix) = split_prompt_prefix(cursor_line) {
        if prefix.is_empty() {
            // 两行提示符（starship / p10k / pure）：光标行以 `❯ ` / `$ ` 起头，
            // 目录通常印在紧邻的上一行。
            if lines.len() >= 2 {
                collect_prompt_line_candidates(lines[lines.len() - 2], &mut out);
            }
        } else {
            collect_prompt_line_candidates(prefix, &mut out);
        }
    }
    out
}

/// 把本机路径列表格式化成适合粘贴进本机终端的参数串。
///
/// Unix（macOS / Linux）走 POSIX 单引号转义；Windows 走双引号转义以同时兼容
/// PowerShell 与 cmd。空输入返回 `None`。
pub fn format_local_paths(paths: &[PathBuf]) -> Option<String> {
    #[cfg(windows)]
    {
        format_windows_paths(paths)
    }
    #[cfg(not(windows))]
    {
        format_unix_paths(paths)
    }
}

/// POSIX shell（bash / zsh / sh / fish）本地路径转义并空格拼接。
pub fn format_unix_paths(paths: &[PathBuf]) -> Option<String> {
    let mut out = String::new();
    for path in paths {
        let raw = path.to_string_lossy();
        if raw.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&quote_posix(&raw));
    }
    (!out.is_empty()).then_some(out)
}

/// Windows（PowerShell / cmd）本地路径转义并空格拼接。
pub fn format_windows_paths(paths: &[PathBuf]) -> Option<String> {
    let mut out = String::new();
    for path in paths {
        let raw = path.to_string_lossy();
        if raw.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&quote_windows(&raw));
    }
    (!out.is_empty()).then_some(out)
}

/// 过滤掉没有文件名的路径（例如根目录 `/` 或空路径）。
pub fn filter_droppable_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| has_file_name(path))
        .collect()
}

fn has_file_name(path: &Path) -> bool {
    path.file_name().is_some_and(|name| !name.is_empty())
}

fn quote_posix(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+'))
    {
        return path.to_owned();
    }
    format!("'{}'", path.replace('\'', r"'\''"))
}

fn quote_windows(path: &str) -> String {
    if !path.is_empty()
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'\\' | b'/' | b':' | b'.' | b'_' | b'-' | b'+')
        })
    {
        return path.to_owned();
    }
    format!("\"{}\"", path.replace('"', r#"\""#))
}

fn join_params(params: &[&[u8]]) -> Vec<u8> {
    let mut buf = Vec::new();
    for (idx, part) in params.iter().enumerate() {
        if idx > 0 {
            buf.push(b';');
        }
        buf.extend_from_slice(part);
    }
    buf
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 校验并清理上报的路径：只认 `/`、`~`、`~/...` 或 Windows 盘符路径，
/// 拒绝控制字符与裸相对词（如 `bash`、`vim`）。
pub fn normalize_reported_dir(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    if !is_plausible_dir_path(trimmed) {
        return None;
    }
    // 除根目录 `/` 以及 Windows 盘符根（如 `C:\`、`/C:/`）外去掉多余尾部斜杠。
    let cleaned = if trimmed == "/" || is_windows_root(trimmed) {
        trimmed.to_owned()
    } else {
        let stripped = trimmed.trim_end_matches(['/', '\\']);
        if stripped.is_empty() {
            "/".to_owned()
        } else if is_windows_drive_prefix(stripped) {
            format!("{stripped}/")
        } else {
            stripped.to_owned()
        }
    };
    Some(cleaned)
}

/// 是否像一条绝对路径或家目录路径（`/`、`~`、`~/...`、`C:\...`、`C:/...`）。
pub fn is_plausible_dir_path(raw: &str) -> bool {
    raw == "~" || raw.starts_with("~/") || raw.starts_with('/') || starts_with_windows_drive(raw)
}

fn starts_with_windows_drive(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn is_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':')
}

fn is_windows_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    (bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || (bytes.len() == 4
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && bytes[3] == b'/')
}

/// 判断冒号左侧是否像 `user@host` / `[user@host]` / `hostname` 前缀（不含空格，不把
/// `vim: /etc/hosts` 以外的整句话误认成主机前缀）。
fn looks_like_host_prefix(prefix: &str) -> bool {
    let p = prefix.trim().trim_start_matches('[').trim_end_matches(']');
    if p.is_empty() || p.contains(char::is_whitespace) {
        return false;
    }
    // 明确带 `@`（`user@host`）或形如主机名（字母/数字/`-`/`_`/`.`），且不是典型编辑器名。
    if p.contains('@') {
        let (user, host) = p.split_once('@').unwrap_or(("", ""));
        return !user.is_empty() && !host.is_empty();
    }
    let lower = p.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "vim" | "nvim" | "vi" | "nano" | "less" | "more" | "cat" | "man" | "tail" | "head"
    ) {
        return false;
    }
    p.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 切出提示符符号（`$` / `#` / `%` / `❯` / `➜` / `>`）之前的那一段。
/// 找不到典型提示符边界时返回 `None`。
fn split_prompt_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    prompt_marker(trimmed).map(|(idx, _)| trimmed[..idx].trim())
}

/// 取第一个后接空格或行尾的分隔符，跳过 $VAR 之类的变量引用。
fn prompt_marker(line: &str) -> Option<(usize, char)> {
    line.char_indices().find(|&(idx, ch)| {
        matches!(ch, '$' | '#' | '%' | '❯' | '➜' | '>')
            && matches!(line.as_bytes().get(idx + ch.len_utf8()), None | Some(b' '))
    })
}

/// 从已合并软换行的网格文本中借出提示符（含分隔符）与回显命令。
/// 空命令也是有效边界。本地折叠、时间槽与纯本地命令历史共用此口径。
pub(crate) fn split_shell_prompt(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    // cmd.exe 在盘符路径与命令间只留一个 >，后面没有空格。
    if starts_with_windows_drive(line) {
        let end = line.find('>')? + 1;
        return Some((&line[..end], line[end..].trim_start()));
    }

    // Oh My Zsh 默认 robbyrussell 主题：`➜  ~ cmd`、`➜  proj git:(main) [✗ ]cmd`。
    // 仅在出现明确的 `git:(` 段或独立 `~` 时前移提示符边界，避免把裸 `➜` 提示符后
    // 直接输入的绝对路径程序（如 `➜ /usr/bin/env`）误当成目录剥掉。
    if let Some((prompt, command)) = split_robbyrussell_prompt(line) {
        return Some((prompt, command));
    }

    let (idx, marker) = prompt_marker(line)?;
    let prefix = &line[..idx];
    // 保留原样的提示符返回，判断时略过前导虚拟环境名（支持多层 `(base) (venv) `）。
    let mut shell = prefix;
    while let Some(rest) = shell
        .strip_prefix('(')
        .and_then(|s| s.split_once(") "))
        .map(|(_, rest)| rest.trim_start())
    {
        shell = rest;
    }
    let context = shell.trim_end();
    let identity = context.split([' ', ':', ']']).next()?;
    let plausible = if context.is_empty() {
        // 裸 > 是 shell 续行，>> 与 >>> 常见于 PowerShell 续行及 Python。
        marker != '>'
    } else if marker == '>' && (context == "PS" || context.starts_with("PS ")) {
        context == "PS" || is_plausible_dir_path(context[3..].trim())
    } else if identity.contains('@') {
        // user@host:~/work$、[root@host ~]#、user@host ~>（fish）。
        looks_like_host_prefix(identity) && !identity.contains('\'') && !context.ends_with(':')
    } else if matches!(marker, '$' | '#' | '%') && looks_like_macos_bash_prompt(context) {
        // macOS 默认 bash 提示符：`MacBook-Pro:~ alice$`、`host:/var/log user$`。
        true
    } else {
        let normalized_shell = shell.trim_start_matches('-');
        is_plausible_dir_path(context)
            || matches!(marker, '❯' | '➜')
            || matches!(marker, '$' | '#')
                && (context == "└─"
                    || shell == context
                        && normalized_shell.starts_with(char::is_alphabetic)
                        && looks_like_host_prefix(normalized_shell)
                        && (normalized_shell.contains('@')
                            || normalized_shell == "sh"
                            || normalized_shell.starts_with("sh-")
                            || normalized_shell.starts_with("ash")
                            || normalized_shell.starts_with("dash")
                            || normalized_shell.starts_with("bash")
                            || normalized_shell.starts_with("zsh")
                            || normalized_shell.starts_with("fish")
                            || normalized_shell.starts_with("ksh")
                            || normalized_shell.starts_with("csh")
                            || normalized_shell.starts_with("tcsh")))
    };
    let (prompt, command) = line.split_at(idx + marker.len_utf8());
    plausible.then_some((prompt, command.trim_start()))
}

/// 识别 macOS 默认 bash 风格的 `<host>:<dir> <user>` 提示符上下文。
fn looks_like_macos_bash_prompt(context: &str) -> bool {
    let Some((host, rest)) = context.split_once(':') else {
        return false;
    };
    let Some((dir, user)) = rest.rsplit_once(' ') else {
        return false;
    };
    looks_like_host_prefix(host)
        && is_plausible_dir_path(dir.trim())
        && !user.is_empty()
        && !user.contains('@')
        && looks_like_host_prefix(user)
}

/// 识别 Oh My Zsh 默认 `robbyrussell` 提示符：
/// - `➜  proj git:(main) [✗ ]<cmd>`
/// - `➜  ~ <cmd>` / `➜  ~`
fn split_robbyrussell_prompt(line: &str) -> Option<(&str, &str)> {
    let after_arrow = line.strip_prefix('➜')?;
    if !after_arrow.starts_with(' ') {
        return None;
    }
    let body_offset = line.len() - after_arrow.trim_start().len();
    let body = &line[body_offset..];
    if body.is_empty() {
        return None;
    }
    let (dir_token, rest_after_dir) = match body.find(' ') {
        Some(pos) => (&body[..pos], &body[pos..]),
        None => (body, ""),
    };
    let after_dir_trimmed = rest_after_dir.trim_start();
    // 形态 1：`➜  <dir> git:(<branch>) [✗ ]<cmd>`
    if let Some(git_body) = after_dir_trimmed.strip_prefix("git:(")
        && let Some(close_rel) = git_body.find(')')
    {
        let mut prompt_end = line.len() - git_body.len() + close_rel + 1;
        let tail = &line[prompt_end..];
        let tail_trimmed = tail.trim_start();
        for mark in ['✗', '✘'] {
            if let Some(after_mark) = tail_trimmed.strip_prefix(mark)
                && (after_mark.is_empty() || after_mark.starts_with(' '))
            {
                prompt_end = line.len() - after_mark.len();
                break;
            }
        }
        return Some((&line[..prompt_end], line[prompt_end..].trim_start()));
    }
    // 形态 2：`➜  ~ <cmd>` 或空提示符 `➜  ~`
    if dir_token == "~" {
        let prompt_end = body_offset + dir_token.len();
        return Some((&line[..prompt_end], line[prompt_end..].trim_start()));
    }
    None
}

fn push_unique(out: &mut Vec<String>, candidate: String) {
    if !out.iter().any(|existing| existing == &candidate) {
        out.push(candidate);
    }
}

fn collect_prompt_line_candidates(segment: &str, out: &mut Vec<String>) {
    let s = segment.trim();
    if s.is_empty() {
        return;
    }

    // PowerShell 的默认提示符 `PS C:\Users\Alice\My App>`，路径本身可能含空格。
    if let Some(path) = s.strip_prefix("PS ")
        && let Some(dir) = normalize_reported_dir(path)
    {
        push_unique(out, dir);
        return;
    }

    // 1. 方括号形式：`[root@box /etc/nginx]` 或 `(venv) [user@host ~/app]`
    if let Some(open) = s.rfind('[')
        && let Some(close_rel) = s[open..].find(']')
    {
        let inner = s[open + 1..open + close_rel].trim();
        if let Some((_, rest)) = inner.split_once(' ')
            && let Some(dir) = normalize_reported_dir(rest.trim())
        {
            push_unique(out, dir);
            return;
        }
    }

    // 2. `user@host:/path` 或 `(venv) ubuntu@srv:~/work`
    if let Some(at) = s.find('@')
        && let Some(colon_rel) = s[at..].find(':')
    {
        let after_colon = s[at + colon_rel + 1..].trim();
        // 打开相对路径只取第一个候选，先剥掉 git 分支（`~/app (main)`）。
        if let Some((before_branch, _)) = after_colon
            .split_once(" (")
            .or_else(|| after_colon.split_once(" on "))
            && let Some(dir) = normalize_reported_dir(before_branch)
        {
            push_unique(out, dir);
        }
        if let Some(dir) = normalize_reported_dir(after_colon) {
            push_unique(out, dir);
        }
    }

    // 3. 像 starship / zsh 那样以路径起头再跟分支/耗时修饰（例如 `~/projects/app on ⎇ main`）
    //    先尝试截到常见分隔（` on ` / ` (`）或首段，再保留整段以兼容含空格的真实目录名。
    if s.starts_with('/') || s.starts_with("~/") || s == "~" {
        if let Some((before_on, _)) = s.split_once(" on ")
            && let Some(dir) = normalize_reported_dir(before_on.trim())
        {
            push_unique(out, dir);
            return;
        }
        if let Some((before_paren, _)) = s.split_once(" (")
            && let Some(dir) = normalize_reported_dir(before_paren.trim())
        {
            push_unique(out, dir);
        }
        if let Some(dir) = normalize_reported_dir(s) {
            push_unique(out, dir);
        }
        if let Some((first, _)) = s.split_once(' ')
            && let Some(dir) = normalize_reported_dir(first)
        {
            push_unique(out, dir);
        }
    } else {
        // 整段直接就是其他格式路径（如 `C:\Users\alice`）
        if let Some(dir) = normalize_reported_dir(s) {
            push_unique(out, dir);
            return;
        }
        // 如 `user@host ~/projects/app on main`：找第一个以 `/` 或 `~/` 起头的独立词。
        for token in s.split_whitespace() {
            if (token == "~" || token.starts_with("~/") || token.starts_with('/'))
                && let Some(dir) = normalize_reported_dir(token)
            {
                push_unique(out, dir);
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/terminal/cwd.rs"]
mod tests;
