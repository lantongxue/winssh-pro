use std::collections::HashSet;

use super::*;
use crate::proxy::{HostProxy, ProxyConfig};

#[test]
fn decode_empty_or_invalid_json_returns_defaults() {
    let empty = GlobalProbeConfig::decode("");
    assert_eq!(empty.policy, ProbePolicy::default());
    assert_eq!(empty.alert_rules.len(), 6);

    let broken = GlobalProbeConfig::decode("{not json");
    assert_eq!(broken.policy, ProbePolicy::default());
    assert_eq!(broken.alert_rules.len(), 6);
}

#[test]
fn encode_and_decode_roundtrip_clamps_out_of_range_policy() {
    let mut cfg = GlobalProbeConfig::default();
    cfg.hosts.push(MonitoredHostConfig {
        host_id: "h-1".into(),
        geo_override: Some(ProbeGeo {
            country_code: "JP".into(),
            city: "Tokyo".into(),
            region: ProbeRegion::Apac,
            lat: 35.7,
            lon: 139.7,
            isp: "Vultr".into(),
        }),
    });
    cfg.policy.interval_secs = 0;
    cfg.policy.max_concurrency = 999;
    cfg.policy.background_interval_secs = 1;
    cfg.policy.history_points = 2;

    let raw = cfg.encode();
    let decoded = GlobalProbeConfig::decode(&raw);

    assert_eq!(decoded.hosts.len(), 1);
    assert_eq!(decoded.hosts[0].host_id.as_ref(), "h-1");
    assert_eq!(decoded.policy.interval_secs, ProbePolicy::INTERVAL_RANGE.0);
    assert_eq!(
        decoded.policy.max_concurrency,
        ProbePolicy::CONCURRENCY_RANGE.1
    );
    assert_eq!(
        decoded.policy.background_interval_secs,
        ProbePolicy::BG_INTERVAL_RANGE.0
    );
    assert_eq!(decoded.policy.history_points, ProbePolicy::HISTORY_RANGE.0);
}

#[test]
fn set_monitored_host_ids_preserves_geo_override_and_drops_unselected() {
    let mut cfg = GlobalProbeConfig::default();
    cfg.hosts.push(MonitoredHostConfig {
        host_id: "hk-1".into(),
        geo_override: Some(ProbeGeo {
            country_code: "HK".into(),
            city: "Hong Kong".into(),
            region: ProbeRegion::Apac,
            lat: 22.3,
            lon: 114.2,
            isp: "DMIT".into(),
        }),
    });
    cfg.hosts.push(MonitoredHostConfig {
        host_id: "old-1".into(),
        geo_override: None,
    });

    cfg.set_monitored_host_ids(&["hk-1".into(), "sg-1".into()]);

    assert_eq!(cfg.hosts.len(), 2);
    assert!(cfg.hosts[0].geo_override.is_some());
    assert_eq!(cfg.hosts[1].host_id.as_ref(), "sg-1");
    assert!(cfg.hosts[1].geo_override.is_none());
}

#[test]
fn retain_existing_hosts_prunes_deleted_entries() {
    let mut cfg = GlobalProbeConfig::default();
    cfg.set_monitored_host_ids(&["a".into(), "b".into(), "c".into()]);
    let valid: HashSet<SharedString> = ["a".into(), "c".into()].into_iter().collect();
    cfg.retain_existing_hosts(&valid);
    let ids: Vec<&str> = cfg.hosts.iter().map(|h| h.host_id.as_ref()).collect();
    assert_eq!(ids, vec!["a", "c"]);
}

#[test]
fn remove_monitored_host_drops_target_and_preserves_other_overrides() {
    let mut cfg = GlobalProbeConfig::default();
    cfg.hosts.push(MonitoredHostConfig {
        host_id: "hk-1".into(),
        geo_override: Some(ProbeGeo {
            country_code: "HK".into(),
            city: "Hong Kong".into(),
            region: ProbeRegion::Apac,
            lat: 22.3,
            lon: 114.2,
            isp: "DMIT".into(),
        }),
    });
    cfg.hosts.push(MonitoredHostConfig {
        host_id: "sg-1".into(),
        geo_override: None,
    });

    assert!(cfg.remove_monitored_host("sg-1"));
    assert!(!cfg.remove_monitored_host("sg-1"));
    assert_eq!(cfg.hosts.len(), 1);
    assert_eq!(cfg.hosts[0].host_id.as_ref(), "hk-1");
    assert!(cfg.hosts[0].geo_override.is_some());
}

fn sample_host() -> Host {
    Host {
        id: "h1".into(),
        name: "test".into(),
        kind: crate::host::HostKind::Ssh,
        user: "root".into(),
        hostname: "10.0.0.1".into(),
        port: 22,
        platform: "".into(),
        auth_method: crate::host::AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: crate::host::MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: HostProxy::default(),
        vnc: crate::settings::vnc::VncSettings::default(),
        rdp: crate::settings::rdp::RdpSettings::default(),
        serial: crate::settings::serial::SerialSettings::default(),
        easytier: crate::settings::easytier::EasyTierSettings::default(),
        s3: crate::settings::s3::S3Settings::default(),
        ftp: crate::settings::ftp::FtpSettings::default(),
        webdav: crate::settings::webdav::WebdavSettings::default(),
        sftp: crate::settings::sftp::SftpSettings::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

#[test]
fn link_kind_reflects_jump_proxy_and_easytier() {
    let mut host = sample_host();
    assert_eq!(
        ProbeLinkKind::from_host(&host, false),
        ProbeLinkKind::Direct
    );
    assert_eq!(ProbeLinkKind::from_host(&host, true), ProbeLinkKind::Socks5);

    host.proxy = HostProxy {
        mode: ProxyMode::EasyTier,
        config: ProxyConfig::default(),
        network: "et-1".into(),
    };
    assert_eq!(
        ProbeLinkKind::from_host(&host, false),
        ProbeLinkKind::EasyTier
    );

    host.proxy.mode = ProxyMode::Clash;
    assert_eq!(ProbeLinkKind::from_host(&host, false), ProbeLinkKind::Clash);

    host.jump_host_id = Some("bastion".into());
    assert_eq!(ProbeLinkKind::from_host(&host, false), ProbeLinkKind::Jump);
}
