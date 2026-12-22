use super::*;
use crate::host::{AuthMethod, MonitorIntervals};

fn host_of(name: &str, kind: HostKind, user: &str, hostname: &str, port: u16) -> Host {
    Host {
        vnc: Default::default(),
        rdp: Default::default(),
        serial: Default::default(),
        easytier: Default::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        id: name.into(),
        name: name.into(),
        kind,
        user: user.into(),
        hostname: hostname.into(),
        port,
        platform: "Ubuntu".into(),
        auth_method: AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        shell_integration: false,
        favorites: Vec::new(),
    }
}

fn group(name: &str, hosts: Vec<Host>) -> HostGroup {
    HostGroup {
        name: name.into(),
        hosts,
    }
}

#[test]
fn parse_user_at_host_defaults_to_ssh_port_22() {
    let target = parse_quick_target("ops@10.0.1.11").expect("should parse");
    assert_eq!(target.kind, HostKind::Ssh);
    assert_eq!(target.user, "ops");
    assert_eq!(target.hostname, "10.0.1.11");
    assert_eq!(target.port, 22);
    assert_eq!(target.display_label(), "ops@10.0.1.11");
}

#[test]
fn parse_user_at_host_with_custom_port() {
    let target = parse_quick_target("dba@10.0.1.24:2222").expect("should parse");
    assert_eq!(target.kind, HostKind::Ssh);
    assert_eq!(target.user, "dba");
    assert_eq!(target.hostname, "10.0.1.24");
    assert_eq!(target.port, 2222);
    assert_eq!(target.display_label(), "dba@10.0.1.24:2222");
}

#[test]
fn parse_ssh_command_shorthand_with_port_flag() {
    let target = parse_quick_target("ssh -p 2200 deploy@prod.example.com").expect("should parse");
    assert_eq!(target.kind, HostKind::Ssh);
    assert_eq!(target.user, "deploy");
    assert_eq!(target.hostname, "prod.example.com");
    assert_eq!(target.port, 2200);
}

#[test]
fn parse_uri_schemes_use_protocol_default_ports() {
    let sftp = parse_quick_target("sftp://deploy@192.168.10.8").expect("sftp uri");
    assert_eq!(sftp.kind, HostKind::Sftp);
    assert_eq!(sftp.user, "deploy");
    assert_eq!(sftp.hostname, "192.168.10.8");
    assert_eq!(sftp.port, 22);

    let rdp = parse_quick_target("rdp://192.168.50.18").expect("rdp uri");
    assert_eq!(rdp.kind, HostKind::Rdp);
    assert_eq!(rdp.user, "");
    assert_eq!(rdp.hostname, "192.168.50.18");
    assert_eq!(rdp.port, 3389);

    let vnc = parse_quick_target("vnc://10.0.0.9:5901").expect("vnc uri");
    assert_eq!(vnc.kind, HostKind::Vnc);
    assert_eq!(vnc.port, 5901);

    let telnet = parse_quick_target("telnet://10.0.0.1").expect("telnet uri");
    assert_eq!(telnet.kind, HostKind::Telnet);
    assert_eq!(telnet.port, 23);
}

#[test]
fn parse_serial_device_paths_on_unix_and_windows() {
    let unix = parse_quick_target("/dev/ttyUSB0").expect("unix serial");
    assert_eq!(unix.kind, HostKind::Serial);
    assert_eq!(unix.hostname, "/dev/ttyUSB0");
    assert_eq!(unix.port, 0);

    let mac = parse_quick_target("/dev/cu.usbserial-110").expect("mac serial");
    assert_eq!(mac.kind, HostKind::Serial);

    let win = parse_quick_target("COM3").expect("windows serial");
    assert_eq!(win.kind, HostKind::Serial);
    assert_eq!(win.hostname, "COM3");
}

#[test]
fn parse_ipv6_bracketed_with_port() {
    let target = parse_quick_target("root@[::1]:2222").expect("ipv6 target");
    assert_eq!(target.kind, HostKind::Ssh);
    assert_eq!(target.user, "root");
    assert_eq!(target.hostname, "::1");
    assert_eq!(target.port, 2222);
}

#[test]
fn plain_search_keywords_return_none_for_quick_target() {
    assert!(parse_quick_target("").is_none());
    assert!(parse_quick_target("   ").is_none());
    assert!(parse_quick_target("prod").is_none());
    assert!(parse_quick_target("web-01").is_none());
    assert!(parse_quick_target("生产环境").is_none());
}

#[test]
fn quick_target_to_host_fills_default_ssh_user() {
    let target = parse_quick_target("10.0.1.11").expect("bare ipv4");
    let host = target.to_host();
    assert_eq!(host.kind, HostKind::Ssh);
    assert_eq!(host.user.as_ref(), "root");
    assert_eq!(host.hostname.as_ref(), "10.0.1.11");
    assert_eq!(host.port, 22);
}

#[test]
fn find_exact_host_matches_saved_host_by_kind_address_port_and_user() {
    let groups = vec![group(
        "生产",
        vec![
            host_of("web", HostKind::Ssh, "ops", "10.0.1.11", 22),
            host_of("db", HostKind::Ssh, "dba", "10.0.1.24", 2222),
        ],
    )];

    let exact = parse_quick_target("ops@10.0.1.11").unwrap();
    assert_eq!(
        find_exact_host(&groups, &exact).map(|h| h.id),
        Some("web".into())
    );

    // 用户名不同不算同一条，避免悄悄用错账号。
    let other_user = parse_quick_target("root@10.0.1.11").unwrap();
    assert!(find_exact_host(&groups, &other_user).is_none());

    // 省略用户名时匹配同主机同端口。
    let no_user = parse_quick_target("10.0.1.24:2222").unwrap();
    assert_eq!(
        find_exact_host(&groups, &no_user).map(|h| h.id),
        Some("db".into())
    );
}

#[test]
fn match_hosts_searches_name_address_protocol_group_and_respects_limit() {
    let groups = vec![
        group(
            "生产环境",
            vec![
                host_of("prod-web-01", HostKind::Ssh, "ops", "10.0.1.11", 22),
                host_of("prod-db-01", HostKind::Ssh, "dba", "10.0.1.24", 2222),
            ],
        ),
        group(
            "桌面",
            vec![host_of(
                "win-box",
                HostKind::Rdp,
                "admin",
                "192.168.1.9",
                3389,
            )],
        ),
    ];

    let by_name = match_hosts(&groups, "web", 5);
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].id.as_ref(), "prod-web-01");

    let by_proto = match_hosts(&groups, "rdp", 5);
    assert_eq!(by_proto.len(), 1);
    assert_eq!(by_proto[0].id.as_ref(), "win-box");

    let by_group_limited = match_hosts(&groups, "生产", 1);
    assert_eq!(by_group_limited.len(), 1);
}

#[test]
fn select_recent_hosts_prioritizes_live_then_recent_then_saved_order() {
    let groups = vec![group(
        "默认",
        vec![
            host_of("h1", HostKind::Ssh, "root", "10.0.0.1", 22),
            host_of("h2", HostKind::Ssh, "root", "10.0.0.2", 22),
            host_of("h3", HostKind::Ssh, "root", "10.0.0.3", 22),
            host_of("h4", HostKind::Ssh, "root", "10.0.0.4", 22),
            host_of("h5", HostKind::Ssh, "root", "10.0.0.5", 22),
            host_of("h6", HostKind::Ssh, "root", "10.0.0.6", 22),
        ],
    )];

    let live: HashSet<SharedString> = [SharedString::from("h4")].into_iter().collect();
    let recent = vec![SharedString::from("h6"), SharedString::from("h2")];

    let selected = select_recent_hosts(&groups, &live, &recent, 5);
    let ids: Vec<&str> = selected.iter().map(|h| h.id.as_ref()).collect();
    // h4 活跃最前；接着是最近打开的 h6、h2；剩余名额由列表顺序 h1、h3 补齐，最多 5 条。
    assert_eq!(ids, vec!["h4", "h6", "h2", "h1", "h3"]);
}

#[test]
fn select_recent_hosts_returns_empty_when_no_hosts_saved() {
    let live = HashSet::new();
    let selected = select_recent_hosts(&[], &live, &[], 5);
    assert!(selected.is_empty());
}

#[gpui_kit::test]
fn empty_populated_and_popover_states_draw_all_the_way_through(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let entity = WelcomePanel::new(window, cx);
        // WelcomePanel::new 返回 Entity<Self>，这里直接用 add_window_view 的 cx 拿回内部值。
        let quick_input = entity.read(cx).quick_input.clone();
        WelcomePanel {
            focus_handle: cx.focus_handle(),
            quick_input,
            input_focused: false,
            popover_open: false,
            groups: Vec::new(),
            live_ids: HashSet::new(),
            recent_ids: Vec::new(),
            total_hosts: 0,
            recent_hosts: Vec::new(),
        }
    });

    // 1. 首次空态绘制
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 2. 写入主机分组与活跃会话并绘制常规态
    panel.update(cx, |this, cx| {
        this.set_groups(
            vec![group(
                "生产环境",
                vec![
                    host_of("prod-web-01", HostKind::Ssh, "ops", "10.0.1.11", 22),
                    host_of("release-s3", HostKind::S3, "ci", "s3.example.com", 0),
                    host_of("build-win11", HostKind::Rdp, "admin", "192.168.50.18", 3389),
                ],
            )],
            cx,
        );
        this.set_sessions(
            [SharedString::from("prod-web-01")].into_iter().collect(),
            vec![SharedString::from("prod-web-01")],
            cx,
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 3. 填入直连地址，展开浮动解析层并绘制
    panel.update_in(cx, |this, window, cx| {
        this.fill_query("ops@10.0.1.99:2222", window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 4. 填入关键词检索已有主机，绘制匹配列表
    panel.update_in(cx, |this, window, cx| {
        this.fill_query("prod", window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}
