use std::time::Duration;

use super::*;

#[test]
fn parse_host_port_handles_host_port_url_and_ipv6() {
    assert_eq!(
        parse_host_port("api.github.com:443", 80),
        Some(("api.github.com".into(), 443))
    );
    assert_eq!(
        parse_host_port("https://winssh.net:8443/health", 443),
        Some(("winssh.net".into(), 8443))
    );
    assert_eq!(
        parse_host_port("[::1]:2222", 22),
        Some(("::1".into(), 2222))
    );
    assert_eq!(
        parse_host_port("example.com", 443),
        Some(("example.com".into(), 443))
    );
    assert_eq!(parse_host_port("   ", 443), None);
}

#[test]
fn build_remote_probe_script_rejects_shell_injection_in_host() {
    assert!(build_remote_probe_script(NetProbeKind::Tcp, "1.1.1.1; rm -rf /:443").is_none());
    assert!(build_remote_probe_script(NetProbeKind::Icmp, "$(whoami)").is_none());
    assert!(build_remote_probe_script(NetProbeKind::Tcp, "api.github.com:443").is_some());
    assert!(build_remote_probe_script(NetProbeKind::Https, "https://winssh.net/health").is_some());
}

#[test]
fn parse_remote_probe_output_reads_status_and_rtt() {
    let out = "some noise\n##PROBE 1 42 HTTP_200\n";
    let parsed = parse_remote_probe_output(out, Duration::from_millis(99));
    assert_eq!(parsed, Some((true, Some(42), "HTTP 200".into())));

    let failed = parse_remote_probe_output("##PROBE 0 0 TIMEOUT\n", Duration::from_millis(99));
    assert_eq!(failed, Some((false, None, "TIMEOUT".into())));
}

#[test]
fn parse_ping_rtt_ms_handles_unix_and_windows_output() {
    let linux = "64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=23.6 ms";
    assert_eq!(parse_ping_rtt_ms(linux), Some(24));

    let win_fast = "Reply from 127.0.0.1: bytes=32 time<1ms TTL=128";
    assert_eq!(parse_ping_rtt_ms(win_fast), Some(1));
}
