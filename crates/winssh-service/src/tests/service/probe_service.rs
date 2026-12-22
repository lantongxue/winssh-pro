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
fn monitored_hosts_and_policy_persist_through_service() {
    crate::db::runtime().block_on(async {
        let service = ProbeService::in_memory().await.unwrap();
        let host = test_host("h-tokyo", "tokyo-edge-01", "45.76.10.20");
        let groups = vec![HostGroup {
            name: "APAC".into(),
            hosts: vec![host],
        }];
        service.sync_host_groups(&groups);
        service
            .set_monitored_hosts(vec!["h-tokyo".into()])
            .await
            .unwrap();

        let snap = service.snapshot();
        assert_eq!(snap.nodes.len(), 1);
        assert_eq!(snap.nodes[0].name.as_ref(), "tokyo-edge-01");
        assert_eq!(snap.nodes[0].geo.country_code.as_ref(), "JP");

        let mut policy = service.config().policy;
        policy.interval_secs = 5;
        policy.max_concurrency = 12;
        service.save_policy(policy).await.unwrap();

        let reloaded = service.settings.load_probe_config().await.unwrap();
        assert_eq!(reloaded.policy.interval_secs, 5);
        assert_eq!(reloaded.policy.max_concurrency, 12);
        assert_eq!(reloaded.hosts.len(), 1);
    });
}

#[test]
fn add_and_remove_net_probe_and_toggle_alert_rule() {
    crate::db::runtime().block_on(async {
        let service = ProbeService::in_memory().await.unwrap();
        service
            .add_net_probe(NetProbeTarget {
                id: "p-1".into(),
                name: "API".into(),
                kind: NetProbeKind::Https,
                target: "https://winssh.net".into(),
                interval_secs: 5, // below minimum 10s, should clamp
                vantage: VantageMode::AllNodes,
                enabled: true,
            })
            .await
            .unwrap();

        let cfg = service.config();
        assert_eq!(cfg.net_probes.len(), 1);
        assert_eq!(cfg.net_probes[0].interval_secs, 10);

        let toggled = service.toggle_alert_rule("r-cpu").await.unwrap();
        assert!(!toggled);

        service.remove_net_probe("p-1").await.unwrap();
        assert!(service.config().net_probes.is_empty());
    });
}

#[test]
fn remove_monitored_host_persists_and_updates_snapshot() {
    crate::db::runtime().block_on(async {
        let service = ProbeService::in_memory().await.unwrap();
        let groups = vec![HostGroup {
            name: "APAC".into(),
            hosts: vec![
                test_host("h-tokyo", "tokyo-edge-01", "45.76.10.20"),
                test_host("h-sg", "sg-core-01", "45.77.20.30"),
            ],
        }];
        service.sync_host_groups(&groups);
        service
            .set_monitored_hosts(vec!["h-tokyo".into(), "h-sg".into()])
            .await
            .unwrap();
        assert_eq!(service.snapshot().nodes.len(), 2);

        let removed = service.remove_monitored_host("h-tokyo").await.unwrap();
        assert!(removed);
        assert!(!service.remove_monitored_host("h-tokyo").await.unwrap());

        let snap = service.snapshot();
        assert_eq!(snap.nodes.len(), 1);
        assert_eq!(snap.nodes[0].host_id.as_ref(), "h-sg");

        let reloaded = service.settings.load_probe_config().await.unwrap();
        assert_eq!(reloaded.hosts.len(), 1);
        assert_eq!(reloaded.hosts[0].host_id.as_ref(), "h-sg");
    });
}
