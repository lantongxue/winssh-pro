//! `links` 的纯函数测试。
//!
//! `url_span_at` 是纯函数，直接喂文本测。`url_at` / `line_under` 要造
//! `Content`，但只用到 `cells`、`columns`、`screen_lines`、`display_offset`
//! 几个字段 —— 造一个最小快照就够。

use super::*;
use alacritty_terminal::term::cell::Flags;

/// 造一个普通格子。
fn cell(line: i32, col: usize, c: char) -> GridCell {
    GridCell::from_parts(line, col, c, Flags::empty())
}

/// 造一个带 WRAPLINE 的格子（行末软换行标志）。
fn wrap_cell(line: i32, col: usize, c: char) -> GridCell {
    GridCell::from_parts(line, col, c, Flags::WRAPLINE)
}

/// 造一行的格子，末格不含 WRAPLINE。
fn row(line: i32, text: &str) -> Vec<GridCell> {
    text.chars()
        .enumerate()
        .map(|(col, c)| cell(line, col, c))
        .collect()
}

/// 用一批行造一个 Content 快照。display_offset = 0，屏幕行 = 行数。
fn content(rows: Vec<Vec<GridCell>>, columns: usize) -> Content {
    let cells: Vec<GridCell> = rows.into_iter().flatten().collect();
    let screen_lines = cells.len() / columns.max(1);
    Content {
        cells,
        cursor: None,
        selection: None,
        display_offset: 0,
        history_size: 0,
        screen_lines,
        columns,
        mode: Default::default(),
        folds: Vec::new(),
        running_fold: None,
        timestamps: Vec::new(),
    }
}

// ─── url_span_at ───────────────────────────────────────────────────────────

#[test]
fn detects_https_and_strips_trailing_punct() {
    let (s, e, url) = url_span_at("see https://example.com/path.", 4).unwrap();
    assert_eq!(url, "https://example.com/path");
    assert_eq!(s, 4);
    assert_eq!(e, 4 + "https://example.com/path".chars().count() - 1);
}

#[test]
fn promotes_bare_www_to_https() {
    let (_, _, url) = url_span_at("visit www.example.com now", 6).unwrap();
    assert_eq!(url, "https://www.example.com");
}

#[test]
fn ignores_plain_words() {
    assert!(url_span_at("hello world", 0).is_none());
    assert!(url_span_at("foo.bar.baz", 0).is_none());
}

#[test]
fn strips_leading_wrappers() {
    let (s, _, url) = url_span_at("(https://example.com)", 1).unwrap();
    assert_eq!(url, "https://example.com");
    // 左括号被剥掉，start 从 1 开始。
    assert_eq!(s, 1);
}

#[test]
fn accepts_file_and_ftp_schemes() {
    assert!(url_span_at("file:///etc/hosts", 0).is_some());
    assert!(url_span_at("ftp://ftp.example.com/pub/", 0).is_some());
}

#[test]
fn keeps_balanced_parens_inside_url() {
    let (_, _, url) = url_span_at("https://en.wikipedia.org/wiki/Foo_(bar)", 0).unwrap();
    assert_eq!(url, "https://en.wikipedia.org/wiki/Foo_(bar)");
}

#[test]
fn stops_at_unbalanced_close_paren() {
    let (_, _, url) = url_span_at("https://example.com/a)", 0).unwrap();
    assert_eq!(url, "https://example.com/a");
}

#[test]
fn rejects_www_without_dot() {
    // "www" 不以 "www." 开头，不是 URL。
    assert!(url_span_at("www near text", 0).is_none());
    // "..." 全是标点，不是 URL。
    assert!(url_span_at("...", 0).is_none());
    // "httpsomething" 没有 "://"，不是 URL。
    assert!(url_span_at("httpsomething", 3).is_none());
}

#[test]
fn strips_full_width_trailing_punctuation() {
    let (_, _, url) = url_span_at("https://example.com。", 0).unwrap();
    assert_eq!(url, "https://example.com");
}

// ─── url_at（需要 Content 快照）──────────────────────────────────────────────

#[test]
fn url_at_finds_link_on_single_line() {
    let text = "see https://example.com here";
    let content = content(vec![row(0, text)], text.chars().count());

    // 鼠标在 'h' 上（第 4 列）。
    let m = url_at(&content, GridPoint { line: 0, column: 4 }).unwrap();
    assert_eq!(m.url, "https://example.com");
    assert_eq!(m.start, GridPoint { line: 0, column: 4 });
    // "https://example.com" 是 19 个字符，末列 = 4 + 19 - 1 = 22
    assert_eq!(
        m.end,
        GridPoint {
            line: 0,
            column: 22
        }
    );
}

#[test]
fn url_at_returns_none_on_whitespace() {
    let text = "see https://example.com here";
    let content = content(vec![row(0, text)], text.chars().count());
    assert!(url_at(&content, GridPoint { line: 0, column: 0 }).is_none());
}

#[test]
fn url_at_follows_wrapline_across_rows() {
    // 一个 URL 跨两行，第一行末格带 WRAPLINE。
    let cols = 10;
    let row0: Vec<GridCell> = "https://ex"
        .chars()
        .enumerate()
        .map(|(col, c)| {
            if col == cols - 1 {
                wrap_cell(0, col, c)
            } else {
                cell(0, col, c)
            }
        })
        .collect();
    let row1 = row(1, "ample.com ");
    let mut cells = row0;
    cells.extend(row1);
    let content = Content {
        cells,
        cursor: None,
        selection: None,
        display_offset: 0,
        history_size: 0,
        screen_lines: 2,
        columns: cols,
        mode: Default::default(),
        folds: Vec::new(),
        running_fold: None,
        timestamps: Vec::new(),
    };

    // 鼠标在第二行 'a' 上（第 0 列）。
    let m = url_at(&content, GridPoint { line: 1, column: 0 }).unwrap();
    assert_eq!(m.url, "https://example.com");
    assert_eq!(m.start, GridPoint { line: 0, column: 0 });
    // 末字符 'm' 在第二行第 8 列。
    assert_eq!(m.end, GridPoint { line: 1, column: 8 });
}

#[test]
fn url_at_returns_none_on_plain_text() {
    let text = "just some text";
    let content = content(vec![row(0, text)], text.chars().count());
    assert!(url_at(&content, GridPoint { line: 0, column: 0 }).is_none());
}

#[test]
fn url_at_detects_url_in_middle_of_line() {
    let text = "error: see https://docs.example.com/guide for details";
    let content = content(vec![row(0, text)], text.chars().count());
    // 'h' 在 "see " 之后，第 11 列。
    let m = url_at(
        &content,
        GridPoint {
            line: 0,
            column: 11,
        },
    )
    .unwrap();
    assert_eq!(m.url, "https://docs.example.com/guide");
}

// ─── file_span_at ──────────────────────────────────────────────────────────

fn file_at_col(text: &str, needle: &str) -> (usize, usize, FileLink) {
    let byte_off = text.find(needle).expect("needle 应该在测试文本里");
    let col = text[..byte_off].chars().count();
    file_span_at(text, col).unwrap_or_else(|| panic!("未在 `{text}` 第 {col} 列识别出路径"))
}

#[test]
fn detects_nginx_error_path_and_line() {
    let text = r#"nginx: [emerg] unknown directive "foo" in /etc/nginx/nginx.conf:128"#;
    let (s, e, link) = file_at_col(text, "/etc/nginx/nginx.conf:128");
    assert_eq!(
        link,
        FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: None,
        }
    );
    let span: String = text.chars().skip(s).take(e - s + 1).collect();
    assert_eq!(span, "/etc/nginx/nginx.conf:128");
}

#[test]
fn quoted_traceback_keeps_spaces_and_multibyte_path_alive_across_all_cells() {
    let text = r#"File "/srv/My App/配置，甲.py", line 128, in main"#;
    let path = "/srv/My App/配置，甲.py";
    let start = text.find(path).unwrap();
    for (index, _) in path.char_indices() {
        let (span, target) = text_link_at(text, start + index, true).unwrap();
        assert_eq!(&text[span], path);
        assert_eq!(
            target,
            LinkTarget::File(FileLink {
                path: path.into(),
                line: Some(128),
                column: None,
            })
        );
    }
}

#[test]
fn quoted_windows_path_includes_line_and_column_after_quote() {
    let text = r#"error in "C:/Program Files/project/main.rs":42:7: failed"#;
    for needle in ["C:/", "Files", "main.rs", ":42", ":7"] {
        let (_, _, link) = file_at_col(text, needle);
        assert_eq!(link.path, "C:/Program Files/project/main.rs");
        assert_eq!((link.line, link.column), (Some(42), Some(7)));
    }
}

#[test]
fn paired_wrappers_do_not_split_drive_letter_from_absolute_path() {
    let (_, _, link) = file_at_col("at build (D:/src/app.js:21:5)", "/src");
    assert_eq!(link.path, "D:/src/app.js");
    assert_eq!((link.line, link.column), (Some(21), Some(5)));
}

#[test]
fn known_hidden_files_need_a_location_if_given_without_directories() {
    assert!(file_span_at(".env", 0).is_none());
    let (_, _, link) = file_at_col(".env:24", ".env");
    assert_eq!(link.path, ".env");
    assert_eq!(link.line, Some(24));
}

#[test]
fn assignment_keys_and_file_separators_are_not_part_of_links() {
    let text = "config=src/a.rs,src/b.rs;/etc/nginx/nginx.conf";
    for needle in ["config", "=", ",", ";"] {
        assert!(text_link_at(text, text.find(needle).unwrap(), true).is_none());
    }
}

#[test]
fn command_block_byte_ranges_select_only_the_link_after_unicode() {
    let text = "错误：/tmp/日志.txt:3:5；详情 https://example.com/a.rs";
    let start = text.find("日志").unwrap();
    let (range, target) = text_link_at(text, start, true).unwrap();
    assert_eq!(&text[range], "/tmp/日志.txt:3:5");
    assert!(matches!(target, LinkTarget::File(_)));
    assert!(text_link_at(text, start + 1, true).is_none());
    assert!(text_link_at(text, start, false).is_none());
    assert!(text_link_at(text, text.len(), true).is_none());
    assert!(text_link_at(text, usize::MAX, true).is_none());

    let (range, target) = text_link_at(text, text.find("a.rs").unwrap(), false).unwrap();
    assert_eq!(&text[range], "https://example.com/a.rs");
    assert_eq!(target, LinkTarget::Url("https://example.com/a.rs".into()));
}

#[test]
fn detects_path_with_line_and_column_and_trailing_colon() {
    let text = "/etc/nginx/nginx.conf:128:15: error";
    let (_, _, link) = file_at_col(text, "/etc/nginx");
    assert_eq!(
        link,
        FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: Some(15),
        }
    );
}

#[test]
fn detects_path_next_to_chinese_punctuation_without_spaces() {
    let text = "日志报错：/etc/nginx/nginx.conf:128，请检查配置";
    let (s, e, link) = file_at_col(text, "/etc/nginx");
    assert_eq!(link.path, "/etc/nginx/nginx.conf");
    assert_eq!(link.line, Some(128));
    let span: String = text.chars().skip(s).take(e - s + 1).collect();
    assert_eq!(span, "/etc/nginx/nginx.conf:128");
}

#[test]
fn detects_paren_and_hash_line_syntaxes() {
    let (_, _, ts) = file_at_col("error in /app/src/index.ts(128,15) here", "/app/src");
    assert_eq!(
        ts,
        FileLink {
            path: "/app/src/index.ts".into(),
            line: Some(128),
            column: Some(15),
        }
    );

    let (_, _, cs) = file_at_col("src/Program.cs(42): CS1002", "src/Program.cs");
    assert_eq!(
        cs,
        FileLink {
            path: "src/Program.cs".into(),
            line: Some(42),
            column: None,
        }
    );

    let (_, _, hash) = file_at_col("see /etc/nginx/nginx.conf#L128C4", "/etc/nginx");
    assert_eq!(
        hash,
        FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: Some(4),
        }
    );

    let (_, _, range) = file_at_col("see src/main.rs#L42-L50", "src/main.rs");
    assert_eq!(
        range,
        FileLink {
            path: "src/main.rs".into(),
            line: Some(42),
            column: None,
        }
    );
}

#[test]
fn detects_grep_inline_output_without_corrupting_timestamp_filenames() {
    let text = "/etc/nginx/nginx.conf:128:listen 80;";
    let (s, e, link) = file_at_col(text, "/etc/nginx");
    assert_eq!(link.path, "/etc/nginx/nginx.conf");
    assert_eq!(link.line, Some(128));
    let span: String = text.chars().skip(s).take(e - s + 1).collect();
    assert_eq!(span, "/etc/nginx/nginx.conf:128");
    // 点在 `:listen` 上不该算路径。
    let listen_col = text.find("listen").unwrap();
    assert!(file_span_at(text, listen_col).is_none());

    let rg = "src/main.rs:42:5:fn main()";
    let (_, _, rg_link) = file_at_col(rg, "src/main.rs");
    assert_eq!(rg_link.path, "src/main.rs");
    assert_eq!(rg_link.line, Some(42));
    assert_eq!(rg_link.column, Some(5));

    // 文件名里自带 ISO 时间戳的冒号不能被截断成行号。
    let ts_log = "/var/log/app-2026-12-17T10:30:00.log";
    let (_, _, ts_link) = file_at_col(ts_log, "/var/log");
    assert_eq!(ts_link.path, ts_log);
    assert_eq!(ts_link.line, None);
}

#[test]
fn detects_python_php_and_perl_adjacent_line_numbers() {
    let py = r#"  File "/app/server.py", line 128, in handle"#;
    let (_, _, link) = file_at_col(py, "/app/server.py");
    assert_eq!(link.path, "/app/server.py");
    assert_eq!(link.line, Some(128));

    let php = "Parse error: syntax error in /var/www/html/index.php on line 42";
    let (_, _, link) = file_at_col(php, "/var/www");
    assert_eq!(link.path, "/var/www/html/index.php");
    assert_eq!(link.line, Some(42));

    let perl = "syntax error at /usr/local/bin/script.pl line 99, col 5";
    let (_, _, link) = file_at_col(perl, "/usr/local");
    assert_eq!(link.path, "/usr/local/bin/script.pl");
    assert_eq!(link.line, Some(99));
    assert_eq!(link.column, Some(5));
}

#[test]
fn detects_wrapped_flagged_json_and_colon_separated_paths() {
    let (_, _, q) = file_at_col("cannot parse '/etc/nginx/nginx.conf':128:", "/etc/nginx");
    assert_eq!(q.path, "/etc/nginx/nginx.conf");
    assert_eq!(q.line, Some(128));

    let (_, _, flag) = file_at_col("--config=/etc/nginx/nginx.conf:128", "/etc/nginx");
    assert_eq!(flag.path, "/etc/nginx/nginx.conf");
    assert_eq!(flag.line, Some(128));

    let (_, _, json_abs) = file_at_col(
        r#"{"level":"error","file":"/etc/nginx/nginx.conf:128","msg":"bad"}"#,
        "/etc/nginx",
    );
    assert_eq!(json_abs.path, "/etc/nginx/nginx.conf");
    assert_eq!(json_abs.line, Some(128));

    let (_, _, json_rel) = file_at_col(r#"{"file":"src/main.rs:42"}"#, "src/main.rs");
    assert_eq!(json_rel.path, "src/main.rs");
    assert_eq!(json_rel.line, Some(42));

    let (_, _, label) = file_at_col("error:/etc/nginx/nginx.conf:128", "/etc/nginx");
    assert_eq!(label.path, "/etc/nginx/nginx.conf");
    assert_eq!(label.line, Some(128));

    let mount = "-v /host/nginx.conf:/etc/nginx/nginx.conf";
    let (_, _, right) = file_at_col(mount, "/etc/nginx");
    assert_eq!(right.path, "/etc/nginx/nginx.conf");
    let (_, _, left) = file_at_col(mount, "/host/nginx.conf");
    assert_eq!(left.path, "/host/nginx.conf");

    let (_, _, list) = file_at_col("files=/etc/a.conf,/etc/b.conf:12", "/etc/b.conf");
    assert_eq!(list.path, "/etc/b.conf");
    assert_eq!(list.line, Some(12));
}

#[test]
fn detects_tilde_relative_windows_and_bare_filename_with_line() {
    let (_, _, tilde) = file_at_col("edit ~/nginx.conf:10", "~/nginx.conf");
    assert_eq!(tilde.path, "~/nginx.conf");
    assert_eq!(tilde.line, Some(10));

    let (_, _, dot_rel) = file_at_col("see ./config/app.toml:15", "./config");
    assert_eq!(dot_rel.path, "./config/app.toml");
    assert_eq!(dot_rel.line, Some(15));

    let (_, _, parent_rel) = file_at_col("see ../Cargo.toml", "../Cargo.toml");
    assert_eq!(parent_rel.path, "../Cargo.toml");
    assert_eq!(parent_rel.line, None);

    let (_, _, win_bs) = file_at_col(r"in C:\nginx\conf\nginx.conf:128", r"C:\nginx");
    assert_eq!(win_bs.path, r"C:\nginx\conf\nginx.conf");
    assert_eq!(win_bs.line, Some(128));

    let (_, _, win_fs) = file_at_col("in D:/src/main.rs:42:5", "D:/src");
    assert_eq!(win_fs.path, "D:/src/main.rs");
    assert_eq!(win_fs.line, Some(42));
    assert_eq!(win_fs.column, Some(5));

    let (_, _, bare) = file_at_col("nginx.conf:128: unknown directive", "nginx.conf");
    assert_eq!(bare.path, "nginx.conf");
    assert_eq!(bare.line, Some(128));

    let (_, _, make) = file_at_col("Makefile:15: recipe failed", "Makefile");
    assert_eq!(make.path, "Makefile");
    assert_eq!(make.line, Some(15));
}

#[test]
fn rejects_dates_ratios_http_mime_host_ports_and_directories() {
    for sample in [
        "2026/12/17",
        "10:00:00",
        "HTTP/1.1",
        "text/html",
        "application/json",
        "1/3",
        "12MB/s",
        "Ctrl/Cmd",
        "origin/main",
        "myorg/nginx:2024",
        "/etc/nginx/",
        "/api",
        "api.example.com:443",
        "db.prod.local:5432",
        "registry.k8s.io:443",
        "127.0.0.1:8080",
        "nginx.conf",
        "redis://localhost:6379/0",
        "postgres://user:pass@host/db",
    ] {
        assert!(
            file_span_at(sample, sample.chars().count() / 2).is_none(),
            "`{sample}` 不该被误认成文件路径"
        );
    }
}

// ─── link_at（URL 优先 + 路径 + 软换行）─────────────────────────────────────

#[test]
fn link_at_prefers_url_over_file_path() {
    let text = "see https://example.com/etc/nginx/nginx.conf:8080 ok";
    let snap = content(vec![row(0, text)], text.chars().count());
    let col = text.find("/etc/nginx").unwrap();
    let m = link_at(
        &snap,
        GridPoint {
            line: 0,
            column: col,
        },
        true,
    )
    .unwrap();
    assert_eq!(
        m.target,
        LinkTarget::Url("https://example.com/etc/nginx/nginx.conf:8080".into())
    );
}

#[test]
fn link_at_respects_detect_files_flag() {
    let text = "error in /etc/nginx/nginx.conf:128";
    let snap = content(vec![row(0, text)], text.chars().count());
    let col = text.find("/etc/nginx").unwrap();

    assert!(
        link_at(
            &snap,
            GridPoint {
                line: 0,
                column: col
            },
            false
        )
        .is_none()
    );
    let m = link_at(
        &snap,
        GridPoint {
            line: 0,
            column: col,
        },
        true,
    )
    .unwrap();
    assert_eq!(
        m.target,
        LinkTarget::File(FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: None,
        })
    );
}

#[test]
fn link_at_follows_wrapline_for_file_paths() {
    let cols = 14;
    let row0: Vec<GridCell> = "/etc/nginx/ngi"
        .chars()
        .enumerate()
        .map(|(col, c)| {
            if col == cols - 1 {
                wrap_cell(0, col, c)
            } else {
                cell(0, col, c)
            }
        })
        .collect();
    let row1 = row(1, "nx.conf:128   ");
    let mut cells = row0;
    cells.extend(row1);
    let snap = Content {
        cells,
        cursor: None,
        selection: None,
        display_offset: 0,
        history_size: 0,
        screen_lines: 2,
        columns: cols,
        mode: Default::default(),
        folds: Vec::new(),
        running_fold: None,
        timestamps: Vec::new(),
    };

    let m = link_at(&snap, GridPoint { line: 1, column: 2 }, true).unwrap();
    assert_eq!(
        m.target,
        LinkTarget::File(FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: None,
        })
    );
    assert_eq!(m.start, GridPoint { line: 0, column: 0 });
    assert_eq!(
        m.end,
        GridPoint {
            line: 1,
            column: 10
        }
    );
}

#[test]
fn wrapped_wide_character_spacers_do_not_break_paths() {
    // 路径正好在中文字符前软换行，上一行末格是占位符，下一行第二格是半个汉字。
    let mut first = row(0, "/tmp/");
    first.push(GridCell::from_parts(
        0,
        5,
        ' ',
        Flags::LEADING_WIDE_CHAR_SPACER | Flags::WRAPLINE,
    ));
    let mut second = row(1, "中 :12 ");
    second[0] = GridCell::from_parts(1, 0, '中', Flags::WIDE_CHAR);
    second[1] = GridCell::from_parts(1, 1, ' ', Flags::WIDE_CHAR_SPACER);
    let snap = content(vec![first, second], 6);
    let found = link_at(&snap, GridPoint { line: 1, column: 1 }, true).unwrap();
    assert_eq!(found.start, GridPoint { line: 0, column: 0 });
    assert_eq!(found.end, GridPoint { line: 1, column: 4 });
    assert_eq!(
        found.target,
        LinkTarget::File(FileLink {
            path: "/tmp/中".into(),
            line: Some(12),
            column: None,
        })
    );
}

#[test]
fn link_at_refuses_a_prefix_truncated_by_the_wrap_scan_cap() {
    // 20 个物理行连成一个逻辑行；超过 MAX_WRAP_ROWS 后，截出来的前缀仍像一条
    // 具有多级目录和扩展名的合法路径。点击它不能打开不存在的截断目标。
    let cols = 4;
    let rows = (0..20)
        .map(|line| {
            let text = if line == 0 {
                "/abc"
            } else if line < 19 {
                "/def"
            } else {
                "/g.h"
            };
            text.chars()
                .enumerate()
                .map(|(col, ch)| {
                    if line < 19 && col == cols - 1 {
                        wrap_cell(line as i32, col, ch)
                    } else {
                        cell(line as i32, col, ch)
                    }
                })
                .collect()
        })
        .collect();
    let snap = content(rows, cols);
    assert!(
        link_at(
            &snap,
            GridPoint {
                line: 19,
                column: 1
            },
            true
        )
        .is_none(),
        "达到扫描上限时不能把路径前缀当作完整目标"
    );
}

#[test]
fn combining_marks_are_preserved_without_shifting_grid_positions() {
    let mut cells = row(0, "/tmp/cafe.rs:4");
    cells[8].cell.push_zerowidth('\u{301}');
    let snap = content(vec![cells], 14);
    let found = link_at(
        &snap,
        GridPoint {
            line: 0,
            column: 13,
        },
        true,
    )
    .unwrap();
    assert_eq!(found.end.column, 13);
    assert_eq!(
        found.target,
        LinkTarget::File(FileLink {
            path: "/tmp/cafe\u{301}.rs".into(),
            line: Some(4),
            column: None,
        })
    );
}
