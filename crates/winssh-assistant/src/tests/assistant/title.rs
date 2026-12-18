use super::*;
use rig_agent::test_utils::MockCompletionModel;

#[test]
fn sanitize_title_strips_quotes_markdown_prefixes_and_punctuation() {
    assert_eq!(
        sanitize_title("  \"排查 Nginx 502 超时。\"  ").as_deref(),
        Some("排查 Nginx 502 超时")
    );
    assert_eq!(
        sanitize_title("标题：「清理 /var/log 磁盘空间」！").as_deref(),
        Some("清理 /var/log 磁盘空间")
    );
    assert_eq!(
        sanitize_title("## **Title: Fix Docker port conflict**\nExtra details").as_deref(),
        Some("Fix Docker port conflict")
    );
    assert_eq!(
        sanitize_title("`检查 systemd 服务状态`").as_deref(),
        Some("检查 systemd 服务状态")
    );
}

#[test]
fn sanitize_title_drops_leaked_think_blocks_and_empty_text() {
    assert_eq!(
        sanitize_title("<think>用户在问磁盘空间，总结一下</think>\n清理根分区磁盘空间").as_deref(),
        Some("清理根分区磁盘空间")
    );
    assert_eq!(sanitize_title("<think>只有思考没有正文</think>"), None);
    assert_eq!(sanitize_title("<think>没闭合的思考"), None);
    assert_eq!(sanitize_title("   \n\t  "), None);
}

#[test]
fn sanitize_title_clips_overlong_titles_at_char_boundary() {
    let long = "这是一段非常非常长完全超出二十八个字上限的服务器排障对话标题用来验证截断逻辑";
    let got = sanitize_title(long).unwrap();
    assert_eq!(got.chars().count(), MAX_TITLE_CHARS + 1);
    assert!(got.ends_with('…'));
}

#[test]
fn clip_excerpt_keeps_head_and_tail_for_long_logs() {
    let head = "A".repeat(TITLE_INPUT_LIMIT + 100);
    let tail = "帮我看下这个报错怎么修";
    let input = format!("{head}\n{tail}");
    let clipped = clip_excerpt(&input);
    assert!(clipped.starts_with(&"A".repeat(50)));
    assert!(clipped.ends_with(tail));
    assert!(clipped.contains("\n…\n"));
}

#[test]
fn generate_with_model_produces_clean_short_title() {
    winssh_db::runtime().block_on(async {
        let model = MockCompletionModel::text("「排查 Nginx 502 超时」。");
        let target = ModelTarget {
            model: "test-model".into(),
            api_key: "sk-test".into(),
            ..Default::default()
        };
        let title = generate_with_model(
            model.clone().into(),
            &target,
            "Nginx 突然大量 502，帮我看下日志和 8080 端口",
        )
        .await
        .unwrap();
        assert_eq!(title.as_deref(), Some("排查 Nginx 502 超时"));

        let requests = model.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].tools.is_empty(), "标题生成不该挂任何工具");
    });
}
