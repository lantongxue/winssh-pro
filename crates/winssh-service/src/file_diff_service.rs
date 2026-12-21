//! 远程与本地文件差异对比的核心计算与并发读取服务。
//!
//! 本模块不碰任何界面类型，只负责三件事：
//!
//! 1. **并发读取**：经 [`EditorFileService`]（支持 SFTP / FTP / S3 / WebDAV / WSL / 本地）
//!    并发拉取左右两侧文件的原始字节；
//! 2. **纯函数差异计算**：二进制检测、SHA-256 摘要、行尾符识别、全上下文 Unified Diff
//!    生成（带全文件未变更行，交给 `gpui-kit::component::diff::Diff` 动态折叠与按需展开）
//!    以及与 Split 行坐标一一对应的 [`DiffChangeGroup`] 列表；
//! 3. **纯函数逐块合入**：把指定 [`DiffChangeGroup`] 按 `LeftToRight` 或 `RightToLeft`
//!    合入目标文本缓冲（保留目标侧原有行尾风格与末尾换行习惯），供界面做内存暂存、撤销
//!    与最终保存。

use std::fmt::Write as _;
use std::ops::Range;

use anyhow::Result;
use sha2::{Digest, Sha256};
use similar::{DiffOp, TextDiff};

use super::EditorFileService;

/// 判定二进制时扫描的最大前缀字节数（与 Git `buffer_is_binary` 同一档：8 KiB）。
const BINARY_PROBE_BYTES: usize = 8192;

/// 文本行尾符风格。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    /// 全部使用 Unix LF (`\n`)。
    Lf,
    /// 全部使用 Windows CRLF (`\r\n`)。
    Crlf,
    /// 同时包含 LF 与 CRLF。
    Mixed,
    /// 没有换行符（空文件或单行无尾换行）。
    None,
}

impl LineEnding {
    /// 状态栏展示用的紧凑标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
            Self::Mixed => "Mixed",
            Self::None => "—",
        }
    }
}

/// 单个变更块的形态：双侧修改、右侧纯新增、左侧纯删除。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffChangeKind {
    Modified,
    PureAddition,
    PureDeletion,
}

/// 差异应用方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyDirection {
    /// 以左侧（Original / A）为准应用到右侧（Modified / B）。
    LeftToRight,
    /// 以右侧（Modified / B）为准应用到左侧（Original / A）。
    RightToLeft,
}

/// 差异计算选项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffOptions {
    /// 忽略行尾空白字符（空格 / Tab）与 CRLF/LF 行尾符差异。
    pub ignore_trailing_whitespace: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            ignore_trailing_whitespace: true,
        }
    }
}

/// 一处连续变更块的坐标描述。
///
/// `left_range` / `right_range` 是 0 起数行下标区间；`first_left_line` / `first_right_line`
/// 是 1 起数源文件行号，与 `gpui_kit::component::diff::DiffSplitRow` 直接对应。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffChangeGroup {
    pub index: usize,
    pub left_range: Range<usize>,
    pub right_range: Range<usize>,
    pub first_left_line: Option<usize>,
    pub first_right_line: Option<usize>,
}

impl DiffChangeGroup {
    /// 本变更块是双侧修改、纯新增还是纯删除。
    pub fn kind(&self) -> DiffChangeKind {
        match (self.left_range.is_empty(), self.right_range.is_empty()) {
            (true, false) => DiffChangeKind::PureAddition,
            (false, true) => DiffChangeKind::PureDeletion,
            _ => DiffChangeKind::Modified,
        }
    }

    /// 该 Split 渲染行是不是本变更块的**首行**（中缝按钮只画在每块首行）。
    ///
    /// `gpui-kit::Diff` 解析 patch 时会把同一连续变更块内的删除行与新增行从首行起逐对配对：
    /// - 修改块首行是 `(Some(first_left), Some(first_right))`；
    /// - 纯新增块首行是 `(None, Some(first_right))`；
    /// - 纯删除块首行是 `(Some(first_left), None)`。
    pub fn matches_split_first_row(
        &self,
        original_line: Option<usize>,
        modified_line: Option<usize>,
    ) -> bool {
        original_line == self.first_left_line && modified_line == self.first_right_line
    }

    /// 导航到本变更块时应滚动到的目标侧与 1 起数行号。
    pub fn scroll_target(&self) -> Option<(bool /* is_right */, usize)> {
        if let Some(line) = self.first_right_line {
            Some((true, line))
        } else {
            self.first_left_line.map(|line| (false, line))
        }
    }
}

/// 一次文本差异计算的全部输出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedDiff {
    /// 携带全文件上下文的标准 Unified Diff 文本（供 `DiffFile::parse` 使用）。
    pub unified_patch: String,
    pub additions: usize,
    pub deletions: usize,
    pub changes: Vec<DiffChangeGroup>,
    pub identical: bool,
    pub left_line_ending: LineEnding,
    pub right_line_ending: LineEnding,
}

/// 检测字节流是否包含二进制内容（前 8 KiB 内出现 NUL 字节）。
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_PROBE_BYTES).any(|&b| b == 0)
}

/// 计算字节流的小写十六进制 SHA-256 摘要。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// 把 64 位 SHA-256 缩成 `前8位…后8位`，适合信息卡片里展示。
pub fn sha256_short(hex: &str) -> String {
    if hex.len() <= 18 {
        return hex.to_string();
    }
    format!("{}…{}", &hex[..8], &hex[hex.len() - 8..])
}

/// 统计一段文本使用的行尾符风格。
pub fn detect_line_ending(text: &str) -> LineEnding {
    let mut lf = false;
    let mut crlf = false;
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf = true;
            } else {
                lf = true;
            }
            if lf && crlf {
                return LineEnding::Mixed;
            }
        }
    }
    match (lf, crlf) {
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
        (false, false) => LineEnding::None,
    }
}

/// 把文本拆成「不含 `\n` 的逻辑行」与「末尾是否带 `\n`」。
///
/// 空串返回空切片，与普通单行文件区分开（避免把空文件误算成 1 行空行）。
fn split_lines(text: &str) -> (Vec<&str>, bool) {
    if text.is_empty() {
        return (Vec::new(), false);
    }
    let ends_with_newline = text.ends_with('\n');
    let trimmed = if ends_with_newline {
        &text[..text.len() - 1]
    } else {
        text
    };
    (trimmed.split('\n').collect(), ends_with_newline)
}

/// 计算两段文本的差异，生成**全文件上下文**的 Unified Diff 文本与变更块坐标列表。
///
/// `display_path` 会写入 `--- a/<path>` / `+++ b/<path>`，作为 `DiffFile::path()` 的标识。
/// 使用全文件上下文而不是 3 行上下文的原因：`gpui-kit::Diff` 只能展开 patch 里携带的行，
/// 把全部未变更行放入单个 hunk 后，组件自己的 `with_context_lines(Some(3))` 会自动折叠远端
/// 上下文并让用户随时零延迟展开。
pub fn compute_text_diff(
    display_path: &str,
    left: &str,
    right: &str,
    options: DiffOptions,
) -> ComputedDiff {
    let left_line_ending = detect_line_ending(left);
    let right_line_ending = detect_line_ending(right);
    let (left_lines, left_nl) = split_lines(left);
    let (right_lines, right_nl) = split_lines(right);

    let left_keys: Vec<&str> = left_lines
        .iter()
        .map(|line| compare_key(line, options.ignore_trailing_whitespace))
        .collect();
    let right_keys: Vec<&str> = right_lines
        .iter()
        .map(|line| compare_key(line, options.ignore_trailing_whitespace))
        .collect();

    let diff = TextDiff::from_slices(&left_keys, &right_keys);
    let ops = diff.ops();

    // 合并相邻的非 Equal 操作（防御性处理，保证每个 DiffChangeGroup 都是极大连续变更块）。
    let mut changes: Vec<DiffChangeGroup> = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;

    let mut pending: Option<(Range<usize>, Range<usize>)> = None;
    let flush = |pending: &mut Option<(Range<usize>, Range<usize>)>,
                 changes: &mut Vec<DiffChangeGroup>| {
        if let Some((l_range, r_range)) = pending.take() {
            let first_left_line = (!l_range.is_empty()).then_some(l_range.start + 1);
            let first_right_line = (!r_range.is_empty()).then_some(r_range.start + 1);
            changes.push(DiffChangeGroup {
                index: changes.len(),
                left_range: l_range,
                right_range: r_range,
                first_left_line,
                first_right_line,
            });
        }
    };

    for op in ops {
        match *op {
            DiffOp::Equal { .. } => flush(&mut pending, &mut changes),
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => {
                deletions += old_len;
                extend_pending(
                    &mut pending,
                    old_index..old_index + old_len,
                    new_index..new_index,
                );
            }
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                additions += new_len;
                extend_pending(
                    &mut pending,
                    old_index..old_index,
                    new_index..new_index + new_len,
                );
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                deletions += old_len;
                additions += new_len;
                extend_pending(
                    &mut pending,
                    old_index..old_index + old_len,
                    new_index..new_index + new_len,
                );
            }
        }
    }
    flush(&mut pending, &mut changes);

    // 若严格模式且仅有末尾换行符不同，也视为存在差异（否则在忽略空白模式下视为一致）。
    let newline_diff = !options.ignore_trailing_whitespace
        && !left_lines.is_empty()
        && !right_lines.is_empty()
        && left_nl != right_nl;
    let identical = changes.is_empty() && !newline_diff;

    if identical {
        return ComputedDiff {
            unified_patch: String::new(),
            additions: 0,
            deletions: 0,
            changes,
            identical: true,
            left_line_ending,
            right_line_ending,
        };
    }

    let safe_path = sanitize_header_path(display_path);
    let mut patch = String::with_capacity(left.len().max(right.len()) + 128);
    let _ = writeln!(&mut patch, "--- a/{safe_path}");
    let _ = writeln!(&mut patch, "+++ b/{safe_path}");

    let old_start = if left_lines.is_empty() { 0 } else { 1 };
    let new_start = if right_lines.is_empty() { 0 } else { 1 };
    let _ = writeln!(
        &mut patch,
        "@@ -{},{} +{},{} @@",
        old_start,
        left_lines.len(),
        new_start,
        right_lines.len()
    );

    let last_left = left_lines.len().saturating_sub(1);
    let last_right = right_lines.len().saturating_sub(1);

    let mut l_cursor = 0usize;
    let mut r_cursor = 0usize;

    for group in &changes {
        // 先输出变更块之前的未变更上下文行。
        while l_cursor < group.left_range.start && r_cursor < group.right_range.start {
            let line = format_patch_line(left_lines[l_cursor], options.ignore_trailing_whitespace);
            patch.push(' ');
            patch.push_str(line);
            patch.push('\n');
            l_cursor += 1;
            r_cursor += 1;
        }
        // 输出删除行。
        for l_ix in group.left_range.clone() {
            let line = format_patch_line(left_lines[l_ix], options.ignore_trailing_whitespace);
            patch.push('-');
            patch.push_str(line);
            patch.push('\n');
            if l_ix == last_left && !left_nl {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
        // 输出新增行。
        for r_ix in group.right_range.clone() {
            let line = format_patch_line(right_lines[r_ix], options.ignore_trailing_whitespace);
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
            if r_ix == last_right && !right_nl {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
        l_cursor = group.left_range.end;
        r_cursor = group.right_range.end;
    }

    // 输出最后一个变更块之后的剩余上下文行。
    while l_cursor < left_lines.len() && r_cursor < right_lines.len() {
        let is_last = l_cursor == last_left && r_cursor == last_right;
        if is_last && newline_diff {
            // 仅尾换行不同：拆成删除 + 新增，使 Diff 显示出 `\ No newline at end of file`。
            let left_line = format_patch_line(left_lines[l_cursor], false);
            patch.push('-');
            patch.push_str(left_line);
            patch.push('\n');
            if !left_nl {
                patch.push_str("\\ No newline at end of file\n");
            }
            let right_line = format_patch_line(right_lines[r_cursor], false);
            patch.push('+');
            patch.push_str(right_line);
            patch.push('\n');
            if !right_nl {
                patch.push_str("\\ No newline at end of file\n");
            }
            deletions += 1;
            additions += 1;
        } else {
            let line = format_patch_line(left_lines[l_cursor], options.ignore_trailing_whitespace);
            patch.push(' ');
            patch.push_str(line);
            patch.push('\n');
            if is_last && !left_nl && !right_nl {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
        l_cursor += 1;
        r_cursor += 1;
    }

    ComputedDiff {
        unified_patch: patch,
        additions,
        deletions,
        changes,
        identical: false,
        left_line_ending,
        right_line_ending,
    }
}

/// 将指定变更块按方向合入到对应侧文本，返回 `(new_left, new_right)`。
///
/// - 仅被写入的一侧会发生变化，另一侧原样返回；
/// - 拷入的行自动对齐目标侧原有的行尾风格（CRLF 保留 `\r`，LF 去掉 `\r`），
///   避免在 Linux 服务器配置文件里混入 Windows `\r`；
/// - 目标侧原有的末尾换行习惯保持不变（原本空文件被写入内容时默认跟随源侧尾换行）。
pub fn apply_change(
    left: &str,
    right: &str,
    group: &DiffChangeGroup,
    direction: ApplyDirection,
) -> (String, String) {
    let (left_lines, left_nl) = split_lines(left);
    let (right_lines, right_nl) = split_lines(right);

    match direction {
        ApplyDirection::LeftToRight => {
            let target_crlf = matches!(detect_line_ending(right), LineEnding::Crlf)
                || (right.is_empty() && matches!(detect_line_ending(left), LineEnding::Crlf));
            let next_right = splice_lines(
                &right_lines,
                group.right_range.clone(),
                &left_lines,
                group.left_range.clone(),
                target_crlf,
                if right.is_empty() { left_nl } else { right_nl },
            );
            (left.to_string(), next_right)
        }
        ApplyDirection::RightToLeft => {
            let target_crlf = matches!(detect_line_ending(left), LineEnding::Crlf)
                || (left.is_empty() && matches!(detect_line_ending(right), LineEnding::Crlf));
            let next_left = splice_lines(
                &left_lines,
                group.left_range.clone(),
                &right_lines,
                group.right_range.clone(),
                target_crlf,
                if left.is_empty() { right_nl } else { left_nl },
            );
            (next_left, right.to_string())
        }
    }
}

/// 生成标准精简上下文（默认 3 行）的 Unified Patch，用于「复制 Patch 到剪贴板」。
pub fn export_compact_unified_patch(
    left_header: &str,
    right_header: &str,
    left: &str,
    right: &str,
    context_lines: usize,
) -> String {
    TextDiff::from_lines(left, right)
        .unified_diff()
        .context_radius(context_lines)
        .header(left_header, right_header)
        .to_string()
}

/// 并发读取左右两份文件原始字节的服务门面。
pub struct FileDiffService;

impl FileDiffService {
    /// 同时从左右两侧的 [`EditorFileService`] 读取原始字节（一趟并发等待，不串行）。
    pub async fn read_pair(
        left: &EditorFileService,
        left_path: &str,
        right: &EditorFileService,
        right_path: &str,
    ) -> (Result<Vec<u8>>, Result<Vec<u8>>) {
        tokio::join!(left.read_bytes(left_path), right.read_bytes(right_path))
    }
}

fn compare_key(line: &str, ignore_trailing_whitespace: bool) -> &str {
    if ignore_trailing_whitespace {
        line.trim_end_matches(['\r', ' ', '\t'])
    } else {
        line
    }
}

fn format_patch_line(line: &str, ignore_trailing_whitespace: bool) -> &str {
    if ignore_trailing_whitespace {
        line.trim_end_matches('\r')
    } else {
        line
    }
}

/// Unified diff 文件头路径不能含换行或制表符，也不能为空。
fn sanitize_header_path(path: &str) -> String {
    let cleaned: String = path
        .trim_start_matches('/')
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect();
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

fn extend_pending(
    pending: &mut Option<(Range<usize>, Range<usize>)>,
    l_range: Range<usize>,
    r_range: Range<usize>,
) {
    match pending {
        Some((acc_l, acc_r)) => {
            acc_l.end = l_range.end;
            acc_r.end = r_range.end;
        }
        None => *pending = Some((l_range, r_range)),
    }
}

fn splice_lines(
    target: &[&str],
    target_range: Range<usize>,
    source: &[&str],
    source_range: Range<usize>,
    target_crlf: bool,
    ends_with_newline: bool,
) -> String {
    let start = target_range.start.min(target.len());
    let end = target_range.end.min(target.len());
    let src_start = source_range.start.min(source.len());
    let src_end = source_range.end.min(source.len());

    let mut out_lines: Vec<String> = Vec::with_capacity(
        target
            .len()
            .saturating_sub(end - start)
            .saturating_add(src_end - src_start),
    );
    for &line in &target[..start] {
        out_lines.push(line.to_string());
    }
    for &line in &source[src_start..src_end] {
        let bare = line.trim_end_matches('\r');
        if target_crlf {
            let mut with_cr = String::with_capacity(bare.len() + 1);
            with_cr.push_str(bare);
            with_cr.push('\r');
            out_lines.push(with_cr);
        } else {
            out_lines.push(bare.to_string());
        }
    }
    for &line in &target[end..] {
        out_lines.push(line.to_string());
    }

    if out_lines.is_empty() {
        return String::new();
    }
    let mut joined = out_lines.join("\n");
    if ends_with_newline {
        joined.push('\n');
    }
    joined
}

#[cfg(test)]
#[path = "tests/file_diff_service.rs"]
mod tests;
