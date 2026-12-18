//! 终端内 URL 与文件路径链接识别。
//!
//! 从屏幕快照里找出可点击的链接（URL 或文件路径，后者支持附带行号/列号，
//! 如 `/etc/nginx/nginx.conf:128`、`src/main.rs:42:10`），给出它在网格上的起止位置
//! 和解析结果，供渲染层高亮、鼠标悬停改成手型光标、Ctrl/Cmd+点击直接打开。
//!
//! URL 识别部分移植自 tty7 的 `terminal/search.rs` 里 `url_span_at` 那一串纯函数
//! （<https://github.com/l0ng-ai/tty7>，Apache-2.0）；文件路径识别在此之上复用同一条
//! 逻辑行拼接路径（`line_under`），并按 URL 优先于路径的顺序匹配。
//!
//! # 流程
//!
//! 1. 鼠标停在某个格子上 → [`line_under`] 沿 `WRAPLINE` 标志把这一条
//!    逻辑行从 `Content` 的快照里刮出来，得到文本、每个字符的缓冲坐标、
//!    以及鼠标落在第几个字符上。
//! 2. [`link_at`] 先用 [`url_span_at`] 找 URL；没命中且启用了路径识别时，再用
//!    [`file_span_at`] 找文件路径（含可选 `:行[:列]`、`(行[,列])`、`#L行[C列]`
//!    以及紧邻的 `, line N` / `on line N`）。
//! 3. 起止索引映射回缓冲坐标，就是要在屏幕上高亮的那几个格子。
//! 4. 按住 Ctrl/Cmd 悬停时画下划线、指针设成手型；Ctrl/Cmd+点击时，URL 走
//!    `cx.open_url`，文件路径交给宿主用内置编辑器打开并定位到指定行。

use std::ops::Range;

use alacritty_terminal::term::cell::Flags;

use super::emulator::{Content, GridCell, GridPoint};

/// 一条逻辑行里鼠标位置上的一个 URL，连同它在网格上的起止。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlMatch {
    /// URL 的文本（已经补好 `https://` 前缀，如果是裸 `www.` 的话）。
    pub url: String,
    /// URL 覆盖的格子，缓冲坐标，含首含尾。
    pub start: GridPoint,
    pub end: GridPoint,
}

/// 终端里识别出的一条文件路径，附带可选的 1 起数行号与列号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    /// 识别出的原始路径文本（如 `/etc/nginx/nginx.conf`、`~/app.conf`、`src/main.rs`）。
    pub path: String,
    /// 1 起数行号（例如 `:128`、`(128)`、`#L128`、`, line 128`）。
    pub line: Option<usize>,
    /// 1 起数列号（例如 `:128:15`、`(128,15)`、`#L128C15`）。
    pub column: Option<usize>,
}

/// 终端里一个可点击链接指向的目标：外部 URL 或本地/远端文件路径。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Url(String),
    File(FileLink),
}

/// 一条逻辑行里鼠标位置上的一个可点击链接（URL 或文件路径），连同它在网格上的起止。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkMatch {
    pub target: LinkTarget,
    /// 链接覆盖的格子，缓冲坐标，含首含尾。
    pub start: GridPoint,
    pub end: GridPoint,
}

/// 一条逻辑行从 `content` 里刮出来的样子。
///
/// `text` 是拼好的文本，`points[i]` 是 `text` 第 `i` 个字符在网格上的缓冲坐标。
/// 软换行（`WRAPLINE`）连接的多行会拼成一条；宽字符的后半格占位符不占字符位。
struct LogicalLine {
    text: String,
    points: Vec<GridPoint>,
    /// 遇到 [`MAX_WRAP_ROWS`] 防爆上限时逻辑行还没走到真实边界。[`link_at`] / [`url_at`]
    /// 必须拒绝这种不完整文本，不能把截断后的前缀当作完整路径或 URL 打开。
    complete: bool,
}

/// 最多跨几行拼一条逻辑行。
///
/// 兜底用：正常情况下 `WRAPLINE` 链自己会断，这个数只在屏幕被别的东西写花了、
/// 换行标记连成一片时挡一下。
const MAX_WRAP_ROWS: i32 = 16;

/// 接受的最大行号 / 列号上限，挡住时间戳或随机大数字被误认成行号。
const MAX_LINE_OR_COL: usize = 10_000_000;

/// 从快照里取出指针所在的那一条逻辑行的文本与每个字符的缓冲坐标。
///
/// `click` 是缓冲坐标（`line` 相对可见区域，回卷区是负数）。
/// 返回 `None` 表示指针落在空白处或者越界。
fn line_under(content: &Content, click: GridPoint) -> Option<LogicalLine> {
    let columns = content.columns;
    if columns == 0 || click.column >= columns {
        return None;
    }

    // 快照里的格子按屏幕行逐行排满。`cell.point` 是缓冲坐标，
    // 屏幕行号 = `cell.point.line + display_offset`。
    // 用 `cell_at` 把缓冲坐标换回下标。
    let screen_line = click.line + content.display_offset as i32;
    if screen_line < 0 || screen_line as usize >= content.screen_lines {
        return None;
    }

    // 这一行的格子是否软换行接到下一行：末格带 `WRAPLINE`。
    // 快照里 `cell.point.line` 是缓冲坐标，`screen_line` 是屏幕行号，
    // 某行末格的屏幕行号是 `screen_line`，缓冲行号是 `screen_line - display_offset`。
    let wraps = |buf_line: i32| -> bool {
        let screen = buf_line + content.display_offset as i32;
        if screen < 0 || screen as usize >= content.screen_lines {
            return false;
        }
        let idx = screen as usize * columns + (columns - 1);
        content.cells.get(idx).is_some_and(is_wrap)
    };

    // 向上找逻辑行的起点：上一行末格带 WRAPLINE 才算接到这一行。
    let mut start_line = click.line;
    let mut guard = 0;
    while guard < MAX_WRAP_ROWS {
        let prev = start_line - 1;
        if prev + (content.display_offset as i32) < 0 {
            break;
        }
        if !wraps(prev) {
            break;
        }
        start_line = prev;
        guard += 1;
    }
    let mut complete = true;
    if guard == MAX_WRAP_ROWS {
        let before = start_line - 1;
        if before + content.display_offset as i32 >= 0 && wraps(before) {
            complete = false;
        }
    }

    // 向下找逻辑行的终点：这一行末格带 WRAPLINE 才算接到下一行。
    let mut end_line = click.line;
    guard = 0;
    while guard < MAX_WRAP_ROWS {
        if !wraps(end_line) {
            break;
        }
        let next = end_line + 1;
        if next + content.display_offset as i32 >= content.screen_lines as i32 {
            break;
        }
        end_line = next;
        guard += 1;
    }
    if guard == MAX_WRAP_ROWS {
        let after = end_line + 1;
        if after + (content.display_offset as i32) < content.screen_lines as i32
            && wraps(end_line)
        {
            complete = false;
        }
    }

    // 把 start_line..=end_line 每一行的 0..columns 格子拼成文本。
    let mut text = String::new();
    let mut points = Vec::new();
    for buf_line in start_line..=end_line {
        let screen = buf_line + content.display_offset as i32;
        if screen < 0 || screen as usize >= content.screen_lines {
            break;
        }
        let row = screen as usize * columns;
        for col in 0..columns {
            let Some(cell) = content.cells.get(row + col) else {
                continue;
            };
            // 宽字符在行尾放不下时，alacritty 会先补一格再换到下一行。
            // 两种占位符都不属于路径，不能把它们拼成分隔词段的空格。
            if cell
                .cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let point = GridPoint {
                line: buf_line,
                column: col,
            };
            text.push(cell.character());
            points.push(point);
            // 组合音标与基字符共用同一格，路径必须原样还原（如分解形式的 é）。
            for &ch in cell.zero_width().unwrap_or_default() {
                text.push(ch);
                points.push(point);
            }
        }
    }

    if text.is_empty() {
        return None;
    }
    Some(LogicalLine {
        text,
        points,
        complete,
    })
}

/// 这个格子的末尾带 `WRAPLINE` 标志（软换行接到下一行）。
fn is_wrap(cell: &GridCell) -> bool {
    cell.is_wrap()
}

// ─── URL 识别 ───────────────────────────────────────────────────────────────

/// 一行文本的鼠标位置上是不是一个 URL；是的话给出 URL 文本与起止字符索引。
///
/// 移植自 tty7 `search::url_span_at`。识别四类 scheme（`https://`、`http://`、
/// `file://`、`ftp://`）和裸 `www.` 开头的域名。行首行尾的标点和括号会被剥掉。
fn url_span_at(text: &str, col: usize) -> Option<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    if col >= chars.len() || chars[col].is_whitespace() {
        return None;
    }

    // 从鼠标位置向两边扩展到空白处，取出一个"词"。
    let mut start = col;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < chars.len() && !chars[end + 1].is_whitespace() {
        end += 1;
    }
    let mut token: String = chars[start..=end].iter().collect();
    trim_trailing_punct(&mut token);

    const SCHEMES: [&str; 4] = ["https://", "http://", "file://", "ftp://"];
    if let Some(off) = SCHEMES.iter().filter_map(|s| token.find(s)).min() {
        start += token[..off].chars().count();
        token.drain(..off);
        if let Some(bad) = token.find(|c: char| !is_url_char(c)) {
            token.truncate(bad);
        }
        truncate_at_unbalanced_close(&mut token);
        trim_trailing_punct(&mut token);
        let end = start + token.chars().count() - 1;
        return (start..=end).contains(&col).then_some((start, end, token));
    }

    // 裸 www. 开头：剥掉前导的左括号/引号后再判断。
    while token
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '(' | '[' | '<' | '\'' | '"' | '{'))
    {
        token.remove(0);
        start += 1;
    }
    trim_trailing_punct(&mut token);
    if token.starts_with("www.") && token.contains('.') {
        let end = start + token.chars().count() - 1;
        (start..=end)
            .contains(&col)
            .then(|| (start, end, format!("https://{token}")))
    } else {
        None
    }
}

/// 哪些字符可以出现在 URL 里。参考 RFC 3986 的 unreserved + reserved，
/// 加上实践中常见的 `()`, `'`。
fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '-' | '.'
                | '_'
                | '~'
                | ':'
                | '/'
                | '?'
                | '#'
                | '['
                | ']'
                | '@'
                | '!'
                | '$'
                | '&'
                | '\''
                | '('
                | ')'
                | '*'
                | '+'
                | ','
                | ';'
                | '='
                | '%'
        )
}

/// 剥掉 token 尾部的标点与多余的右括号。右括号只在它比左括号多时才剥，
/// 这样 `(https://example.com/a(b))` 里的内层括号会保留。
fn trim_trailing_punct(token: &mut String) {
    loop {
        let strip = match token.chars().next_back() {
            Some(')') => count_char(token, ')') > count_char(token, '('),
            Some(']') => count_char(token, ']') > count_char(token, '['),
            Some(
                '.' | ',' | ';' | ':' | '\'' | '"' | '>' | '）' | '］' | '】' | '》' | '」' | '。'
                | '，' | '；' | '：',
            ) => true,
            _ => false,
        };
        if !strip {
            return;
        }
        token.pop();
    }
}

fn count_char(s: &str, needle: char) -> usize {
    s.chars().filter(|&c| c == needle).count()
}

/// URL 里出现不匹配的右括号时在它前面截断。`https://example.com/a)`
/// 截成 `https://example.com/a`，但 `https://en.wikipedia.org/wiki/Foo_(bar)`
/// 保留完整。
fn truncate_at_unbalanced_close(token: &mut String) {
    let mut parens = 0usize;
    let mut brackets = 0usize;
    for (i, c) in token.char_indices() {
        match c {
            '(' => parens += 1,
            '[' => brackets += 1,
            ')' if parens == 0 => {
                token.truncate(i);
                return;
            }
            ']' if brackets == 0 => {
                token.truncate(i);
                return;
            }
            ')' => parens -= 1,
            ']' => brackets -= 1,
            _ => {}
        }
    }
}

// ─── 文件路径识别 ───────────────────────────────────────────────────────────

/// 空白与全角标点算文件路径 token 的自然边界。
///
/// 中文报错或日志里常见 `错误：/etc/nginx/nginx.conf:128，请检查`（路径紧贴中文
/// 标点而没有空格）。只把全角标点当边界，不拆普通 CJK 字符，这样含中文名的
/// 真实路径（`/tmp/配置/应用.conf:12`）依然完整保留。
fn is_file_token_boundary(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '，' | '。'
                | '、'
                | '；'
                | '：'
                | '！'
                | '？'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '「'
                | '」'
                | '『'
                | '』'
                | '［'
                | '］'
                | '“'
                | '”'
                | '‘'
                | '’'
        )
}

/// 一行文本的鼠标位置上是不是一条文件路径；是的话给出起止字符索引与解析出的
/// [`FileLink`]（路径 + 可选 1 起数行号/列号）。
///
/// 识别场景包括：
/// - 绝对路径（`/etc/nginx/nginx.conf:128`、`/etc/hosts`、`C:\nginx\nginx.conf:128`）
/// - 家目录路径（`~/app.conf:10`、`~/.ssh/config`）
/// - 显式相对路径（`./nginx.conf:128`、`../Cargo.toml:12`）
/// - 隐式相对路径（`src/main.rs:42:10`、`conf/nginx.conf`、`dir/Makefile:15`）
/// - 附带行号的裸文件名（`nginx.conf:128`、`main.rs:42:5`，仅认常见源码/配置扩展名，
///   避免把 `api.example.com:443` 或 `db.prod.local:5432` 当成文件）
/// - 多种行号写法：`:128`、`:128:15`、`(128)`、`(128,15)`、`#L128`、`#L128C15`、
///   `grep -n` 风格 `/etc/nginx/nginx.conf:128:listen`、以及 Python/PHP/Perl 紧邻的
///   `, line 128` / `on line 128` / `line 128`。
fn file_span_at(text: &str, col: usize) -> Option<(usize, usize, FileLink)> {
    let chars: Vec<char> = text.chars().collect();
    let (start, end) = quoted_path_bounds(&chars, col).or_else(|| bare_path_bounds(&chars, col))?;

    // 从词段里拆出路径与行/列号（含 `grep -n` 无空格续接代码行）。
    let slice: String = chars[start..=end].iter().collect();
    let (token_len, mut path, mut line, mut column) = extract_path_and_location(&slice);
    if token_len == 0 {
        return None;
    }
    let end = start + token_len - 1;
    if !(start..=end).contains(&col) {
        return None;
    }

    // 引号贴在 `:line` 前面（如 `'/etc/nginx/nginx.conf':128`）：拆完行号后顺手剥掉路径尾巴上的引号。
    if line.is_some() {
        while path.ends_with(['\'', '"', '`']) {
            path.pop();
        }
    }

    // 如果词段本身没带行号，回头看紧跟在词段后面的 `, line 128` / `on line 128` / `line 128`
    //    （Python traceback、PHP 报错、Perl 报错）。视觉高亮仍紧贴路径本体。
    if line.is_none()
        && let Some((adj_line, adj_col)) = lookahead_adjacent_line(&chars, end + 1)
    {
        line = Some(adj_line);
        column = adj_col;
    }

    if !is_valid_file_path(&path, line.is_some()) {
        return None;
    }

    Some((start, end, FileLink { path, line, column }))
}

/// 引号中的路径可以包含空格、中文标点或逗号。先成对匹配，防止把前一段
/// 引号的末尾当成起始引号。附在闭引号外面的 `:行[:列]` 也算链接的一部分。
fn quoted_path_bounds(chars: &[char], col: usize) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < col {
        let quote = *chars.get(i)?;
        i += 1;
        if !matches!(quote, '\'' | '"' | '`') || (i >= 2 && chars[i - 2].is_alphanumeric()) {
            continue;
        }
        let start = i;
        let close = start + chars[start..].iter().position(|&ch| ch == quote)?;
        i = close + 1;
        if close == start {
            continue;
        }
        let mut end = close - 1;
        if chars.get(i) == Some(&':') && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
            while chars
                .get(i)
                .is_some_and(|ch| ch.is_ascii_digit() || *ch == ':')
            {
                if chars[i].is_ascii_digit() {
                    end = i;
                }
                i += 1;
            }
        }
        if !(start..=end).contains(&col) {
            continue;
        }

        // 如 `"cat /etc/nginx/nginx.conf"`，不能把命令和参数当作一整个相对路径。
        let quoted = &chars[start..close];
        let first_separator = quoted.iter().position(|&c| matches!(c, '/' | '\\'));
        if let Some(slash) = first_separator
            && quoted[..slash].iter().any(|c| c.is_whitespace())
        {
            return None;
        }
        return Some((start, end));
    }
    None
}

/// 对未用引号包围的路径，按分隔符和鼠标位置找出候选词段。
fn bare_path_bounds(chars: &[char], col: usize) -> Option<(usize, usize)> {
    if col >= chars.len() || is_file_token_boundary(chars[col]) {
        return None;
    }

    // 1. 取包含 `col` 的词段（空白与全角标点截断）。
    let mut start = col;
    while start > 0 && !is_file_token_boundary(chars[start - 1]) {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < chars.len() && !is_file_token_boundary(chars[end + 1]) {
        end += 1;
    }

    // 2. 分号和不属于 `(line,col)` 的逗号也截断（处理 `/etc/a.conf,/etc/b.conf` 这类列表）。
    if chars[col] == ';'
        || (chars[col] == ',' && !is_comma_in_paren_location(chars, col, start, end))
    {
        return None;
    }
    narrow_around_delimiters(chars, col, &mut start, &mut end);

    // 3. 任何带 `://` 的都是 URI/连接串（`redis://`、`postgres://` 等），不是文件路径。
    if chars[start..=end]
        .windows(3)
        .any(|part| part == [':', '/', '/'])
    {
        return None;
    }

    // 4. `key=value` 参数（如 `--config=/etc/nginx/nginx.conf:128`）：`=` 左侧不含路径分隔符且
    //    指针在 `=` 右侧时剥掉 `key=`。保留 `/etc/foo=bar.conf` 这类路径自身的 `=`。
    if let Some(eq_rel) = (start..=end).position(|i| chars[i] == '=') {
        let eq_abs = start + eq_rel;
        let left_has_sep = chars[start..eq_abs].iter().any(|&c| c == '/' || c == '\\');
        if !left_has_sep {
            if col <= eq_abs {
                return None;
            }
            start = eq_abs + 1;
        }
    }

    // 5. 按 `:/` 切开 `label:/path`（`error:/etc/nginx/nginx.conf:128`）或 Docker 卷映射
    //    （`/host/nginx.conf:/etc/nginx/nginx.conf`）；保留 Windows 盘符 `C:/`。
    narrow_around_colon_slash(chars, col, &mut start, &mut end);
    if start > end || !(start..=end).contains(&col) {
        return None;
    }

    // 6. 剥外层括号、引号、尾部标点；保留平衡的内层 `(...)` 与 `[...]`（如 `foo.ts(12,5)`
    //    或 Next.js 的 `/app/[id]/page.tsx`）。
    strip_file_wrappers(chars, &mut start, &mut end);
    if start > end || !(start..=end).contains(&col) {
        return None;
    }

    Some((start, end))
}

/// 按 `;` 与非 `(line,col)` 内部的 `,` 收缩 `[start..=end]` 到包含 `col` 的那一段。
fn narrow_around_delimiters(chars: &[char], col: usize, start: &mut usize, end: &mut usize) {
    // 向左扫到最近的硬分隔符。
    let mut i = col;
    while i > *start {
        let prev = chars[i - 1];
        if prev == ';' || (prev == ',' && !is_comma_in_paren_location(chars, i - 1, *start, *end)) {
            *start = i;
            break;
        }
        i -= 1;
    }
    // 向右扫到最近的硬分隔符。
    let mut j = col;
    while j < *end {
        let next = chars[j + 1];
        if next == ';' || (next == ',' && !is_comma_in_paren_location(chars, j + 1, *start, *end)) {
            *end = j;
            break;
        }
        j += 1;
    }
}

/// 位于 `comma_idx` 的逗号是不是写在 `(128,15)` 这种行列括号里面。
fn is_comma_in_paren_location(chars: &[char], comma_idx: usize, start: usize, end: usize) -> bool {
    if comma_idx <= start || comma_idx >= end {
        return false;
    }
    // 左边必须紧跟一串数字且前面是 `(`。
    let mut l = comma_idx;
    while l > start && chars[l - 1].is_ascii_digit() {
        l -= 1;
    }
    if l == comma_idx || l == start || chars[l - 1] != '(' {
        return false;
    }
    // 右边必须紧跟一串数字且后面是 `)`。
    let mut r = comma_idx + 1;
    while r <= end && chars[r].is_ascii_digit() {
        r += 1;
    }
    r > comma_idx + 1 && r <= end && chars[r] == ')'
}

/// 按 `:/`、`:"/`、`:'/` 或 JSON 键值分隔符 `":"` 切分 `label:/path`、
/// `{"file":"/etc/nginx/nginx.conf:128"}` 或 Docker 卷映射
/// （`/host/nginx.conf:/etc/nginx/nginx.conf`）；避开 Windows 盘符 `C:/`。
fn narrow_around_colon_slash(chars: &[char], col: usize, start: &mut usize, end: &mut usize) {
    let mut seg_start = *start;
    let mut i = *start;
    while i < *end {
        if chars[i] == ':' {
            let next = chars[i + 1];
            let next_after_quote =
                (matches!(next, '"' | '\'' | '`') && i + 2 <= *end).then(|| chars[i + 2]);
            let is_windows_drive = next == '/'
                && i > seg_start
                && chars[i - 1].is_ascii_alphabetic()
                && chars[seg_start..i - 1]
                    .iter()
                    .all(|c| matches!(c, '(' | '[' | '{' | '<' | '"' | '\''));
            let is_json_kv =
                i > seg_start && matches!(chars[i - 1], '"' | '\'') && matches!(next, '"' | '\'');
            let is_colon_path = next == '/' || next_after_quote == Some('/');

            if (!is_windows_drive && is_colon_path) || is_json_kv {
                if col <= i {
                    *start = seg_start;
                    *end = i.saturating_sub(1);
                    return;
                }
                seg_start = i + 1;
            }
        }
        i += 1;
    }
    *start = seg_start;
}

/// 剥掉路径词段首尾的成对/孤立外层符号（引号、括号、尾部标点）。
fn strip_file_wrappers(chars: &[char], start: &mut usize, end: &mut usize) {
    while *start <= *end
        && matches!(
            chars[*start],
            '(' | '[' | '<' | '{' | '\'' | '"' | '`' | ',' | ';' | ':'
        )
    {
        *start += 1;
    }
    while *start <= *end {
        let slice = &chars[*start..=*end];
        let strip = match *slice.last().unwrap() {
            ')' => {
                slice.iter().filter(|&&c| c == ')').count()
                    > slice.iter().filter(|&&c| c == '(').count()
            }
            ']' => {
                slice.iter().filter(|&&c| c == ']').count()
                    > slice.iter().filter(|&&c| c == '[').count()
            }
            '.' | ',' | ';' | ':' | '\'' | '"' | '`' | '>' | '}' | '!' | '?' => true,
            _ => false,
        };
        if !strip {
            break;
        }
        if *end == 0 {
            *start = 1;
            break;
        }
        *end -= 1;
    }
}

/// 从一个清洗后的词段里拆出 `(有效字符长度, 路径, 行号, 列号)`。
///
/// 有效字符长度用于收紧高亮范围（例如 `grep -n` 输出 `/etc/nginx/nginx.conf:128:listen`
/// 时只高亮 `/etc/nginx/nginx.conf:128`，不把后面的 `:listen` 也划上横线）。
fn extract_path_and_location(slice: &str) -> (usize, String, Option<usize>, Option<usize>) {
    let full_chars = slice.chars().count();

    // 1. `(line,col)` / `(line)` 结尾（MSBuild / TypeScript / Vite / C#）。
    if let Some((path, line, col)) = split_paren_location(slice) {
        return (full_chars, path.to_owned(), Some(line), col);
    }

    // 2. `#L128` / `#L128C15` / `#L128-L140` 结尾。
    if let Some((path, line, col)) = split_hash_location(slice) {
        return (full_chars, path.to_owned(), Some(line), col);
    }

    // 3. `:line` / `:line:col` 结尾（最常见：nginx、gcc、rustc、go、node、grep）。
    if let Some((path, line, col)) = split_colon_location(slice) {
        return (full_chars, path.to_owned(), Some(line), col);
    }

    // 4. `grep -n` / `rg -n` 紧接正文无空格的写法：`/etc/nginx/nginx.conf:128:listen` 或
    //    `src/main.rs:42:5:let`。只在 `:` 左侧本身像文件（有扩展名或常见文件名）且行号不带前导 0
    //    时才拆，防止误伤带时间戳的文件名（`/var/log/app-2026T10:30:00.log`）。
    if let Some((used_chars, path, line, col)) = split_grep_inline_location(slice) {
        return (used_chars, path.to_owned(), Some(line), col);
    }

    (full_chars, slice.to_owned(), None, None)
}

/// 解析正整数行号/列号：只认纯 ASCII 数字、非前导 0、范围 `1..=MAX_LINE_OR_COL`。
fn parse_positive_pos(s: &str) -> Option<usize> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = s.parse::<usize>().ok()?;
    (1..=MAX_LINE_OR_COL).contains(&value).then_some(value)
}

/// 拆分 `path(line)` 或 `path(line,col)`。
fn split_paren_location(s: &str) -> Option<(&str, usize, Option<usize>)> {
    let inner = s.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let path = &inner[..open];
    if path.is_empty() {
        return None;
    }
    let coords = &inner[open + 1..];
    if let Some((l, c)) = coords.split_once(',') {
        let line = parse_positive_pos(l)?;
        let col = parse_positive_pos(c)?;
        Some((path, line, Some(col)))
    } else {
        let line = parse_positive_pos(coords)?;
        Some((path, line, None))
    }
}

/// 拆分 `path#L128`、`path#L128C15`、`path#L128-L140`。
fn split_hash_location(s: &str) -> Option<(&str, usize, Option<usize>)> {
    let (path, frag) = s.rsplit_once('#')?;
    if path.is_empty() {
        return None;
    }
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    // 去掉 `#L128-L140` 尾部的范围段。
    let rest = rest.split_once('-').map_or(rest, |(head, _)| head);
    if let Some((l, c)) = rest.split_once('C').or_else(|| rest.split_once('c')) {
        let line = parse_positive_pos(l)?;
        let col = parse_positive_pos(c)?;
        Some((path, line, Some(col)))
    } else {
        let line = parse_positive_pos(rest)?;
        Some((path, line, None))
    }
}

/// 从右端剥 `:line` 或 `:line:col`，避免误剥 Windows 盘符 `C:`。
fn split_colon_location(s: &str) -> Option<(&str, usize, Option<usize>)> {
    let (before_last, last) = s.rsplit_once(':')?;
    let last_num = parse_positive_pos(last)?;
    if before_last.is_empty() || is_bare_drive(before_last) {
        return None;
    }
    if let Some((before_prev, prev)) = before_last.rsplit_once(':')
        && !before_prev.is_empty()
        && !is_bare_drive(before_prev)
        && let Some(prev_num) = parse_positive_pos(prev)
    {
        return Some((before_prev, prev_num, Some(last_num)));
    }
    Some((before_last, last_num, None))
}

/// 仅单个 ASCII 盘符字母（如 `"C"`），防止把 `C:128` 误拆成路径 `"C"` + 行 128。
fn is_bare_drive(s: &str) -> bool {
    s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic()
}

/// 识别 `grep -n` / `rg -n` 把代码正文直接粘在冒号后面的输出：
/// `/etc/nginx/nginx.conf:128:listen` 或 `src/main.rs:42:5:fn`。
fn split_grep_inline_location(s: &str) -> Option<(usize, &str, usize, Option<usize>)> {
    // 跳过 Windows 盘符 `C:\` / `C:/` 里的第一个冒号。
    let search_from = if is_windows_drive_path(s) { 2 } else { 0 };
    let tail = &s[search_from..];
    for (rel_colon, _) in tail.match_indices(':') {
        let colon = search_from + rel_colon;
        let prefix = &s[..colon];
        if prefix.is_empty() {
            continue;
        }
        // 只在前段已经像一个带扩展名或常见文件名的路径时才切，避免切碎带 `:` 的文件名。
        let basename = path_basename(prefix);
        if !(has_file_ext(basename) || is_well_known_filename(basename)) {
            continue;
        }
        let after = &s[colon + 1..];
        let Some((line_str, rest)) = after.split_once(':') else {
            continue;
        };
        let Some(line) = parse_positive_pos(line_str) else {
            continue;
        };
        // 可选的 `:col:`（`rg --vimgrep` 格式 `src/main.rs:42:5:fn`）。
        if let Some((col_str, _)) = rest.split_once(':')
            && let Some(col) = parse_positive_pos(col_str)
        {
            let matched = &s[..colon + 1 + line_str.len() + 1 + col_str.len()];
            return Some((matched.chars().count(), prefix, line, Some(col)));
        }
        let matched = &s[..colon + 1 + line_str.len()];
        return Some((matched.chars().count(), prefix, line, None));
    }
    None
}

/// 往后扫紧邻的 `, line 128`、`on line 128`、`line 128`（可选 `, col 15` / `, column 15`）。
///
/// 覆盖 Python traceback（`File "/app/server.py", line 128`）、PHP（`in /var/www/index.php on line 42`）
/// 与 Perl 等把行号写在路径后面的报错。
fn lookahead_adjacent_line(chars: &[char], from: usize) -> Option<(usize, Option<usize>)> {
    let mut i = from;
    // 跳过紧贴路径尾部的引号/括号/逗号/冒号（如 `"/app/server.py",`）。
    while i < chars.len()
        && matches!(
            chars[i],
            '\'' | '"' | '`' | ')' | ']' | '}' | '>' | ',' | ':' | ';'
        )
    {
        i += 1;
    }
    // 至少要有一个空白隔开路径与关键字。
    let ws_start = i;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i == ws_start || i >= chars.len() {
        return None;
    }

    // 可选的 `on `（PHP：`on line 42`）。
    if let Some(after_on) = strip_ascii_word(chars, i, "on") {
        let mut j = after_on;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j > after_on {
            i = j;
        }
    }

    // 必须跟 `line` + 空白（或冒号/等号）+ 正整数。
    let after_line = strip_ascii_word(chars, i, "line")?;
    let mut j = after_line;
    if j < chars.len() && matches!(chars[j], ':' | '=') {
        j += 1;
    }
    while j < chars.len() && chars[j].is_whitespace() {
        j += 1;
    }
    if j == after_line || j >= chars.len() {
        return None;
    }
    let (line, after_num) = take_positive_digits(chars, j)?;

    // 可选的 `, col 15` / `, column 15` / `:15`。
    let col = parse_adjacent_column(chars, after_num);
    Some((line, col))
}

fn parse_adjacent_column(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    if i < chars.len() && chars[i] == ':' {
        return take_positive_digits(chars, i + 1).map(|(n, _)| n);
    }
    while i < chars.len() && (chars[i] == ',' || chars[i].is_whitespace()) {
        i += 1;
    }
    let after_word =
        strip_ascii_word(chars, i, "column").or_else(|| strip_ascii_word(chars, i, "col"))?;
    let mut j = after_word;
    if j < chars.len() && matches!(chars[j], ':' | '=') {
        j += 1;
    }
    while j < chars.len() && chars[j].is_whitespace() {
        j += 1;
    }
    if j == after_word {
        return None;
    }
    take_positive_digits(chars, j).map(|(n, _)| n)
}

/// 大小写不敏感匹配一个完整 ASCII 词（后面不能紧跟 ASCII 字母或数字）。
fn strip_ascii_word(chars: &[char], at: usize, word: &str) -> Option<usize> {
    let len = word.len();
    if at + len > chars.len() {
        return None;
    }
    for (offset, expected) in word.bytes().enumerate() {
        let actual = chars[at + offset];
        if !actual.is_ascii() || actual.to_ascii_lowercase() as u8 != expected {
            return None;
        }
    }
    let end = at + len;
    if end < chars.len() && chars[end].is_ascii_alphanumeric() {
        return None;
    }
    Some(end)
}

fn take_positive_digits(chars: &[char], at: usize) -> Option<(usize, usize)> {
    let mut end = at;
    while end < chars.len() && chars[end].is_ascii_digit() {
        end += 1;
    }
    if end == at {
        return None;
    }
    let s: String = chars[at..end].iter().collect();
    let num = parse_positive_pos(&s)?;
    Some((num, end))
}

/// 校验拆出来的路径本身是不是可信的文件路径，严格挡住日期、分数、版本号、
/// MIME 类型、域名:端口、纯目录等常见误报。
fn is_valid_file_path(path: &str, has_line: bool) -> bool {
    if path.is_empty() || path.len() > 4096 {
        return false;
    }
    // 以分隔符结尾的是目录，不是可编辑文件。
    if path.ends_with('/') || path.ends_with('\\') {
        return false;
    }
    if path.contains("://") {
        return false;
    }
    // 含控制字符、引号或通配符的不是普通文件路径。
    if path
        .chars()
        .any(|c| c.is_control() || matches!(c, '*' | '?' | '<' | '>' | '|' | '"' | '\'' | '`'))
    {
        return false;
    }
    if matches!(path, "." | "..")
        || path.ends_with("/.")
        || path.ends_with("/..")
        || path.ends_with("\\.")
        || path.ends_with("\\..")
    {
        return false;
    }

    let basename = path_basename(path);
    if basename.is_empty()
        || basename == "."
        || basename == ".."
        || !basename.chars().any(|c| c.is_alphanumeric())
    {
        return false;
    }

    // 1. Unix 绝对路径：`/etc/nginx/nginx.conf`、`/etc/hosts`、`/.env`。
    //    跳过 `//` 开头（协议相对 URL / UNC 占位）；单段路径（如 `/api`、`/health`）
    //    只有在带行号、扩展名或点文件（`/.env`）时才认，避免误伤 HTTP 路由与 Windows 开关。
    if path.starts_with('/') {
        if path.starts_with("//") {
            return false;
        }
        let segments = path.split('/').filter(|s| !s.is_empty()).count();
        return segments >= 2
            || has_line
            || has_file_ext(basename)
            || is_dotfile(basename)
            || is_well_known_filename(basename);
    }

    // 2. 家目录路径：`~/nginx.conf`、`~/.ssh/config`。
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return !rest.is_empty();
    }

    // 3. 显式相对路径：`./nginx.conf`、`../Cargo.toml`、`.\main.rs`。
    if path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with(".\\")
        || path.starts_with("..\\")
    {
        return true;
    }

    // 4. Windows 盘符路径：`C:\nginx\conf\nginx.conf`、`D:/app/main.rs`。
    if is_windows_drive_path(path) {
        return path.len() > 3;
    }

    // 5. 隐式相对路径（含 `/` 或 `\`，例如 `src/main.rs:42`、`conf/nginx.conf`）。
    //    必须靠扩展名、常见文件名、或三段以上+行号确认，挡掉 `2026/12/17`、`HTTP/1.1`、
    //    `text/html`、`12MB/s`、`Ctrl/Cmd`、`origin/main` 与 `myorg/nginx:2024`。
    if path.contains('/') || path.contains('\\') {
        if path.starts_with('\\') || path.starts_with('-') {
            return false;
        }
        // 不接受空段（`a//b`）。
        if path.contains("//") || path.contains("\\\\") {
            return false;
        }
        let segments = path.split(['/', '\\']).filter(|s| !s.is_empty()).count();
        if segments < 2 {
            return false;
        }
        return has_file_ext(basename)
            || is_well_known_filename(basename)
            || is_known_dotfile(basename)
            || (has_line && segments >= 3 && basename.chars().any(|c| c.is_ascii_alphabetic()));
    }

    // 6. 裸文件名（不含路径分隔符，如 `nginx.conf:128`、`main.rs:42`、`Makefile:15`）：
    //    必须带行号，且扩展名落在白名单里（或为常见无扩展名构建文件），
    //    严防把 `api.example.com:443`、`db.prod.local:5432`、`127.0.0.1:8080` 当成文件。
    has_line
        && (has_known_bare_ext(basename)
            || is_well_known_filename(basename)
            || is_known_dotfile(basename))
}

/// 路径的最后一段（同时认 `/` 与 `\`）。
fn path_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `C:\...` 或 `C:/...` 形式的 Windows 盘符绝对路径。
fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// 文件名是不是形如 `.env`、`.bashrc` 的隐藏点文件。
fn is_dotfile(basename: &str) -> bool {
    basename.starts_with('.')
        && basename.len() > 1
        && basename[1..].chars().any(|c| c.is_ascii_alphabetic())
}

/// 相对路径里常见且无歧义的隐藏配置文件名（如 `app/.env`、`repo/.gitignore`）。
fn is_known_dotfile(basename: &str) -> bool {
    matches!(
        basename.to_ascii_lowercase().as_str(),
        ".env"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".dockerignore"
            | ".htaccess"
            | ".htpasswd"
            | ".bashrc"
            | ".bash_profile"
            | ".zshrc"
            | ".profile"
            | ".vimrc"
            | ".editorconfig"
            | ".npmrc"
            | ".yarnrc"
            | ".prettierrc"
            | ".eslintrc"
            | ".cargo"
    ) || basename.to_ascii_lowercase().starts_with(".env.")
}

/// 文件名是否带看起来正常的扩展名：`stem.ext`，其中 `ext` 1..=10 字符、
/// 以 ASCII 字母开头且全为 ASCII 字母/数字（自动挡住 `HTTP/1.1`、`v1.2`、`127.0.0.1`）。
fn has_file_ext(basename: &str) -> bool {
    let Some((stem, ext)) = basename.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || stem.ends_with('.') {
        return false;
    }
    let bytes = ext.as_bytes();
    (1..=10).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric())
}

/// 常见无扩展名配置文件 / 构建脚本。
fn is_well_known_filename(basename: &str) -> bool {
    matches!(
        basename.to_ascii_lowercase().as_str(),
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "containerfile"
            | "jenkinsfile"
            | "vagrantfile"
            | "procfile"
            | "gemfile"
            | "rakefile"
            | "justfile"
            | "brewfile"
            | "caddyfile"
            | "cmakelists.txt"
    )
}

/// 裸文件名（无 `/` 仅靠 `:行号` 触发，如 `nginx.conf:128`）认可的源码与配置扩展名白名单。
///
/// 刻意不收常见域名后缀（`com`/`net`/`org`/`io`/`dev`/`app`/`local`/`cn` 等），
/// 避免 `example.com:443`、`redis.local:6379` 这类日志里的主机端口被误认。
fn has_known_bare_ext(basename: &str) -> bool {
    let Some((stem, ext)) = basename.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "conf"
            | "cfg"
            | "cnf"
            | "ini"
            | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "jsonc"
            | "json5"
            | "xml"
            | "env"
            | "log"
            | "txt"
            | "md"
            | "markdown"
            | "mdx"
            | "rs"
            | "go"
            | "py"
            | "pyw"
            | "pyi"
            | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "mts"
            | "cts"
            | "tsx"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "hh"
            | "hxx"
            | "cs"
            | "java"
            | "kt"
            | "kts"
            | "scala"
            | "swift"
            | "rb"
            | "php"
            | "lua"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ksh"
            | "ps1"
            | "bat"
            | "cmd"
            | "sql"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "vue"
            | "svelte"
            | "astro"
            | "tf"
            | "tfvars"
            | "hcl"
            | "proto"
            | "graphql"
            | "gql"
            | "zig"
            | "ex"
            | "exs"
            | "erl"
            | "hs"
            | "ml"
            | "clj"
            | "dart"
            | "pl"
            | "pm"
            | "awk"
            | "sed"
            | "mk"
            | "cmake"
            | "gradle"
            | "service"
            | "socket"
            | "timer"
            | "target"
            | "mount"
            | "rules"
            | "vhost"
            | "nginx"
            | "properties"
            | "prop"
            | "lock"
            | "mod"
            | "sum"
            | "csv"
            | "tsv"
            | "patch"
            | "diff"
            | "pem"
            | "crt"
            | "key"
            | "pub"
            | "list"
            | "sources"
            | "erb"
            | "ejs"
            | "j2"
            | "tmpl"
    )
}

// ─── 快照入口 ───────────────────────────────────────────────────────────────

/// 把缓冲坐标映射成逻辑行里的字符下标（含宽字符后半格回退）。
fn click_index(line: &LogicalLine, click: GridPoint) -> Option<usize> {
    line.points.iter().position(|p| *p == click).or_else(|| {
        // 宽字符后半格占位符上：归到前一个字符。
        line.points
            .iter()
            .rposition(|p| p.line == click.line && p.column < click.column)
    })
}

/// 指针位置上是不是一个可点击链接（URL 或文件路径）。
///
/// 始终优先识别 URL（避免把 `https://example.com/a/b:8080` 或 `file:///etc/hosts`
/// 误拆成文件路径）；URL 未命中且 `detect_files` 为 `true` 时再尝试文件路径。
/// 返回的 `start`/`end` 均为缓冲坐标，可直接交给渲染层画下划线。
pub fn link_at(content: &Content, click: GridPoint, detect_files: bool) -> Option<LinkMatch> {
    let line = line_under(content, click)?;
    if !line.complete {
        return None;
    }
    let idx = click_index(&line, click)?;
    let (start, end, target) = link_span_at(&line.text, idx, detect_files)?;
    Some(LinkMatch {
        target,
        start: *line.points.get(start)?,
        end: *line.points.get(end)?,
    })
}

/// 命令块使用 UTF-8 字节偏移，不需要构造终端网格。输入必须落在字符开头，
/// 返回范围为左闭右开的字节区间，可直接索引原文。
pub fn text_link_at(
    text: &str,
    byte_index: usize,
    detect_files: bool,
) -> Option<(Range<usize>, LinkTarget)> {
    let column = text.get(..byte_index)?.chars().count();
    let (first, last, target) = link_span_at(text, column, detect_files)?;
    let mut offsets = text.char_indices();
    let (start, _) = offsets.nth(first)?;
    let end = offsets
        .nth(last - first)
        .map_or(text.len(), |(byte, _)| byte);
    Some((start..end, target))
}

/// 网格和命令块共用同一套识别逻辑。内部坐标为字符下标，含首尾。
fn link_span_at(
    text: &str,
    column: usize,
    detect_files: bool,
) -> Option<(usize, usize, LinkTarget)> {
    if let Some((start, end, url)) = url_span_at(text, column) {
        return Some((start, end, LinkTarget::Url(url)));
    }
    if !detect_files {
        return None;
    }
    let (start, end, file) = file_span_at(text, column)?;
    Some((start, end, LinkTarget::File(file)))
}

/// 指针位置上是不是一个 URL。
///
/// `click` 是缓冲坐标。返回 [`UrlMatch`]，其中的 `start`/`end` 也是缓冲坐标，
/// 可直接和 `Content` 里的格子比对。
pub fn url_at(content: &Content, click: GridPoint) -> Option<UrlMatch> {
    let line = line_under(content, click)?;
    if !line.complete {
        return None;
    }
    let idx = click_index(&line, click)?;
    let (start, end, url) = url_span_at(&line.text, idx)?;
    let start = *line.points.get(start)?;
    let end = *line.points.get(end)?;
    Some(UrlMatch { url, start, end })
}

/// 这一格是否在 URL 上（缓冲坐标版，供悬停判定用）。
///
/// 和 [`url_at`] 一样，但只返回是/否，不返回 URL 文本。用于鼠标移动时
/// 快速判断"这格要不要画下划线"。
pub fn is_url_cell(content: &Content, point: GridPoint) -> bool {
    url_at(content, point).is_some()
}

#[cfg(test)]
#[path = "tests/terminal/links.rs"]
mod tests;
