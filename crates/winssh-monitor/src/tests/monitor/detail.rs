    use super::*;

    const DOCKER_CID: &str =
        "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn sample_stat_line(pid: u32, comm: &str, state: char, ppid: u32, utime: u64, stime: u64) -> String {
        // 字段顺序遵循 Linux proc_pid_stat(5)：
        // 1:pid 2:(comm) 3:state 4:ppid 5:pgrp 6:session 7:tty 8:tpgid 9:flags
        // 10:minflt 11:cminflt 12:majflt 13:cmajflt 14:utime 15:stime 16:cutime
        // 17:cstime 18:priority 19:nice 20:threads 21:itrealvalue 22:starttime
        // 23:vsize 24:rss
        format!(
            "{pid} ({comm}) {state} {ppid} 100 100 0 -1 4194304 10 0 0 0 {utime} {stime} 0 0 20 -5 8 0 10000 104857600 16384"
        )
    }

    #[test]
    fn detail_script_includes_metadata_only_when_requested() {
        let light = detail_script(1420, false, false);
        assert!(light.contains("pid=1420"));
        assert!(!light.contains("sleep "), "无窗口采集不该阻塞等待");
        assert!(!light.contains("##meta"), "周期趋势刷新不该重复拉取静态元数据");
        assert!(!light.contains("docker inspect"), "周期趋势刷新不该调 docker inspect");
        assert!(light.contains("##cwd"), "工作目录可能随运行改变，轻量采集照常读");

        let full = detail_script(1420, true, true);
        assert!(full.contains("sleep 0.25"));
        assert!(full.contains("##meta"));
        assert!(full.contains("##cmdline"));
        assert!(full.contains("##cgroup"));
        assert!(full.contains("systemctl show"));
        assert!(full.contains("docker inspect"));
        assert!(full.contains("ss -H -tulpn"));
        assert!(full.trim_end().ends_with("echo '##end'"));
    }

    #[test]
    fn parses_missing_process_cleanly() {
        let out = "##missing\n##end\n";
        let probe = parse_detail(out).expect("已退出进程不该被当成解析错误");
        assert!(matches!(probe, ProcessDetailProbe::Missing));
    }

    #[test]
    fn rejects_incomplete_output_without_end_marker() {
        let out = "##hz\n100 4\n##uptime\n1000.0\n";
        assert!(parse_detail(out).is_err());
    }

    #[test]
    fn parses_stat_with_spaces_and_parentheses_in_comm() {
        // 内核线程或自定义线程名里可以带空格与括号（如 `Web Content (1)`）。
        let line = sample_stat_line(999, "Web Content (1)", 'R', 100, 250, 50);
        let stat = parse_proc_stat(&line).expect("含空格和括号的进程名应解析成功");
        assert_eq!(stat.pid, 999);
        assert_eq!(stat.comm, "Web Content (1)");
        assert_eq!(stat.state, 'R');
        assert_eq!(stat.ppid, 100);
        assert_eq!(stat.utime, 250);
        assert_eq!(stat.stime, 50);
        assert_eq!(stat.priority, 20);
        assert_eq!(stat.nice, -5);
        assert_eq!(stat.threads, 8);
        assert_eq!(stat.start_ticks, 10000);
        assert_eq!(stat.vsize_bytes, 104_857_600);
        assert_eq!(stat.rss_pages, 16_384);
    }

    #[test]
    fn parses_cmdline_preserving_spaces_within_arguments() {
        let raw = "/usr/bin/node\x1fserver.js\x1f--title\x1fHello World\x1f--port=8080\x1f\n";
        let args = parse_cmdline(raw);
        assert_eq!(
            args,
            vec![
                SharedString::from("/usr/bin/node"),
                SharedString::from("server.js"),
                SharedString::from("--title"),
                SharedString::from("Hello World"),
                SharedString::from("--port=8080"),
            ]
        );
        let cmdline = format_command_line(&args, "node");
        assert_eq!(
            cmdline,
            "/usr/bin/node server.js --title 'Hello World' --port=8080"
        );
    }

    #[test]
    fn empty_cmdline_formats_as_kernel_thread() {
        assert!(parse_cmdline("\n").is_empty());
        assert_eq!(format_command_line(&[], "kworker/0:1"), "[kworker/0:1]");
    }

    #[test]
    fn strips_deleted_suffix_and_computes_parent_dir() {
        let (path, deleted) = strip_deleted_suffix("/usr/sbin/nginx (deleted)");
        assert_eq!(path, "/usr/sbin/nginx");
        assert!(deleted);

        assert_eq!(parent_dir("/usr/sbin/nginx").as_deref(), Some("/usr/sbin"));
        assert_eq!(parent_dir("/init").as_deref(), Some("/"));
        assert_eq!(parent_dir("/"), None);
    }

    #[test]
    fn detects_docker_systemd_scope_and_skips_service_duplication() {
        let cg = format!("0::/system.slice/docker-{DOCKER_CID}.scope\n");
        let (path, container, service) = parse_cgroup(&cg);
        assert_eq!(
            path.as_deref(),
            Some(format!("/system.slice/docker-{DOCKER_CID}.scope").as_str())
        );
        let c = container.expect("应识别出 Docker 容器");
        assert_eq!(c.runtime, ContainerRuntime::Docker);
        assert_eq!(c.id, DOCKER_CID);
        assert_eq!(c.short_id, "a1b2c3d4e5f6");
        assert!(
            service.is_none(),
            "docker-<cid>.scope 已归入容器卡，不应重复识别为 systemd 服务"
        );
    }

    #[test]
    fn detects_kubernetes_containerd_pod_and_container() {
        let cg = format!(
            "0::/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod1234_5678_90ab.slice/cri-containerd-{DOCKER_CID}.scope\n"
        );
        let (_, container, service) = parse_cgroup(&cg);
        let c = container.expect("应识别出 Kubernetes containerd 容器");
        assert_eq!(c.runtime, ContainerRuntime::Containerd);
        assert_eq!(c.id, DOCKER_CID);
        assert_eq!(c.pod_uid.as_deref(), Some("1234-5678-90ab"));
        assert!(service.is_none());
    }

    #[test]
    fn detects_podman_and_lxc_containers() {
        let podman_cg = format!("0::/machine.slice/libpod-{DOCKER_CID}.scope/container\n");
        let (_, podman, _) = parse_cgroup(&podman_cg);
        let podman = podman.expect("应识别出 Podman 容器");
        assert_eq!(podman.runtime, ContainerRuntime::Podman);
        assert_eq!(podman.id, DOCKER_CID);

        let lxc_cg = "0::/lxc.payload.app-box/system.slice/nginx.service\n";
        let (_, lxc, svc) = parse_cgroup(lxc_cg);
        let lxc = lxc.expect("应识别出 LXC 容器");
        assert_eq!(lxc.runtime, ContainerRuntime::Lxc);
        assert_eq!(lxc.name.as_deref(), Some("app-box"));
        assert_eq!(svc.expect("容器内 systemd 服务也应识别").unit, "nginx.service");
    }

    #[test]
    fn detects_system_and_user_systemd_services() {
        let sys_cg = "0::/system.slice/system-postgresql.slice/postgresql@16-main.service\n";
        let (_, container, svc) = parse_cgroup(sys_cg);
        assert!(container.is_none());
        let svc = svc.expect("应识别出系统级 systemd 服务");
        assert_eq!(svc.unit, "postgresql@16-main.service");
        assert_eq!(svc.slice.as_deref(), Some("system-postgresql.slice"));
        assert!(!svc.user_unit);

        let user_cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/my-worker.service\n";
        let (_, _, user_svc) = parse_cgroup(user_cg);
        let user_svc = user_svc.expect("应识别出用户级 systemd 服务");
        assert_eq!(user_svc.unit, "my-worker.service");
        assert_eq!(user_svc.slice.as_deref(), Some("app.slice"));
        assert!(user_svc.user_unit);
    }

    #[test]
    fn parses_full_detail_and_merges_systemd_and_docker_metadata() {
        let stat1 = sample_stat_line(1420, "nginx", 'S', 1, 500, 100);
        let stat2 = sample_stat_line(1420, "nginx", 'R', 1, 515, 110);
        let stdout = format!(
            concat!(
                "##hz\n100 4\n",
                "##window\n1000.00 1000.25\n",
                "##uptime\n1000.25 3000.00\n",
                "##btime\n1700000000\n",
                "##memtotal\n16384000\n",
                "##stat\n{stat1}\n@@\n{stat2}\n",
                "##status\n",
                "Name:\tnginx\n",
                "Uid:\t33\t33\t33\t33\n",
                "Gid:\t33\t33\t33\t33\n",
                "VmSize:\t204800 kB\n",
                "VmRSS:\t65536 kB\n",
                "VmSwap:\t1024 kB\n",
                "RssAnon:\t40000 kB\n",
                "RssFile:\t24000 kB\n",
                "RssShmem:\t1536 kB\n",
                "##io\n",
                "rchar: 100000\n",
                "wchar: 50000\n",
                "read_bytes: 40960\n",
                "write_bytes: 81920\n",
                "##fd\n42\n",
                "##cwd\nok:/var/www/app\n",
                "##meta\n1\n",
                "##exe\nok:/usr/sbin/nginx (deleted)\n",
                "##root\nok:/\n",
                "##cmdline\n/usr/sbin/nginx\x1f-g\x1fdaemon off;\x1f\n",
                "##limits\nMax open files            65535                65535                files\n",
                "##user\nwww-data www-data\n",
                "##parent\n1\tsystemd\n",
                "##cgroup\n0::/system.slice/nginx.service\n",
                "##containerenv\n",
                "##systemd\n",
                "Id=nginx.service\n",
                "Description=A high performance web server\n",
                "ActiveState=active\n",
                "SubState=running\n",
                "LoadState=loaded\n",
                "UnitFileState=enabled\n",
                "FragmentPath=/lib/systemd/system/nginx.service\n",
                "MainPID=1420\n",
                "##container\ndocker\t{cid}\t/web-proxy\tnginx:1.27-alpine\trunning\tprod-edge\tproxy\t/etc/nginx\n",
                "##ports\n",
                "tcp   LISTEN 0      511    0.0.0.0:80   0.0.0.0:*   users:((\"nginx\",pid=1420,fd=6))\n",
                "tcp   LISTEN 0      511    [::]:443     [::]:*      users:((\"nginx\",pid=1420,fd=7))\n",
                "##end\n",
            ),
            stat1 = stat1,
            stat2 = stat2,
            cid = DOCKER_CID,
        );

        let probe = parse_detail(&stdout).expect("完整详情输出应解析成功");
        let mut collector = ProcessDetailCollector::new("fallback", "nginx", 0., Vec::new());
        let ProcessDetailUpdate::Alive(detail) = collector.ingest(probe) else {
            panic!("进程应处于存活状态");
        };

        assert_eq!(detail.pid, 1420);
        assert_eq!(detail.ppid, 1);
        assert_eq!(detail.parent_name.as_deref(), Some("systemd"));
        assert_eq!(detail.user, "www-data");
        assert_eq!(detail.group.as_deref(), Some("www-data"));
        assert_eq!(detail.uid, Some(33));
        assert_eq!(detail.state, ProcessState::Running);
        // 0.25s 窗口内 utime+stime 涨了 25 ticks（hz=100）→ 100.0%
        assert_eq!(detail.cpu_percent, 100.0);
        assert_eq!(detail.memory.rss_kb, 65536);
        assert_eq!(detail.memory.swap_kb, 1024);
        assert_eq!(detail.open_fds, Some(42));
        assert_eq!(detail.fd_soft_limit.as_deref(), Some("65535"));
        assert!(detail.exe_deleted);
        assert_eq!(detail.exe.as_str(), Some("/usr/sbin/nginx"));
        assert_eq!(detail.cwd.as_str(), Some("/var/www/app"));
        assert_eq!(detail.args.len(), 3);
        assert_eq!(detail.command_line, "/usr/sbin/nginx -g 'daemon off;'");
        assert_eq!(detail.listening_ports.len(), 2);
        assert_eq!(detail.listening_ports[0].protocol, "TCP");
        assert_eq!(detail.listening_ports[0].local_address, "0.0.0.0:80");

        let svc = detail.service.as_ref().expect("应含 systemd 服务详情");
        assert_eq!(svc.unit, "nginx.service");
        assert_eq!(svc.active_state.as_deref(), Some("active"));
        assert_eq!(svc.sub_state.as_deref(), Some("running"));
        assert_eq!(svc.enabled_state.as_deref(), Some("enabled"));
        assert_eq!(svc.fragment_path.as_deref(), Some("/lib/systemd/system/nginx.service"));
        assert_eq!(svc.main_pid, Some(1420));

        let c = detail.container.as_ref().expect("应含容器详情");
        assert_eq!(c.runtime, ContainerRuntime::Docker);
        assert_eq!(c.name.as_deref(), Some("web-proxy"));
        assert_eq!(c.image.as_deref(), Some("nginx:1.27-alpine"));
        assert_eq!(c.compose_project.as_deref(), Some("prod-edge"));
        assert_eq!(c.compose_service.as_deref(), Some("proxy"));
        assert_eq!(c.working_dir.as_deref(), Some("/etc/nginx"));

        let dirs = detail.related_directories();
        assert_eq!(dirs.len(), 3, "根目录为 / 时不重复展示 RootDir");
        assert_eq!(dirs[0].kind, RelatedDirectoryKind::WorkingDir);
        assert_eq!(dirs[0].path, "/var/www/app");
        assert_eq!(dirs[1].kind, RelatedDirectoryKind::ExecutableDir);
        assert_eq!(dirs[1].path, "/usr/sbin");
        assert_eq!(dirs[2].kind, RelatedDirectoryKind::ServiceUnitDir);
        assert_eq!(dirs[2].path, "/lib/systemd/system");
    }

    #[test]
    fn collector_retains_metadata_and_computes_deltas_on_light_polls() {
        let seeded = vec![ProcessTrendPoint {
            cpu_percent: 5.0,
            mem_percent: 1.0,
            rss_kb: 10240,
            io_read_kbps: None,
            io_write_kbps: None,
        }];
        let mut collector = ProcessDetailCollector::new("root", "worker", 5.0, seeded);

        // 第 1 次：含元数据、无采样窗口 → 沿用 seeded CPU，缓存元数据。
        let first = format!(
            concat!(
                "##hz\n100 4\n##window\n500.00 500.00\n##uptime\n500.00 900.00\n",
                "##memtotal\n1000000\n##stat\n{stat}\n@@\n\n",
                "##status\nName:\tworker\nVmRSS:\t20000 kB\n",
                "##io\nread_bytes: 10240\nwrite_bytes: 20480\n",
                "##cwd\nok:/opt/worker\n",
                "##meta\n1\n##exe\nok:/opt/worker/bin/worker\n##root\nok:/\n",
                "##cmdline\n/opt/worker/bin/worker\x1f--serve\x1f\n",
                "##user\napp app\n##cgroup\n0::/system.slice/worker.service\n",
                "##end\n"
            ),
            stat = sample_stat_line(77, "worker", 'S', 1, 100, 0),
        );
        let ProcessDetailUpdate::Alive(d1) =
            collector.ingest(parse_detail(&first).unwrap())
        else {
            panic!("expected alive");
        };
        assert_eq!(d1.cpu_percent, 5.0);
        assert_eq!(d1.trend.len(), 2);
        assert!(!collector.needs_metadata());

        // 第 2 次：轻量轮询（无 ##meta）间隔 2 秒，utime +100 ticks → 50.0% CPU；
        // read_bytes +20480（10 KB/s），write_bytes +40960（20 KB/s）。
        let second = format!(
            concat!(
                "##hz\n100 4\n##window\n502.00 502.00\n##uptime\n502.00 902.00\n",
                "##memtotal\n1000000\n##stat\n{stat}\n@@\n\n",
                "##status\nName:\tworker\nVmRSS:\t24000 kB\n",
                "##io\nread_bytes: 30720\nwrite_bytes: 61440\n",
                "##cwd\nok:/opt/worker/run\n",
                "##end\n"
            ),
            stat = sample_stat_line(77, "worker", 'R', 1, 200, 0),
        );
        let ProcessDetailUpdate::Alive(d2) =
            collector.ingest(parse_detail(&second).unwrap())
        else {
            panic!("expected alive");
        };
        assert_eq!(d2.cpu_percent, 50.0);
        assert_eq!(d2.io_read_kbps, Some(10.0));
        assert_eq!(d2.io_write_kbps, Some(20.0));
        assert_eq!(d2.cwd.as_str(), Some("/opt/worker/run"), "工作目录应实时更新");
        assert_eq!(d2.exe.as_str(), Some("/opt/worker/bin/worker"), "静态元数据应保留");
        assert_eq!(d2.args.len(), 2, "启动参数应保留");
        assert_eq!(d2.service.as_ref().map(|s| s.unit.as_str()), Some("worker.service"));
        assert_eq!(d2.trend.len(), 3);
    }

    #[test]
    fn permission_denied_paths_are_distinguished_from_unavailable() {
        let out = format!(
            concat!(
                "##hz\n100 4\n##window\n100.0 100.0\n##uptime\n100.0 100.0\n",
                "##memtotal\n1000000\n##stat\n{stat}\n@@\n\n",
                "##cwd\ndenied\n##meta\n1\n##exe\ndenied\n##root\n\n##end\n"
            ),
            stat = sample_stat_line(1, "systemd", 'S', 0, 10, 10),
        );
        let ProcessDetailProbe::Alive(sample) = parse_detail(&out).unwrap() else {
            panic!("expected alive");
        };
        assert_eq!(sample.cwd, PathRead::PermissionDenied);
        assert_eq!(sample.exe, PathRead::PermissionDenied);
        assert_eq!(sample.root, PathRead::Unavailable);
    }
