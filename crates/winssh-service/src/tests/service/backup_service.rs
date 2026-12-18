
use super::*;

/// 只认自己写上去的那种名字。
///
/// 远端 root 底下不保证只有我们的文件，而删副本这条路是拿界面上的名字
/// 直接递给 `op.delete` 的 —— 认得太宽，一次误删就没得撤。
#[test]
fn only_our_own_snapshots_count_as_backups() {
    assert!(is_backup_filename("winssh_backup_20260921_101500.wspbak"));
    // 早期版本直接传裸库，清单里还留着这种。
    assert!(is_backup_filename("winssh_backup_20260921_101500.db"));

    // 别人的文件不碰。
    assert!(!is_backup_filename("notes.txt"));
    assert!(!is_backup_filename("winssh_backup_20260921_101500.zip"));
    assert!(!is_backup_filename("backup_20260921.wspbak"));
    // 后缀对但前缀不对：不是我们生成的。
    assert!(!is_backup_filename(".wspbak"));

    // 带路径的一律不认：副本平铺在 root 下，出现分隔符就是想往外走。
    assert!(!is_backup_filename(
        "../winssh_backup_20260921_101500.wspbak"
    ));
    assert!(!is_backup_filename(
        "sub/winssh_backup_20260921_101500.wspbak"
    ));
    assert!(!is_backup_filename(
        "winssh_backup_20260921_101500.wspbak/../../etc.wspbak"
    ));
}

/// 未设置加密密码时，无论是手动还是自动备份都拒绝执行且不写入远端/配置。
#[test]
fn perform_backup_rejects_missing_password_for_manual_and_auto_backup() {
    let _guard = backup::exclusive_for_test();
    db::runtime().block_on(async {
        let service = BackupService::in_memory().await.unwrap();
        let settings = SettingService::in_memory().await.unwrap();

        let mut config = BackupConfig::default();
        config.webdav.endpoint = "https://dav.example.com".to_string();

        // 手动备份（enabled = false）但密码为空：拒绝
        let err = service
            .perform_backup_inner(&settings, config.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("密码"));

        // 自动备份（enabled = true）密码为空白：拒绝
        config.enabled = true;
        config.password = "   ".to_string();
        let err = service
            .perform_backup_inner(&settings, config)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("密码"));
    });
}

/// 定时调度遇到无密码的自动备份配置时，直接停用自动备份并记录状态，不触发备份。
#[test]
fn scheduled_tick_disables_unencrypted_auto_backup_without_backing_up() {
    let _guard = backup::exclusive_for_test();
    db::runtime().block_on(async {
        let service = BackupService::in_memory().await.unwrap();
        let settings = SettingService::in_memory().await.unwrap();

        let invalid = BackupConfig {
            enabled: true,
            password: String::new(),
            interval_mins: 60,
            ..BackupConfig::default()
        };
        let now = chrono::Local::now().naive_local();

        BackupService::run_scheduled_tick(&service, &settings, invalid, now).await;

        let saved = settings.load_backup_config().await.unwrap();
        assert!(!saved.enabled, "无加密密码的自动备份应被停用");
        assert!(
            saved
                .last_backup_status
                .as_deref()
                .unwrap_or("")
                .contains("已停用")
        );
        assert!(saved.last_backup_at.is_none());
    });
}
