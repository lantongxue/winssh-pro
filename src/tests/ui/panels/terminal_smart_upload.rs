    use super::*;

    #[test]
    fn speed_meter_throttles_ui_updates_and_estimates_bytes_per_sec() {
        let start = Instant::now();
        let mut meter = SpeedMeter::new(start);

        // 首次采样即刻触发刷新（避免刚开始上传时浮条停在 0）。
        assert!(meter.sample(16 * 1024, start));
        // 80ms 内重复采样会被节流。
        assert!(!meter.sample(32 * 1024, start + Duration::from_millis(20)));
        // 超过 80ms 放行一次刷新。
        assert!(meter.sample(64 * 1024, start + Duration::from_millis(90)));
        // 经过 500ms 窗口后算出合理速率（512 KiB / 0.5s ≈ 1 MiB/s）。
        assert!(meter.sample(512 * 1024, start + Duration::from_millis(500)));
        assert!(
            meter.bytes_per_sec > 900_000 && meter.bytes_per_sec < 1_200_000,
            "估算速率应接近 1 MiB/s，实际 {}",
            meter.bytes_per_sec
        );
    }

    #[test]
    fn format_upload_outcome_covers_single_batch_partial_and_failed_cases() {
        assert_eq!(format_upload_outcome(&[], &[], "/tmp"), None);

        let single = format_upload_outcome(&["app.conf".to_owned()], &[], "/etc/nginx").unwrap();
        assert!(single.contains("app.conf"));
        assert!(single.contains("/etc/nginx"));

        let batch = format_upload_outcome(
            &["a.txt".to_owned(), "b.txt".to_owned()],
            &[],
            "/var/www",
        )
        .unwrap();
        assert!(batch.contains('2'));
        assert!(batch.contains("/var/www"));

        let partial = format_upload_outcome(
            &["a.txt".to_owned()],
            &[("b.txt".to_owned(), "permission denied".to_owned())],
            "/var/www",
        )
        .unwrap();
        assert!(partial.contains("/var/www"));
        assert!(partial.contains("b.txt: permission denied"));

        let failed = format_upload_outcome(
            &[],
            &[("secret.key".to_owned(), "disk full".to_owned())],
            "/tmp",
        )
        .unwrap();
        assert!(failed.contains("secret.key: disk full"));
    }
