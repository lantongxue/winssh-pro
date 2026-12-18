
use super::*;
use crate::assistant::TransferDirection;
use sea_orm::EntityTrait as _;

fn host(id: &str) -> BoundHost {
    BoundHost::new(id, id)
}

/// 对话与多种消息的整条来回：建对话、塞消息、读回来一字不差、
/// 删对话连消息与绑定主机一起没了。
#[test]
fn conversations_and_messages_round_trip() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        assert!(service.list_conversations().await.unwrap().is_empty());

        let chat = service
            .create_conversation(
                "帮我看看 web-01 上 nginx 为什么起不来，然后修好它",
                &[host("host-a")],
                "",
                None,
            )
            .await
            .unwrap();
        assert!(chat.title.starts_with("帮我看看 web-01"));
        assert_eq!(chat.hosts, vec![host("host-a")]);

        service
            .append_message(&chat.id, ChatRole::User, MessageBody::text("nginx 起不来"))
            .await
            .unwrap();
        service
            .append_message(
                &chat.id,
                ChatRole::Assistant,
                MessageBody::Command {
                    command: "systemctl status nginx".into(),
                    session: "web-01".into(),
                    output: "inactive (dead)".into(),
                    status: CommandStatus::Failed,
                },
            )
            .await
            .unwrap();
        service
            .append_message(
                &chat.id,
                ChatRole::Assistant,
                MessageBody::HostBinding {
                    hosts: vec!["web-01".into(), "web-02".into()],
                },
            )
            .await
            .unwrap();

        let messages = service.messages(&chat.id).await.unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, ChatRole::User);
        assert_eq!(messages[0].body, MessageBody::text("nginx 起不来"));
        assert_eq!(
            messages[1].body,
            MessageBody::Command {
                command: "systemctl status nginx".into(),
                session: "web-01".into(),
                output: "inactive (dead)".into(),
                status: CommandStatus::Failed,
            }
        );
        assert_eq!(
            messages[2].body,
            MessageBody::HostBinding {
                hosts: vec!["web-01".into(), "web-02".into()],
            }
        );

        service.delete_conversation(&chat.id).await.unwrap();
        assert!(service.list_conversations().await.unwrap().is_empty());
        assert!(
            service.messages(&chat.id).await.unwrap().is_empty(),
            "外键该把消息连带删光"
        );
        let left_hosts = ai_conversation_host::Entity::find()
            .all(&service.db)
            .await
            .unwrap();
        assert!(left_hosts.is_empty(), "外键该把主机绑定记录连带删光");
    });
}

/// 传输卡片也要能原样存了再读回来。
#[test]
fn transfer_cards_round_trip() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let chat = service
            .create_conversation("传一下日志", &[host("host-a")], "", None)
            .await
            .unwrap();
        let card = TransferCard {
            direction: TransferDirection::Download,
            session: "web-01".into(),
            source: "/var/log/nginx/error.log".into(),
            destination: "/home/kali/Downloads/error.log".into(),
            status: CommandStatus::Failed,
            files: 3,
            bytes: 12_345,
            error: "No space left on device".into(),
        };
        service
            .append_message(
                &chat.id,
                ChatRole::Assistant,
                MessageBody::Transfer(card.clone()),
            )
            .await
            .unwrap();
        let read = service.messages(&chat.id).await.unwrap();
        assert_eq!(read.last().unwrap().body, MessageBody::Transfer(card));
    });
}

/// 带图的提问：图的字节、格式、尺寸与先后一字不差地读回来，删对话两层级联删光。
#[test]
fn images_round_trip_with_their_message() {
    fn png(width: u32, height: u32) -> ChatImage {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        ChatImage::prepare(&bytes).unwrap()
    }

    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let chat = service
            .create_conversation("这个报错是什么意思", &[], "", None)
            .await
            .unwrap();
        let shots = vec![png(40, 30), png(8, 8)];
        service
            .append_message(
                &chat.id,
                ChatRole::User,
                MessageBody::Text {
                    text: "这个报错是什么意思".into(),
                    images: shots.clone(),
                    tokens_per_sec: None,
                    model: None,
                },
            )
            .await
            .unwrap();
        service
            .append_message(
                &chat.id,
                ChatRole::Assistant,
                MessageBody::text("是磁盘满了"),
            )
            .await
            .unwrap();

        let messages = service.messages(&chat.id).await.unwrap();
        let MessageBody::Text { text, images, .. } = &messages[0].body else {
            panic!("第一条该是文字消息");
        };
        assert_eq!(text.as_ref(), "这个报错是什么意思");
        assert_eq!(images, &shots, "图要按原样、原顺序读回来");
        assert_eq!((images[0].width(), images[0].height()), (40, 30));
        assert_eq!(messages[1].body, MessageBody::text("是磁盘满了"));

        service.delete_conversation(&chat.id).await.unwrap();
        let left = ai_image::Entity::find().all(&service.db).await.unwrap();
        assert!(left.is_empty(), "删对话该把图连带删光");
    });
}

/// 模型的思考与带速度的回复原样落库与读回。
#[test]
fn reasoning_and_reply_speed_round_trip() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let chat = service
            .create_conversation("磁盘满了吗", &[host("host-a")], "", None)
            .await
            .unwrap();
        for (role, body) in [
            (ChatRole::User, MessageBody::text("磁盘满了吗")),
            (
                ChatRole::Assistant,
                MessageBody::Reasoning {
                    text: "先看 df，再看 inode".into(),
                },
            ),
            (
                ChatRole::Assistant,
                MessageBody::reply("根分区还有 28G。", Some(42.5)),
            ),
        ] {
            service.append_message(&chat.id, role, body).await.unwrap();
        }

        let bodies: Vec<_> = service
            .messages(&chat.id)
            .await
            .unwrap()
            .into_iter()
            .map(|message| message.body)
            .collect();
        assert_eq!(
            bodies,
            [
                MessageBody::text("磁盘满了吗"),
                MessageBody::Reasoning {
                    text: "先看 df，再看 inode".into(),
                },
                MessageBody::reply("根分区还有 28G。", Some(42.5)),
            ]
        );
    });
}

/// 标题：取第一行非空、超长截断、全空白给兜底名。
#[test]
fn titles_come_from_the_first_line() {
    assert_eq!(conversation_title("\n  查看磁盘  \n剩下的"), "查看磁盘");
    let long = "长".repeat(60);
    let title = conversation_title(&long);
    assert_eq!(title.chars().count(), TITLE_CHARS + 1, "截断后缀省略号");
    assert!(!conversation_title("   ").is_empty(), "空提问有兜底名");
}

/// 一段会话支持绑定 0 / 1 / N 台主机，支持中途增删改（自动去重保序），且置顶排在最前。
#[test]
fn multi_host_bindings_and_pinning_round_trip() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let pure = service
            .create_conversation("纯对话写脚本", &[], "", None)
            .await
            .unwrap();
        assert!(pure.hosts.is_empty(), "无主机对话应为空列表");

        let multi = service
            .create_conversation(
                "批量查 502",
                &[
                    BoundHost::new("h1", "web-01"),
                    BoundHost::new("h2", "web-02"),
                    BoundHost::new("h1", "web-01"),
                ],
                "",
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            multi.hosts,
            vec![
                BoundHost::new("h1", "web-01"),
                BoundHost::new("h2", "web-02"),
            ],
            "重复主机 id 应去重并保持顺序"
        );

        // 中途替换绑定主机（从 2 台改成 3 台，再到清空为纯对话）
        service
            .set_conversation_hosts(
                &multi.id,
                &[
                    BoundHost::new("h2", "web-02"),
                    BoundHost::new("h3", "db-01"),
                ],
            )
            .await
            .unwrap();
        // 置顶纯对话，验证列表置顶优先
        service
            .set_conversation_pinned(&pure.id, true)
            .await
            .unwrap();

        let listed = service.list_conversations().await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, pure.id, "置顶会话应排在最前");
        assert!(listed[0].pinned);
        assert!(listed[0].hosts.is_empty());
        assert_eq!(listed[1].id, multi.id);
        assert_eq!(
            listed[1].hosts,
            vec![
                BoundHost::new("h2", "web-02"),
                BoundHost::new("h3", "db-01"),
            ]
        );

        // 清空回纯对话
        service
            .set_conversation_hosts(&multi.id, &[])
            .await
            .unwrap();
        let listed = service.list_conversations().await.unwrap();
        assert!(listed[1].hosts.is_empty());
    });
}

/// 对话记着自己的模型与思考强度。
#[test]
fn conversations_remember_their_model_and_effort() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let chat = service
            .create_conversation(
                "看看负载",
                &[host("host-a")],
                "model-a",
                Some(ThinkingEffort::High),
            )
            .await
            .unwrap();
        assert_eq!(chat.model_id.as_ref(), "model-a");
        assert_eq!(chat.effort, Some(ThinkingEffort::High));

        service
            .set_conversation_model(&chat.id, "model-b", Some(ThinkingEffort::None))
            .await
            .unwrap();
        let listed = service.list_conversations().await.unwrap();
        assert_eq!(listed[0].model_id.as_ref(), "model-b");
        assert_eq!(listed[0].effort, Some(ThinkingEffort::None));

        service
            .set_conversation_model(&chat.id, "model-c", None)
            .await
            .unwrap();
        let listed = service.list_conversations().await.unwrap();
        assert_eq!(listed[0].effort, None, "清掉的强度读回来是没挑过");

        assert!(
            service
                .set_conversation_model("chat-gone", "model-a", None)
                .await
                .is_err(),
            "对话已经删了要说一声"
        );
    });
}

/// 回复记着是哪个模型说的，读回来还在。
#[test]
fn reply_model_round_trips() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let chat = service
            .create_conversation("磁盘", &[host("host-a")], "", None)
            .await
            .unwrap();
        let reply = MessageBody::reply("还有 28G。", Some(30.0)).with_model("glm-4.5");
        service
            .append_message(&chat.id, ChatRole::Assistant, reply.clone())
            .await
            .unwrap();
        service
            .append_message(&chat.id, ChatRole::User, MessageBody::text("好"))
            .await
            .unwrap();
        let bodies: Vec<_> = service
            .messages(&chat.id)
            .await
            .unwrap()
            .into_iter()
            .map(|message| message.body)
            .collect();
        assert_eq!(bodies, [reply, MessageBody::text("好")]);
    });
}

/// 自动生成的简短标题回写库里后读得回来，且不改动"最近动过"先后。
#[test]
fn renaming_a_conversation_persists_without_reordering() {
    db::runtime().block_on(async {
        let service = AssistantService::in_memory().await.unwrap();
        let first = service
            .create_conversation("先问第一段长长的问题", &[host("host-a")], "", None)
            .await
            .unwrap();
        let second = service
            .create_conversation("再问第二段", &[host("host-a")], "", None)
            .await
            .unwrap();

        service
            .rename_conversation(&first.id, "排查 Nginx 502 超时")
            .await
            .unwrap();

        let listed = service.list_conversations().await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, second.id, "改标题不该把旧对话顶到最前");
        assert_eq!(listed[1].id, first.id);
        assert_eq!(listed[1].title.as_ref(), "排查 Nginx 502 超时");

        assert!(
            service
                .rename_conversation("chat-gone", "新标题")
                .await
                .is_err(),
            "对话已经删了要报错"
        );
    });
}
