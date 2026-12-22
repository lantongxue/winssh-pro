
use super::*;
use crate::host::{AuthMethod, Host};

fn unreachable_host() -> Host {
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
        id: "test-unreachable".into(),
        name: "unreachable".into(),
        user: "root".into(),
        hostname: "127.0.0.1".into(),
        port: 22222,
        platform: "Linux".into(),
        auth_method: AuthMethod::Password,
        password: "wrong".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: Default::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        shell_integration: false,
        favorites: Vec::new(),
    }
}

#[test]
fn service_connect_without_tokio_reactor_does_not_panic() {
    // 模拟 GPUI 线程：没有 tokio reactor，直接 block_on 一个非 tokio executor。
    // 修复前这里会 panic `there is no reactor running`。
    let host = unreachable_host();
    let window = WindowSize::new(80, 24, 640, 384);
    let service = SshService::new();
    let result = futures::executor::block_on(service.connect(&host, window));
    assert!(result.is_err(), "不可达主机应返回错误而非 panic");
}

/// 主机表单在 gpui 线程上调这条（同样没有 tokio reactor），认得的私钥
/// 说好、粘错的东西说不好。私钥本身怎么解由
/// [`crate::ssh::decode_private_key`] 那边的测试盯着，这条只管这层壳。
#[test]
fn checking_a_key_works_off_the_tokio_reactor() {
    const PLAIN_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACCSYs7/Ou/C2pPI7ZxckzxEd+/ccwDwhRrBZ5LSX/1hMAAAAJiU1PCmlNTw
pgAAAAtzc2gtZWQyNTUxOQAAACCSYs7/Ou/C2pPI7ZxckzxEd+/ccwDwhRrBZ5LSX/1hMA
AAAEA8+fBsnVb31tspnDJupy7iZ0yI+tnQezazJTwOlyeX9ZJizv8678Lak8jtnFyTPER3
79xzAPCFGsFnktJf/WEwAAAAD3dpbnNzaC1wcm8tdGVzdAECAwQFBg==
-----END OPENSSH PRIVATE KEY-----
";
    let service = SshService::new();

    let good = futures::executor::block_on(
        service.check_private_key(PLAIN_KEY.to_string(), String::new()),
    );
    assert!(good.is_ok(), "这是一把好私钥：{:?}", good.err());

    let bad = futures::executor::block_on(
        service.check_private_key("не ключ".to_string(), String::new()),
    );
    assert!(bad.is_err(), "不是私钥的东西不该通过");
}

#[test]
fn prepare_dial_trust_covers_every_jump_hop_and_respects_overrides() {
    crate::db::runtime().block_on(async {
        let hosts = crate::HostService::in_memory().await.unwrap();
        let trusted = crate::TrustedHostService::in_memory().await.unwrap();

        let mut bastion_draft = crate::host::HostDraft {
            name: "bastion".into(),
            kind: crate::host::HostKind::Ssh,
            user: "jump".into(),
            hostname: "198.51.100.1".into(),
            port: 2222,
            platform: "Ubuntu".into(),
            auth_method: AuthMethod::Password,
            password: "pw".into(),
            key_content: String::new(),
            key_passphrase: String::new(),
            jump_host_id: None,
            tags: Vec::new(),
            proxy: Default::default(),
            vnc: Default::default(),
            rdp: Default::default(),
            serial: Default::default(),
            easytier: Default::default(),
            s3: Default::default(),
            ftp: Default::default(),
            webdav: Default::default(),
            sftp: Default::default(),
            terminal_scheme: String::new(),
            terminal_font_size: None,
        };
        let bastion = hosts.insert_host("生产", bastion_draft.clone()).await.unwrap();

        bastion_draft.name = "app".into();
        bastion_draft.hostname = "10.0.0.10".into();
        bastion_draft.port = 22;
        bastion_draft.jump_host_id = Some(bastion.id.to_string());
        let app = hosts.insert_host("生产", bastion_draft).await.unwrap();

        // 只把目标放进信任库，跳板机尚未信任：非交互模式必须返回 None（提示先信任）。
        trusted
            .save(&HostKeyInfo {
                hostname: "10.0.0.10".into(),
                port: 22,
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:target-fp".into(),
                old_fingerprint: None,
            })
            .await
            .unwrap();
        let verified = SshService::new()
            .prepare_verified_dial_trust_with(&app, &hosts, &trusted)
            .await
            .unwrap();
        assert!(verified.is_none(), "跳板机尚未信任时不能绕过校验");

        // 交互模式：跳板机走 CaptureAndAbort，目标走 Verify。
        let plan = SshService::new()
            .prepare_dial_trust_with(&app, &hosts, &trusted, &HashSet::new(), &HashMap::new())
            .await
            .unwrap();
        assert_eq!(plan.jumps.len(), 1);
        assert_eq!(plan.jumps[0].host.id, bastion.id);
        assert!(matches!(plan.jumps[0].trust, TrustPolicy::CaptureAndAbort { .. }));
        assert!(matches!(plan.target, TrustPolicy::Verify { .. }));
        assert_eq!(
            plan.endpoints,
            vec![("198.51.100.1".to_string(), 2222), ("10.0.0.10".to_string(), 22)]
        );

        // 用户选了"仅本次信任"跳板机：跳板机切为 TrustOnce。
        let mut trust_once = HashSet::new();
        trust_once.insert(("198.51.100.1".to_string(), 2222));
        let plan = SshService::new()
            .prepare_dial_trust_with(&app, &hosts, &trusted, &trust_once, &HashMap::new())
            .await
            .unwrap();
        assert!(matches!(plan.jumps[0].trust, TrustPolicy::TrustOnce));

        // 跳板机落库后，非交互模式通过并返回完整链路。
        trusted
            .save(&HostKeyInfo {
                hostname: "198.51.100.1".into(),
                port: 2222,
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:bastion-fp".into(),
                old_fingerprint: None,
            })
            .await
            .unwrap();
        let verified = SshService::new()
            .prepare_verified_dial_trust_with(&app, &hosts, &trusted)
            .await
            .unwrap()
            .expect("跳板与目标均已信任");
        assert_eq!(verified.jumps.len(), 1);
        assert_eq!(verified.endpoints.len(), 2);
    });
}
