
use super::*;
use crate::proxy::ProxyConfig;

/// 这几条都会动进程级的那份缓存（`save_global_proxy` 一并写它），
/// 所以和别处动它的测试共用同一把锁。
use crate::proxy::exclusive_for_test as exclusive;

fn configured() -> GlobalProxy {
    GlobalProxy {
        enabled: true,
        config: ProxyConfig {
            host: "10.0.0.9".into(),
            port: 1080,
            username: "deploy".into(),
            password: " spaces matter ".into(),
        },
    }
}

/// 没写过就是出厂档；写一次读得回来；再写一次是覆盖不是插第二行。
#[test]
fn the_global_proxy_round_trips_and_overwrites() {
    let _guard = exclusive();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_global_proxy().await.unwrap(),
            GlobalProxy::default(),
            "没写过就是不使用代理"
        );

        service.save_global_proxy(configured()).await.unwrap();
        assert_eq!(service.load_global_proxy().await.unwrap(), configured());

        // 关掉之后那份地址还留着：下次再打开不必重填一遍。
        let mut off = configured();
        off.enabled = false;
        service.save_global_proxy(off.clone()).await.unwrap();
        assert_eq!(service.load_global_proxy().await.unwrap(), off);
    });
}

/// 存一次同时把进程里那份缓存换掉 —— 拨号读的是缓存那一份。
#[test]
fn saving_also_updates_the_process_cache() {
    let _guard = exclusive();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        service.save_global_proxy(configured()).await.unwrap();
        assert_eq!(proxy::global(), configured());
    });
}

/// 终端字体走的是另一行、另一份缓存，读写与出厂档都要各自成立。
#[test]
fn the_terminal_font_round_trips_into_its_own_row() {
    let _guard = font::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_terminal_font().await.unwrap(),
            TerminalFont::default(),
            "没写过就是跟随主题"
        );

        let picked = TerminalFont {
            family: "JetBrains Mono".into(),
            size: 16.,
        };
        service.save_terminal_font(picked.clone()).await.unwrap();
        assert_eq!(service.load_terminal_font().await.unwrap(), picked);
        assert_eq!(font::global(), picked, "缓存也一起换了");
    });
}

/// 界面字体走的是又一行、又一份缓存 —— 与终端字体互不相干，
/// 读写与出厂档都要各自成立。
#[test]
fn the_ui_font_round_trips_into_its_own_row() {
    let _guard = ui_font::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_ui_font().await.unwrap(),
            UiFont::default(),
            "没写过就是跟随平台默认"
        );

        let picked = UiFont {
            family: "Microsoft YaHei".into(),
            size: 18.,
        };
        service.save_ui_font(picked.clone()).await.unwrap();
        assert_eq!(service.load_ui_font().await.unwrap(), picked);
        assert_eq!(ui_font::global(), picked, "缓存也一起换了");
    });
}

/// 界面主题存的是主题名那一个词，走它自己那一行与缓存。
#[test]
fn the_ui_theme_round_trips_into_its_own_row() {
    let _guard = ui_theme::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_ui_theme().await.unwrap(),
            "",
            "没写过就是跟随系统"
        );

        let picked = SharedString::from("Catppuccin Mocha");
        service.save_ui_theme(picked.clone()).await.unwrap();
        assert_eq!(service.load_ui_theme().await.unwrap(), picked);
        assert_eq!(ui_theme::global(), picked, "缓存也一起换了");

        // 恢复默认存的是空串：下次启动回到跟随系统。
        service
            .save_ui_theme(SharedString::default())
            .await
            .unwrap();
        assert_eq!(service.load_ui_theme().await.unwrap(), "");
        assert_eq!(ui_theme::global(), SharedString::default());
    });
}

#[test]
fn ui_logo_switches_immediately_and_only_the_latest_choice_persists() {
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(service.load_ui_logo().await.unwrap(), LogoStyle::Classic);

        for style in LogoStyle::ALL {
            let save = service.save_ui_logo(style);
            assert_eq!(ui_logo::global(), style);
            save.await.unwrap();
            assert_eq!(service.load_ui_logo().await.unwrap(), style);
        }

        let delayed = service.save_ui_logo(LogoStyle::Porcelain);
        service.save_ui_logo(LogoStyle::Classic).await.unwrap();
        delayed.await.unwrap();
        assert_eq!(ui_logo::global(), LogoStyle::Classic);
        assert_eq!(service.load_ui_logo().await.unwrap(), LogoStyle::Classic);
    });
}

/// 配色存的是 id 那一个词。认不出来的存进去也要规范化成空串，
/// 不然下次启动还要再认一次、再记一行日志。
#[test]
fn the_terminal_scheme_stores_a_normalized_id() {
    let _guard = scheme::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_terminal_scheme().await.unwrap(),
            "",
            "没写过就是跟随界面主题"
        );

        service.save_terminal_scheme("nord".into()).await.unwrap();
        assert_eq!(service.load_terminal_scheme().await.unwrap(), "nord");
        assert_eq!(scheme::global(), "nord", "缓存也一起换了");

        service
            .save_terminal_scheme("查无此色".into())
            .await
            .unwrap();
        assert_eq!(service.load_terminal_scheme().await.unwrap(), "");
        assert_eq!(scheme::global(), "");
    });
}

/// 光标闪烁走的是另一行、另一份缓存，读写与出厂档都要各自成立。
#[test]
fn the_cursor_blink_round_trips_into_its_own_row() {
    let _guard = cursor::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert!(
            service.load_cursor_blink().await.unwrap(),
            "没写过就是闪烁（true）"
        );

        service.save_cursor_blink(false).await.unwrap();
        assert!(!service.load_cursor_blink().await.unwrap());
        assert!(!cursor::global(), "缓存也一起换了");

        service.save_cursor_blink(true).await.unwrap();
        assert!(service.load_cursor_blink().await.unwrap());
        assert!(cursor::global(), "缓存也一起换了");
    });
}

/// 终端右键行为默认弹菜单，右键复制/粘贴档能落库并同步缓存。
#[test]
fn the_terminal_right_click_round_trips_into_its_own_row() {
    let _guard = right_click::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_terminal_right_click().await.unwrap(),
            RightClickMode::Menu,
            "没写过就是右键菜单"
        );

        service
            .save_terminal_right_click(RightClickMode::Paste)
            .await
            .unwrap();
        assert_eq!(
            service.load_terminal_right_click().await.unwrap(),
            RightClickMode::Paste
        );
        assert_eq!(
            right_click::global(),
            RightClickMode::Paste,
            "缓存也一起换了"
        );
    });
}

/// 智能拖入文件默认开启，关闭与重新开启均能落库并同步进程级缓存。
#[test]
fn the_terminal_smart_drop_round_trips_into_its_own_row() {
    let _guard = smart_drop::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert!(
            service.load_terminal_smart_drop().await.unwrap(),
            "没写过就是默认开启（true）"
        );

        service.save_terminal_smart_drop(false).await.unwrap();
        assert!(!service.load_terminal_smart_drop().await.unwrap());
        assert!(!smart_drop::global(), "缓存也一起换了");

        service.save_terminal_smart_drop(true).await.unwrap();
        assert!(service.load_terminal_smart_drop().await.unwrap());
        assert!(smart_drop::global(), "缓存也一起换了");
    });
}

/// 命令块模式默认关闭，开启与重新关闭均能落库并同步进程级缓存。
#[test]
fn the_terminal_command_blocks_round_trips_into_its_own_row() {
    let _guard = block_mode::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert!(
            !service.load_terminal_command_blocks().await.unwrap(),
            "没写过就是默认关闭（false）"
        );

        service.save_terminal_command_blocks(true).await.unwrap();
        assert!(service.load_terminal_command_blocks().await.unwrap());
        assert!(block_mode::global(), "缓存也一起换了");

        service.save_terminal_command_blocks(false).await.unwrap();
        assert!(!service.load_terminal_command_blocks().await.unwrap());
        assert!(!block_mode::global(), "缓存也一起换了");
    });
}

/// 数据备份与同步配置走的是独立的一行，读写与出厂档都要成立，缓存同步更新。
#[test]
fn the_backup_config_round_trips_into_its_own_row() {
    let _guard = backup::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        let default_cfg = BackupConfig::default();
        assert_eq!(
            service.load_backup_config().await.unwrap(),
            default_cfg,
            "没写过就是默认关闭状态"
        );

        let mut custom_cfg = default_cfg.clone();
        custom_cfg.enabled = true;
        custom_cfg.protocol = crate::backup::BackupProtocol::S3;
        custom_cfg.interval_mins = 120;
        custom_cfg.retention_count = 5;
        custom_cfg.password = "secret_pass123".to_string();
        custom_cfg.s3.bucket = "my-test-bucket".to_string();

        service
            .save_backup_config(custom_cfg.clone())
            .await
            .unwrap();
        assert_eq!(service.load_backup_config().await.unwrap(), custom_cfg);
        assert_eq!(backup::global(), custom_cfg, "全局缓存同步更新");
    });
}

/// 密码为空或纯空白时，不允许保存「启用自动备份」的配置，也不影响现有库内数据。
#[test]
fn save_backup_config_rejects_auto_backup_without_password() {
    let _guard = backup::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();

        let empty_auto = BackupConfig {
            enabled: true,
            password: String::new(),
            ..BackupConfig::default()
        };
        assert!(service.save_backup_config(empty_auto).await.is_err());

        let blank_pw_auto = BackupConfig {
            enabled: true,
            password: "  ".to_string(),
            ..BackupConfig::default()
        };
        assert!(service.save_backup_config(blank_pw_auto).await.is_err());
        assert_eq!(backup::global(), BackupConfig::default());
    });
}

/// 读取旧版本遗留的无密码自动备份配置时，自动将 `enabled` 修正为关闭。
#[test]
fn load_backup_config_disables_legacy_unencrypted_auto_backup() {
    let _guard = backup::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        let legacy = BackupConfig {
            enabled: true,
            password: String::new(),
            ..BackupConfig::default()
        };
        let raw = serde_json::to_string(&legacy).unwrap();
        service
            .repo
            .set(&service.db, BACKUP_CONFIG_KEY, &raw)
            .await
            .unwrap();

        let loaded = service.load_backup_config().await.unwrap();
        assert!(!loaded.enabled);

        // 旧版 JSON 里遗留的 `encrypt` 字段能被静默兼容忽略，有效密码继续保留。
        let legacy_json = r#"{"enabled":false,"encrypt":true,"password":"legacy-pass"}"#;
        service
            .repo
            .set(&service.db, BACKUP_CONFIG_KEY, legacy_json)
            .await
            .unwrap();
        let loaded_legacy = service.load_backup_config().await.unwrap();
        assert_eq!(loaded_legacy.encryption_password(), Some("legacy-pass"));
        assert!(!loaded_legacy.enabled);
    });
}

/// ZMODEM 偏好走的是独立的一行，读写、出厂档与缓存同步都要成立。
#[test]
fn the_zmodem_config_round_trips_into_its_own_row() {
    let _guard = zmodem_config::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_zmodem_config().await.unwrap(),
            zmodem_config::ZmodemConfig::default(),
            "没写过就是开着、接收先问、跟随系统下载目录"
        );

        let picked = zmodem_config::ZmodemConfig {
            enabled: true,
            ask_before_receive: false,
            download_dir: "/tmp/zmodem-incoming".into(),
        };
        service.save_zmodem_config(picked.clone()).await.unwrap();
        assert_eq!(service.load_zmodem_config().await.unwrap(), picked);
        assert_eq!(zmodem_config::global(), picked, "缓存也一起换了");
    });
}

/// 命令执行时间偏好默认开启，读写与进程缓存同步。
#[test]
fn terminal_command_timestamps_round_trips_and_syncs_cache() {
    let _guard = timestamps::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert!(
            service.load_terminal_command_timestamps().await.unwrap(),
            "没写过时应为出厂默认（开启）"
        );

        service.save_terminal_command_timestamps(false).await.unwrap();
        assert!(!service.load_terminal_command_timestamps().await.unwrap());
        assert!(!timestamps::global());

        service.save_terminal_command_timestamps(true).await.unwrap();
        assert!(service.load_terminal_command_timestamps().await.unwrap());
        assert!(timestamps::global());
    });
}

/// 关闭主窗口行为默认每次询问，三档均可正常读写并同步进程缓存。
#[test]
fn close_action_round_trips_and_syncs_cache() {
    let _guard = crate::tray::exclusive_for_test();
    db::runtime().block_on(async {
        let service = SettingService::in_memory().await.unwrap();
        assert_eq!(
            service.load_close_action().await.unwrap(),
            crate::tray::CloseAction::Ask,
            "没写过时应为出厂默认（每次询问）"
        );

        for action in [
            crate::tray::CloseAction::MinimizeToTray,
            crate::tray::CloseAction::Quit,
            crate::tray::CloseAction::Ask,
        ] {
            service.save_close_action(action).await.unwrap();
            assert_eq!(service.load_close_action().await.unwrap(), action);
            assert_eq!(crate::tray::global(), action);
        }
    });
}
