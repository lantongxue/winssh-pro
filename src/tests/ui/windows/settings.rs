use super::*;

/// 使用窗口自己的选择记录，点击测试不打开用户的数据库或系统托盘。
#[cfg(debug_assertions)]
#[gpui_kit::test]
fn logo_selector_switches_all_previews_in_both_layouts(cx: &mut gpui_kit::TestAppContext) {
    struct Selection(LogoStyle);
    impl Global for Selection {}
    struct Picker(RenderOptions);
    impl Render for Picker {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            logo_selector(&self.0, cx.global::<Selection>().0, |style, cx| {
                cx.set_global(Selection(style));
                cx.refresh_windows();
            })
        }
    }

    cx.update(gpui_kit::init);
    cx.update(|cx| cx.set_global(Selection(LogoStyle::Classic)));
    for layout in [gpui_kit::Axis::Horizontal, gpui_kit::Axis::Vertical] {
        let (_, cx) = cx.add_window_view(|_, _| Picker(RenderOptions::new().with_layout(layout)));
        for (button, expected) in [
            ("settings-logo-porcelain", LogoStyle::Porcelain),
            ("settings-logo-prompt", LogoStyle::Prompt),
            ("settings-logo-echo", LogoStyle::Echo),
            ("settings-logo-classic", LogoStyle::Classic),
        ] {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = cx.debug_bounds(button).expect("图标选项应该可见");
            cx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
            assert_eq!(cx.read(|cx| cx.global::<Selection>().0), expected);
        }
    }
}

/// 挑过主题之后通用页也要画得通：主题那一行的触发行按当前主题取色、写名字，
/// 那条路只有真的画一遍才走得到。
///
/// 只动进程里那两份缓存（主题名与主题本身），不碰服务层 —— 界面测试不该去开
/// 用户那座真库。
#[gpui_kit::test]
fn the_general_page_draws_with_a_theme_picked(cx: &mut gpui_kit::TestAppContext) {
    let _guard = crate::service::ui_theme::exclusive_for_test();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        crate::ui::theme::selection::init(cx);
        crate::service::ui_theme::set_global(SharedString::from("Gruvbox Dark"));
        crate::ui::apply_theme_preference(cx);
    });

    let (shell, cx) = cx.add_window_view(SettingsWindow::new);
    shell.update(cx, |shell, cx| shell.set_tab(SettingsTab::General, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // 第二帧走的不是同一条路：元素状态、焦点都只有这一帧才读得到。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(
        crate::service::ui_theme::global().as_ref(),
        "Gruvbox Dark",
        "画一遍不该改掉它"
    );
    assert_eq!(
        cx.read(|cx| cx.theme().theme_name().clone()).as_ref(),
        "Gruvbox Dark",
        "主题本身也不该被画一遍改掉"
    );
}

#[gpui_kit::test]
fn fps_monitor_global_state_sync(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let (_shell, cx) = cx.add_window_view(|window, cx| SettingsWindow::new(window, cx));
    cx.update(|_window, cx| assert!(!show_fps_monitor(cx), "默认关闭"));
    cx.update(|window, cx| {
        set_show_fps_monitor(true, Some(window), cx);
        assert!(show_fps_monitor(cx));
    });
    cx.update(|window, cx| {
        set_show_fps_monitor(false, Some(window), cx);
        assert!(!show_fps_monitor(cx));
    });
}

/// 配好代理之后那一页也要画得通：开着的时候多出四格输入框，那几格只有
/// 这一档才走得到，深 builder 链上的错只有真的画一遍才掉得出来。
///
/// 只动进程里那份缓存，不碰服务层 —— 界面测试不该去开用户那座真库。
#[gpui_kit::test]
fn the_proxy_page_draws_with_a_proxy_configured(cx: &mut gpui_kit::TestAppContext) {
    let _guard = proxy::exclusive_for_test();
    proxy::set_global(GlobalProxy {
        enabled: true,
        config: ProxyConfig {
            host: "127.0.0.1".into(),
            port: 1080,
            username: "deploy".into(),
            password: "hunter2".into(),
        },
    });

    cx.update(gpui_kit::init);
    let (shell, cx) = cx.add_window_view(SettingsWindow::new);
    shell.update(cx, |shell, cx| shell.set_tab(SettingsTab::Proxy, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // 第二帧走的不是同一条路：元素状态、焦点都只有这一帧才读得到。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 四格是照着缓存那一份预填的。
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.proxy.host.read(cx).value(), "127.0.0.1");
        assert_eq!(shell.proxy.port.read(cx).value(), "1080");
        assert_eq!(shell.proxy.username.read(cx).value(), "deploy");
        assert_eq!(shell.proxy.password.read(cx).value(), "hunter2");
    });
}

/// 挑过字体之后那一页也要画得通。
///
/// 挑中的那个族名多半不在筛出来的清单里（测试用的文字系统一个字体都
/// 报不出来），[`SettingsWindow::terminal_page`] 得把它补进下拉 ——
/// 那条补齐的路只有真的画一遍才走得到。
///
/// 只动进程里那份缓存，不碰服务层。
#[gpui_kit::test]
fn the_terminal_page_draws_with_a_font_picked(cx: &mut gpui_kit::TestAppContext) {
    let _guard = font::exclusive_for_test();
    font::set_global(TerminalFont {
        family: "JetBrains Mono".into(),
        size: 18.,
    });

    cx.update(gpui_kit::init);
    let (shell, cx) = cx.add_window_view(SettingsWindow::new);
    shell.update(cx, |shell, cx| shell.set_tab(SettingsTab::Terminal, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // 第二帧走的不是同一条路：数字输入框的状态只有这一帧才读得到。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(font::global().family, "JetBrains Mono", "画一遍不该改掉它");
    assert_eq!(font::global().size, 18.);
}

/// 配色选择器画得通，而且画一遍不会动当前选中的方案。方案列表齐全性
/// （每一套都挑得上）由选择器自己的测试盯着（`src/tests/ui/pickers/`）。
#[gpui_kit::test]
fn the_scheme_picker_renders_without_touching_the_global_scheme(cx: &mut gpui_kit::TestAppContext) {
    let _guard = scheme::exclusive_for_test();
    scheme::set_global("gruvbox_dark");

    cx.update(gpui_kit::init);
    let (shell, cx) = cx.add_window_view(SettingsWindow::new);
    shell.update(cx, |shell, cx| shell.set_tab(SettingsTab::Terminal, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(scheme::global(), "gruvbox_dark", "画一遍不该改掉它");
}

/// 挑中一家预设厂商之后，那家的地址要真的落进 endpoint 那一格。
///
/// 这一下在真机上是从下拉的弹出菜单里发出来的：那一刻正跑在设置窗口自己
/// 的事件派发里，GPUI 已经把 `Window` 从窗口表里取走了，当场再借一次只
/// 拿得到 `Err` —— 而那个 `Err` 是被 `_ =` 吞掉的，于是输入框一个字都没
/// 填上，界面上什么也看不出来。测试照同一条路走：在 `window.update` 里
/// 调，回填得能穿过去（见 [`defer_with_settings_window`]）。
///
/// 只走回填这一半，不走 [`BackupInputs::apply_s3_preset`] 的落库那一半：
/// 后者派到后台的任务会去开用户真正那座库。
#[gpui_kit::test]
fn picking_an_s3_preset_fills_the_endpoint_box(cx: &mut gpui_kit::TestAppContext) {
    let _guard = backup::exclusive_for_test();
    backup::set_global(BackupConfig {
        protocol: BackupProtocol::S3,
        s3: S3Config {
            endpoint: String::new(),
            region: String::new(),
            ..S3Config::default()
        },
        ..BackupConfig::default()
    });

    cx.update(gpui_kit::init);

    // 照着 [`SettingsWindow::open`] 搭：单例句柄拿的是 `Root` 那一层，
    // 借窗口那条路只有这么搭才走得到。
    let shell_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<SettingsWindow>>>> =
        Default::default();
    let window = cx.add_window({
        let shell_slot = shell_slot.clone();
        move |window, cx| {
            let shell = cx.new(|cx| SettingsWindow::new(window, cx));
            *shell_slot.borrow_mut() = Some(shell.clone());
            Root::new(shell, window, cx)
        }
    });
    cx.update(|cx| cx.set_global(ActiveSettingsWindow(window)));
    let shell = shell_slot.borrow().clone().expect("外壳建起来了");

    let aliyun = backup::find_s3_preset("aliyun").expect("内置预设里有阿里云");
    window
        .update(cx, |_, _window, cx| {
            let inputs = shell.read(cx).backup.clone();
            assert_eq!(inputs.s3_endpoint.read(cx).value(), "", "起手是空的");
            inputs.fill_s3_endpoint_and_region(aliyun.default_endpoint, aliyun.default_region, cx);
        })
        .expect("设置窗口还开着");

    window
        .update(cx, |_, _window, cx| {
            let inputs = shell.read(cx).backup.clone();
            assert_eq!(
                inputs.s3_endpoint.read(cx).value(),
                aliyun.default_endpoint,
                "厂商地址没回填"
            );
            assert_eq!(inputs.s3_region.read(cx).value(), aliyun.default_region);
        })
        .expect("设置窗口还开着");
}

/// 设置窗口得把弹层画出来。
///
/// `window.open_dialog` 只把弹窗记到 `Root` 上，真让它上屏的是窗口第一层
/// 那个 `Root` 自己（0.6.5 起弹层统一由 `Root` 挂，各扇窗的 render 里不再
/// 需要那三句 `Root::render_*_layer`）。漏掉 `Root` 这一层，弹窗照开，
/// 只是谁也看不见 —— 「从云端恢复」那颗按钮当初就这么看着像坏了。
/// 所以这里断的不是「开没开」，是「画没画出来」。
#[gpui_kit::test]
fn the_settings_window_draws_the_dialog_layer(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);

    // 照着 [`SettingsWindow::open`] 搭：弹层归 `Root` 存，得有那一层才验得到。
    let window = cx.add_window(|window, cx| {
        let shell = cx.new(|cx| SettingsWindow::new(window, cx));
        Root::new(shell, window, cx)
    });

    // 开弹窗走 `VisualTestContext`，不走 `window.update`：后者进的是 `Root`
    // 自己那层实体更新，`open_dialog` 在里面再 `Root::update` 一次就炸。
    let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        assert!(!window.has_active_dialog(cx), "起手不该有弹窗");
        window.open_dialog(cx, |dialog, _, _| dialog.title("云端副本管理"));
        assert!(window.has_active_dialog(cx), "弹窗没记到 Root 上");
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("dialog-layer").is_some(),
        "弹层没画出来：弹窗开着也上不了屏，点按钮和按钮坏了长得一样"
    );
}

#[gpui_kit::test]
fn settings_window_draws_all_tabs(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let (shell, cx) = cx.add_window_view(|window, cx| SettingsWindow::new(window, cx));

    // 五个偏好设置 tab 都要画得出来，不崩（大模型配置已剥离到 LlmConfigWindow）。
    for tab in SettingsTab::ALL {
        shell.update(cx, |shell, cx| {
            shell.set_tab(tab, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        #[cfg(debug_assertions)]
        if matches!(tab, SettingsTab::General) {
            let buttons = [
                "settings-logo-classic",
                "settings-logo-porcelain",
                "settings-logo-prompt",
                "settings-logo-echo",
            ]
            .map(|id| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("缺少选项 {id}"))
            });
            assert_eq!(buttons.len(), LogoStyle::ALL.len());
            assert!(
                buttons.windows(2).all(|pair| {
                    pair[0].right() <= pair[1].left() && pair[0].top() == pair[1].top()
                }),
                "图标选项应并排显示"
            );
        }
    }
}

/// 自动备份开关必须要求备份密码非空；清空密码时联动关闭自动备份。
#[test]
fn auto_backup_toggle_requires_non_empty_password() {
    let mut config = BackupConfig::default();

    // 空密码：拒绝开启自动备份。
    assert!(!try_toggle_auto_backup(&mut config, true));
    assert!(!config.enabled);

    // 纯空白密码：依然拒绝。
    config.password = "   ".to_string();
    assert!(!try_toggle_auto_backup(&mut config, true));
    assert!(!config.enabled);

    // 设置有效密码后：允许开启自动备份。
    config.password = "StrongPass123!".to_string();
    assert!(try_toggle_auto_backup(&mut config, true));
    assert!(config.enabled);

    // 清空密码后：`sanitize_auto_backup` 联动关闭自动备份。
    config.password.clear();
    assert!(config.sanitize_auto_backup());
    assert!(!config.enabled);
}

/// 经 `notify_settings_window` 向设置窗口发通知不能触发 `Root` 重入 panic。
///
/// 线上事故：空密码下点「开启自动备份」时，`defer_with_settings_window` 曾用
/// `WindowHandle<Root>::update` 借出 `Root`，随后 `window.push_notification` 再读 `Root`
/// 直接触发 `cannot read gpui_base::root::Root while it is already being updated`。
#[gpui_kit::test]
fn notify_settings_window_pushes_notification_without_root_reentrancy(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _guard = backup::exclusive_for_test();
    backup::set_global(BackupConfig::default());

    cx.update(gpui_kit::init);
    let window = cx.add_window(|window, cx| {
        let shell = cx.new(|cx| SettingsWindow::new(window, cx));
        Root::new(shell, window, cx)
    });
    cx.update(|cx| cx.set_global(ActiveSettingsWindow(window)));

    let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    visual.update(|_window, cx| {
        notify_settings_window(t!("settings.backup_auto_requires_password"), cx);
    });
    visual.update(|window, cx| {
        assert_eq!(
            window.notifications(cx).len(),
            1,
            "提示应挂到设置窗口通知层"
        );
        window.draw(cx).clear(cx);
    });
}
