    use std::cell::RefCell;

    use super::*;
    use crate::monitor::{ProcessIoInfo, ProcessMemoryInfo, ProcessPort};

    fn test_service() -> MonitorService {
        // 测试里仅用于构造抽屉并手工灌入详情快照，不走真实网络；WSL 句柄本身零 I/O。
        MonitorService::wsl("test-distro")
    }

    fn noop_actions(opened_dirs: Rc<RefCell<Vec<SharedString>>>) -> ProcessDetailActions {
        ProcessDetailActions {
            on_open_directory: Rc::new(move |dir, _, _| {
                opened_dirs.borrow_mut().push(dir);
            }),
            on_run_command: Rc::new(|_, _, _| {}),
            on_open_docker: Some(Rc::new(|_, _, _| {})),
            on_process_killed: Rc::new(|_, _| {}),
        }
    }

    fn rich_detail() -> ProcessDetail {
        ProcessDetail {
            pid: 1420,
            ppid: 1,
            parent_name: Some("systemd".into()),
            name: "nginx".into(),
            state: ProcessState::Running,
            user: "www-data".into(),
            group: Some("www-data".into()),
            uid: Some(33),
            gid: Some(33),
            args: vec![
                "/usr/sbin/nginx".into(),
                "-g".into(),
                "daemon off;".into(),
                "--prefix=/etc/nginx".into(),
            ],
            command_line: "/usr/sbin/nginx -g 'daemon off;' --prefix=/etc/nginx".into(),
            cwd: PathRead::Available("/var/www/app".into()),
            exe: PathRead::Available("/usr/sbin/nginx".into()),
            exe_deleted: true,
            root: PathRead::Available("/srv/chroot".into()),
            threads: 8,
            nice: 0,
            priority: 20,
            open_fds: Some(128),
            fd_soft_limit: Some("65535".into()),
            fd_hard_limit: Some("65535".into()),
            elapsed_secs: Some(90_061.),
            start_epoch_secs: Some(1_700_000_000),
            total_cpu_secs: 252.4,
            cpu_percent: 18.6,
            mem_percent: 4.2,
            memory: ProcessMemoryInfo {
                rss_kb: 262_144,
                vmsize_kb: 1_048_576,
                swap_kb: 1024,
                rss_anon_kb: Some(200_000),
                rss_file_kb: Some(60_000),
                rss_shmem_kb: Some(2144),
                system_total_kb: 8_388_608,
            },
            io: Some(ProcessIoInfo {
                read_bytes: 50_000_000,
                write_bytes: 12_000_000,
                rchar: 80_000_000,
                wchar: 20_000_000,
            }),
            io_read_kbps: Some(42.5),
            io_write_kbps: Some(11.2),
            container: Some(ProcessContainerInfo {
                runtime: ContainerRuntime::Docker,
                id: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90".into(),
                short_id: "a1b2c3d4e5f6".into(),
                name: Some("web-proxy".into()),
                image: Some("nginx:1.27-alpine".into()),
                status: Some("running".into()),
                compose_project: Some("prod".into()),
                compose_service: Some("gateway".into()),
                working_dir: Some("/etc/nginx".into()),
                pod_uid: None,
            }),
            service: Some(ProcessServiceInfo {
                unit: "nginx.service".into(),
                slice: Some("system.slice".into()),
                user_unit: false,
                description: Some("A high performance web server".into()),
                active_state: Some("active".into()),
                sub_state: Some("running".into()),
                enabled_state: Some("enabled".into()),
                fragment_path: Some("/lib/systemd/system/nginx.service".into()),
                main_pid: Some(1400),
            }),
            cgroup_path: Some("/system.slice/nginx.service".into()),
            inside_container_host: false,
            listening_ports: vec![
                ProcessPort {
                    protocol: "TCP".into(),
                    local_address: "0.0.0.0:80".into(),
                },
                ProcessPort {
                    protocol: "TCP".into(),
                    local_address: "[::]:443".into(),
                },
            ],
            trend: (0..20)
                .map(|i| ProcessTrendPoint {
                    cpu_percent: 5. + i as f32 * 0.7,
                    mem_percent: 3.5 + i as f32 * 0.05,
                    rss_kb: 240_000 + i * 1024,
                    io_read_kbps: Some(10.),
                    io_write_kbps: Some(4.),
                })
                .collect(),
        }
    }

    #[test]
    fn short_command_name_extracts_binary_basename() {
        assert_eq!(short_command_name("/usr/sbin/nginx -g 'daemon off;'"), "nginx");
        assert_eq!(short_command_name("postgres: writer"), "postgres:");
        assert_eq!(short_command_name("[kworker/0:1]"), "[kworker/0:1]");
    }

    #[test]
    fn trend_chart_points_pads_single_sample_into_baseline() {
        assert!(trend_chart_points(&[]).is_empty());

        let single = [ProcessTrendPoint {
            cpu_percent: 0.0,
            mem_percent: 1.5,
            rss_kb: 16384,
            io_read_kbps: None,
            io_write_kbps: None,
        }];
        let padded = trend_chart_points(&single);
        assert_eq!(padded.len(), 2, "单个点应补成两点水平基线以便 AreaChart 画出曲线");
        assert_eq!(padded[0].rss_kb, 16384);
        assert_eq!(padded[1].rss_kb, 16384);
    }

    /// 进程详情抽屉在各种数据形状（完整容器+服务+趋势 / 单点+无权限+内核线程 / 已退出+报错）
    /// 下都能正常渲染不 panic，且快速打开目录回调能收到目标路径。
    #[gpui_kit::test]
    fn renders_full_and_edge_case_states_without_panicking(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::Root;

        cx.update(gpui_kit::init);
        let opened_dirs = Rc::new(RefCell::new(Vec::new()));
        let opened_clone = opened_dirs.clone();

        struct Harness {
            drawer: Entity<ProcessDetailDrawer>,
            footer: Entity<ProcessDetailFooter>,
        }
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .w(px(580.))
                    .h(px(800.))
                    .child(self.drawer.clone())
                    .child(self.footer.clone())
            }
        }

        let (root, cx) = cx.add_window_view(|window, cx| {
            let item = ProcessItem {
                pid: 1420,
                user: "www-data".into(),
                cpu: 18.6,
                mem: 4.2,
                rss_kb: 262_144,
                command: "/usr/sbin/nginx -g 'daemon off;'".into(),
                state: "R".into(),
            };
            let drawer = cx.new(|cx| {
                let mut d = ProcessDetailDrawer::new(
                    test_service(),
                    ProcessSeed::from(&item),
                    noop_actions(opened_clone),
                    cx,
                );
                // 停掉真实后台轮询，用可控的详情快照测渲染路径。
                d.stop();
                d.detail = Some(rich_detail());
                d.samples_collected = 5;
                d
            });
            let footer = cx.new(|cx| ProcessDetailFooter::new(drawer.clone(), cx));
            Root::new(cx.new(|_| Harness { drawer, footer }), window, cx)
        });

        let drawer = root.read_with(cx, |root, cx| {
            root.view()
                .clone()
                .downcast::<Harness>()
                .expect("harness")
                .read(cx)
                .drawer
                .clone()
        });

        // 1. 完整态：双趋势图 + Docker 容器 + systemd 服务 + 快捷目录 + 结构化参数 + 监听端口。
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 2. 边界态：单点 0% 趋势 + 权限不足路径 + 内核线程（空参数）+ 独立主机进程。
        drawer.update(cx, |d, cx| {
            let mut edge = rich_detail();
            edge.cpu_percent = 0.0;
            edge.args.clear();
            edge.command_line = "[kworker/0:1]".into();
            edge.cwd = PathRead::PermissionDenied;
            edge.exe = PathRead::Unavailable;
            edge.root = PathRead::Unavailable;
            edge.container = None;
            edge.service = None;
            edge.io = None;
            edge.open_fds = None;
            edge.listening_ports.clear();
            edge.trend = vec![ProcessTrendPoint {
                cpu_percent: 0.0,
                mem_percent: 0.0,
                rss_kb: 0,
                io_read_kbps: None,
                io_write_kbps: None,
            }];
            d.detail = Some(edge);
            d.exited = true;
            d.error = Some("connection reset".into());
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 3. 验证打开目录动作把路径完整送达宿主回调。
        cx.update(|window, cx| {
            drawer.update(cx, |this, cx| {
                this.open_directory("/var/www/app".into(), window, cx);
            });
        });
        assert_eq!(opened_dirs.borrow().as_slice(), &[SharedString::from("/var/www/app")]);
    }
