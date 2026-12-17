use std::time::{Duration, Instant};

use super::*;
use winssh_domain::probe::{AlertRule, AlertRuleKind};

fn sample_node<'a>(cpu: f32, failures: u32) -> NodeAlertInput<'a> {
    NodeAlertInput {
        host_id: "sg-1",
        name: "sg-db-primary",
        city: "新加坡",
        consecutive_failures: failures,
        cpu_percent: Some(cpu),
        mem_percent: Some(50.),
        disk_percent: Some(40.),
        rtt_ms: Some(45),
        offline_secs: 0,
    }
}

#[test]
fn cpu_high_rule_respects_duration_debounce_window() {
    let mut engine = AlertEngine::new();
    let rules = vec![AlertRule {
        id: "r-cpu".into(),
        kind: AlertRuleKind::CpuHigh,
        enabled: true,
        threshold: 90.,
        duration_secs: 30,
    }];
    let t0 = Instant::now();

    // 首次超阈值未满 30 秒，不应立即告警。
    let fired0 = engine.evaluate(&rules, &[sample_node(95., 0)], &[], t0);
    assert!(fired0.is_empty());
    assert!(engine.active_alerts().is_empty());

    // 20 秒仍未满窗口。
    let fired1 = engine.evaluate(
        &rules,
        &[sample_node(94., 0)],
        &[],
        t0 + Duration::from_secs(20),
    );
    assert!(fired1.is_empty());

    // 满 30 秒触发告警并记入事件流。
    let fired2 = engine.evaluate(
        &rules,
        &[sample_node(93., 0)],
        &[],
        t0 + Duration::from_secs(31),
    );
    assert_eq!(fired2.len(), 1);
    assert_eq!(engine.active_alerts().len(), 1);
    assert_eq!(engine.events().len(), 1);

    // 恢复正常后自动解除告警并追加恢复事件。
    let fired3 = engine.evaluate(
        &rules,
        &[sample_node(40., 0)],
        &[],
        t0 + Duration::from_secs(40),
    );
    assert!(fired3.is_empty());
    assert!(engine.active_alerts().is_empty());
    assert_eq!(engine.events().len(), 2);
}

#[test]
fn mute_toggle_marks_active_alert_muted_and_unmuted() {
    let mut engine = AlertEngine::new();
    let rules = vec![AlertRule {
        id: "r-offline".into(),
        kind: AlertRuleKind::Offline,
        enabled: true,
        threshold: 3.,
        duration_secs: 0,
    }];
    let t0 = Instant::now();
    let fired = engine.evaluate(&rules, &[sample_node(0., 3)], &[], t0);
    assert_eq!(fired.len(), 1);
    let id = fired[0].id.clone();

    assert!(engine.toggle_mute(&id, t0));
    assert!(engine.active_alerts()[0].muted);

    assert!(!engine.toggle_mute(&id, t0 + Duration::from_secs(10)));
    assert!(!engine.active_alerts()[0].muted);
}

#[test]
fn tls_expiry_rule_alerts_when_days_below_threshold() {
    let mut engine = AlertEngine::new();
    let rules = vec![AlertRule {
        id: "r-tls".into(),
        kind: AlertRuleKind::TlsExpiry,
        enabled: true,
        threshold: 21.,
        duration_secs: 0,
    }];
    let probe = NetProbeAlertInput {
        probe_id: "p1",
        name: "API",
        target: "https://example.com",
        cert_days_left: Some(12),
    };
    let fired = engine.evaluate(&rules, &[], &[probe], Instant::now());
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].rule_kind, AlertRuleKind::TlsExpiry);
}
