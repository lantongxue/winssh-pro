
use super::cards::path_basename;
use super::*;
use crate::assistant::{LocalAction, LocalReview, TransferDirection};
use crate::ui::panels::TerminalPanel;
use futures::FutureExt as _;
use gpui_kit::component::dock::{DockLayout, DockPlacement, DockSkin, PanelStyle, panel_handle};

/// 一张编码好的 PNG（渐变，免得像纯色块那样被压得过分小）。
fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    ::image::DynamicImage::ImageRgb8(::image::RgbImage::from_fn(width, height, |x, y| {
        ::image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    }))
    .write_to(
        &mut std::io::Cursor::new(&mut bytes),
        ::image::ImageFormat::Png,
    )
    .unwrap();
    bytes
}

fn sample_image() -> ChatImage {
    ChatImage::prepare(&png_bytes(160, 90)).unwrap()
}

fn sample_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage {
            id: "m1".into(),
            role: ChatRole::User,
            body: MessageBody::Text {
                text: "看看 web-01 磁盘还剩多少，报错截图在这".into(),
                images: vec![sample_image(), sample_image()],
                tokens_per_sec: None,
                model: None,
            },
        },
        // 只贴了图、没写字的提问：不画气泡，也没有复制键。
        ChatMessage {
            id: "m0".into(),
            role: ChatRole::User,
            body: MessageBody::Text {
                text: "".into(),
                images: vec![sample_image()],
                tokens_per_sec: None,
                model: None,
            },
        },
        ChatMessage {
            id: "m2".into(),
            role: ChatRole::Assistant,
            body: MessageBody::Command {
                command: "df -h /".into(),
                session: "web-01".into(),
                output: "/dev/vda1  40G  12G  28G  30% /".into(),
                status: CommandStatus::Ok,
            },
        },
        ChatMessage {
            id: "m3".into(),
            role: ChatRole::Assistant,
            body: MessageBody::Command {
                command: "rm -rf /var/log/old".into(),
                session: "web-01".into(),
                output: "".into(),
                status: CommandStatus::Denied,
            },
        },
        // 想完了的一段思考：收着，只剩一行标题。
        ChatMessage {
            id: "m5".into(),
            role: ChatRole::Assistant,
            body: MessageBody::Reasoning {
                text: "先看 df，再看 inode".into(),
            },
        },
        ChatMessage {
            id: "m4".into(),
            role: ChatRole::Assistant,
            body: MessageBody::reply("根分区还有 **28G** 可用。", Some(42.5)).with_model("glm-4.5"),
        },
    ]
}

fn test_conversation(
    id: &str,
    title: &str,
    hosts: Vec<BoundHost>,
    pinned: bool,
    model_id: &str,
    effort: Option<ThinkingEffort>,
) -> Conversation {
    Conversation {
        id: SharedString::from(id.to_owned()),
        title: SharedString::from(title.to_owned()),
        hosts,
        pinned,
        updated_at: "2026-12-02 10:00:00".into(),
        model_id: SharedString::from(model_id.to_owned()),
        effort,
    }
}

/// 为当前激活会话（若无则先建一个内存测试会话）挂上 `ActiveRun`，方便单测直接驱动流式事件与审批队列。
fn attach_test_run(panel: &mut AssistantPanel, model: &str) -> SharedString {
    let id = panel.active.clone().unwrap_or_else(|| {
        let id: SharedString = "chat-test".into();
        if !panel.conversations.iter().any(|chat| chat.id == id) {
            panel.conversations.push(test_conversation(
                "chat-test",
                "测试会话",
                vec![BoundHost::new("web-01", "web-01")],
                false,
                model,
                None,
            ));
        }
        panel.active = Some(id.clone());
        id
    });
    let run = ActiveRun::new(
        HostPool::default(),
        SharedString::from(model.to_owned()),
        panel.messages.clone(),
        Arc::new(AtomicBool::new(false)),
    );
    panel.runs.insert(id.clone(), run);
    id
}

/// 各种消息画法齐上阵地画一整帧：气泡、带速度的 Markdown 回复、带图的提问、
/// 收着的与正在想的思考、三种状态的命令卡片、主机绑定留痕，外加顶栏入口、
/// 警示牌、侧边会话栏（窄抽屉与宽双栏）和输入行上的图片排。
#[gpui_kit::test]
fn the_panel_draws_every_message_shape(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    let mut config = assistant_config::single_model_for_test("test-model", true);
    config.auto_execute = true;
    // 认思考强度的模型：输入行上那颗强度键也画出来。
    config.providers[0].models[0].efforts = vec![ThinkingEffort::None, ThinkingEffort::High];
    assistant_config::set_global(config);

    let (harness, cx) = dock_harness(cx, sample_messages());
    harness.update(cx, |harness, cx| {
        harness.assistant.update(cx, |panel, cx| {
            panel.drafts = vec![
                Draft {
                    id: "d1".into(),
                    image: Some(sample_image()),
                },
                Draft {
                    id: "d2".into(),
                    image: None,
                },
            ];
            let conv_id = attach_test_run(panel, "test-model");
            // 正在想的那一段：默认收起，标题上走流光。
            panel.reasoning_delta_for(&conv_id, "磁盘满了的话", cx);
            cx.notify();
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // 第二帧走的不是同一条路：虚拟列表的量测只有这一帧才读得到。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    harness.read_with(cx, |harness, cx| {
        let panel = harness.assistant.read(cx);
        assert_eq!(panel.messages.len(), 7);
        assert!(panel.is_active_running());
    });

    // 同时演练窄栏抽屉打开与宽屏双栏展开的渲染路径，再切回手动确认。
    assistant_config::set_global(assistant_config::AssistantConfig::default());
    harness.update(cx, |harness, cx| {
        harness.assistant.update(cx, |panel, cx| {
            panel.runs.clear();
            panel.drawer_open = true;
            panel.last_width = px(380.);
            cx.notify();
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    harness.update(cx, |harness, cx| {
        harness.assistant.update(cx, |panel, cx| {
            panel.last_width = px(640.);
            panel.drawer_open = true;
            cx.notify();
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 审核卡片开着也要画得通，而且"拒绝"要落一张 Denied 卡片、
/// 把 `ApprovalDecision::Deny` 送回运行侧。
#[gpui_kit::test]
fn denying_an_approval_records_a_card(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());

    let (respond, decision) = oneshot::channel();
    panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        panel
            .runs
            .get_mut(&conv_id)
            .unwrap()
            .approvals
            .push_back(PendingApproval {
                sessions: vec!["web-01".into()],
                proposal: Proposal::Command("systemctl restart nginx".into()),
                respond: Some(respond),
            });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    panel.update(cx, |panel, cx| panel.decide_approval(false, false, cx));
    panel.read_with(cx, |panel, _| {
        assert!(
            panel.active_run().unwrap().approvals.is_empty(),
            "答复之后卡片该收走"
        );
        let Some(ChatMessage {
            body:
                MessageBody::Command {
                    status: CommandStatus::Denied,
                    command,
                    ..
                },
            ..
        }) = panel.messages.last()
        else {
            panic!("拒绝该落一张 Denied 卡片");
        };
        assert_eq!(command.as_ref(), "systemctl restart nginx");
    });
    assert_eq!(
        decision.now_or_never().and_then(Result::ok),
        Some(ApprovalDecision::Deny),
        "运行侧该收到 ApprovalDecision::Deny"
    );
}

fn upload_request(overwrite: bool) -> crate::assistant::TransferRequest {
    crate::assistant::TransferRequest {
        direction: TransferDirection::Upload,
        local: "/home/kali/dist".into(),
        remote: "/opt/app".into(),
        overwrite,
    }
}

/// 传输的审核卡片也要画得通（含"将覆盖"那行），拒绝落一张 Denied 的
/// 传输卡片，两端路径照审核卡片上写的。
#[gpui_kit::test]
fn denying_a_transfer_records_a_transfer_card(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());

    let (respond, decision) = oneshot::channel();
    panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        panel
            .runs
            .get_mut(&conv_id)
            .unwrap()
            .approvals
            .push_back(PendingApproval {
                sessions: vec!["web-01".into()],
                proposal: Proposal::Transfer(upload_request(true)),
                respond: Some(respond),
            });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    panel.update(cx, |panel, cx| panel.decide_approval(false, false, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        let Some(ChatMessage {
            body: MessageBody::Transfer(card),
            ..
        }) = panel.messages.last()
        else {
            panic!("拒绝该落一张传输卡片");
        };
        assert_eq!(card.status, CommandStatus::Denied);
        assert_eq!(card.source.as_ref(), "/home/kali/dist");
        assert_eq!(card.destination.as_ref(), "/opt/app");
    });
    assert_eq!(
        decision.now_or_never().and_then(Result::ok),
        Some(ApprovalDecision::Deny)
    );
}

/// 一次传输在对话里只占**一行**：开始摆一张带进度条的卡片，进度只改数，
/// 结束把同一行换成搬完的那张、交出去落库 —— 不是再追加一张。
#[gpui_kit::test]
fn a_transfer_card_lives_in_one_row_from_start_to_finish(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());
    let planned = TransferCard::planned("web-01".into(), &upload_request(false), CommandStatus::Ok);

    let conv_id = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        let saved = panel.transfer_update_for(
            &conv_id,
            TransferUpdate::Started {
                id: 7,
                card: planned.clone(),
            },
            cx,
        );
        assert!(saved.is_none(), "开始那张不落库");
        // 目录还没走完，总数是 0：进度条转着等。
        panel.transfer_update_for(
            &conv_id,
            TransferUpdate::Progress {
                id: 7,
                transferred: 0,
                total: 0,
            },
            cx,
        );
        conv_id
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.update(cx, |panel, cx| {
        panel.transfer_update_for(
            &conv_id,
            TransferUpdate::Progress {
                id: 7,
                transferred: 512,
                total: 2048,
            },
            cx,
        );
        assert_eq!(panel.runs[&conv_id].transfers[&7].transferred, 512);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let done = TransferCard {
        destination: "/opt/app/dist".into(),
        files: 3,
        bytes: 2048,
        ..planned
    };
    panel.update(cx, |panel, cx| {
        let saved = panel.transfer_update_for(
            &conv_id,
            TransferUpdate::Finished {
                id: 7,
                card: done.clone(),
            },
            cx,
        );
        assert_eq!(
            saved,
            Some(MessageBody::Transfer(done.clone())),
            "结束那张该交出去落库"
        );
        assert_eq!(panel.messages.len(), 1, "结束是换掉那一行，不是再追加一张");
        assert_eq!(panel.messages[0].body, MessageBody::Transfer(done));
        assert!(panel.runs[&conv_id].transfers.is_empty());
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 运行侧没报结束就收摊了：那张卡片别一直写着"传输中"。
#[gpui_kit::test]
fn an_abandoned_transfer_is_marked_failed(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());
    panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        let card =
            TransferCard::planned("web-01".into(), &upload_request(false), CommandStatus::Ok);
        panel.transfer_update_for(&conv_id, TransferUpdate::Started { id: 1, card }, cx);
        panel.abandon_transfers_for(&conv_id, cx);
        assert!(panel.runs[&conv_id].transfers.is_empty());
        let MessageBody::Transfer(card) = &panel.messages[0].body else {
            panic!("该是传输卡片");
        };
        assert_eq!(card.status, CommandStatus::Failed);
    });
}

/// 写本机文件的审核卡片画得通（带正文开头、覆盖与敏感两行提醒），拒绝
/// 落一张命令卡片，来处写"本机"。
#[gpui_kit::test]
fn denying_a_local_write_records_a_card_from_this_computer(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());
    let review = LocalReview {
        action: LocalAction::Write {
            path: "/home/kali/.ssh/config".into(),
            content: (1..40).map(|n| format!("line {n}\n")).collect(),
            overwrite: true,
        },
        sensitive: true,
        replaces: true,
    };

    let (respond, decision) = oneshot::channel();
    panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        panel
            .runs
            .get_mut(&conv_id)
            .unwrap()
            .approvals
            .push_back(PendingApproval {
                sessions: vec![crate::assistant::local::local_label()],
                proposal: Proposal::Local(review.clone()),
                respond: Some(respond),
            });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    panel.update(cx, |panel, cx| panel.decide_approval(false, false, cx));
    panel.read_with(cx, |panel, _| {
        let Some(ChatMessage {
            body:
                MessageBody::Command {
                    status: CommandStatus::Denied,
                    command,
                    session,
                    ..
                },
            ..
        }) = panel.messages.last()
        else {
            panic!("拒绝该落一张 Denied 卡片");
        };
        assert_eq!(command.as_ref(), review.action.describe());
        assert_eq!(session, &crate::assistant::local::local_label());
    });
    assert_eq!(
        decision.now_or_never().and_then(Result::ok),
        Some(ApprovalDecision::Deny)
    );
}

/// 标签条上打开侧边会话栏的那颗按钮得真的画在屏幕上。
///
/// 栽过一次：顺手实现了 [`Panel::tab_name`]，而 `render_tabs` 一看它有值
/// 就整个换掉标题元素画一个纯字符串 —— 会话栏开关连画都不画，换会话的入口
/// 当场没了，而 `cargo check` 和别的测试一个字都不会说。
#[gpui_kit::test]
fn the_tab_bar_keeps_the_conversation_menu(cx: &mut gpui_kit::TestAppContext) {
    let (_harness, cx) = dock_harness(cx, sample_messages());
    assert!(
        cx.debug_bounds(CONVERSATION_MENU_SELECTOR).is_some(),
        "标签条上没有打开侧边会话栏的入口了"
    );
}

/// 流式输出：一轮里的增量接在同一条消息上，说完了整条换成规范全文，
/// 下一轮另起一条。
#[gpui_kit::test]
fn streaming_appends_within_a_turn_and_replaces_at_the_end(cx: &mut gpui_kit::TestAppContext) {
    fn text_of(message: &ChatMessage) -> &str {
        match &message.body {
            MessageBody::Text { text, .. } => text.as_ref(),
            MessageBody::Reasoning { .. }
            | MessageBody::Command { .. }
            | MessageBody::Transfer(_)
            | MessageBody::HostBinding { .. } => panic!("这条该是文字消息"),
        }
    }

    let (harness, cx) = dock_harness(cx, Vec::new());
    let panel = harness.read_with(cx, |harness, _| harness.assistant.clone());

    let conv_id = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "");
        panel.stream_delta_for(&conv_id, "根分区", cx);
        panel.stream_delta_for(&conv_id, "还有 ", cx);
        panel.stream_delta_for(&conv_id, "**28G**", cx);
        conv_id
    });
    // 一边流一边画：行高在变，虚拟列表得跟着重新量。
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 1, "一轮的增量该落在同一条消息上");
        assert_eq!(text_of(&panel.messages[0]), "根分区还有 **28G**");
        assert!(panel.runs[&conv_id].streaming.is_some(), "这一轮还没说完");
    });

    panel.update(cx, |panel, cx| {
        panel.end_turn_for(&conv_id, Some(reply("根分区还有 **28G** 可用。")), cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 1, "收尾不该再多出一条");
        assert_eq!(
            text_of(&panel.messages[0]),
            "根分区还有 **28G** 可用。",
            "收尾那份是替换，不是接在后面"
        );
        assert!(
            panel.runs[&conv_id].streaming.is_none(),
            "说完了就不在流里了"
        );
    });

    panel.update(cx, |panel, cx| {
        panel.stream_delta_for(&conv_id, "再看看内存", cx)
    });
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 2, "下一轮该另起一条");
        assert_eq!(text_of(&panel.messages[1]), "再看看内存");
    });
}

/// 复制键：画得出来，真按下去，消息原文就在剪贴板里。
#[gpui_kit::test]
fn copying_a_message_puts_its_source_on_the_clipboard(cx: &mut gpui_kit::TestAppContext) {
    const TEXT: &str = "根分区还有 **28G** 可用。";

    let (_root, _panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::text(TEXT),
        }],
    );

    let bounds = cx.debug_bounds(COPY_SELECTOR).expect("消息下面没有复制键");
    cx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(TEXT), "复制的该是 Markdown 原文");
}

/// 回车发送，Shift+回车只换行（零主机纯对话模式下也允许直接发送）。
#[gpui_kit::test]
fn shift_enter_breaks_the_line_instead_of_sending(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(assistant_config::single_model_for_test("test-model", false));

    let (_root, panel, cx) = root_harness(cx, Vec::new());
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.composer.update(cx, |composer, cx| {
                composer.set_value("看看磁盘还剩多少", window, cx);
            });
        });
    });

    let press_enter = |cx: &mut gpui_kit::VisualTestContext, shift: bool| {
        panel.update(cx, |panel, cx| {
            panel.composer.update(cx, |_, cx| {
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift,
                });
            });
        });
    };

    press_enter(cx, true);
    panel.read_with(cx, |panel, _| {
        assert!(panel.messages.is_empty(), "Shift+回车只换行，不该发出去");
        assert!(!panel.is_active_running());
    });

    press_enter(cx, false);
    panel.update(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 1, "回车该把这句发出去");
        assert!(panel.is_active_running());
        assert!(panel.active.is_some(), "发第一句该即时创建会话");
        panel.runs.clear();
    });
}

/// 在输入框里粘贴一张图：变成缩略图，规整到模型收的尺寸，点移除键消失。
#[gpui_kit::test]
fn pasting_an_image_attaches_it_instead_of_typing(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(assistant_config::single_model_for_test("test-model", true));

    let (_root, panel, cx) = root_harness(cx, Vec::new());
    paste_image(cx, &panel, png_bytes(3136, 100));

    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.drafts.len(), 1, "贴上的图该排到输入框上方");
        let image = panel.drafts[0].image.as_ref().expect("后台规整完该有图");
        assert_eq!(
            (image.width(), image.height()),
            (assistant::image::MAX_EDGE, 50),
            "该缩到模型收的尺寸"
        );
        assert!(
            panel.composer.read(cx).value().is_empty(),
            "图不该变成一串字插进输入框"
        );
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let remove = cx
        .debug_bounds(DRAFT_REMOVE_SELECTOR)
        .expect("缩略图上没有移除键");
    cx.simulate_click(remove.center(), gpui_kit::Modifiers::none());
    panel.read_with(cx, |panel, _| {
        assert!(panel.drafts.is_empty(), "按了移除键图还在");
    });
}

/// 模型没开看图：贴图一张都不收。
#[gpui_kit::test]
fn a_text_only_model_takes_no_images(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(assistant_config::AssistantConfig::default());

    let (_root, panel, cx) = root_harness(cx, Vec::new());
    paste_image(cx, &panel, png_bytes(32, 32));

    panel.read_with(cx, |panel, cx| {
        assert!(panel.drafts.is_empty(), "没开看图不该收图");
        assert!(panel.composer.read(cx).value().is_empty());
    });
}

/// 只贴了图、一个字没写也能发；还有图没规整完时不许发。
#[gpui_kit::test]
fn sending_takes_the_images_along(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(assistant_config::single_model_for_test("test-model", true));

    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let press_enter = |cx: &mut gpui_kit::VisualTestContext| {
        panel.update(cx, |panel, cx| {
            panel.composer.update(cx, |_, cx| {
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            });
        });
    };

    panel.update(cx, |panel, _| {
        panel.drafts.push(Draft {
            id: "d1".into(),
            image: None,
        });
    });
    press_enter(cx);
    panel.read_with(cx, |panel, _| {
        assert!(panel.messages.is_empty(), "还在规整的图不该跟着发出去");
        assert_eq!(panel.drafts.len(), 1);
    });

    panel.update(cx, |panel, _| panel.drafts[0].image = Some(sample_image()));
    press_enter(cx);
    panel.update(cx, |panel, _| {
        assert!(panel.drafts.is_empty(), "发出去之后输入行上的图该清空");
        let Some(ChatMessage {
            role: ChatRole::User,
            body: MessageBody::Text { text, images, .. },
            ..
        }) = panel.messages.last()
        else {
            panic!("该有一条提问上屏");
        };
        assert!(text.is_empty());
        assert_eq!(images, &vec![sample_image()]);
        assert!(panel.is_active_running());
        panel.runs.clear();
    });
}

/// 一轮的规范全文：只有正文。
fn reply(text: &str) -> TurnOutput {
    TurnOutput {
        text: text.into(),
        ..Default::default()
    }
}

/// 思考：默认收起不自动展开；用户点击标题后可手动展开或收起，且手动展开的条目不会在开始回答时被强行合上。
#[gpui_kit::test]
fn thinking_starts_collapsed_and_toggles_on_click(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());

    let conv_id = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "");
        panel.reasoning_delta_for(&conv_id, "用户问磁盘，", cx);
        panel.reasoning_delta_for(&conv_id, "先跑 df。", cx);
        conv_id
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 1, "一段思考的增量该落在同一条上");
        assert_eq!(
            panel.messages[0].body,
            MessageBody::Reasoning {
                text: "用户问磁盘，先跑 df。".into()
            }
        );
        assert!(panel.expanded.is_empty(), "思考默认不该自动展开");
    });
    assert!(
        cx.debug_bounds(REASONING_BODY_SELECTOR).is_none(),
        "默认状态下思考正文不该画出来"
    );

    // 用户点击标题：展开看到灰字正文。
    let head = cx
        .debug_bounds(REASONING_HEAD_SELECTOR)
        .expect("思考标题行没画出来");
    cx.simulate_click(head.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds(REASONING_BODY_SELECTOR).is_some(),
        "点击标题后思考正文该展开"
    );

    // 模型开口说话：用户手动展开的思考保持原样，不会强行合上。
    panel.update(cx, |panel, cx| {
        panel.stream_delta_for(&conv_id, "根分区还有 28G", cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.messages.len(), 2, "回复该另起一条");
        assert_eq!(panel.expanded.len(), 1, "手动展开的思考不该被强行收起");
    });
    assert!(cx.debug_bounds(REASONING_BODY_SELECTOR).is_some());

    // 再点一次标题收起。
    let head = cx
        .debug_bounds(REASONING_HEAD_SELECTOR)
        .expect("思考标题行还在");
    cx.simulate_click(head.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds(REASONING_BODY_SELECTOR).is_none(),
        "再点一次思考标题该收起"
    );

    let finished = panel.update(cx, |panel, cx| {
        panel.end_turn_for(
            &conv_id,
            Some(TurnOutput {
                reasoning: "用户问磁盘，先跑 df。".into(),
                text: "根分区还有 28G 可用。".into(),
                tokens_per_sec: Some(30.0),
            }),
            cx,
        )
    });
    assert_eq!(
        finished,
        [
            MessageBody::Reasoning {
                text: "用户问磁盘，先跑 df。".into()
            },
            MessageBody::reply("根分区还有 28G 可用。", Some(30.0)),
        ],
        "收尾要按屏上的先后交出两条去落库"
    );
    panel.read_with(cx, |panel, _| {
        let run = &panel.runs[&conv_id];
        assert!(run.reasoning.is_none() && run.streaming.is_none());
        assert_eq!(panel.messages.len(), 2, "收尾是替换，不多出一条");
        assert!(panel.expanded.is_empty());
    });
}

/// 构造一段多轮长对话（含超过 4KB 走异步解析的长 Markdown 回复、思考与命令卡）。
fn multi_turn_messages() -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    let long_markdown: String = (0..45)
            .map(|i| {
                format!(
                    "### 检查项 {i}\n\n系统在节点 `web-{i:02}` 上的 `/var/log/nginx/error.log` 出现上游超时，需要核对 `proxy_read_timeout` 与连接池上限配置，确保长连接复用稳定。\n\n"
                )
            })
            .collect();
    assert!(long_markdown.len() > 4 * 1024, "必须跨过 4KB 异步解析阈值");

    for turn in 0..7 {
        messages.push(ChatMessage {
            id: format!("u-{turn}").into(),
            role: ChatRole::User,
            body: MessageBody::text(format!("第 {turn} 轮排查：请检查服务状态与磁盘日志。")),
        });
        messages.push(ChatMessage {
            id: format!("r-{turn}").into(),
            role: ChatRole::Assistant,
            body: MessageBody::Reasoning {
                text: format!("第 {turn} 轮推理过程：先看日志再看进程。").into(),
            },
        });
        messages.push(ChatMessage {
            id: format!("c-{turn}").into(),
            role: ChatRole::Assistant,
            body: MessageBody::Command {
                command: format!("systemctl status app-{turn}").into(),
                session: "web-01".into(),
                output: "active (running)".into(),
                status: CommandStatus::Ok,
            },
        });
        let reply_text = if turn == 1 {
            long_markdown.clone()
        } else {
            format!(
                "第 {turn} 轮结论：\n\n- 服务 `app-{turn}` 运行正常\n- 根分区剩余空间充足\n\n```bash\nsystemctl status app-{turn}\n```"
            )
        };
        messages.push(ChatMessage {
            id: format!("a-{turn}").into(),
            role: ChatRole::Assistant,
            body: MessageBody::reply(reply_text, Some(38.0)).with_model("test-model"),
        });
    }
    messages
}

/// 多轮含 4KB+ 长回复的对话从底一路滚到第 0 条再点"回到最新"：量程恒定、严格单调不跳动。
#[gpui_kit::test]
fn multi_turn_transcript_scrolls_monotonically_without_jumping(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, multi_turn_messages());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (viewport, initial_max) = panel.read_with(cx, |panel, _| {
        assert!(panel.list_state.is_following_tail());
        (
            panel.list_state.viewport_bounds(),
            panel.list_state.max_offset_for_scrollbar().y,
        )
    });
    assert!(
        initial_max > px(1500.),
        "多轮含 4KB+ 长回复的对话应当远超一屏，实际 max={initial_max:?}"
    );
    assert!(
        cx.debug_bounds(JUMP_TO_LATEST_SELECTOR).is_none(),
        "停在底部时不该出现回到最新按钮"
    );

    let mut prev_offset = panel.read_with(cx, |panel, _| {
        -panel.list_state.scroll_px_offset_for_scrollbar().y
    });
    let mut steps = 0usize;
    while prev_offset > px(0.) {
        let step = px(120.);
        cx.simulate_event(gpui_kit::ScrollEvent {
            position: viewport.center(),
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), step)),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (max_now, next_offset) = panel.read_with(cx, |panel, _| {
            (
                panel.list_state.max_offset_for_scrollbar().y,
                -panel.list_state.scroll_px_offset_for_scrollbar().y,
            )
        });
        assert!(
            (max_now - initial_max).abs() < px(1.),
            "滚动到旧轮次（含 4KB+ 长回复）时总高度不该跳变：initial={initial_max:?} now={max_now:?}"
        );
        let expected = (prev_offset - step).max(px(0.));
        assert!(
            (next_offset - expected).abs() < px(1.5),
            "滚动偏移出现跳动或卡死：prev={prev_offset:?} next={next_offset:?} expected={expected:?}"
        );
        prev_offset = next_offset;
        steps += 1;
        assert!(steps < 200, "未能滚到顶部");
    }

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(panel.list_state.logical_scroll_top().offset_in_item, px(0.));
        assert!(!panel.list_state.is_following_tail());
    });
    let jump = cx
        .debug_bounds(JUMP_TO_LATEST_SELECTOR)
        .expect("向上滚动后应当显示回到最新按钮");
    cx.simulate_click(jump.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert!(
            panel.list_state.is_following_tail(),
            "点击回到最新应恢复跟尾"
        );
    });
    assert!(
        cx.debug_bounds(JUMP_TO_LATEST_SELECTOR).is_none(),
        "回到底部后回到最新按钮该收起"
    );
}

/// 离散鼠标滚轮（`ScrollDelta::Lines`）在助手对话面板里应通过动画帧平滑过渡。
#[gpui_kit::test]
fn discrete_wheel_scrolls_transcript_smoothly(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, multi_turn_messages());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (viewport, start) = panel.read_with(cx, |panel, _| {
        (
            panel.list_state.viewport_bounds(),
            -panel.list_state.scroll_px_offset_for_scrollbar().y,
        )
    });

    cx.simulate_event(gpui_kit::ScrollEvent {
        position: viewport.center(),
        delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, 3.0)),
        ..Default::default()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (after_first, active) = panel.read_with(cx, |panel, _| {
        (
            -panel.list_state.scroll_px_offset_for_scrollbar().y,
            panel.smooth_scroll.is_active(),
        )
    });
    assert!(active, "离散滚轮首帧后应处于平滑推进中");
    assert!(
        after_first < start && start - after_first < px(30.),
        "离散滚轮首帧只应移动一小步：start={start:?} after_first={after_first:?}"
    );

    let mut frames = 1usize;
    while panel.read_with(cx, |panel, _| panel.smooth_scroll.is_active()) && frames < 120 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(8));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        frames += 1;
    }
    let end = panel.read_with(cx, |panel, _| {
        assert!(!panel.smooth_scroll.is_active());
        -panel.list_state.scroll_px_offset_for_scrollbar().y
    });
    assert!(frames >= 6, "平滑滚轮应跨多帧落定，实际 {frames} 帧");
    assert!(
        end < after_first,
        "后续动画帧应继续平滑向上移动：after_first={after_first:?} end={end:?}"
    );
}

/// 带工具的一场在屏上必须是"思考 → 工具卡片 → 思考 → 回答"。
#[gpui_kit::test]
fn a_tool_run_reads_think_card_think_answer(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());

    let finished = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "");
        let mut finished = Vec::new();
        // 第一轮：想 → 一个空白的正文 → 叫工具 → 收尾（正文报成空串）。
        panel.reasoning_delta_for(&conv_id, "用户要看终端在跑什么，", cx);
        panel.stream_delta_for(&conv_id, "\n\n", cx);
        finished.extend(panel.end_turn_for(
            &conv_id,
            Some(TurnOutput {
                reasoning: "用户要看终端在跑什么，".into(),
                ..Default::default()
            }),
            cx,
        ));
        // 工具跑完，卡片上屏。
        panel.push_run_message(
            &conv_id,
            ChatMessage {
                id: "card".into(),
                role: ChatRole::Assistant,
                body: MessageBody::Command {
                    command: "读取终端输出（最近 30 行）".into(),
                    session: "web-01".into(),
                    output: "PING qq.com".into(),
                    status: CommandStatus::Ok,
                },
            },
            cx,
        );
        // 第二轮：再想 → 回答 → 收尾。
        panel.reasoning_delta_for(&conv_id, "是 ping qq.com。", cx);
        panel.stream_delta_for(&conv_id, "你当前执行的命令是 ping qq.com。", cx);
        finished.extend(panel.end_turn_for(
            &conv_id,
            Some(TurnOutput {
                reasoning: "是 ping qq.com。".into(),
                text: "你当前执行的命令是 ping qq.com。".into(),
                tokens_per_sec: Some(25.7),
            }),
            cx,
        ));
        finished
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let shape = |body: &MessageBody| match body {
        MessageBody::Reasoning { .. } => "思考",
        MessageBody::Command { .. }
        | MessageBody::Transfer(_)
        | MessageBody::HostBinding { .. } => "卡片",
        MessageBody::Text { .. } => "回答",
    };
    panel.read_with(cx, |panel, _| {
        let order: Vec<_> = panel.messages.iter().map(|m| shape(&m.body)).collect();
        assert_eq!(
            order,
            ["思考", "卡片", "思考", "回答"],
            "回答跑到卡片前面、或者多出一块空白了"
        );
    });
    assert_eq!(
        finished.iter().map(shape).collect::<Vec<_>>(),
        ["思考", "思考", "回答"]
    );
}

/// 模型首字迟迟不来时，停止要直接掐断当前会话等待，不影响后台其他会话。
#[gpui_kit::test]
fn stopping_aborts_a_run_waiting_for_the_model(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let run_handle = crate::db::runtime().spawn(std::future::pending::<anyhow::Result<()>>());
    let conv_id = cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let conv_id = attach_test_run(panel, "test-model");
            panel.runs.get_mut(&conv_id).unwrap().abort = Some(run_handle.abort_handle());
            panel.stop_active(window, cx);
            conv_id
        })
    });

    let error = crate::db::runtime().block_on(run_handle).unwrap_err();
    assert!(error.is_cancelled(), "停止后任务还在等模型返回");
    panel.read_with(cx, |panel, _| {
        let run = &panel.runs[&conv_id];
        assert!(run.cancel.load(Ordering::Relaxed));
        assert!(run.abort.is_none());
    });
}

/// 被停掉、出错时没等到收尾：想到一半、说到一半的照样留下来交去落库，两个槽也照样关掉。
#[gpui_kit::test]
fn an_interrupted_turn_keeps_what_was_streamed(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let (conv_id, finished) = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "");
        panel.reasoning_delta_for(&conv_id, "先看看", cx);
        panel.stream_delta_for(&conv_id, "根分区还", cx);
        let finished = panel.end_turn_for(&conv_id, None, cx);
        (conv_id, finished)
    });
    assert_eq!(
        finished,
        [
            MessageBody::Reasoning {
                text: "先看看".into()
            },
            MessageBody::text("根分区还"),
        ]
    );
    panel.read_with(cx, |panel, _| {
        let run = &panel.runs[&conv_id];
        assert_eq!(panel.messages.len(), 2);
        assert!(run.reasoning.is_none() && run.streaming.is_none());
    });
}

/// 模型的回复在复制键旁边写着 tokens/s；没测出速度的那一格不画。
#[gpui_kit::test]
fn a_reply_shows_its_speed_beside_the_copy_key(cx: &mut gpui_kit::TestAppContext) {
    let (_root, _panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::reply("根分区还有 28G。", Some(42.5)),
        }],
    );
    assert!(cx.debug_bounds(COPY_SELECTOR).is_some());
    assert!(
        cx.debug_bounds(SPEED_SELECTOR).is_some(),
        "复制键旁边该写着速度"
    );
    assert_eq!(format!("{:.1} tokens/s", 42.5_f32), "42.5 tokens/s");
}

#[gpui_kit::test]
fn a_reply_without_a_speed_draws_no_speed(cx: &mut gpui_kit::TestAppContext) {
    let (_root, _panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::text("根分区还有 28G。"),
        }],
    );
    assert!(cx.debug_bounds(COPY_SELECTOR).is_some());
    assert!(cx.debug_bounds(SPEED_SELECTOR).is_none());
}

/// 回复脚注里写着是哪个模型答的；没记模型的（老回复）那一格不画。
#[gpui_kit::test]
fn a_reply_names_the_model_that_wrote_it(cx: &mut gpui_kit::TestAppContext) {
    let (_root, _panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::reply("根分区还有 28G。", None).with_model("glm-4.5"),
        }],
    );
    assert!(
        cx.debug_bounds(MODEL_SELECTOR).is_some(),
        "复制键旁边该写着模型名"
    );
}

#[gpui_kit::test]
fn an_old_reply_draws_no_model_name(cx: &mut gpui_kit::TestAppContext) {
    let (_root, _panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::text("根分区还有 28G。"),
        }],
    );
    assert!(cx.debug_bounds(MODEL_SELECTOR).is_none());
}

/// 脚注只落在跑完那一场的最后一条回复上；正在跑的那一场整段都先不画。
#[test]
fn reply_footers_wait_for_the_last_reply_of_a_finished_run() {
    let message = |id: &str, role: ChatRole, body: MessageBody| ChatMessage {
        id: id.into(),
        role,
        body,
    };
    let card = || MessageBody::Command {
        command: "df -h /".into(),
        session: "web-01".into(),
        output: "/dev/vda1  40G  12G  28G  30% /".into(),
        status: CommandStatus::Ok,
    };
    let messages = vec![
        message("u1", ChatRole::User, MessageBody::text("看看磁盘")),
        message(
            "a1",
            ChatRole::Assistant,
            MessageBody::reply("我来查一下。", Some(40.0)),
        ),
        message("a2", ChatRole::Assistant, card()),
        message(
            "a3",
            ChatRole::Assistant,
            MessageBody::reply("还剩 28G。", Some(30.0)),
        ),
        message("u2", ChatRole::User, MessageBody::text("那内存呢")),
        message(
            "a4",
            ChatRole::Assistant,
            MessageBody::reply("也够。", Some(50.0)),
        ),
    ];
    assert_eq!(reply_footers(&messages, false), HashSet::from([3, 5]));
    assert_eq!(reply_footers(&messages[..5], true), HashSet::from([3]));
    assert!(reply_footers(&messages[..3], false).is_empty());
}

/// 一场还没跑完的运行里，屏上的回复下面先不摆脚注。
#[gpui_kit::test]
fn a_running_reply_draws_no_footer_yet(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(
        cx,
        vec![
            ChatMessage {
                id: "m1".into(),
                role: ChatRole::User,
                body: MessageBody::text("看看磁盘还剩多少"),
            },
            ChatMessage {
                id: "m2".into(),
                role: ChatRole::Assistant,
                body: MessageBody::reply("我来看看。", Some(42.5)).with_model("glm-4.5"),
            },
        ],
    );
    panel.update(cx, |panel, cx| {
        attach_test_run(panel, "glm-4.5");
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds(SPEED_SELECTOR).is_none(),
        "这一场还没跑完，不该先摆出速度"
    );
    assert!(
        cx.debug_bounds(MODEL_SELECTOR).is_none(),
        "这一场还没跑完，不该先摆出模型名"
    );
}

/// 一轮收尾时，回复记上这一场发起时用的模型 —— 跑到一半换模型不影响这一场。
#[gpui_kit::test]
fn a_finished_turn_is_tagged_with_the_run_model(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let finished = panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "model-a");
        panel.model_id = "model-b".into();
        panel.stream_delta_for(&conv_id, "根分区还有 28G。", cx);
        panel.end_turn_for(&conv_id, Some(reply("根分区还有 28G。")), cx)
    });
    assert_eq!(
        finished,
        [MessageBody::text("根分区还有 28G。").with_model("model-a")]
    );
}

/// 两家服务商、三个模型的配置：A 认两档思考，B 一档不认，C 只认开/关。
fn three_models() -> assistant_config::AssistantConfig {
    use crate::assistant::{ModelConfig, Provider};
    let model = |id: &str, efforts: Vec<ThinkingEffort>| ModelConfig {
        id: id.into(),
        name: format!("name-{id}"),
        vision: false,
        efforts,
        max_tokens: None,
    };
    assistant_config::AssistantConfig {
        providers: vec![
            Provider {
                id: "p1".into(),
                api_key: "sk-1".into(),
                models: vec![
                    model("a", vec![ThinkingEffort::Low, ThinkingEffort::High]),
                    model("b", Vec::new()),
                ],
                ..Default::default()
            },
            Provider {
                id: "p2".into(),
                api_key: "sk-2".into(),
                models: vec![model("c", vec![ThinkingEffort::None, ThinkingEffort::High])],
                ..Default::default()
            },
        ],
        default_model: "a".into(),
        default_effort: Some(ThinkingEffort::Low),
        auto_execute: false,
    }
}

/// 模型与思考强度按对话各记各的：在一段对话里换了的，换去别的对话再回来还是它；
/// 新开的空白对话从"最近挑的那个"起步。
#[gpui_kit::test]
fn each_conversation_keeps_its_own_model(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(three_models());
    let (_root, panel, cx) = root_harness(cx, Vec::new());

    let switch_to = |panel: &mut AssistantPanel, id: &str| {
        let id = SharedString::from(id.to_owned());
        panel.adopt_conversation(&id);
        panel.active = Some(id);
    };
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.conversations = vec![
                test_conversation(
                    "chat-1",
                    "t",
                    vec![BoundHost::new("host", "host")],
                    false,
                    "a",
                    Some(ThinkingEffort::High),
                ),
                test_conversation(
                    "chat-2",
                    "t",
                    vec![BoundHost::new("host", "host")],
                    false,
                    "c",
                    Some(ThinkingEffort::None),
                ),
                // 升级前的旧对话：没记过模型，用默认。
                test_conversation("chat-3", "t", Vec::new(), false, "", None),
            ];
            switch_to(panel, "chat-1");
            assert_eq!(
                (panel.model_id.as_ref(), panel.effort),
                ("a", Some(ThinkingEffort::High))
            );
            switch_to(panel, "chat-2");
            assert_eq!(
                (panel.model_id.as_ref(), panel.effort),
                ("c", Some(ThinkingEffort::None))
            );
            switch_to(panel, "chat-3");
            assert_eq!(
                (panel.model_id.as_ref(), panel.effort),
                ("a", Some(ThinkingEffort::Low)),
                "没记过的旧对话用默认"
            );

            // 在 chat-2 里换成 B：记到 chat-2 上，也成了新对话的起点。
            switch_to(panel, "chat-2");
            panel.choose_model("b".into(), cx);
            let chat2 = panel
                .conversations
                .iter()
                .find(|chat| chat.id.as_ref() == "chat-2")
                .unwrap();
            assert_eq!(chat2.model_id.as_ref(), "b");
            assert_eq!(assistant_config::global().default_model, "b");

            switch_to(panel, "chat-1");
            assert_eq!(panel.model_id.as_ref(), "a", "chat-1 不受 chat-2 的影响");

            panel.new_conversation(window, cx);
            assert_eq!(panel.model_id.as_ref(), "b", "新对话从最近挑的那个起步");
        });
    });
}

/// 换模型时思考强度按新模型认的档位退。
#[gpui_kit::test]
fn switching_models_settles_the_effort(cx: &mut gpui_kit::TestAppContext) {
    let _exclusive = assistant_config::exclusive_for_test();
    assistant_config::set_global(three_models());
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    panel.update(cx, |panel, cx| {
        panel.choose("a".into(), Some(ThinkingEffort::Low), cx);
        panel.choose_model("c".into(), cx);
        assert_eq!(panel.effort, Some(ThinkingEffort::High));
        panel.choose("c".into(), Some(ThinkingEffort::None), cx);
        panel.choose_model("b".into(), cx);
        assert_eq!(
            panel.effort,
            Some(ThinkingEffort::None),
            "B 不认任何档，原样留着"
        );
        panel.choose_model("c".into(), cx);
        assert_eq!(panel.effort, Some(ThinkingEffort::None));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 读终端只读存活的 SSH 会话：中心区停着空壳终端（无 SSH 连接）时，`open_sessions` 为空，
/// 读指定主机终端只拿到 `None`。
#[gpui_kit::test]
fn reading_the_terminal_needs_a_live_session(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx, Vec::new());
    let (dock_area, panel) = harness.read_with(cx, |harness, _| {
        (harness.dock_area.clone(), harness.assistant.clone())
    });
    cx.update(|window, cx| {
        let session = TerminalPanel::new_detached(dock_area.downgrade(), window, cx);
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(session),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();

    panel.read_with(cx, |panel, cx| {
        assert!(
            panel.open_sessions.is_empty(),
            "没有 SSH 连接的空壳终端不进已打开会话池"
        );
        assert_eq!(panel.read_terminal_for("web-01", 100, cx), None);
    });
}

/// 往剪贴板里放一张图，焦点放进输入框，派发一次 `Paste`，再等后台规整完。
fn paste_image(cx: &mut gpui_kit::VisualTestContext, panel: &Entity<AssistantPanel>, png: Vec<u8>) {
    cx.write_to_clipboard(ClipboardItem::new_image(&gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        png,
    )));
    cx.update(|window, cx| {
        let handle = panel.read(cx).composer.focus_handle(cx);
        window.focus(&handle, cx);
        window.dispatch_action(Box::new(gpui_kit::component::input::Paste), cx);
    });
    cx.run_until_parked();
}

/// 命令卡片一上屏是收着的：输出压根不画，点一下卡片头才摊开，再点一下收回去。
#[gpui_kit::test]
fn a_command_card_starts_collapsed(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(
        cx,
        vec![ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            body: MessageBody::Command {
                command: "df -h /".into(),
                session: "web-01".into(),
                output: "/dev/vda1  40G  12G  28G  30% /".into(),
                status: CommandStatus::Ok,
            },
        }],
    );

    let head = cx.debug_bounds(CARD_HEAD_SELECTOR).expect("卡片头没画出来");
    assert!(
        cx.debug_bounds(CARD_OUTPUT_SELECTOR).is_none(),
        "卡片一上屏就把输出摊开了"
    );

    cx.simulate_click(head.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    panel.read_with(cx, |panel, _| {
        assert!(panel.expanded.contains(&SharedString::from("m1")));
    });
    assert!(
        cx.debug_bounds(CARD_OUTPUT_SELECTOR).is_some(),
        "点开了还不见输出"
    );

    cx.simulate_click(head.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds(CARD_OUTPUT_SELECTOR).is_none(),
        "再点一下该收回去"
    );
}

fn fake_session_target(id: &str, name: &str) -> SessionTarget {
    use crate::ssh::SftpLaunch;
    let (handle, _) = crate::db::runtime().block_on(crate::ssh::exec::fake::connect("", "", true));
    SessionTarget {
        id: SharedString::from(id.to_owned()),
        name: SharedString::from(name.to_owned()),
        login: SharedString::from(format!("ops@{name}")),
        platform: "Linux".into(),
        handle,
        sftp: SftpLaunch::default(),
    }
}

/// 核心 V2 行为：切换中心区终端 / 编辑标签页只刷新 `open_sessions` 与 `active_terminal_host_id`，
/// **绝不**切走当前选中的 Agent 会话。
#[gpui_kit::test]
fn switching_tabs_does_not_switch_conversation(cx: &mut gpui_kit::TestAppContext) {
    use crate::ui::panels::SftpEditorPanel;

    let (harness, cx) = dock_harness(cx, Vec::new());
    let (dock_area, panel) = harness.read_with(cx, |harness, _| {
        (harness.dock_area.downgrade(), harness.assistant.clone())
    });

    // 先锁定用户正在查看的 Agent 会话 `chat-a`（绑定 web-01）。
    panel.update(cx, |panel, _| {
        panel.conversations = vec![
            test_conversation(
                "chat-a",
                "集群巡检",
                vec![BoundHost::new("web-01", "web-01")],
                false,
                "",
                None,
            ),
            test_conversation(
                "chat-b",
                "数据库慢查询",
                vec![BoundHost::new("db-01", "db-01")],
                false,
                "",
                None,
            ),
        ];
        panel.active = Some("chat-a".into());
    });

    // 依次打开两台主机的中心区标签页（带真实假 SSH 句柄）。
    for (id, name) in [("web-01", "web-01"), ("db-01", "db-01")] {
        let target = fake_session_target(id, name);
        cx.update(|window, cx| {
            let area = dock_area.upgrade().expect("dock 还在");
            let editor = cx.new(|cx| SftpEditorPanel::new_detached(Some(target), cx));
            area.update(cx, |area, cx| {
                area.add_panel_view(
                    panel_handle(editor),
                    DockPlacement::Center,
                    None,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    panel.read_with(cx, |panel, _| {
        assert_eq!(
            panel.active.as_deref(),
            Some("chat-a"),
            "切换中心区主机标签页绝不该切走当前 Agent 会话"
        );
        assert_eq!(
            panel.active_terminal_host_id.as_deref(),
            Some("db-01"),
            "应当感知中心区最新激活标签页的主机"
        );
        let open_ids: Vec<&str> = panel
            .open_sessions
            .iter()
            .map(|s| s.target.id.as_ref())
            .collect();
        assert_eq!(open_ids, vec!["web-01", "db-01"]);
    });
}

/// 确认决策 2 & 3：新建会话默认预勾当前激活终端，允许点 `×` 取消进入 0 主机纯对话，
/// 也支持主动勾选多台已打开会话。
#[gpui_kit::test]
fn new_conversation_prechecks_active_terminal_and_allows_unbinding(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::ui::panels::SftpEditorPanel;

    let (harness, cx) = dock_harness(cx, Vec::new());
    let (dock_area, panel) = harness.read_with(cx, |harness, _| {
        (harness.dock_area.downgrade(), harness.assistant.clone())
    });

    for (id, name) in [("web-01", "web-01"), ("db-01", "db-01")] {
        let target = fake_session_target(id, name);
        cx.update(|window, cx| {
            let area = dock_area.upgrade().expect("dock 还在");
            let editor = cx.new(|cx| SftpEditorPanel::new_detached(Some(target), cx));
            area.update(cx, |area, cx| {
                area.add_panel_view(
                    panel_handle(editor),
                    DockPlacement::Center,
                    None,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.new_conversation(window, cx);
            assert_eq!(
                panel.draft_hosts,
                vec![BoundHost::new("db-01", "db-01")],
                "发起新会话应默认预勾中心区当前激活终端"
            );

            // 手动取消预勾选 → 0 主机纯对话
            panel.unbind_host(&"db-01".into(), window, cx);
            assert!(
                panel.draft_hosts.is_empty(),
                "应允许手动取消进入 0 主机纯对话"
            );

            // 主动勾选多台主机
            panel.toggle_bound_host(BoundHost::new("web-01", "web-01"), window, cx);
            panel.toggle_bound_host(BoundHost::new("db-01", "db-01"), window, cx);
            assert_eq!(panel.draft_hosts.len(), 2);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 核心 V2 并发体验：会话 A 运行中且有待审批时，可自由切换到会话 B 或新开会话，
/// 后台增量继续写入 A 而不串台，切回 A 立刻恢复实时消息与审批卡。
#[gpui_kit::test]
fn switching_conversations_while_running_keeps_background_run_alive(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());

    let (respond, _rx) = oneshot::channel();
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.conversations = vec![
                test_conversation(
                    "chat-a",
                    "滚动重启",
                    vec![BoundHost::new("web-01", "web-01")],
                    false,
                    "test-model",
                    None,
                ),
                test_conversation("chat-b", "日常问答", Vec::new(), false, "test-model", None),
            ];
            panel.active = Some("chat-a".into());
            let run_a = attach_test_run(panel, "test-model");
            panel.stream_delta_for(&run_a, "正在排查 web-01...", cx);
            panel
                .runs
                .get_mut(&run_a)
                .unwrap()
                .approvals
                .push_back(PendingApproval {
                    sessions: vec!["web-01".into()],
                    proposal: Proposal::Command("systemctl reload nginx".into()),
                    respond: Some(respond),
                });

            // 运行中直接切换到空闲会话 B（不阻塞、不中止 A）
            panel.open_conversation("chat-b".into(), window, cx);
            assert_eq!(panel.active.as_deref(), Some("chat-b"));
            assert!(!panel.is_active_running(), "会话 B 自身不是运行态");
            assert!(
                panel.has_background_attention(),
                "后台会话 A 正在等待审批，抽屉入口该亮关注微点"
            );

            // 后台会话 A 继续吐流，不应串台到当前查看的会话 B
            panel.stream_delta_for(&run_a, " 发现上游超时。", cx);
            assert!(
                panel.messages.is_empty(),
                "后台运行中的增量绝不该污染当前查看的会话"
            );

            // 切回会话 A：无缝恢复实时消息流与待审批卡
            panel.open_conversation("chat-a".into(), window, cx);
            assert_eq!(panel.active.as_deref(), Some("chat-a"));
            assert!(panel.is_active_running());
            assert!(!panel.has_background_attention());
            assert_eq!(panel.messages.len(), 1);
            assert_eq!(
                panel.messages[0].body,
                MessageBody::text("正在排查 web-01... 发现上游超时。")
            );
            assert_eq!(panel.active_run().unwrap().approvals.len(), 1);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 确认决策 4：「全部批准（N 台）」放行所有排队的远端命令审批并传递 `approve_all_for_run: true`，
/// 但绝不绕过队列里的 SFTP 传输或本地写操作审批。
#[gpui_kit::test]
fn batch_approve_all_approves_queued_remote_commands_only(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());

    let (tx1, rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();
    let (tx_xfer, rx_xfer) = oneshot::channel();

    panel.update(cx, |panel, cx| {
        let conv_id = attach_test_run(panel, "test-model");
        let approvals = &mut panel.runs.get_mut(&conv_id).unwrap().approvals;
        approvals.push_back(PendingApproval {
            sessions: vec!["web-01".into(), "web-02".into()],
            proposal: Proposal::Command("df -h /".into()),
            respond: Some(tx1),
        });
        approvals.push_back(PendingApproval {
            sessions: vec!["db-01".into()],
            proposal: Proposal::Command("free -h".into()),
            respond: Some(tx2),
        });
        approvals.push_back(PendingApproval {
            sessions: vec!["web-01".into()],
            proposal: Proposal::Transfer(upload_request(false)),
            respond: Some(tx_xfer),
        });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    panel.update(cx, |panel, cx| panel.decide_approval(true, true, cx));

    assert_eq!(
        rx1.now_or_never().and_then(Result::ok),
        Some(ApprovalDecision::Approve {
            approve_all_for_run: true
        })
    );
    assert_eq!(
        rx2.now_or_never().and_then(Result::ok),
        Some(ApprovalDecision::Approve {
            approve_all_for_run: true
        })
    );
    assert!(
        rx_xfer.now_or_never().is_none(),
        "传输审核必须保留，不能被远端命令的「全部批准」绕过"
    );
    panel.read_with(cx, |panel, _| {
        let remaining = &panel.active_run().unwrap().approvals;
        assert_eq!(remaining.len(), 1);
        assert!(matches!(remaining[0].proposal, Proposal::Transfer(_)));
    });
}

/// 绑定方式 ②：AI 在对话中通过 `host_connection_ask` 弹出内联主机选择卡片（混合已连接与未连接主机），
/// 勾选确认后自动打开未连接主机的会话并全部绑定进 `HostPool`、记录 `HostBinding` 留痕。
#[gpui_kit::test]
fn ai_host_selection_card_binds_hosts_and_records_trace(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let (respond, answer) = oneshot::channel();
    let web_target = fake_session_target("web-01", "web-01");
    let db_target = fake_session_target("prod-db", "prod-db");
    let opened_ids = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let opened_for_hook = opened_ids.clone();

    panel.update(cx, |panel, cx| {
        // web-01 已在中心区打开，prod-db 尚未连接（确定后自动打开）
        panel.open_sessions = vec![OpenTerminalSession {
            target: web_target.clone(),
            panel: None,
        }];
        let db_for_hook = db_target.clone();
        panel.open_host_hook = Some(Rc::new(move |host_id, _, _| {
            opened_for_hook.lock().unwrap().push(host_id.to_owned());
            if host_id == "prod-db" {
                OpenHostAttempt::Ready(db_for_hook.clone())
            } else {
                OpenHostAttempt::Failed("unexpected host".into())
            }
        }));
        panel.conversations = vec![test_conversation(
            "chat-ai-sel",
            "排查连接数",
            Vec::new(),
            false,
            "test-model",
            None,
        )];
        panel.active = Some("chat-ai-sel".into());
        let conv_id = attach_test_run(panel, "test-model");
        panel.runs.get_mut(&conv_id).unwrap().host_selection = Some(PendingHostConnectionAsk {
            reason: "请选择需要检查连接数的节点（未连接主机确认后将自动打开）".into(),
            candidates: vec![
                HostConnectionCandidate {
                    id: "web-01".into(),
                    name: "web-01".into(),
                    group: "生产集群".into(),
                    login: "ops@10.0.1.11".into(),
                    platform: "Linux".into(),
                    tags: vec!["web".into()],
                    connected: true,
                    bound: false,
                },
                HostConnectionCandidate {
                    id: "prod-db".into(),
                    name: "prod-db".into(),
                    group: "生产集群".into(),
                    login: "root@10.0.2.21".into(),
                    platform: "Debian 12".into(),
                    tags: vec!["mysql".into()],
                    connected: false,
                    bound: false,
                },
            ],
            recommended: HashSet::from(["web-01".into()]),
            selected: HashSet::from(["web-01".into()]),
            phase: HostAskPhase::Selecting,
            auto_opened: HashSet::new(),
            respond: Some(respond),
        });
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            // 追加勾选未连接的 prod-db 后确认并自动连接
            panel.toggle_pending_host_selection(&"prod-db".into(), cx);
            panel.confirm_pending_host_connection(true, window, cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(
        *opened_ids.lock().unwrap(),
        vec!["prod-db".to_owned()],
        "只应对未连接主机触发自动打开，已连接的 web-01 不该重复打开"
    );
    assert_eq!(
        answer.now_or_never().and_then(Result::ok),
        Some(HostConnectionOutcome {
            skipped: false,
            connected_ids: vec!["web-01".into(), "prod-db".into()],
            newly_connected: vec!["prod-db".into()],
            failed: Vec::new(),
        })
    );
    panel.read_with(cx, |panel, _| {
        assert_eq!(
            panel.active_bound_hosts(),
            vec![
                BoundHost::new("web-01", "web-01"),
                BoundHost::new("prod-db", "prod-db"),
            ]
        );
        let live_ids: Vec<SharedString> = panel
            .active_run()
            .unwrap()
            .pool
            .bound()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(
            live_ids,
            vec![SharedString::from("web-01"), "prod-db".into()],
            "自动连上的主机句柄必须立刻进入 HostPool"
        );
        assert_eq!(
            panel.messages.last().map(|m| &m.body),
            Some(&MessageBody::HostBinding {
                hosts: vec!["web-01".into(), "prod-db".into()],
            })
        );
    });
}

/// `host_connection_ask` 异步拨号过程：进入 `Connecting` 进度态能正常绘制，
/// 收到 `SessionEvent::DialFailed` 后立刻收口并把失败原因回传给模型，不会卡死。
#[gpui_kit::test]
fn host_connection_ask_waits_for_async_dial_and_handles_failure(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    let (respond, answer) = oneshot::channel();
    let dialing_holder: Arc<std::sync::Mutex<Option<Entity<TerminalPanel>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let holder_for_hook = dialing_holder.clone();

    panel.update(cx, |panel, cx| {
        let dock = panel.dock_area.clone();
        panel.open_host_hook = Some(Rc::new(move |_, window, cx| {
            let term = TerminalPanel::new_detached(dock.clone(), window, cx);
            *holder_for_hook.lock().unwrap() = Some(term.clone());
            OpenHostAttempt::Dialing(term)
        }));
        panel.conversations = vec![test_conversation(
            "chat-dial",
            "连接数据库",
            Vec::new(),
            false,
            "test-model",
            None,
        )];
        panel.active = Some("chat-dial".into());
        let conv_id = attach_test_run(panel, "test-model");
        panel.runs.get_mut(&conv_id).unwrap().host_selection = Some(PendingHostConnectionAsk {
            reason: "连接 broken-db".into(),
            candidates: vec![HostConnectionCandidate {
                id: "broken-db".into(),
                name: "broken-db".into(),
                group: "测试".into(),
                login: "ops@10.0.9.9".into(),
                platform: "Linux".into(),
                tags: Vec::new(),
                connected: false,
                bound: false,
            }],
            recommended: HashSet::from(["broken-db".into()]),
            selected: HashSet::from(["broken-db".into()]),
            phase: HostAskPhase::Selecting,
            auto_opened: HashSet::new(),
            respond: Some(respond),
        });
        cx.notify();
    });

    // 确认后进入异步拨号进度态
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.confirm_pending_host_connection(true, window, cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    panel.read_with(cx, |panel, _| {
        let sel = panel
            .active_run()
            .unwrap()
            .host_selection
            .as_ref()
            .expect("拨号进行中卡片应保持在进度态");
        assert!(matches!(sel.phase, HostAskPhase::Connecting { .. }));
    });

    // 模拟终端拨号失败事件：卡片立刻收口并向模型回报失败原因
    let term = dialing_holder
        .lock()
        .unwrap()
        .clone()
        .expect("hook 应打开终端面板");
    term.update(cx, |_, cx| {
        cx.emit(SessionEvent::DialFailed);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let outcome = answer
        .now_or_never()
        .and_then(Result::ok)
        .expect("拨号失败后应立即回传 HostConnectionOutcome");
    assert!(!outcome.skipped);
    assert!(outcome.connected_ids.is_empty());
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0.as_ref(), "broken-db");
    panel.read_with(cx, |panel, _| {
        assert!(panel.active_run().unwrap().host_selection.is_none());
    });
}

/// 后台生成完简短标题后回写面板内存快照：标题栏立刻读到新标题，
/// 对话已不在列表里时静默跳过。
#[gpui_kit::test]
fn applying_generated_title_updates_the_active_chat_header(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    panel.update(cx, |panel, cx| {
        panel.conversations = vec![test_conversation(
            "chat-1",
            "帮我看看 nginx 为什么一直报 502…",
            vec![BoundHost::new("web-01", "web-01")],
            false,
            "",
            None,
        )];
        panel.active = Some("chat-1".into());

        panel.apply_conversation_title(&"chat-1".into(), "排查 Nginx 502 超时".into(), cx);
        assert_eq!(panel.conversation_title().as_ref(), "排查 Nginx 502 超时");

        panel.apply_conversation_title(&"chat-gone".into(), "无效标题".into(), cx);
        assert_eq!(panel.conversation_title().as_ref(), "排查 Nginx 502 超时");
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 空态运维起手面板与已绑定主机离线提示都要能干净画通，点快捷排障条能填入输入框。
#[gpui_kit::test]
fn empty_state_launchpad_fills_composer_and_renders_cleanly(cx: &mut gpui_kit::TestAppContext) {
    let (_root, panel, cx) = root_harness(cx, Vec::new());
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_sidebar_mode(true);
            panel.fill_starter("检查 CPU 与磁盘占用".into(), window, cx);
            assert_eq!(
                panel.composer.read(cx).value().as_ref(),
                "检查 CPU 与磁盘占用"
            );
            // 模拟绑定的主机已关闭：多主机条与离线提醒条都要画通。
            panel.draft_hosts = vec![BoundHost::new("web-prod-01", "web-prod-01")];
            cx.notify();
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

#[test]
fn path_basename_extracts_compact_signals() {
    assert_eq!(path_basename("./deploy/nginx.conf"), "nginx.conf");
    assert_eq!(path_basename("/var/log/nginx/"), "nginx");
    assert_eq!(path_basename(r"C:\Users\ops\app.yml"), "app.yml");
    assert_eq!(path_basename("/"), "/");
}

/// 把面板当窗口的根视图画两帧，不进 Dock —— 要按下去的测试用这个。
fn root_harness(
    cx: &mut gpui_kit::TestAppContext,
    messages: Vec<ChatMessage>,
) -> (
    Entity<gpui_kit::component::Root>,
    Entity<AssistantPanel>,
    &mut gpui_kit::VisualTestContext,
) {
    use gpui_kit::component::Root;

    let service = AssistantService::in_memory_blocking();
    cx.update(gpui_kit::init);
    let mut panel = None;
    let (root, cx) = cx.add_window_view(|window, cx| {
        let dock_area = cx.new(|cx| DockArea::new("assistant-root-test", None, window, cx));
        let assistant = cx.new(|cx| {
            AssistantPanel::from_snapshot(service, dock_area.downgrade(), messages, window, cx)
        });
        panel = Some(assistant.clone());
        Root::new(assistant, window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (root, panel.expect("面板刚建出来"), cx)
}

/// 把面板停进右侧 dock 里画一帧，和真实应用一样。
fn dock_harness(
    cx: &mut gpui_kit::TestAppContext,
    messages: Vec<ChatMessage>,
) -> (Entity<Harness>, &mut gpui_kit::VisualTestContext) {
    let service = AssistantService::in_memory_blocking();
    cx.update(gpui_kit::init);
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let (dock_area, skin) = DockSkin::dock_area("assistant-test-dock", Some(1), window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);
        let assistant = cx.new(|cx| {
            AssistantPanel::from_snapshot(service, dock_area.downgrade(), messages, window, cx)
        });
        dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Right,
                DockLayout::tabs().panel_view(panel_handle(assistant.clone()), cx),
                window,
                cx,
            );
        });
        Harness {
            dock_area,
            assistant,
            _skin: skin,
        }
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (harness, cx)
}

struct Harness {
    dock_area: Entity<DockArea>,
    assistant: Entity<AssistantPanel>,
    _skin: Rc<gpui_kit::component::dock::DockSkin>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.dock_area.clone())
    }
}
