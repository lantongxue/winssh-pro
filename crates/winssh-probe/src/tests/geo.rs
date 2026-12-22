use super::*;
use winssh_domain::{
    host::{AuthMethod, HostKind, MonitorIntervals},
    proxy::HostProxy,
    settings::{
        easytier::EasyTierSettings, ftp::FtpSettings, rdp::RdpSettings, s3::S3Settings,
        serial::SerialSettings, sftp::SftpSettings, vnc::VncSettings, webdav::WebdavSettings,
    },
};

fn make_host(id: &str, name: &str, hostname: &str, tags: Vec<&str>) -> Host {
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
        tags: tags.into_iter().map(|t| t.to_owned().into()).collect(),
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
fn infer_geo_matches_city_and_isp_keywords_from_host_name() {
    let host = make_host("h1", "tokyo-vultr-edge-01", "45.76.10.20", vec![]);
    let geo = infer_geo(&host, "Prod", true);
    assert_eq!(geo.country_code.as_ref(), "JP");
    assert_eq!(geo.region, ProbeRegion::Apac);
    assert_eq!(geo.isp.as_ref(), "Vultr");
}

#[test]
fn infer_geo_matches_chinese_city_names_in_group_or_tags() {
    let host = make_host(
        "h2",
        "edge-01",
        "138.201.44.91",
        vec!["法兰克福", "hetzner"],
    );
    let geo = infer_geo(&host, "EU", true);
    assert_eq!(geo.country_code.as_ref(), "DE");
    assert_eq!(geo.region, ProbeRegion::Eu);
    assert_eq!(geo.isp.as_ref(), "Hetzner");
}

#[test]
fn infer_geo_detects_private_ip_as_lan() {
    let host = make_host("h3", "nas-box", "192.168.1.50", vec![]);
    let geo = infer_geo(&host, "", true);
    assert_eq!(geo.country_code.as_ref(), "LAN");
    assert_eq!(geo.region, ProbeRegion::Cn);
}

#[test]
fn infer_geo_disabled_uses_deterministic_fallback() {
    let host = make_host("h4", "tokyo-node", "1.1.1.1", vec![]);
    let a = infer_geo(&host, "", false);
    let b = infer_geo(&host, "", false);
    assert_eq!(a.region, ProbeRegion::Other);
    assert_eq!(a, b);
}
