
use super::*;

#[test]
fn kinds_round_trip_through_storage_and_dropdown() {
    for kind in HostKind::ALL {
        assert_eq!(HostKind::from_str_or_default(kind.as_str()), kind);
        assert_eq!(HostKind::from_index(kind.index()), kind);
    }
    assert_eq!(HostKind::from_index(99), HostKind::Ssh);
    // 老库补出来的是 `ssh`；任何读不懂的值也按 SSH 处理，行为不变。
    assert_eq!(HostKind::from_str_or_default(""), HostKind::Ssh);
    assert_eq!(HostKind::from_str_or_default("VNC"), HostKind::Vnc);
    assert_eq!(HostKind::from_str_or_default("RDP"), HostKind::Rdp);
    assert_eq!(HostKind::from_str_or_default("SFTP"), HostKind::Sftp);
    assert_eq!(HostKind::from_str_or_default("FTP"), HostKind::Ftp);
    assert_eq!(HostKind::from_str_or_default("ftp"), HostKind::Ftp);
    assert_eq!(HostKind::from_str_or_default("rdp "), HostKind::Rdp);
    assert_eq!(HostKind::from_str_or_default("telnet"), HostKind::Telnet);
    assert_eq!(HostKind::from_str_or_default("Telnet"), HostKind::Telnet);
    assert_eq!(HostKind::from_str_or_default("serial"), HostKind::Serial);
    assert_eq!(HostKind::from_str_or_default("Serial "), HostKind::Serial);
    assert_eq!(
        HostKind::from_str_or_default("EasyTier"),
        HostKind::EasyTier
    );
}

/// 远程桌面那一档（VNC / RDP）与 SSH 的分叉点：界面拿它决定
/// "打开终端"还是"打开远程桌面"这类说法。
#[test]
fn remote_desktop_kinds_are_marked_as_such() {
    assert!(!HostKind::Ssh.is_remote_desktop());
    assert!(!HostKind::Sftp.is_remote_desktop());
    assert!(HostKind::Vnc.is_remote_desktop());
    assert!(HostKind::Rdp.is_remote_desktop());
    assert!(!HostKind::Telnet.is_remote_desktop());
    assert!(!HostKind::Serial.is_remote_desktop());
    assert!(!HostKind::EasyTier.is_remote_desktop());
}

#[test]
fn address_omits_the_default_port_of_each_kind() {
    let mut host = Host {
        id: "h".into(),
        name: "h".into(),
        kind: HostKind::Ssh,
        user: "root".into(),
        hostname: "10.0.0.1".into(),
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
        proxy: crate::proxy::HostProxy::default(),
        vnc: crate::settings::vnc::VncSettings::default(),
        rdp: crate::settings::rdp::RdpSettings::default(),
        serial: crate::settings::serial::SerialSettings::default(),
        easytier: crate::settings::easytier::EasyTierSettings::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    };
    assert_eq!(host.address(), "root@10.0.0.1");

    host.kind = HostKind::Vnc;
    host.port = 5900;
    assert_eq!(host.address(), "root@10.0.0.1");
    host.port = 5901;
    assert_eq!(host.address(), "root@10.0.0.1:5901");

    // 独立 SFTP 走的就是 SSH 的惯例端口。
    host.kind = HostKind::Sftp;
    host.port = 22;
    assert_eq!(host.address(), "root@10.0.0.1");
    host.port = 2222;
    assert_eq!(host.address(), "root@10.0.0.1:2222");

    // 独立 FTP 是 21。
    host.kind = HostKind::Ftp;
    host.port = 21;
    assert_eq!(host.address(), "root@10.0.0.1");
    host.port = 2121;
    assert_eq!(host.address(), "root@10.0.0.1:2121");

    host.kind = HostKind::Rdp;
    host.port = 3389;
    assert_eq!(host.address(), "root@10.0.0.1");
    host.port = 3390;
    assert_eq!(host.address(), "root@10.0.0.1:3390");

    host.kind = HostKind::Telnet;
    host.port = 23;
    assert_eq!(host.address(), "root@10.0.0.1");
    host.port = 2323;
    assert_eq!(host.address(), "root@10.0.0.1:2323");

    // 串口：地址就是设备路径，user、port 一概不参与。
    host.kind = HostKind::Serial;
    host.hostname = "/dev/cu.usbserial-0001".into();
    host.port = 0;
    assert_eq!(host.address(), "/dev/cu.usbserial-0001");
    host.port = 22;
    assert_eq!(host.address(), "/dev/cu.usbserial-0001");

    // EasyTier：网络名称加第一个节点，多出来的记个数。
    host.kind = HostKind::EasyTier;
    host.hostname = "home-net".into();
    host.port = 0;
    assert_eq!(host.address(), "home-net");
    host.easytier.peers = vec!["tcp://public.easytier.cn:11010".into()];
    assert_eq!(host.address(), "home-net · tcp://public.easytier.cn:11010");
    host.easytier.peers.push("udp://1.2.3.4:11010".into());
    host.easytier.peers.push("udp://5.6.7.8:11010".into());
    assert_eq!(
        host.address(),
        "home-net · tcp://public.easytier.cn:11010 +2"
    );
}

#[test]
fn tags_round_trip() {
    let tags: Vec<SharedString> = vec!["生产".into(), "K8s".into(), "核心, 数据库".into()];
    let encoded = encode_tags(&tags);
    assert_eq!(decode_tags(&encoded), tags);
    assert!(encode_tags(&[]).is_empty());
    assert!(decode_tags("").is_empty());
    assert!(decode_tags("   ").is_empty());
    assert!(decode_tags("{ invalid json").is_empty());
}

fn sample_ssh_host(id: &str, name: &str, jump_host_id: Option<&str>) -> Host {
    Host {
        id: id.to_owned().into(),
        name: name.to_owned().into(),
        kind: HostKind::Ssh,
        user: "root".into(),
        hostname: format!("{id}.example.com").into(),
        port: 22,
        platform: "Ubuntu".into(),
        auth_method: AuthMethod::Password,
        password: String::new().into(),
        key_content: String::new().into(),
        key_passphrase: String::new().into(),
        jump_host_id: jump_host_id.map(|v| v.to_owned().into()),
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: crate::proxy::HostProxy::default(),
        vnc: crate::settings::vnc::VncSettings::default(),
        rdp: crate::settings::rdp::RdpSettings::default(),
        serial: crate::settings::serial::SerialSettings::default(),
        easytier: crate::settings::easytier::EasyTierSettings::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: String::new().into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

#[test]
fn resolve_jump_chain_orders_multi_hop_outer_to_inner() {
    let outer = sample_ssh_host("bastion-1", "外层跳板", None);
    let inner = sample_ssh_host("bastion-2", "内层跳板", Some("bastion-1"));
    let target = sample_ssh_host("app-01", "应用节点", Some("bastion-2"));
    let table: std::collections::HashMap<&str, Host> = [
        ("bastion-1", outer),
        ("bastion-2", inner),
        ("app-01", target.clone()),
    ]
    .into_iter()
    .collect();

    let chain = resolve_jump_chain(&target, |id| table.get(id)).expect("多级跳板链应解析成功");
    let ids: Vec<&str> = chain.iter().map(|h| h.id.as_ref()).collect();
    assert_eq!(ids, vec!["bastion-1", "bastion-2"]);

    // 直连与纯空白 jump_host_id 一律视作无跳板。
    let mut direct = sample_ssh_host("direct", "直连", Some("   "));
    assert!(resolve_jump_chain(&direct, |id| table.get(id)).unwrap().is_empty());
    direct.jump_host_id = None;
    assert!(resolve_jump_chain(&direct, |id| table.get(id)).unwrap().is_empty());
}

#[test]
fn resolve_jump_chain_rejects_missing_non_ssh_cycle_and_too_deep() {
    let mut vnc = sample_ssh_host("vnc-1", "桌面机", None);
    vnc.kind = HostKind::Vnc;
    let a = sample_ssh_host("a", "A", Some("b"));
    let b = sample_ssh_host("b", "B", Some("a"));
    let self_ref = sample_ssh_host("self", "Self", Some("self"));
    let via_missing = sample_ssh_host("app", "App", Some("deleted-bastion"));
    let via_vnc = sample_ssh_host("app2", "App2", Some("vnc-1"));

    let table: std::collections::HashMap<&str, Host> = [
        ("vnc-1", vnc),
        ("a", a.clone()),
        ("b", b),
        ("self", self_ref.clone()),
    ]
    .into_iter()
    .collect();

    assert_eq!(
        resolve_jump_chain(&via_missing, |id| table.get(id)).unwrap_err(),
        JumpChainError::Missing {
            host_name: "App".into(),
            jump_id: "deleted-bastion".into(),
        }
    );
    assert_eq!(
        resolve_jump_chain(&via_vnc, |id| table.get(id)).unwrap_err(),
        JumpChainError::NotSsh {
            host_name: "App2".into(),
            jump_name: "桌面机".into(),
            kind: HostKind::Vnc,
        }
    );
    assert_eq!(
        resolve_jump_chain(&self_ref, |id| table.get(id)).unwrap_err(),
        JumpChainError::Cycle {
            host_name: "Self".into(),
        }
    );
    assert_eq!(
        resolve_jump_chain(&a, |id| table.get(id)).unwrap_err(),
        JumpChainError::Cycle {
            host_name: "A".into(),
        }
    );

    // 超过 MAX_JUMP_HOPS 级的链必须被拦住。
    let mut deep: std::collections::HashMap<String, Host> = std::collections::HashMap::new();
    for i in 0..=(MAX_JUMP_HOPS + 1) {
        let id = format!("hop-{i}");
        let next = (i > 0).then(|| format!("hop-{}", i - 1));
        deep.insert(id.clone(), sample_ssh_host(&id, &id, next.as_deref()));
    }
    let deepest = deep.get(&format!("hop-{}", MAX_JUMP_HOPS + 1)).unwrap();
    assert_eq!(
        resolve_jump_chain(deepest, |id| deep.get(id)).unwrap_err(),
        JumpChainError::TooDeep {
            max_hops: MAX_JUMP_HOPS,
        }
    );
}

#[test]
fn would_create_jump_cycle_detects_self_direct_indirect_and_broken_chains() {
    let bastion = sample_ssh_host("bastion", "Bastion", None);
    let mid = sample_ssh_host("mid", "Mid", Some("bastion"));
    let app = sample_ssh_host("app", "App", Some("mid"));
    let free = sample_ssh_host("free", "Free", None);
    let loop1 = sample_ssh_host("loop1", "L1", Some("loop2"));
    let loop2 = sample_ssh_host("loop2", "L2", Some("loop1"));
    let table: std::collections::HashMap<&str, Host> = [
        ("bastion", bastion),
        ("mid", mid),
        ("app", app),
        ("free", free),
        ("loop1", loop1),
        ("loop2", loop2),
    ]
    .into_iter()
    .collect();

    let lookup = |id: &str| table.get(id);
    assert!(would_create_jump_cycle("bastion", "bastion", lookup));
    assert!(would_create_jump_cycle("bastion", "mid", lookup));
    assert!(would_create_jump_cycle("bastion", "app", lookup));
    assert!(!would_create_jump_cycle("bastion", "free", lookup));
    assert!(!would_create_jump_cycle("app", "bastion", lookup));
    assert!(would_create_jump_cycle("free", "loop1", lookup));
}
