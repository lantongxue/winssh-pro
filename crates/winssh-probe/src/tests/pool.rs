use std::sync::Arc;

use super::*;
use winssh_domain::{
    host::{AuthMethod, HostKind, MonitorIntervals},
    proxy::HostProxy,
    settings::{
        easytier::EasyTierSettings, ftp::FtpSettings, rdp::RdpSettings, s3::S3Settings,
        serial::SerialSettings, sftp::SftpSettings, vnc::VncSettings, webdav::WebdavSettings,
    },
};

fn test_host(id: &str, name: &str, hostname: &str) -> Host {
    Host {
        id: id.to_owned().into(),
        name: name.to_owned().into(),
        kind: HostKind::Ssh,
        user: "root".into(),
        hostname: hostname.to_owned().into(),
        port: 22,
        platform: "".into(),
        auth_method: AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: HostProxy::default(),
        vnc: VncSettings::default(),
        rdp: RdpSettings::default(),
        serial: SerialSettings::default(),
        easytier: EasyTierSettings::default(),
        s3: S3Settings::default(),
        ftp: FtpSettings::default(),
        webdav: WebdavSettings::default(),
        sftp: SftpSettings::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

#[test]
fn removing_last_monitored_host_clears_node_state_and_active_alerts_immediately() {
    let mut initial = GlobalProbeConfig::default();
    initial.set_monitored_host_ids(&["h-1".into()]);
    let trust_lookup: TrustLookup = Arc::new(|_, _| Box::pin(async { None }));
    let runtime = ProbeRuntime::new(initial.clone(), trust_lookup);
    runtime.sync_catalog(
        vec![(test_host("h-1", "tokyo-01", "45.76.10.20"), "APAC".into())],
        false,
    );

    // 模拟该节点已连续失败 3 次并触发离线告警。
    {
        let mut nodes = runtime.nodes.lock().unwrap();
        let st = nodes
            .entry("h-1".into())
            .or_insert_with(|| NodeState::new(30));
        st.total_checks = 3;
        st.failed_checks = 3;
        st.consecutive_failures = 3;
        st.offline_since = Some(Instant::now());
    }
    runtime.evaluate_alerts_and_publish();
    let before = runtime.snapshot();
    assert_eq!(before.nodes.len(), 1);
    assert_eq!(before.alerts.len(), 1);

    // 移除最后一台主机后，即使不跑下一轮 poll_once，快照里的节点、内存状态与活跃告警都必须立刻清空。
    let mut next = initial;
    assert!(next.remove_monitored_host("h-1"));
    runtime.apply_config(next);

    let after = runtime.snapshot();
    assert!(after.nodes.is_empty());
    assert!(after.alerts.is_empty());
    assert!(runtime.nodes.lock().unwrap().is_empty());
}

#[test]
fn probe_rejects_untrusted_or_missing_jump_host() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut bastion = test_host("bastion", "bastion", "198.51.100.1");
        bastion.port = 2222;
        let mut target = test_host("app", "app", "10.0.0.5");
        target.jump_host_id = Some("bastion".into());

        // 只信任目标、不信任跳板：必须返回未信任错误，绝不静默跳过跳板。
        let trust_lookup: TrustLookup = Arc::new(|hostname, port| {
            Box::pin(async move {
                (hostname == "10.0.0.5" && port == 22).then(|| "SHA256:target-fp".to_string())
            })
        });
        let runtime = ProbeRuntime::new(GlobalProbeConfig::default(), trust_lookup);
        runtime.sync_catalog(
            vec![
                (bastion, "Prod".into()),
                (target.clone(), "Prod".into()),
            ],
            false,
        );

        let err = match runtime.acquire_ssh_handle(&target, false, None).await {
            Ok(_) => panic!("跳板机未信任时探针不得继续建连"),
            Err(err) => err,
        };
        assert_eq!(err, t!("probe.err_untrusted_host").to_string());

        // 移除跳板机后，探针应报跳板缺失错误而不是直连目标。
        runtime.sync_catalog(vec![(target.clone(), "Prod".into())], false);
        let err = match runtime.acquire_ssh_handle(&target, false, None).await {
            Ok(_) => panic!("跳板机不存在时探针应报错"),
            Err(err) => err,
        };
        assert!(err.contains("bastion"), "应提示缺失的跳板机，实际：{err}");
    });
}
