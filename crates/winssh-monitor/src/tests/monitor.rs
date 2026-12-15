    use super::*;

    fn empty_telemetry() -> MonitorTelemetry {
        MonitorTelemetry {
            cpu_percent: 0.,
            cpu_per_core: Vec::new(),
            cpu_history: Vec::new(),
            memory_history: Vec::new(),
            memory_used_gb: 1.,
            memory_total_gb: 0.,
            disk_used_gb: 1.,
            disk_total_gb: 0.,
            net_in_kbps: 0.,
            net_out_kbps: 0.,
            uptime: "—".into(),
            load_avg: [0.; 3],
            latency_ms: 0,
            latency_history: Vec::new(),
            processes: Vec::new(),
            process_total: None,
        }
    }

    #[test]
    fn percentages_guard_against_a_zero_total() {
        let telemetry = empty_telemetry();
        assert_eq!(telemetry.memory_percent(), 0.);
        assert_eq!(telemetry.disk_percent(), 0.);
    }

    #[test]
    fn latency_summary_computes_min_rounded_avg_and_max() {
        let mut telemetry = empty_telemetry();
        telemetry.latency_ms = 45;
        telemetry.latency_history = vec![10, 21, 45];
        // (10 + 21 + 45) / 3 = 76 / 3 = 25.33 → 四舍五入为 25。
        assert_eq!(telemetry.latency_summary(), (10, 25, 45));

        telemetry.latency_history = vec![10, 22, 45];
        // (10 + 22 + 45) / 3 = 77 / 3 = 25.67 → 四舍五入为 26。
        assert_eq!(telemetry.latency_summary(), (10, 26, 45));
    }

    #[test]
    fn latency_summary_falls_back_to_current_when_history_is_empty() {
        let mut telemetry = empty_telemetry();
        telemetry.latency_ms = 826;
        assert_eq!(telemetry.latency_summary(), (826, 826, 826));
    }

    #[test]
    fn latency_summary_does_not_overflow_on_large_values() {
        let mut telemetry = empty_telemetry();
        telemetry.latency_history = vec![u32::MAX, u32::MAX];
        assert_eq!(telemetry.latency_summary(), (u32::MAX, u32::MAX, u32::MAX));
    }
