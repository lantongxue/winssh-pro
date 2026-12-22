
use super::*;
use crate::host::{AuthMethod, HostKind, MonitorIntervals};

fn sample_host(name: &str, hostname: &str, tags: Vec<&str>) -> Host {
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
        kind: HostKind::Ssh,
        user: "root".into(),
        hostname: hostname.into(),
        port: 22,
        platform: "Ubuntu".into(),
        auth_method: AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: tags.into_iter().map(SharedString::from).collect(),
        proxy: Default::default(),
        shell_integration: false,
        favorites: Vec::new(),
    }
}

#[test]
fn test_host_explorer_matches_by_tags() {
    let group = HostGroup {
        name: "生产集群".into(),
        hosts: Vec::new(),
    };
    let host = sample_host("web-01", "10.0.1.10", vec!["K8s", "生产环境", "Core"]);

    // 1. 空查询匹配全部
    assert!(HostExplorerView::matches(&host, &group, ""));

    // 2. 匹配名称、地址、分组
    assert!(HostExplorerView::matches(&host, &group, "web"));
    assert!(HostExplorerView::matches(&host, &group, "10.0.1"));
    assert!(HostExplorerView::matches(&host, &group, "生产集群"));

    // 3. 匹配标签（忽略大小写）
    assert!(HostExplorerView::matches(&host, &group, "k8s"));
    assert!(HostExplorerView::matches(&host, &group, "生产环境"));
    assert!(HostExplorerView::matches(&host, &group, "core"));

    // 4. 显式按标签前缀搜索: tag: / tag：/ #
    assert!(HostExplorerView::matches(&host, &group, "tag:k8s"));
    assert!(HostExplorerView::matches(&host, &group, "tag: k8s"));
    assert!(HostExplorerView::matches(&host, &group, "tag：生产"));
    assert!(HostExplorerView::matches(&host, &group, "#core"));

    // 前缀不匹配
    assert!(!HostExplorerView::matches(&host, &group, "tag:redis"));
    assert!(!HostExplorerView::matches(&host, &group, "#redis"));

    // 不匹配的普通查询
    assert!(!HostExplorerView::matches(&host, &group, "database"));
}

fn host_of(name: &str, kind: HostKind) -> Host {
    Host {
        kind,
        ..sample_host(name, "10.0.0.1", Vec::new())
    }
}

#[test]
fn present_kinds_lists_only_kinds_in_use_in_declared_order() {
    let groups = vec![
        HostGroup {
            name: "a".into(),
            hosts: vec![host_of("rdp", HostKind::Rdp), host_of("ssh", HostKind::Ssh)],
        },
        HostGroup {
            name: "b".into(),
            hosts: vec![host_of("ssh-2", HostKind::Ssh), host_of("s3", HostKind::S3)],
        },
        HostGroup {
            name: "empty".into(),
            hosts: Vec::new(),
        },
    ];

    // 跨分组去重，顺序跟 `HostKind::ALL` 走，不跟建主机的先后走。
    assert_eq!(
        present_kinds(&groups),
        vec![HostKind::Ssh, HostKind::S3, HostKind::Rdp]
    );
}

#[test]
fn present_kinds_is_empty_without_hosts() {
    assert!(present_kinds(&[]).is_empty());
}

#[test]
fn kind_filter_admits_only_its_own_kind() {
    let ssh = host_of("ssh", HostKind::Ssh);
    let vnc = host_of("vnc", HostKind::Vnc);

    assert!(HostFilter::All.admits(&ssh));
    assert!(HostFilter::All.admits(&vnc));
    assert!(HostFilter::Kind(HostKind::Ssh).admits(&ssh));
    assert!(!HostFilter::Kind(HostKind::Ssh).admits(&vnc));
}

#[test]
fn present_kind_counts_aggregates_across_groups_in_declared_order() {
    let groups = vec![
        HostGroup {
            name: "a".into(),
            hosts: vec![
                host_of("rdp-1", HostKind::Rdp),
                host_of("ssh-1", HostKind::Ssh),
            ],
        },
        HostGroup {
            name: "b".into(),
            hosts: vec![
                host_of("ssh-2", HostKind::Ssh),
                host_of("s3-1", HostKind::S3),
            ],
        },
    ];

    assert_eq!(
        present_kind_counts(&groups),
        vec![(HostKind::Ssh, 2), (HostKind::S3, 1), (HostKind::Rdp, 1)]
    );
}

#[test]
fn partition_keeps_four_short_protocols_inline_without_overflow() {
    let kinds = vec![
        (HostKind::Ssh, 5),
        (HostKind::Sftp, 2),
        (HostKind::Ftp, 1),
        (HostKind::S3, 2),
    ];
    let (inline, overflow) = partition_protocol_kinds(&kinds);
    assert_eq!(inline.len(), 4);
    assert!(overflow.is_empty());
}

#[test]
fn partition_moves_excess_protocols_into_overflow_menu() {
    let kinds: Vec<_> = HostKind::ALL.into_iter().map(|kind| (kind, 1)).collect();
    let (inline, overflow) = partition_protocol_kinds(&kinds);
    assert_eq!(inline.len(), 4);
    assert_eq!(overflow.len(), HostKind::ALL.len() - 4);
    assert_eq!(inline[0].0, HostKind::Ssh);
    assert_eq!(overflow[0].0, HostKind::Webdav);
}

#[test]
fn partition_respects_char_budget_for_long_protocol_names() {
    let kinds = vec![
        (HostKind::Webdav, 1),
        (HostKind::EasyTier, 1),
        (HostKind::Serial, 1),
        (HostKind::Telnet, 1),
    ];
    let (inline, overflow) = partition_protocol_kinds(&kinds);
    assert_eq!(inline.len(), 2);
    assert_eq!(overflow.len(), 2);
}

fn draw_explorer(
    cx: &mut gpui_kit::TestAppContext,
    groups: Vec<HostGroup>,
) -> (Entity<HostExplorerView>, &mut gpui_kit::VisualTestContext) {
    cx.update(gpui_kit::init);
    let service = HostService::in_memory_blocking();
    let credentials = CredentialService::in_memory_blocking();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let dock_area = cx.new(|cx| DockArea::new("host-explorer-test", None, window, cx));
        HostExplorerView::from_snapshot(
            service,
            credentials,
            groups,
            dock_area.downgrade(),
            window,
            cx,
        )
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (view, cx)
}

/// 空主机库引导态完整跑通布局与绘制。
#[gpui_kit::test]
fn empty_view_draws_all_the_way_through(cx: &mut gpui_kit::TestAppContext) {
    let (view, cx) = draw_explorer(cx, Vec::new());
    view.read_with(cx, |this, _| {
        assert!(this.rows.is_empty());
        assert_eq!(this.total_hosts(), 0);
    });
}

/// 多分组、十种协议溢出下拉、全部分组折叠/展开、仅已连接过滤与重置均能完整绘制。
#[gpui_kit::test]
fn grouped_hosts_and_overflow_filters_draw_all_the_way_through(cx: &mut gpui_kit::TestAppContext) {
    let all_kind_hosts: Vec<Host> = HostKind::ALL
        .into_iter()
        .map(|kind| host_of(kind.as_str(), kind))
        .collect();
    let groups = vec![
        HostGroup {
            name: "生产环境".into(),
            hosts: all_kind_hosts,
        },
        HostGroup {
            name: "空分组".into(),
            hosts: Vec::new(),
        },
    ];

    let (view, cx) = draw_explorer(cx, groups);

    // 展开态：2 个分组头 + 10 台主机 = 12 行
    view.read_with(cx, |this, _| assert_eq!(this.rows.len(), 12));

    // 选中一台主机并重绘
    view.update(cx, |this, cx| {
        let first = this.groups[0].hosts[0].clone();
        this.select_host(&first, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 一键收起全部分组：只剩 2 个分组头
    view.update(cx, |this, cx| this.toggle_all_groups(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |this, _| assert_eq!(this.rows.len(), 2));

    // 再次点击一键展开全部分组
    view.update(cx, |this, cx| this.toggle_all_groups(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |this, _| assert_eq!(this.rows.len(), 12));

    // 仅查看已连接主机（当前 0 活动会话 -> 命中为空，渲染筛选空态）
    view.update(cx, |this, cx| this.toggle_live_only(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |this, _| assert!(this.rows.is_empty()));

    // 重置筛选恢复完整列表
    view.update_in(cx, |this, window, cx| this.reset_filters(window, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |this, _| {
        assert!(!this.live_only);
        assert_eq!(this.filter, HostFilter::All);
        assert_eq!(this.rows.len(), 12);
    });
}

/// 深色模式下分组头目录文字基于 `sidebar_foreground`，比 `palette::idle` 更清晰易读。
#[gpui_kit::test]
fn group_row_colors_stay_legible_in_dark_mode(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};

    cx.update(gpui_kit::init);
    cx.update(|cx| {
        Theme::change(ThemeMode::Dark, None, cx);
        let sidebar = cx.theme().sidebar;
        let (label, hover, meta) = group_row_colors(cx);
        let idle = palette::idle(cx);

        let label_on_bg = sidebar.blend(label);
        let hover_on_bg = sidebar.blend(hover);
        let meta_on_bg = sidebar.blend(meta);
        let idle_on_bg = sidebar.blend(idle);

        assert!(label_on_bg.l > idle_on_bg.l);
        assert!(hover_on_bg.l > label_on_bg.l);
        assert!(meta_on_bg.l > idle_on_bg.l);
    });
}
