
use super::*;
use crate::{ThinkingEffort, ThinkingSwitch, TransferOutcome};

/// 审核门的三种裁决。rig 0.43 起"跳过"和"停止"都是 `DispatchAction::Deny`，
/// 只靠报告的 kind 分：`Cancelled` 是停止（整场收口），别的都是跳过（原因
/// 当工具结果回给模型）。审核门从不改参数，见到 `Patch` 就是写错了。
#[derive(Debug, PartialEq)]
enum Verdict {
    Run,
    Skip,
    Stop,
}

fn verdict(action: DispatchAction) -> Verdict {
    match action {
        DispatchAction::Proceed => Verdict::Run,
        DispatchAction::Deny(report) if report.kind == rig_core::ErrorKind::Cancelled => {
            Verdict::Stop
        }
        DispatchAction::Deny(_) => Verdict::Skip,
        other => panic!("审核门不该改参数：{other:?}"),
    }
}

/// 一条挂在假 sshd 上的会话，名字随便起。
async fn target(name: &str) -> (SessionTarget, winssh_ssh::exec::fake::Seen) {
    let (handle, seen) = winssh_ssh::exec::fake::connect("total 0\n", "", true).await;
    (
        SessionTarget {
            id: name.into(),
            name: name.into(),
            login: "root@10.0.0.1".into(),
            platform: "Ubuntu".into(),
            handle,
            sftp: SftpLaunch::Subsystem,
        },
        seen,
    )
}

fn pool_with(targets: Vec<SessionTarget>) -> HostPool {
    let pool = HostPool::default();
    let available: Vec<HostSummary> = targets.iter().map(SessionTarget::summary).collect();
    pool.set_available(available);
    pool.set_bound(targets);
    pool
}

fn approve_once() -> ApprovalDecision {
    ApprovalDecision::Approve {
        approve_all_for_run: false,
    }
}

fn approve_all() -> ApprovalDecision {
    ApprovalDecision::Approve {
        approve_all_for_run: true,
    }
}

/// 工具端到端：命令要一字不差地进远端 `/bin/sh` 的标准输入，输出与
/// 退出码收回来，同时给界面报一条 `Command` 事件。用的是进程内那台
/// 假 sshd（[`winssh_ssh::exec::fake`]），不碰网络。
#[test]
fn run_remote_command_reaches_the_remote_shell_and_reports_back() {
    winssh_db::runtime().block_on(async {
        let (target, seen) = target("web-01").await;
        let (tx, mut rx) = mpsc::unbounded();
        let pool = pool_with(vec![target]);
        let tool = RunRemoteCommand { pool, events: tx };

        let payload = tool
            .call(
                &mut ToolContext::new(),
                RunRemoteCommandArgs {
                    command: "ls -la /tmp".into(),
                    host: None,
                    hosts: None,
                    timeout_secs: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(
            seen.command(),
            "/bin/sh",
            "命令要交给 /bin/sh 而非登录 shell"
        );
        assert_eq!(seen.script(), "ls -la /tmp", "脚本一字不差进 stdin");
        assert_eq!(payload["stdout"], "total 0\n");
        assert_eq!(payload["exit_status"], 0);

        let Some(AgentEvent::Command {
            session,
            command,
            output,
            ok,
        }) = rx.next().await
        else {
            panic!("该有一条 Command 事件");
        };
        assert_eq!(session, "web-01");
        assert_eq!(command, "ls -la /tmp");
        assert_eq!(output, "total 0\n");
        assert!(ok);
    });
}

/// 眼下没有绑定主机时不该 panic 也不该抛错：模型要在 `error` 字段里
/// 读到原因，才知道去调 `select_hosts` 或让用户先连一台。
#[test]
fn no_open_session_reports_why_instead_of_failing() {
    winssh_db::runtime().block_on(async {
        let (tx, _rx) = mpsc::unbounded();
        let tool = RunRemoteCommand {
            pool: HostPool::default(),
            events: tx,
        };

        let payload = tool
            .call(
                &mut ToolContext::new(),
                RunRemoteCommandArgs {
                    command: "uptime".into(),
                    host: None,
                    hosts: None,
                    timeout_secs: None,
                },
            )
            .await
            .unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(error.contains("NOT executed"), "错误里要说清没跑：{error}");
    });
}

/// 多主机批量执行：绑定 web-01 与 db-02 两台，单次 `hosts: ["web-01", "db-02"]`
/// 并发落到两台机器上并各自报出一条 Command 事件；未绑定但已打开的机器必须被拦住。
#[test]
fn run_remote_command_targets_multiple_bound_hosts_and_blocks_unbound() {
    winssh_db::runtime().block_on(async {
        let (web, web_seen) = target("web-01").await;
        let (db, db_seen) = target("db-02").await;
        let (staging, _) = target("staging-01").await;
        let (tx, mut rx) = mpsc::unbounded();
        let pool = HostPool::default();
        pool.set_available(vec![web.summary(), db.summary(), staging.summary()]);
        pool.set_bound(vec![web, db]);
        let tool = RunRemoteCommand {
            pool: pool.clone(),
            events: tx,
        };

        // 批量执行两台绑定主机
        let payload = tool
            .call(
                &mut ToolContext::new(),
                RunRemoteCommandArgs {
                    command: "uptime".into(),
                    host: None,
                    hosts: Some(vec!["web-01".into(), "db-02".into()]),
                    timeout_secs: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(payload["results"].as_array().unwrap().len(), 2);
        assert_eq!(web_seen.script(), "uptime");
        assert_eq!(db_seen.script(), "uptime");

        let mut seen_hosts = Vec::new();
        for _ in 0..2 {
            let Some(AgentEvent::Command { session, .. }) = rx.next().await else {
                panic!("每台主机都该报一条 Command 事件");
            };
            seen_hosts.push(session);
        }
        seen_hosts.sort();
        assert_eq!(
            seen_hosts,
            vec![SharedString::from("db-02"), "web-01".into()]
        );

        // 尝试访问未绑定但已打开的主机：拦截并指引模型调 `host_connection_ask`
        let err_payload = tool
            .call(
                &mut ToolContext::new(),
                RunRemoteCommandArgs {
                    command: "df -h".into(),
                    host: Some("staging-01".into()),
                    hosts: None,
                    timeout_secs: None,
                },
            )
            .await
            .unwrap();
        assert!(
            err_payload["error"]
                .as_str()
                .unwrap()
                .contains("host_connection_ask"),
            "未绑定但已打开的主机应提示调 host_connection_ask：{err_payload}"
        );

        // 尝试访问已保存但尚未连接的主机：同样拦截并指引调 `host_connection_ask`
        pool.set_catalog(vec![CatalogHost {
            id: "prod-db".into(),
            name: "prod-db".into(),
            group: "生产库".into(),
            login: "root@10.0.2.21".into(),
            platform: "Debian 12".into(),
            tags: vec!["mysql".into()],
        }]);
        let saved_err = tool
            .call(
                &mut ToolContext::new(),
                RunRemoteCommandArgs {
                    command: "df -h".into(),
                    host: Some("prod-db".into()),
                    hosts: None,
                    timeout_secs: None,
                },
            )
            .await
            .unwrap();
        assert!(
            saved_err["error"]
                .as_str()
                .unwrap()
                .contains("host_connection_ask"),
            "未连接的已保存主机应提示调 host_connection_ask：{saved_err}"
        );
    });
}

/// 系统提示词里写着本对话绑定的在线/离线主机、窗口里其他已打开会话，以及已保存未连接主机。
#[test]
fn the_preamble_names_the_current_session() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let (db, _) = target("db-02").await;
        let pool = HostPool::default();
        pool.set_bound(vec![web.clone()]);
        pool.set_offline_bound(vec![BoundHost::new("legacy-01", "legacy-01")]);
        pool.set_available(vec![web.summary(), db.summary()]);
        pool.set_catalog(vec![CatalogHost {
            id: "prod-db".into(),
            name: "prod-db".into(),
            group: "生产集群".into(),
            login: "root@10.0.2.21".into(),
            platform: "Debian".into(),
            tags: vec!["prod".into()],
        }]);
        let text = preamble(&pool);
        assert!(text.contains("web-01"), "提示词里该写着已绑定主机：{text}");
        assert!(
            text.contains("legacy-01"),
            "提示词里该写着离线已绑主机：{text}"
        );
        assert!(
            text.contains("db-02"),
            "提示词里该列着其他已打开会话：{text}"
        );
        assert!(
            text.contains("prod-db"),
            "提示词里该列着未连接已保存主机：{text}"
        );
        assert!(!text.contains("{bound_hosts}"), "占位符没替掉");
        assert!(!text.contains("{offline_bound_hosts}"), "占位符没替掉");
        assert!(!text.contains("{available_hosts}"), "占位符没替掉");
        assert!(!text.contains("{saved_hosts}"), "占位符没替掉");
        assert!(preamble(&HostPool::default()).contains(NO_BOUND_HOSTS));
    });
}

/// 系统提示词带上本机系统与此刻的本机时间。
#[test]
fn the_preamble_carries_the_local_clock_and_os() {
    let text = preamble(&HostPool::default());
    assert!(text.contains(local_os()), "提示词里该写着本机系统：{text}");
    assert!(
        !text.contains("{local_os}") && !text.contains("{local_time}"),
        "占位符没替掉：{text}"
    );
    let clock =
        regex::Regex::new(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [+-]\d{2}:\d{2} \(\w+\)").unwrap();
    assert!(clock.is_match(&text), "提示词里该写着本机时间：{text}");
}

/// 一道新的审核门。
fn new_gate(events: mpsc::UnboundedSender<AgentEvent>, pool: HostPool, cancelled: bool) -> Gate {
    Gate {
        events,
        pool,
        cancel: Arc::new(AtomicBool::new(cancelled)),
        first_delta: Mutex::new(None),
        approved_commands: Mutex::new(HashSet::new()),
    }
}

/// 把进程里那份配置拨到某个执行模式。
fn set_auto(auto: bool) {
    crate::config::set_global(crate::AssistantConfig {
        auto_execute: auto,
        ..Default::default()
    });
}

/// 审核门：批准放行、拒绝换成 Skip、自动执行直接放行、按了停止就 Stop、
/// 批量「全部批准」自动放行同命令在其余已绑定主机上的调用。
#[test]
fn the_gate_translates_decisions_into_actions() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        const ARGS: &str = r#"{"command":"rm -rf /tmp/x"}"#;

        let (web, _) = target("web-01").await;
        let (db, _) = target("db-02").await;
        let single = || pool_with(vec![web.clone()]);

        // 没有绑定主机：不发审核事件，直接回一句给模型。
        set_auto(false);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        assert_eq!(verdict(gate.review(ARGS).await), Verdict::Skip);
        assert!(rx.try_recv().is_err(), "没有绑定主机时不该惊动用户");

        // 自动执行：不送审，直接放行。
        set_auto(true);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, single(), false);
        assert_eq!(verdict(gate.review(ARGS).await), Verdict::Run);
        assert!(rx.try_recv().is_err(), "自动执行不该发审核事件");

        // 手动确认：批准 → Run，拒绝 → Skip。
        set_auto(false);
        for (decision, want_run) in [(approve_once(), true), (ApprovalDecision::Deny, false)] {
            let (tx, mut rx) = mpsc::unbounded();
            let gate = new_gate(tx, single(), false);
            let decide = async {
                let Some(AgentEvent::Approval(request)) = rx.next().await else {
                    panic!("该有一条审核事件");
                };
                assert_eq!(request.proposal, Proposal::Command("rm -rf /tmp/x".into()));
                assert_eq!(request.sessions, vec![SharedString::from("web-01")]);
                _ = request.respond.send(decision);
            };
            let (action, ()) = futures::join!(gate.review(ARGS), decide);
            match verdict(action) {
                Verdict::Run => assert!(want_run, "拒绝之后不该放行"),
                Verdict::Skip => assert!(!want_run, "批准之后不该跳过"),
                other => panic!("不该是 {other:?}"),
            }
        }

        // 卡片还挂着的时候用户把这台主机解绑了：批准不作数。
        let (tx, mut rx) = mpsc::unbounded();
        let pool = single();
        let gate = new_gate(tx, pool.clone(), false);
        let decide = async {
            let Some(AgentEvent::Approval(request)) = rx.next().await else {
                panic!("该有一条审核事件");
            };
            pool.set_bound(vec![db.clone()]);
            _ = request.respond.send(approve_once());
        };
        let (action, ()) = futures::join!(gate.review(ARGS), decide);
        assert_eq!(verdict(action), Verdict::Skip, "解绑之后那次批准不该还算数");

        // 多主机「全部批准（N 台）」：点一次 approve_all，后续对另一台主机跑同一条命令直接放行。
        let (tx, mut rx) = mpsc::unbounded();
        let multi = pool_with(vec![web.clone(), db.clone()]);
        let gate = new_gate(tx, multi, false);
        let args_web = r#"{"command":"df -h","host":"web-01"}"#;
        let args_db = r#"{"command":"df -h","host":"db-02"}"#;
        let decide = async {
            let Some(AgentEvent::Approval(request)) = rx.next().await else {
                panic!("第一台该送审");
            };
            assert_eq!(request.sessions, vec![SharedString::from("web-01")]);
            _ = request.respond.send(approve_all());
        };
        let (action1, ()) = futures::join!(gate.review(args_web), decide);
        assert_eq!(verdict(action1), Verdict::Run);
        assert_eq!(verdict(gate.review(args_db).await), Verdict::Run);
        assert!(rx.try_recv().is_err(), "全部批准后同命令不应再弹窗");

        // 停止按钮压倒一切。
        set_auto(true);
        let (tx, _rx) = mpsc::unbounded();
        let gate = new_gate(tx, single(), true);
        assert_eq!(verdict(gate.review(ARGS).await), Verdict::Stop);
    });
}

/// `list_hosts` 主机发现工具：实时拉取已保存主机清单，合并已连接会话并支持按名称/分组/标签检索。
#[test]
fn list_hosts_discovers_connected_and_saved_hosts_with_filtering() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = HostPool::default();
        pool.set_bound(vec![web.clone()]);
        pool.set_available(vec![web.summary()]);

        let (tx, mut rx) = mpsc::unbounded();
        let tool = ListHosts {
            pool: pool.clone(),
            events: tx,
        };

        let ui = async {
            for _ in 0..2 {
                let Some(AgentEvent::DiscoverHosts(respond)) = rx.next().await else {
                    panic!("list_hosts 应先发 DiscoverHosts 刷新主机目录");
                };
                _ = respond.send(vec![
                    CatalogHost {
                        id: "web-01".into(),
                        name: "web-01".into(),
                        group: "生产集群".into(),
                        login: "tester@web-01".into(),
                        platform: "Linux".into(),
                        tags: vec!["prod".into(), "nginx".into()],
                    },
                    CatalogHost {
                        id: "prod-db-01".into(),
                        name: "prod-db-01".into(),
                        group: "生产集群".into(),
                        login: "root@10.0.2.21".into(),
                        platform: "Debian 12".into(),
                        tags: vec!["prod".into(), "mysql".into()],
                    },
                ]);
            }
        };

        let run = async {
            let mut ctx = ToolContext::new();
            let all = tool
                .call(&mut ctx, ListHostsArgs { query: None })
                .await
                .unwrap();
            assert_eq!(all["total_count"], 2);
            assert_eq!(all["connected_count"], 1);
            assert_eq!(all["bound_count"], 1);
            let hosts = all["hosts"].as_array().unwrap();
            assert_eq!(hosts[0]["name"], "web-01");
            assert_eq!(hosts[0]["connected"], true);
            assert_eq!(hosts[0]["bound"], true);
            assert_eq!(hosts[1]["name"], "prod-db-01");
            assert_eq!(hosts[1]["connected"], false);
            assert_eq!(hosts[1]["bound"], false);

            // 按标签检索未连接主机
            let filtered = tool
                .call(
                    &mut ctx,
                    ListHostsArgs {
                        query: Some("mysql".into()),
                    },
                )
                .await
                .unwrap();
            assert_eq!(filtered["matched_count"], 1);
            assert_eq!(filtered["hosts"][0]["name"], "prod-db-01");
        };

        futures::join!(run, ui);
    });
}

/// `host_connection_ask` 工具：同时涵盖已连接会话与已保存未连接主机，支持预勾推荐、
/// 自动连接结果与失败原因回传，以及用户跳过。
#[test]
fn host_connection_ask_handles_unconnected_auto_connect_and_skip() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let (db, _) = target("prod-db-01").await;
        let pool = HostPool::default();
        pool.set_bound(vec![web.clone()]);
        pool.set_available(vec![web.summary()]);

        let catalog = vec![
            CatalogHost {
                id: "web-01".into(),
                name: "web-01".into(),
                group: "生产集群".into(),
                login: "tester@web-01".into(),
                platform: "Linux".into(),
                tags: vec!["web".into()],
            },
            CatalogHost {
                id: "prod-db-01".into(),
                name: "prod-db-01".into(),
                group: "生产集群".into(),
                login: "root@10.0.2.21".into(),
                platform: "Debian 12".into(),
                tags: vec!["mysql".into()],
            },
        ];

        let (tx, mut rx) = mpsc::unbounded();
        let tool = HostConnectionAsk {
            pool: pool.clone(),
            events: tx,
        };

        let catalog_for_ui = catalog.clone();
        let ui = async {
            // 第一次调用：确认并自动连接未连接的 prod-db-01
            let Some(AgentEvent::DiscoverHosts(disc1)) = rx.next().await else {
                panic!("应先发 DiscoverHosts");
            };
            _ = disc1.send(catalog_for_ui.clone());

            let Some(AgentEvent::HostConnectionAsk(req)) = rx.next().await else {
                panic!("该发出 HostConnectionAsk 事件");
            };
            assert_eq!(req.candidates.len(), 2);
            // 推荐的 prod-db-01 加上原本已绑定的 web-01 都应被预勾选
            assert!(req.recommended.contains(&SharedString::from("prod-db-01")));
            assert!(req.recommended.contains(&SharedString::from("web-01")));
            let db_cand = req
                .candidates
                .iter()
                .find(|c| c.id.as_ref() == "prod-db-01")
                .unwrap();
            assert!(!db_cand.connected);

            // 模拟界面自动打开并连上 prod-db-01，更新 HostPool 后回传
            pool.set_bound(vec![web.clone(), db.clone()]);
            _ = req.respond.send(HostConnectionOutcome {
                skipped: false,
                connected_ids: vec!["web-01".into(), "prod-db-01".into()],
                newly_connected: vec!["prod-db-01".into()],
                failed: Vec::new(),
            });

            // 第二次调用：用户跳过
            let Some(AgentEvent::DiscoverHosts(disc2)) = rx.next().await else {
                panic!("第二次也应先发 DiscoverHosts");
            };
            _ = disc2.send(catalog_for_ui);

            let Some(AgentEvent::HostConnectionAsk(req2)) = rx.next().await else {
                panic!("第二次该发出 HostConnectionAsk 事件");
            };
            _ = req2.respond.send(HostConnectionOutcome {
                skipped: true,
                ..Default::default()
            });
        };

        let run = async {
            let mut ctx = ToolContext::new();
            let payload = tool
                .call(
                    &mut ctx,
                    HostConnectionAskArgs {
                        reason: "连接 prod-db-01 检查慢查询".into(),
                        recommended: vec!["prod-db".into()],
                        query: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(payload["selected_count"], 2);
            assert_eq!(payload["bound"].as_array().unwrap().len(), 2);
            assert_eq!(
                payload["newly_connected"],
                serde_json::json!(["prod-db-01"])
            );

            let skipped = tool
                .call(
                    &mut ctx,
                    HostConnectionAskArgs {
                        reason: "确认目标主机".into(),
                        recommended: Vec::new(),
                        query: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(skipped["skipped"], true);
        };

        futures::join!(run, ui);
    });
}

/// 执行模式是**每一条命令现读**的，不在开跑那一刻定格。
#[test]
fn switching_the_mode_mid_run_applies_to_the_next_command() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        const ARGS: &str = r#"{"command":"systemctl restart nginx"}"#;
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, pool, false);

        set_auto(false);
        let decide = async {
            let Some(AgentEvent::Approval(request)) = rx.next().await else {
                panic!("手动确认该送审");
            };
            _ = request.respond.send(approve_once());
        };
        let (action, ()) = futures::join!(gate.review(ARGS), decide);
        assert_eq!(verdict(action), Verdict::Run);

        // 同一道门、同一场运行，用户拨了模式键。
        set_auto(true);
        assert_eq!(verdict(gate.review(ARGS).await), Verdict::Run);
        assert!(rx.try_recv().is_err(), "拨到自动执行之后不该再送审");
    });
}

/// 审核门真的挂在 rig 的派发边界上：整场跑一遍。
#[test]
fn a_whole_run_asks_before_running_and_honors_a_denial() {
    use futures::future::Either;
    use rig_agent::test_utils::{MockCompletionModel, MockStreamEvent};

    let _exclusive = crate::config::exclusive_for_test();
    set_auto(false);
    winssh_db::runtime().block_on(async {
        let (web, seen) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let model = MockCompletionModel::from_stream_turns([
            vec![
                MockStreamEvent::tool_call(
                    "call-1",
                    RunRemoteCommand::NAME,
                    serde_json::json!({ "command": "rm -rf /tmp/x" }),
                ),
                MockStreamEvent::final_response_with_default_usage(),
            ],
            vec![
                MockStreamEvent::text("好的，不删了。"),
                MockStreamEvent::final_response_with_default_usage(),
            ],
        ]);
        let (tx, mut rx) = mpsc::unbounded();
        let input = RunInput {
            target: ModelTarget::default(),
            pool,
            history: Vec::new(),
            prompt: "把 /tmp/x 删掉".into(),
            images: Vec::new(),
            events: tx,
            cancel: Arc::new(AtomicBool::new(false)),
            transfer: Arc::new(FakeTransfer {
                result: Err("这一场不该搬文件".into()),
                seen: Default::default(),
            }),
        };

        let mut asked = Vec::new();
        let mut events = Vec::new();
        let result = {
            let run = drive(model.clone().into(), input);
            let answer = async {
                while let Some(event) = rx.next().await {
                    match event {
                        AgentEvent::Approval(request) => {
                            asked.push(request.proposal.clone());
                            _ = request.respond.send(ApprovalDecision::Deny);
                        }
                        other => events.push(other),
                    }
                }
            };
            futures::pin_mut!(run, answer);
            match futures::future::select(run, answer).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => panic!("运行还没收尾，事件通道不该先断"),
            }
        };
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }

        result.unwrap();
        assert_eq!(
            asked,
            [Proposal::Command("rm -rf /tmp/x".into())],
            "命令该先送审"
        );
        assert_eq!(seen.script(), "", "拒绝了，远端就不该收到这条命令");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Command { .. })),
            "拒绝了就不该有执行卡片"
        );
        let turns: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnEnd(output) => Some(output.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(turns, ["", "好的，不删了。"], "叫工具那一轮也要收尾");

        let requests = model.requests();
        assert_eq!(requests.len(), 2);
        let replayed = serde_json::to_string(&requests[1].chat_history).unwrap();
        assert!(
            replayed.contains(DENIED_FEEDBACK),
            "模型下一轮该读到这条没执行：{replayed}"
        );
    });
}

// ─── 走真的协议编解码 ──────────────────────────────────────────────────
//
// 下面几条把模型接到 rig 自己的 OpenAI / Anthropic 编解码上，只把 HTTP 那一层
// 换成照脚本回话、记下请求的假传输（`SequencedHttpClient`）。守的是升级 rig
// 时最容易悄悄变的两样：发出去的请求体长什么样（思考参数、输出上限、系统
// 提示词落在哪儿），以及兼容端点那些不规矩的回法会不会让一整场失败。

/// 一个照着 `target` 连、只是 HTTP 换成 `http` 的模型。配置走的是和正式
/// 运行同一条路（[`openai_config`] / [`anthropic_config`]），只有传输不同。
fn scripted_model(
    target: &ModelTarget,
    http: &rig_agent::test_utils::SequencedHttpClient,
) -> DynModel<Completion> {
    let model = target.model.as_str();
    match target.protocol {
        ProviderProtocol::OpenAi => openai_config(target)
            .connect(http.clone())
            .chat(model)
            .into(),
        ProviderProtocol::OpenAiResponses => openai_config(target)
            .connect(http.clone())
            .responses(model)
            .into(),
        ProviderProtocol::Anthropic => anthropic_config(target)
            .connect(http.clone())
            .completion(model)
            .into(),
    }
}

/// 拿 `target` 整场跑一遍，服务商回的是 `reply`（一段 SSE）。交回运行结果、
/// 界面收到的每一轮收尾，以及发出去的第一个请求（体已经解成 JSON）。
async fn run_scripted(
    target: ModelTarget,
    reply: String,
) -> (Result<()>, Vec<TurnOutput>, String, serde_json::Value) {
    use rig_agent::test_utils::{MockHttpResponse, SequencedHttpClient};

    let http =
        SequencedHttpClient::new([MockHttpResponse::success_typed(reply, "text/event-stream")]);
    let (tx, mut rx) = mpsc::unbounded();
    let input = RunInput {
        target: target.clone(),
        pool: HostPool::default(),
        history: Vec::new(),
        prompt: "磁盘还剩多少？".into(),
        images: Vec::new(),
        events: tx,
        cancel: Arc::new(AtomicBool::new(false)),
        transfer: Arc::new(FakeTransfer {
            result: Err("这一场不该搬文件".into()),
            seen: Default::default(),
        }),
    };
    let result = drive(scripted_model(&target, &http), input).await;

    let mut turns = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::TurnEnd(output) = event {
            turns.push(output);
        }
    }
    let request = http.requests().into_iter().next().expect("该发出一个请求");
    let body = serde_json::from_slice(&request.body).expect("请求体该是 JSON");
    (result, turns, request.uri, body)
}

/// 一个兼容端点（Chat Completions）上的模型：思考开在 `high`，输出上限 2048。
fn gateway_target() -> ModelTarget {
    ModelTarget {
        protocol: ProviderProtocol::OpenAi,
        base_url: "https://gateway.example/v1".into(),
        api_key: "sk-test".into(),
        thinking_switch: ThinkingSwitch::ThinkingType,
        proxy: ProviderProxy::default(),
        model: "glm-4.5".into(),
        vision: false,
        effort: Some(ThinkingEffort::High),
        max_tokens: Some(2048),
    }
}

/// 兼容端点回的一段 SSE：先一段思考（`reasoning_content`），再一段正文，
/// 最后那一块的 `finish_reason` 是 `finish`（`None` = 压根不带），然后 `[DONE]`。
fn chat_reply(finish: Option<&str>) -> String {
    let chunk = |delta: serde_json::Value, finish: Option<&str>| {
        let chunk = serde_json::json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "glm-4.5",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
        });
        format!("data: {chunk}\n\n")
    };
    [
        chunk(
            serde_json::json!({ "role": "assistant", "reasoning_content": "先看看磁盘。" }),
            None,
        ),
        chunk(serde_json::json!({ "content": "根分区还剩 20%。" }), None),
        chunk(serde_json::json!({}), finish),
        "data: [DONE]\n\n".to_owned(),
    ]
    .concat()
}

/// 那段 SSE 该收成的一轮：思考与正文各一段。太快了量不出速度。
fn chat_turn() -> TurnOutput {
    TurnOutput {
        reasoning: "先看看磁盘。".into(),
        text: "根分区还剩 20%。".into(),
        tokens_per_sec: None,
    }
}

/// Chat Completions 的请求体：思考开关与强度按服务商那一格的写法平铺在顶层，
/// 输出上限是 `max_tokens`，系统提示词是第一条 `system` 消息，九个工具都在；
/// 流式要带上 `stream_options.include_usage`（测速靠它）。回来的思考与正文
/// 收成一轮。
#[test]
fn a_chat_request_carries_thinking_cap_preamble_and_tools() {
    winssh_db::runtime().block_on(async {
        let (result, turns, uri, body) =
            run_scripted(gateway_target(), chat_reply(Some("stop"))).await;

        result.unwrap();
        assert_eq!(turns, [chat_turn()]);
        assert_eq!(uri, "https://gateway.example/v1/chat/completions");
        assert_eq!(body["model"], "glm-4.5");
        assert_eq!(body["thinking"], serde_json::json!({ "type": "enabled" }));
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(
            body["messages"][0]["content"]
                .to_string()
                .contains("WinSSH Pro"),
            "系统提示词该是第一条：{}",
            body["messages"][0]
        );
        let tools: Vec<_> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert_eq!(tools.len(), 11, "{tools:?}");
        assert!(tools.contains(&ListHosts::NAME));
        assert!(tools.contains(&HostConnectionAsk::NAME));
        assert!(tools.contains(&RunRemoteCommand::NAME));
    });
}

/// 流以 `[DONE]` 收尾却一个 `finish_reason` 都没带：按没说完算，整场失败，
/// 流出来的那点正文不收进对话 —— 没说完的话不是完整答复，不能落库。
///
/// 这是 rig 0.43 起的从严默认（0.42 里照常收尾），用户拍板保持。故意守着
/// 它，是防止日后谁顺手把它"修"宽：放宽等于把真被掐断的流当完整答复。
#[test]
fn a_stream_without_a_finish_reason_fails_the_run() {
    winssh_db::runtime().block_on(async {
        let (result, turns, _, _) = run_scripted(gateway_target(), chat_reply(None)).await;
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("the reply ended before the provider ended it"),
            "该按没说完报错：{result:?}"
        );
        assert!(turns.is_empty(), "截断的轮次不该收尾，流出来的正文是暂定的");
    });
}

/// 没见过的 `finish_reason`（智谱的 `sensitive`）：整场报错，错误里带着
/// 那个词；轮次本身照常收尾 —— 话是说完的，只是结束的词没人认得。
///
/// 这是 rig 0.44 起的从严默认（0.42 里未知词原样保留、不报错），用户拍板
/// 保持。兼容端点里确有这种词，线上会表现为"答复照常上屏，底下多一条
/// 运行失败"—— 那是让用户看见，而不是静默收一条说不清的答复。真被内容
/// 过滤（`content_filter`）拦下的轮次同样失败，且不收尾。
#[test]
fn an_unknown_finish_reason_fails_the_turn() {
    winssh_db::runtime().block_on(async {
        let (result, turns, _, _) =
            run_scripted(gateway_target(), chat_reply(Some("sensitive"))).await;
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("sensitive"),
            "错误里该带着那个词，用户才知道是哪儿不让过：{result:?}"
        );
        // 话说完了、只是那个词没人认得：轮次照常收尾（答复完整，进对话），
        // 随后整场报错。和上一条截断的分开：那里连收尾都没有。
        assert_eq!(turns, [chat_turn()]);
    });
}

/// Responses 的请求体：强度在 `reasoning.effort`，带 `summary: auto` 思考才
/// 流得出来；rig 见到 `reasoning` 会自己补上取回加密思考的 `include`；系统
/// 提示词走顶层的 `instructions`。只看请求，回的是一段空流。
#[test]
fn a_responses_request_carries_reasoning_and_instructions() {
    winssh_db::runtime().block_on(async {
        let target = ModelTarget {
            protocol: ProviderProtocol::OpenAiResponses,
            base_url: String::new(),
            model: "gpt-5".into(),
            max_tokens: None,
            ..gateway_target()
        };
        let (_, _, uri, body) = run_scripted(target, String::new()).await;

        assert_eq!(
            uri, "https://api.openai.com/v1/responses",
            "没填 Base URL 走官方地址"
        );
        assert_eq!(
            body["reasoning"],
            serde_json::json!({ "effort": "high", "summary": "auto" })
        );
        assert_eq!(
            body["include"],
            serde_json::json!(["reasoning.encrypted_content"])
        );
        assert!(
            body["instructions"]
                .as_str()
                .is_some_and(|preamble| preamble.contains("WinSSH Pro")),
            "系统提示词该在 instructions：{body}"
        );
        assert!(body.get("max_output_tokens").is_none(), "没填上限就不带");
    });
}

/// Anthropic 的请求体：没填上限也带 `max_tokens`（接口必填，按默认值），
/// 思考是自适应加 `output_config.effort`；Base URL 末尾多粘的 `/v1` 不会
/// 叠成 `/v1/v1/messages`。只看请求，回的是一段空流。
#[test]
fn an_anthropic_request_carries_max_tokens_and_adaptive_thinking() {
    winssh_db::runtime().block_on(async {
        let target = ModelTarget {
            protocol: ProviderProtocol::Anthropic,
            base_url: "https://api.anthropic.com/v1".into(),
            model: "claude-sonnet-4-5".into(),
            max_tokens: None,
            ..gateway_target()
        };
        let (_, _, uri, body) = run_scripted(target, String::new()).await;

        assert_eq!(uri, "https://api.anthropic.com/v1/messages");
        assert_eq!(body["max_tokens"], crate::config::DEFAULT_MAX_TOKENS);
        assert_eq!(body["thinking"], serde_json::json!({ "type": "adaptive" }));
        assert_eq!(
            body["output_config"],
            serde_json::json!({ "effort": "high" })
        );
        assert!(
            body["system"].to_string().contains("WinSSH Pro"),
            "系统提示词该在 system：{}",
            body["system"]
        );
    });
}

/// 读终端：工具向界面要最后几行，界面送回来的原样交给模型，同时往对话里落一张卡片。
#[test]
fn read_terminal_asks_the_panel_and_leaves_a_card() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let (tx, mut rx) = mpsc::unbounded();
        let tool = ReadTerminal { pool, events: tx };

        let panel = async {
            let Some(AgentEvent::ReadTerminal(request)) = rx.next().await else {
                panic!("该先向界面要终端输出");
            };
            assert_eq!(request.host_id, "web-01");
            assert_eq!(request.lines, DEFAULT_TERMINAL_LINES, "没给行数就按默认读");
            _ = request
                .respond
                .send(Some("nginx: [emerg] bind() to 0.0.0.0:80 failed".into()));
        };
        let mut context = ToolContext::new();
        let (payload, ()) = futures::join!(
            tool.call(
                &mut context,
                ReadTerminalArgs {
                    host: None,
                    lines: None
                }
            ),
            panel
        );
        let payload = payload.unwrap();
        assert_eq!(
            payload["output"],
            "nginx: [emerg] bind() to 0.0.0.0:80 failed"
        );
        assert_eq!(payload["session"], "web-01");

        let Some(AgentEvent::Command {
            session,
            output,
            ok,
            ..
        }) = rx.next().await
        else {
            panic!("读完该落一张卡片");
        };
        assert_eq!(session, "web-01");
        assert!(output.contains("bind()"));
        assert!(ok);
    });
}

/// 读不到终端：模型在 `error` 里读到原因；没有绑定主机时连界面都不惊动，也不落卡片。
#[test]
fn read_terminal_without_a_session_reports_why() {
    winssh_db::runtime().block_on(async {
        let (tx, mut rx) = mpsc::unbounded();
        let tool = ReadTerminal {
            pool: HostPool::default(),
            events: tx,
        };
        let payload = tool
            .call(
                &mut ToolContext::new(),
                ReadTerminalArgs {
                    host: None,
                    lines: Some(20),
                },
            )
            .await
            .unwrap();
        assert!(
            payload["error"]
                .as_str()
                .unwrap()
                .contains("nothing was read")
        );
        assert!(rx.try_recv().is_err(), "没有绑定主机时不该向界面要东西");

        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let (tx, mut rx) = mpsc::unbounded();
        let tool = ReadTerminal { pool, events: tx };
        let panel = async {
            let Some(AgentEvent::ReadTerminal(request)) = rx.next().await else {
                panic!("该向界面要终端输出");
            };
            assert_eq!(request.lines, MAX_TERMINAL_LINES, "行数要封顶");
            _ = request.respond.send(None);
        };
        let mut context = ToolContext::new();
        let (payload, ()) = futures::join!(
            tool.call(
                &mut context,
                ReadTerminalArgs {
                    host: None,
                    lines: Some(100_000)
                }
            ),
            panel
        );
        assert!(payload.unwrap()["error"].is_string());
        assert!(rx.try_recv().is_err(), "没读到就不该落卡片");
    });
}

/// 终端输出截的是尾巴：要紧的是最后那几行（报错、提示符）。
#[test]
fn terminal_output_keeps_its_tail_when_clipped() {
    let long = format!("{}TAIL", "x".repeat(MAX_TOOL_OUTPUT));
    let clipped = clip_tail(&long);
    assert!(clipped.starts_with("[earlier output truncated]"));
    assert!(clipped.ends_with("TAIL"), "最后那几行不能被切掉");
    assert_eq!(clip_tail("short"), "short");
}

/// 测速：输出 token 数除以吐字的时长；量不准的（没报用量、一口气到的）不报。
#[test]
fn speed_is_tokens_over_streaming_time() {
    assert_eq!(
        tokens_per_second(Some(50), Duration::from_secs(2)),
        Some(25.0)
    );
    assert_eq!(
        tokens_per_second(None, Duration::from_secs(2)),
        None,
        "供应商没报用量时不该显示 tokens/s"
    );
    assert_eq!(
        tokens_per_second(Some(0), Duration::from_secs(2)),
        None,
        "报了 0 也不该显示 0 tokens/s"
    );
    assert_eq!(
        tokens_per_second(Some(3), Duration::from_millis(5)),
        None,
        "一口气到的回复除出来是几百 tokens/s 的假数"
    );
}

/// 一张规整过的小图。
fn image() -> ChatImage {
    let mut png = Vec::new();
    ::image::DynamicImage::ImageRgb8(::image::RgbImage::new(4, 4))
        .write_to(
            &mut std::io::Cursor::new(&mut png),
            ::image::ImageFormat::Png,
        )
        .unwrap();
    ChatImage::prepare(&png).unwrap()
}

fn user(text: &str, images: usize) -> Turn {
    Turn {
        role: ChatRole::User,
        text: text.into(),
        images: vec![image(); images],
    }
}

fn images_in(message: &Message) -> usize {
    match message {
        Message::User { content } => content
            .iter()
            .filter(|part| matches!(part, UserContent::Image(_)))
            .count(),
        _ => 0,
    }
}

fn texts_in(message: &Message) -> Vec<String> {
    match message {
        Message::User { content } => content
            .iter()
            .filter_map(|part| match part {
                UserContent::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 图怎么进消息：提问自己的全带；历史里从最近的往前数，带满上限为止，
/// 更早的换成一句说明；图排在文字前面，内联的是 PNG 的 base64。
#[test]
fn images_ride_along_up_to_the_history_limit() {
    let history = vec![
        user("第一轮", 3),
        Turn {
            role: ChatRole::Assistant,
            text: "看到了".into(),
            images: Vec::new(),
        },
        user("第二轮", 3),
        user("第三轮", 3),
    ];
    let (messages, prompt) = to_messages(history, user("现在呢", 2), true);

    assert_eq!(images_in(&prompt), 2, "这一次的图一张都不能少");
    assert_eq!(
        messages.iter().map(images_in).collect::<Vec<_>>(),
        [0, 0, 3, 3],
        "历史里只带最近的 {HISTORY_IMAGE_LIMIT} 张"
    );
    let oldest = texts_in(&messages[0]);
    assert!(
        oldest[0].contains("3 image(s)") && oldest[0].contains("no longer included"),
        "没带上的地方该留一句说明：{oldest:?}"
    );
    assert_eq!(oldest.last().map(String::as_str), Some("第一轮"));

    let Message::User { content } = &prompt else {
        panic!("提问该是一条用户消息");
    };
    assert!(
        matches!(content.first(), Some(UserContent::Image(_))),
        "图在前"
    );
    assert!(
        matches!(content.last(), Some(UserContent::Text(_))),
        "字在后"
    );
    let Some(UserContent::Image(inlined)) = content.first() else {
        unreachable!()
    };
    assert_eq!(inlined.media_type, Some(ImageMediaType::PNG));
    assert_eq!(
        inlined.data,
        rig_core::completion::message::DocumentSourceKind::Base64(image().to_base64())
    );
}

/// 模型没开看图：一张都不发（哪怕是这一次提问的），每条换成一句说明。
#[test]
fn a_text_only_model_gets_notes_instead_of_images() {
    let (messages, prompt) = to_messages(vec![user("之前那张", 2)], user("现在这张", 1), false);
    assert_eq!(images_in(&messages[0]), 0);
    assert_eq!(images_in(&prompt), 0);
    assert!(texts_in(&messages[0])[0].contains("2 image(s)"));
    assert!(texts_in(&prompt)[0].contains("without image input"));
    assert_eq!(texts_in(&prompt)[1], "现在这张");
}

/// 只贴了图、一个字没写：消息里只有图，没有空的文字块（Anthropic 不收）。
#[test]
fn an_image_only_prompt_has_no_empty_text_block() {
    let (_, prompt) = to_messages(Vec::new(), user("  ", 1), true);
    let Message::User { content } = &prompt else {
        panic!("提问该是一条用户消息");
    };
    assert_eq!(content.len(), 1);
    assert!(matches!(content[0], UserContent::Image(_)));
}

/// 一轮的收尾报的是规范内容里的思考与正文，正文只有空白就报空串。
///
/// 线上栽过（"读终端"那一场顺序乱了）：模型叫工具之前先吐了一个
/// `"\n\n"`，原先的收尾只在正文非空白时才报，界面那条空白消息于是一直
/// 没关，下一轮的回答接到了它尾巴上、排到了工具卡片前面。现在空白正文
/// 也照样收尾，只是报成空串。
#[test]
fn a_turn_reports_its_reasoning_and_text_even_when_blank() {
    let output = turn_output(
        &[
            AssistantContent::reasoning("用户要看终端，"),
            AssistantContent::text("\n\n"),
            AssistantContent::tool_call(
                "call-1",
                ReadTerminal::NAME.try_into().unwrap(),
                serde_json::json!({ "lines": 30 }),
            ),
        ],
        None,
    );
    assert_eq!(output.reasoning, "用户要看终端，");
    assert_eq!(output.text, "", "叫工具之前那个空白不是一句话");

    let output = turn_output(
        &[
            AssistantContent::text("执行的是 "),
            AssistantContent::text("ping qq.com"),
        ],
        Some(25.7),
    );
    assert_eq!(output.reasoning, "");
    assert_eq!(output.text, "执行的是 \n\nping qq.com");
    assert_eq!(output.tokens_per_sec, Some(25.7));
}

/// 一个假的搬运工：报一段进度，然后照 `result` 收尾。记下收到的请求。
struct FakeTransfer {
    result: Result<TransferOutcome, String>,
    seen: Arc<Mutex<Option<TransferRequest>>>,
}

impl FileTransfer for FakeTransfer {
    fn transfer(
        &self,
        _: Arc<Handle<SshHandler>>,
        _: SftpLaunch,
        request: TransferRequest,
        progress: ProgressFn,
        _: Arc<AtomicBool>,
    ) -> futures::future::BoxFuture<'static, Result<TransferOutcome>> {
        *self.seen.lock().unwrap() = Some(request);
        let result = self.result.clone();
        Box::pin(async move {
            progress(512, 1024);
            result.map_err(|error| anyhow::anyhow!(error))
        })
    }
}

fn transfer_tool(
    pool: HostPool,
    events: mpsc::UnboundedSender<AgentEvent>,
    result: Result<TransferOutcome, String>,
) -> (Transfer, Arc<Mutex<Option<TransferRequest>>>) {
    let seen = Arc::new(Mutex::new(None));
    (
        Transfer {
            pool,
            events,
            cancel: Arc::new(AtomicBool::new(false)),
            transfer: Arc::new(FakeTransfer {
                result,
                seen: seen.clone(),
            }),
        },
        seen,
    )
}

#[test]
fn transfers_are_always_reviewed_even_in_auto_mode() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        set_auto(true);

        for (decision, want_run) in [(approve_once(), true), (ApprovalDecision::Deny, false)] {
            let (tx, mut rx) = mpsc::unbounded();
            let gate = new_gate(tx, pool.clone(), false);
            let decide = async {
                let Some(AgentEvent::Approval(request)) = rx.next().await else {
                    panic!("自动执行也该送审传输");
                };
                let Proposal::Transfer(transfer) = &request.proposal else {
                    panic!("送审的该是一次传输");
                };
                assert_eq!(transfer.direction, TransferDirection::Upload);
                assert_eq!(transfer.remote, "/opt/app");
                assert!(transfer.local.is_absolute(), "本机路径该展开过");
                _ = request.respond.send(decision);
            };
            let args = r#"{"local_path":"~/dist","remote_dir":"/opt/app"}"#;
            let (action, ()) = futures::join!(gate.review_transfer(Upload::NAME, args), decide);
            match (want_run, verdict(action)) {
                (true, Verdict::Run) | (false, Verdict::Skip) => {}
                (_, other) => panic!("want_run={want_run} 时不该是 {other:?}"),
            }
        }
    });
}

#[test]
fn bad_transfers_are_turned_back_without_asking() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);

        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, pool, false);
        let action = gate
            .review_transfer(Upload::NAME, r#"{"local_path":"dist"}"#)
            .await;
        assert_eq!(verdict(action), Verdict::Skip);
        assert!(rx.try_recv().is_err(), "相对路径不该送审");

        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let action = gate
            .review_transfer(Download::NAME, r#"{"remote_path":"/etc/hosts"}"#)
            .await;
        assert_eq!(verdict(action), Verdict::Skip);
        assert!(rx.try_recv().is_err(), "没有绑定主机不该送审");
    });
}

#[test]
fn transfer_args_fill_in_their_defaults() {
    let home = std::env::temp_dir();
    let upload = UploadArgs {
        local_path: "~/dist".into(),
        remote_dir: Some("  ".into()),
        host: None,
        overwrite: false,
    }
    .request(Some(&home))
    .unwrap();
    assert_eq!(upload.local, home.join("dist"));
    assert_eq!(upload.remote, "~");

    let downloads = home.join("Downloads");
    let args = || DownloadArgs {
        remote_path: " /var/log/syslog ".into(),
        local_dir: None,
        host: None,
        overwrite: true,
    };
    let download = args().request(Some(&home), Some(&downloads)).unwrap();
    assert_eq!(download.local, downloads);
    assert_eq!(download.remote, "/var/log/syslog");
    assert!(download.overwrite);
    assert_eq!(args().request(Some(&home), None), Err(NO_DOWNLOAD_DIR));
}

#[test]
fn a_transfer_reports_start_progress_and_finish() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let (tx, mut rx) = mpsc::unbounded();
        let outcome = TransferOutcome {
            source: "/srv/www".into(),
            destination: "/tmp/dl/www".into(),
            files: 4,
            bytes: 1024,
        };
        let (tool, seen) = transfer_tool(pool, tx, Ok(outcome));
        let request = TransferRequest {
            direction: TransferDirection::Download,
            local: "/tmp/dl".into(),
            remote: "/srv/www".into(),
            overwrite: false,
        };

        let payload = tool.run(None, request.clone()).await;
        assert_eq!(seen.lock().unwrap().as_ref(), Some(&request));
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["files"], 4);

        let Some(AgentEvent::Transfer(TransferUpdate::Started { id, card })) = rx.next().await
        else {
            panic!("先该报开始");
        };
        assert_eq!(card.session, "web-01");
        assert_eq!(card.destination, "/tmp/dl", "开始时写的是请求里的目录");
        let Some(AgentEvent::Transfer(TransferUpdate::Progress {
            id: progress_id,
            transferred: 512,
            total: 1024,
        })) = rx.next().await
        else {
            panic!("再该报进度");
        };
        assert_eq!(progress_id, id);
        let Some(AgentEvent::Transfer(TransferUpdate::Finished { id: done_id, card })) =
            rx.next().await
        else {
            panic!("最后该报结束");
        };
        assert_eq!(done_id, id);
        assert_eq!(card.status, CommandStatus::Ok);
        assert_eq!(card.destination, "/tmp/dl/www");
        assert_eq!((card.files, card.bytes), (4, 1024));
    });
}

#[test]
fn a_failed_transfer_tells_the_model_why() {
    winssh_db::runtime().block_on(async {
        let (web, _) = target("web-01").await;
        let pool = pool_with(vec![web]);
        let (tx, mut rx) = mpsc::unbounded();
        let (tool, _) = transfer_tool(pool, tx, Err("/opt/app/dist 已经存在，没有覆盖".into()));
        let payload = tool
            .run(
                None,
                TransferRequest {
                    direction: TransferDirection::Upload,
                    local: "/tmp/dist".into(),
                    remote: "/opt/app".into(),
                    overwrite: false,
                },
            )
            .await;
        assert!(payload["error"].as_str().unwrap().contains("已经存在"));

        let mut finished = None;
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::Transfer(TransferUpdate::Finished { card, .. }) = event {
                finished = Some(card);
            }
        }
        let card = finished.expect("失败也该报结束");
        assert_eq!(card.status, CommandStatus::Failed);
        assert!(card.error.contains("已经存在"));
    });
}

#[test]
fn local_tools_follow_their_own_approval_rules() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("notes.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let read_args = serde_json::json!({ "path": file }).to_string();

        set_auto(true);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let action = gate.review_local(local::READ_FILE, &read_args).await;
        assert_eq!(verdict(action), Verdict::Run);
        assert!(rx.try_recv().is_err(), "自动执行档读普通文件不该送审");

        let secret = serde_json::json!({ "path": "~/.ssh/id_rsa" }).to_string();
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let decide = async {
            let Some(AgentEvent::Approval(request)) = rx.next().await else {
                panic!("读私钥该送审");
            };
            let Proposal::Local(review) = &request.proposal else {
                panic!("送审的该是本机操作");
            };
            assert!(review.sensitive);
            assert_eq!(
                request.sessions,
                vec![local::local_label()],
                "卡片上写的是本机"
            );
            _ = request.respond.send(ApprovalDecision::Deny);
        };
        let (action, ()) = futures::join!(gate.review_local(local::READ_FILE, &secret), decide);
        assert_eq!(verdict(action), Verdict::Skip, "拒绝之后不该放行");

        let target = temp.path().join("out.txt");
        let write_args = serde_json::json!({ "path": target, "content": "x" }).to_string();
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let decide = async {
            let Some(AgentEvent::Approval(request)) = rx.next().await else {
                panic!("写该送审");
            };
            _ = request.respond.send(approve_once());
        };
        let (action, ()) =
            futures::join!(gate.review_local(local::WRITE_FILE, &write_args), decide);
        assert_eq!(verdict(action), Verdict::Run);

        set_auto(false);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let relative = serde_json::json!({ "path": "notes.txt" }).to_string();
        let action = gate.review_local(local::READ_FILE, &relative).await;
        assert_eq!(verdict(action), Verdict::Skip);
        assert!(rx.try_recv().is_err(), "相对路径不该送审");
    });
}

#[test]
fn local_commands_follow_the_execution_mode_like_the_remote() {
    let _exclusive = crate::config::exclusive_for_test();
    winssh_db::runtime().block_on(async {
        let args = serde_json::json!({ "command": "Get-Process" }).to_string();

        set_auto(true);
        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        assert_eq!(verdict(gate.review_shell(&args).await), Verdict::Run);
        assert!(rx.try_recv().is_err(), "自动执行不该发审核事件");

        set_auto(false);
        for (decision, want_run) in [(approve_once(), true), (ApprovalDecision::Deny, false)] {
            let (tx, mut rx) = mpsc::unbounded();
            let gate = new_gate(tx, HostPool::default(), false);
            let decide = async {
                let Some(AgentEvent::Approval(request)) = rx.next().await else {
                    panic!("手动确认该送审");
                };
                assert!(matches!(request.proposal, Proposal::LocalShell(_)));
                assert_eq!(
                    request.sessions,
                    vec![local::local_label()],
                    "卡片上写的是本机"
                );
                _ = request.respond.send(decision);
            };
            let (action, ()) = futures::join!(gate.review_shell(&args), decide);
            match verdict(action) {
                Verdict::Run => assert!(want_run, "拒绝之后不该放行"),
                Verdict::Skip => assert!(!want_run, "批准之后不该跳过"),
                other => panic!("不该是 {other:?}"),
            }
        }

        let (tx, mut rx) = mpsc::unbounded();
        let gate = new_gate(tx, HostPool::default(), false);
        let empty = serde_json::json!({ "command": "  " }).to_string();
        assert_eq!(verdict(gate.review_shell(&empty).await), Verdict::Skip);
        assert!(rx.try_recv().is_err(), "空命令不该送审");
    });
}

/// 本机命令跑完往对话里落一张卡片，来处写"本机"而不是会话名 ——
/// 用户一眼分得清这是在自己电脑上跑的，不是在服务器上。
#[test]
fn a_local_command_leaves_a_card_marked_as_this_computer() {
    let text = if cfg!(windows) {
        "Write-Output winssh"
    } else {
        "echo winssh"
    };
    winssh_db::runtime().block_on(async {
        let (tx, mut rx) = mpsc::unbounded();
        let tool = RunLocalCommand {
            events: tx,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let payload = tool
            .call(
                &mut ToolContext::new(),
                serde_json::json!({ "command": text }),
            )
            .await
            .unwrap();
        assert_eq!(payload["exit_status"], 0);

        let Some(AgentEvent::Command {
            session,
            output,
            ok,
            ..
        }) = rx.next().await
        else {
            panic!("该有一张卡片");
        };
        assert_eq!(session, local::local_label());
        assert!(output.contains("winssh"), "卡片上带着输出：{output}");
        assert!(ok);
    });
}

/// 本机工具做完往对话里落一张卡片，来处写"本机"而不是会话名 —— 用户一眼
/// 分得清这是在自己电脑上做的，不是在服务器上。
#[test]
fn a_local_tool_leaves_a_card_marked_as_this_computer() {
    winssh_db::runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("hosts");
        std::fs::write(&file, "127.0.0.1 localhost\n").unwrap();
        let (tx, mut rx) = mpsc::unbounded();
        let tool = ReadFile(LocalTool { events: tx });

        let payload = tool
            .call(&mut ToolContext::new(), serde_json::json!({ "path": file }))
            .await
            .unwrap();
        assert_eq!(payload["content"], "127.0.0.1 localhost\n");

        let Some(AgentEvent::Command {
            session,
            command,
            output,
            ok,
        }) = rx.next().await
        else {
            panic!("该有一张卡片");
        };
        assert_eq!(session, local::local_label());
        assert!(
            command.contains("hosts"),
            "卡片上写着读了哪个文件：{command}"
        );
        assert_eq!(output, "127.0.0.1 localhost\n");
        assert!(ok);
    });
}

/// 系统提示词把两台机器分开写，本机工具的描述第一句就说"不碰服务器"。
#[test]
fn the_prompt_and_tools_keep_local_and_remote_apart() {
    let text = preamble(&HostPool::default());
    assert!(text.contains("REMOTE") && text.contains("LOCAL"));
    let (tx, _rx) = mpsc::unbounded();
    let description = SearchFiles(LocalTool { events: tx }).description();
    assert!(description.starts_with(LOCAL_ONLY), "{description}");
    assert!(description.contains("NOT touch the server"));
}

/// 提权的主机上，审核卡片写的"在哪台机器上"要带上身份 —— 用户批准之前
/// 得看得见这一趟是以 root 写进去的。没提权的照旧只写名字。
#[test]
fn transfer_label_names_the_elevated_identity() {
    winssh_db::runtime().block_on(async {
        let (mut target, _) = target("web-01").await;
        assert_eq!(target.transfer_label(), "web-01");
        target.sftp = SftpLaunch::Custom {
            command: "sudo /usr/lib/openssh/sftp-server".into(),
        };
        let label = target.transfer_label();
        assert!(label.contains("web-01"), "{label}");
        assert!(
            label.contains("sudo /usr/lib/openssh/sftp-server"),
            "{label}"
        );
    });
}

/// 供应商代理四档的解析规则：直连给 `None`，全局按全局开关走，Clash 没起报错，
/// 自定义按协议（SOCKS5 走 `socks5h://` 远端解析，HTTP 走 `http://`）与认证拼出来。
#[test]
fn resolve_proxy_spec_handles_all_four_modes() {
    let _guard = winssh_proxy::exclusive_for_test();

    assert_eq!(
        resolve_proxy_spec(&ProviderProxy::default()).unwrap(),
        None,
        "Disabled 一律直连"
    );

    let global_mode = ProviderProxy {
        mode: ProviderProxyMode::Global,
        ..Default::default()
    };
    winssh_proxy::set_global(winssh_proxy::GlobalProxy::default());
    assert_eq!(
        resolve_proxy_spec(&global_mode).unwrap(),
        None,
        "全局未开时直连"
    );

    winssh_proxy::set_global(winssh_proxy::GlobalProxy {
        enabled: true,
        config: winssh_proxy::ProxyConfig {
            host: "127.0.0.1".into(),
            port: 1080,
            username: "alice".into(),
            password: "secret".into(),
        },
    });
    assert_eq!(
        resolve_proxy_spec(&global_mode).unwrap(),
        Some(ResolvedProxy {
            url: "socks5h://127.0.0.1:1080".into(),
            auth: Some(("alice".into(), "secret".into())),
        })
    );

    let clash_mode = ProviderProxy {
        mode: ProviderProxyMode::Clash,
        ..Default::default()
    };
    assert!(
        resolve_proxy_spec(&clash_mode).is_err(),
        "Clash 未运行时必须报错而不是静默直连"
    );

    let custom_socks = ProviderProxy {
        mode: ProviderProxyMode::Custom,
        scheme: crate::ProviderProxyScheme::Socks5,
        host: "127.0.0.1".into(),
        port: 10808,
        username: String::new(),
        password: "ignored".into(),
    };
    assert_eq!(
        resolve_proxy_spec(&custom_socks).unwrap(),
        Some(ResolvedProxy {
            url: "socks5h://127.0.0.1:10808".into(),
            auth: None,
        })
    );

    let custom_http = ProviderProxy {
        mode: ProviderProxyMode::Custom,
        scheme: crate::ProviderProxyScheme::Http,
        host: "10.20.0.5".into(),
        port: 8080,
        username: "bot".into(),
        password: "p@ss".into(),
    };
    assert_eq!(
        resolve_proxy_spec(&custom_http).unwrap(),
        Some(ResolvedProxy {
            url: "http://10.20.0.5:8080".into(),
            auth: Some(("bot".into(), "p@ss".into())),
        })
    );

    let incomplete_custom = ProviderProxy {
        mode: ProviderProxyMode::Custom,
        host: String::new(),
        port: 0,
        ..Default::default()
    };
    assert!(resolve_proxy_spec(&incomplete_custom).is_err());
}
