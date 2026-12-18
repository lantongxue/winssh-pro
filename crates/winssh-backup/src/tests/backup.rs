
use super::*;

#[test]
fn test_raw_backup_roundtrip() {
    let dummy_db = b"SQLite format 3\0fake database content for testing";
    let encrypted = encrypt_backup(dummy_db, None).unwrap();
    assert_eq!(&encrypted[0..6], BACKUP_MAGIC);
    assert_eq!(encrypted[7], FLAG_RAW);

    let restored = decrypt_backup(&encrypted, None).unwrap();
    assert_eq!(restored, dummy_db);
}

#[test]
fn test_aes_encrypted_backup_roundtrip() {
    let dummy_db = b"SQLite format 3\0sensitive host passwords and private keys";
    let password = "MySecretPassword123!";
    let encrypted = encrypt_backup(dummy_db, Some(password)).unwrap();
    assert_eq!(&encrypted[0..6], BACKUP_MAGIC);
    assert_eq!(encrypted[7], FLAG_AES256_GCM);

    // 密码正确解密成功
    let decrypted = decrypt_backup(&encrypted, Some(password)).unwrap();
    assert_eq!(decrypted, dummy_db);

    // 未提供密码解密失败
    assert!(decrypt_backup(&encrypted, None).is_err());
    assert!(decrypt_backup(&encrypted, Some("")).is_err());

    // 错误密码解密失败
    assert!(decrypt_backup(&encrypted, Some("WrongPassword")).is_err());
}

#[test]
fn test_sqlite_format_compatibility() {
    let dummy_db = b"SQLite format 3\0pure sqlite file";
    let decrypted = decrypt_backup(dummy_db, None).unwrap();
    assert_eq!(decrypted, dummy_db);
}

#[test]
fn test_s3_preset_defaults() {
    let aliyun = find_s3_preset("aliyun").unwrap();
    assert_eq!(aliyun.name, "阿里云 OSS");
    assert!(aliyun.default_endpoint.contains("aliyuncs.com"));

    let tencent = find_s3_preset("tencent").unwrap();
    assert_eq!(tencent.name, "腾讯云 COS");
    assert!(tencent.default_endpoint.contains("myqcloud.com"));
}

#[test]
fn backup_store_open_validates_required_fields() {
    let mut config = BackupConfig::default();
    config.protocol = BackupProtocol::Webdav;
    assert!(
        BackupStore::open(&config).is_err(),
        "empty endpoint should fail"
    );

    config.webdav.endpoint = "https://dav.example.com".to_string();
    assert!(BackupStore::open(&config).is_ok());

    config.protocol = BackupProtocol::S3;
    config.s3.bucket = "".to_string();
    assert!(
        BackupStore::open(&config).is_err(),
        "empty bucket should fail"
    );

    config.s3.bucket = "my-bucket".to_string();
    assert!(BackupStore::open(&config).is_ok());
}

#[test]
fn s3_keys_sit_flat_under_root() {
    assert_eq!(
        s3_key("winssh_backups", "a.wspbak"),
        "winssh_backups/a.wspbak"
    );
    assert_eq!(s3_key("", "a.wspbak"), "a.wspbak");
    // 空文件名就是列举 root 那一层用的前缀 —— 少了收尾 `/`，同名前缀的
    // 兄弟目录（`winssh_backups_old/`）会被一起列进来。
    assert_eq!(s3_key("winssh_backups", ""), "winssh_backups/");
    assert_eq!(s3_key("", ""), "");
}

#[test]
fn backup_and_auto_backup_require_non_empty_password() {
    let mut config = BackupConfig::default();
    assert!(!config.has_encryption_password());
    assert_eq!(config.encryption_password(), None);
    // 未设置加密密码时，手动备份校验同样拒绝。
    assert!(config.ensure_backup_allowed().is_err());
    // 未启用自动备份时允许保存尚未填写密码的草稿配置。
    assert!(config.ensure_auto_backup_allowed().is_ok());

    // 启用自动备份但密码为空或纯空白：拒绝。
    config.enabled = true;
    assert!(config.ensure_auto_backup_allowed().is_err());

    config.password = "   ".to_string();
    assert!(!config.has_encryption_password());
    assert!(config.ensure_backup_allowed().is_err());
    assert!(config.ensure_auto_backup_allowed().is_err());

    // 密码非空：手动与自动备份均放行。
    config.password = " secret ".to_string();
    assert_eq!(config.encryption_password(), Some("secret"));
    assert_eq!(config.ensure_backup_allowed().unwrap(), "secret");
    assert!(config.has_encryption_password());
    assert!(config.ensure_auto_backup_allowed().is_ok());
}

#[test]
fn sanitize_auto_backup_disables_invalid_enabled_state() {
    let mut invalid = BackupConfig {
        enabled: true,
        password: "   ".to_string(),
        ..BackupConfig::default()
    };
    assert!(invalid.sanitize_auto_backup());
    assert!(!invalid.enabled);
    assert!(!invalid.sanitize_auto_backup());

    let mut valid = BackupConfig {
        enabled: true,
        password: "secret".to_string(),
        ..BackupConfig::default()
    };
    assert!(!valid.sanitize_auto_backup());
    assert!(valid.enabled);
}
