use super::*;

#[test]
fn parse_osc7_decodes_standard_and_utf8_file_uris() {
    assert_eq!(
        parse_osc7(&[b"7", b"file://web-01/var/www/html"]).as_deref(),
        Some("/var/www/html")
    );
    assert_eq!(
        parse_osc7(&[b"7", b"file:///home/alice/my%20project/"]).as_deref(),
        Some("/home/alice/my project")
    );
    assert_eq!(
        parse_osc7(&[b"7", b"file://host/%E4%B8%AD%E6%96%87/%E7%9B%AE%E5%BD%95"]).as_deref(),
        Some("/中文/目录")
    );
    assert_eq!(parse_osc7(&[b"7", b"file://host/"]).as_deref(), Some("/"));
    // 含分号的路径会被 vte 拆成多段参数，必须拼回。
    assert_eq!(
        parse_osc7(&[b"7", b"file://host/tmp/a", b"b"]).as_deref(),
        Some("/tmp/a;b")
    );
    assert_eq!(parse_osc7(&[b"7", b"http://host/var"]), None);
    assert_eq!(parse_osc7(&[b"0", b"file://host/var"]), None);
}

#[test]
fn malformed_osc7_scheme_with_multibyte_text_is_ignored() {
    // 未知 OSC 参数可能以中文开头，按固定字节切片会在终端收包时 panic。
    assert_eq!(parse_osc7(&[b"7", "未知类型:///tmp".as_bytes()]), None);
}

#[test]
fn osc7_rejects_encoded_control_characters_including_the_last_byte() {
    assert_eq!(parse_osc7(&[b"7", b"file:///tmp/work%0A"]), None);
    assert_eq!(parse_osc7(&[b"7", b"file:///tmp/%00file"]), None);
}

#[test]
fn url_title_is_not_a_host_and_working_directory() {
    assert_eq!(parse_title_directory("https://host/app"), None);
}

#[test]
fn powershell_prompt_preserves_spaces_in_directory() {
    assert_eq!(
        parse_prompt_directories(&[r"PS C:\src\My Project> cargo build"]),
        vec![r"C:\src\My Project"]
    );
}

#[test]
fn shell_prompt_keeps_the_marker_and_trims_only_outer_command_space() {
    for prompt in [
        "$",
        "#",
        "%",
        "❯",
        "➜",
        "└─$",
        "bash-5.2$",
        "sh-5.1#",
        "-bash-4.2$",
        "ash-5.1#",
        "dash$",
        "alice@box:~/项目$",
        "(base) (venv) alice@box:~/项目$",
        "(venv) [root@box /etc]#",
        "MacBook-Pro:~ alice$",
        "web-01:/var/log ops$",
        "alice@mac ~ %",
        "alice@fish ~/src>",
        "~/repo on main ❯",
        "➜  ~",
        "➜  winssh-pro git:(main)",
        "➜  winssh-pro git:(main) ✗",
        r"PS C:\My Project>",
        "PS /home/user>",
    ] {
        let line = format!("  {prompt}   echo  $HOME > 文件  ");
        assert_eq!(
            split_shell_prompt(&line),
            Some((prompt, "echo  $HOME > 文件")),
            "{prompt}"
        );
    }
}

#[test]
fn empty_shell_prompt_is_a_boundary_even_when_the_grid_trimmed_spaces() {
    for prompt in ["$", "❯", "user@host:~$", "root@host:/#", "PS>", r"C:\>"] {
        assert_eq!(split_shell_prompt(prompt), Some((prompt, "")));
    }
}

#[test]
fn cmd_prompt_needs_no_separator_space_even_with_output_redirection() {
    assert_eq!(
        split_shell_prompt(r"C:\My Project>dir > log.txt"),
        Some((r"C:\My Project>", "dir > log.txt"))
    );
}

#[test]
fn non_shell_prompts_and_ordinary_output_do_not_start_blocks() {
    for line in [
        "",
        "> continuation",
        ">> ",
        ">>> print(1)",
        "(gdb) run",
        "debug> next",
        "mysql> select 1",
        "Password:",
        "user@host's password: $ test",
        "100% complete",
        "Total $ 42",
        "a > b",
        "echo $HOME",
        "value # comment",
    ] {
        assert_eq!(split_shell_prompt(line), None, "{line}");
    }
}

#[test]
fn first_candidate_for_relative_link_excludes_prompt_branch() {
    let dirs = parse_prompt_directories(&["alice@dev:~/repo (main)$ "]);
    assert_eq!(dirs[0], "~/repo");
}

#[test]
fn parse_osc9_9_extracts_quoted_and_unquoted_paths() {
    assert_eq!(
        parse_osc9_9(&[b"9", b"9", b"/opt/app/"]).as_deref(),
        Some("/opt/app")
    );
    assert_eq!(
        parse_osc9_9(&[b"9", b"9", br#""C:\Users\Alice\Desktop""#]).as_deref(),
        Some(r"C:\Users\Alice\Desktop")
    );
    assert_eq!(parse_osc9_9(&[b"9", b"9", b"not-a-path"]), None);
}

#[test]
fn parse_title_directory_handles_common_linux_and_macos_titles() {
    assert_eq!(
        parse_title_directory("ubuntu@prod-1: /var/log/nginx").as_deref(),
        Some("/var/log/nginx")
    );
    assert_eq!(
        parse_title_directory("root@centos:/etc/systemd/system").as_deref(),
        Some("/etc/systemd/system")
    );
    assert_eq!(parse_title_directory("root@alpine:~").as_deref(), Some("~"));
    assert_eq!(
        parse_title_directory("alice@box: ~/my app/").as_deref(),
        Some("~/my app")
    );
    assert_eq!(
        parse_title_directory("alice@dev: /repo (main)").as_deref(),
        Some("/repo")
    );
    assert_eq!(
        parse_title_directory("root@prod:/srv/app on release").as_deref(),
        Some("/srv/app")
    );
    assert_eq!(
        parse_title_directory("[root@rocky /usr/local/bin]").as_deref(),
        Some("/usr/local/bin")
    );
    assert_eq!(parse_title_directory("/etc").as_deref(), Some("/etc"));
    assert_eq!(parse_title_directory("~/work").as_deref(), Some("~/work"));
    assert_eq!(
        parse_title_directory(r"C:\Users\kali").as_deref(),
        Some(r"C:\Users\kali")
    );
    assert_eq!(
        parse_title_directory("/repo (main)").as_deref(),
        Some("/repo")
    );
    assert_eq!(
        parse_title_directory("~/repo on release").as_deref(),
        Some("~/repo")
    );
    assert_eq!(
        parse_title_directory(r"C:\repo (main)").as_deref(),
        Some(r"C:\repo")
    );

    // 非路径标题与"编辑器 + 文件路径"标题不得误判为当前目录。
    assert_eq!(parse_title_directory("—"), None);
    assert_eq!(parse_title_directory("bash"), None);
    assert_eq!(parse_title_directory("htop"), None);
    assert_eq!(parse_title_directory("vim /etc/hosts"), None);
    assert_eq!(parse_title_directory("vim: /etc/hosts"), None);
    assert_eq!(parse_title_directory("less /var/log/syslog"), None);
}

#[test]
fn display_directory_prefers_osc7_over_title() {
    assert_eq!(
        display_directory(Some("/srv/app"), Some("root@host: /tmp")).as_deref(),
        Some("/srv/app")
    );
    assert_eq!(
        display_directory(None, Some("root@centos:/var/log")).as_deref(),
        Some("/var/log")
    );
    assert_eq!(
        display_directory(None, Some("htop")).as_deref(),
        Some("htop")
    );
}

#[test]
fn parse_prompt_directories_handles_single_and_two_line_prompts() {
    assert_eq!(
        parse_prompt_directories(&["ubuntu@srv:/var/log$ cat "]),
        vec!["/var/log"]
    );
    assert_eq!(
        parse_prompt_directories(&["root@box:~/deploy# "]),
        vec!["~/deploy"]
    );
    assert_eq!(
        parse_prompt_directories(&["[root@rocky /etc/nginx]# ls"]),
        vec!["/etc/nginx"]
    );
    assert_eq!(
        parse_prompt_directories(&["~/projects/web on main", "❯ "]),
        vec!["~/projects/web"]
    );
    // `[root@box nginx]#` 只有末段 basename，不是绝对或 `~` 路径，不应乱猜。
    assert!(parse_prompt_directories(&["[root@box nginx]# "]).is_empty());
    // 含 git 分支提示的提示符：完整串与去分支后的路径都会给出供远端校验。
    let candidates = parse_prompt_directories(&["alice@dev:~/repo (main)$ "]);
    assert!(candidates.contains(&"~/repo".to_owned()));
}

#[test]
fn local_path_formatters_escape_unix_and_windows_paths() {
    let unix = vec![
        PathBuf::from("/Users/alice/app.conf"),
        PathBuf::from("/Users/alice/my file's.txt"),
    ];
    assert_eq!(
        format_unix_paths(&unix).as_deref(),
        Some(r"/Users/alice/app.conf '/Users/alice/my file'\''s.txt'")
    );

    let win = vec![
        PathBuf::from(r"C:\work\app.conf"),
        PathBuf::from(r"C:\Users\Alice\My Docs\a b.txt"),
    ];
    assert_eq!(
        format_windows_paths(&win).as_deref(),
        Some(r#"C:\work\app.conf "C:\Users\Alice\My Docs\a b.txt""#)
    );
}

#[test]
fn filter_droppable_paths_skips_root_without_filename() {
    let filtered = filter_droppable_paths([
        PathBuf::from("/"),
        PathBuf::from("/tmp/a.txt"),
        PathBuf::from(""),
    ]);
    assert_eq!(filtered, vec![PathBuf::from("/tmp/a.txt")]);
}
