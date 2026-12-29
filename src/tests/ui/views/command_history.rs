use super::*;
use crate::host::{AuthMethod, Host, MonitorIntervals};
use std::cell::RefCell;

fn host() -> Host {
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
        kind: crate::host::HostKind::Ssh,
        id: "prod-k8s".into(),
        name: "Prod-K8s-Master-01".into(),
        user: "root".into(),
        hostname: "192.168.1.100".into(),
        port: 22,
        platform: "Ubuntu 24.04".into(),
        auth_method: AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        favorites: Vec::new(),
    }
}

fn records() -> Vec<CommandRecord> {
    [
        "docker compose up -d",
        "cat /etc/nginx/missing.conf",
        "tail -f /var/log/syslog",
    ]
    .into_iter()
    .enumerate()
    .map(|(at, command)| CommandRecord {
        id: format!("cmd-{at}").into(),
        command: command.into(),
        executed_at: "2026-09-12 10:24:31".into(),
    })
    .collect()
}

struct Harness {
    dialog: Entity<CommandHistoryView>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex().size_full().child(self.dialog.clone())
    }
}

/// 把视图挂进窗口画一帧。
///
/// 快照是**直接塞进去**的，不走 `load` —— 那一步要跨到数据层的 tokio
/// runtime 上，而 gpui 的测试调度器会把任何来自别的线程的唤醒判成不确定。
/// 这里要验的是"这份数据画不画得出来"，读库归服务层那几个用例。
fn draw(
    cx: &mut gpui_kit::TestAppContext,
    records: Vec<CommandRecord>,
    on_run: HistoryRunHandler,
) -> (Entity<CommandHistoryView>, &mut gpui_kit::VisualTestContext) {
    use gpui_kit::component::Root;

    // 开窗之前把这一下阻塞做完：之后一次异步都不能再发。
    let service = CommandHistoryService::in_memory_blocking();

    cx.update(gpui_kit::init);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let dialog = cx.new(|cx| {
            let mut this = CommandHistoryView::new(host(), service, on_run, window, cx);
            this.records = records;
            this.loading = false;
            this.apply_filter(cx);
            this
        });
        Root::new(cx.new(|_| Harness { dialog }), window, cx)
    });
    let harness = root.read_with(cx, |root, _| {
        root.view()
            .clone()
            .downcast::<Harness>()
            .expect("刚放进去的就是它")
    });
    let dialog = harness.read_with(cx, |harness, _| harness.dialog.clone());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (dialog, cx)
}

#[gpui_kit::test]
fn the_dialog_draws_all_the_way_through(cx: &mut gpui_kit::TestAppContext) {
    let (_, cx) = draw(cx, records(), Rc::new(|_, _, _| {}));
    // 再画一帧：第一帧和后续帧走的不是同一条路（元素状态、焦点都只有
    // 第二帧才读得到），虚拟列表尤其如此 —— 可见区间是量过一帧才有的。
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 一条都没有时画的是空状态分支，它同样要画得出来。
#[gpui_kit::test]
fn an_empty_history_draws_its_empty_state(cx: &mut gpui_kit::TestAppContext) {
    let (dialog, cx) = draw(cx, Vec::new(), Rc::new(|_, _, _| {}));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    dialog.read_with(cx, |this, _| {
        assert_eq!(
            this.empty_note(),
            SharedString::from(t!("command_history.empty"))
        );
    });
}

/// 还在读库时说的是"正在读取"，不是"没有历史"。两件事差得远。
#[gpui_kit::test]
fn a_dialog_that_is_still_loading_does_not_claim_to_be_empty(cx: &mut gpui_kit::TestAppContext) {
    let (dialog, cx) = draw(cx, Vec::new(), Rc::new(|_, _, _| {}));
    cx.update(|_, cx| {
        dialog.update(cx, |this, _| this.loading = true);
    });
    dialog.read_with(cx, |this, _| {
        assert_eq!(
            this.empty_note(),
            SharedString::from(t!("command_history.loading"))
        );
    });
}

/// 搜索在快照上过滤，不回库里查。
#[gpui_kit::test]
fn the_filter_narrows_the_list(cx: &mut gpui_kit::TestAppContext) {
    let (dialog, cx) = draw(cx, records(), Rc::new(|_, _, _| {}));

    dialog.update_in(cx, |this, window, cx| {
        this.search
            .update(cx, |input, cx| input.set_value("nginx", window, cx));
        // 程序改输入框的值不发 `Change`（那是敲键盘才有的事），
        // 所以这里照着订阅回调里那一句自己叫一次。
        this.apply_filter(cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    dialog.read_with(cx, |this, _| {
        assert_eq!(this.visible.len(), 1, "只有一条命令里带 nginx");
        assert_eq!(
            this.record_at(0).map(|record| record.command.as_ref()),
            Some("cat /etc/nginx/missing.conf")
        );
        // 行高表必须跟着可见行数走，不然虚拟列表算出来的可见区间是错的。
        assert_eq!(this.row_sizes.len(), this.visible.len());
    });
}

/// 点一行就是把那条命令发回会话。这是这一层存在的理由。
#[gpui_kit::test]
fn clicking_a_row_sends_that_command_back(cx: &mut gpui_kit::TestAppContext) {
    let sent: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let recorder = sent.clone();
    let (dialog, cx) = draw(
        cx,
        records(),
        Rc::new(move |command, _, _| *recorder.borrow_mut() = Some(command)),
    );

    cx.update(|window, cx| {
        dialog.update(cx, |this, cx| this.run(0, window, cx));
    });

    assert_eq!(sent.borrow().as_deref(), Some("docker compose up -d"));
}

/// 点复制按钮将完整命令写入剪贴板、不触发发送，并亮起复制反馈态。
#[gpui_kit::test]
fn clicking_copy_writes_command_to_clipboard_without_running(cx: &mut gpui_kit::TestAppContext) {
    let sent: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let recorder = sent.clone();
    let (dialog, cx) = draw(
        cx,
        records(),
        Rc::new(move |command, _, _| *recorder.borrow_mut() = Some(command)),
    );

    dialog.update(cx, |this, cx| this.copy(1, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(*sent.borrow(), None, "复制命令不应触发执行");
    let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        clipboard.as_deref(),
        Some("cat /etc/nginx/missing.conf"),
        "应将完整命令写入剪贴板"
    );
    dialog.read_with(cx, |this, _| {
        assert_eq!(this.copied_id.as_deref(), Some("cmd-1"));
    });
}

/// 实时追加的新命令应当倒序插在最前面（最新在前），并遵守当前筛选词与容量上限。
#[gpui_kit::test]
fn prepending_live_records_places_newest_first_and_respects_filter(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (dialog, cx) = draw(cx, records(), Rc::new(|_, _, _| {}));

    dialog.update(cx, |this, cx| {
        this.prepend_records(
            vec![
                CommandRecord {
                    id: "cmd-new-1".into(),
                    command: "systemctl reload nginx".into(),
                    executed_at: "2026-09-12 10:25:01".into(),
                },
                CommandRecord {
                    id: "cmd-new-2".into(),
                    command: "uptime".into(),
                    executed_at: "2026-09-12 10:25:02".into(),
                },
            ],
            cx,
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    dialog.read_with(cx, |this, _| {
        assert_eq!(
            this.record_at(0).map(|r| r.command.as_ref()),
            Some("uptime")
        );
        assert_eq!(
            this.record_at(1).map(|r| r.command.as_ref()),
            Some("systemctl reload nginx")
        );
        assert_eq!(this.visible.len(), 5);
        assert_eq!(this.row_sizes.len(), 5);
    });

    // 搜索框有过滤词时，实时追加仍维持过滤口径。
    dialog.update_in(cx, |this, window, cx| {
        this.search
            .update(cx, |input, cx| input.set_value("nginx", window, cx));
        this.apply_filter(cx);
        this.prepend_records(
            vec![
                CommandRecord {
                    id: "cmd-new-3".into(),
                    command: "whoami".into(),
                    executed_at: "2026-09-12 10:25:03".into(),
                },
                CommandRecord {
                    id: "cmd-new-4".into(),
                    command: "nginx -t".into(),
                    executed_at: "2026-09-12 10:25:04".into(),
                },
            ],
            cx,
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    dialog.read_with(cx, |this, _| {
        let visible: Vec<&str> = (0..this.visible.len())
            .filter_map(|i| this.record_at(i).map(|r| r.command.as_ref()))
            .collect();
        assert_eq!(
            visible,
            vec![
                "nginx -t",
                "systemctl reload nginx",
                "cat /etc/nginx/missing.conf"
            ]
        );
    });
}

#[test]
fn format_command_detail_keeps_short_text_and_truncates_utf8_safely() {
    let short = "php think achievement:recalc --env=prod";
    assert_eq!(format_command_detail(short).as_ref(), short);

    let exact = "中".repeat(DETAIL_MAX_CHARS);
    assert_eq!(format_command_detail(&exact).as_ref(), exact);

    let oversized = "中".repeat(DETAIL_MAX_CHARS + 25);
    let formatted = format_command_detail(&oversized);
    assert!(formatted.ends_with('…'));
    assert_eq!(formatted.chars().count(), DETAIL_MAX_CHARS + 1);
}

/// 悬停命令详情浮层在长命令下能完整构造并走完渲染，不发生越界或 panic。
#[gpui_kit::test]
fn command_detail_tooltip_builds_and_draws_for_long_command(cx: &mut gpui_kit::TestAppContext) {
    struct TipHarness(AnyView);
    impl Render for TipHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    let long = SharedString::from(format!(
        "php think achievement:recalc --path=/www/ali-intl.5/app/service --ids={}",
        "10086,".repeat(40)
    ));
    let executed_at = SharedString::from("2026-12-29 14:51:10");

    cx.update(gpui_kit::init);
    let (_view, cx) = cx.add_window_view(|window, cx| {
        TipHarness(build_command_tooltip(&long, &executed_at, window, cx))
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}
