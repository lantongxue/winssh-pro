//! 为一段新对话自动生成简短标题（类似 Claude Code 的会话标题归纳）。
//!
//! 走的是同一套模型连接（[`crate::agent::completion_model`]），不挂工具、只跑一轮，
//! 失败或超时一律静默返回 `None` —— 建档时已经用首条提问截出了一份兜底标题，
//! 标题生成只是锦上添花，绝不拖慢或打断主对话。

use std::time::Duration;

use anyhow::Result;
use rig_agent::AgentBuilder;
use rig_core::DynModel;
use rig_core::operation::Completion;

use crate::{ModelTarget, ThinkingEffort, thinking};

/// 标题生成请求的超时上限。超了就直接放弃，留着兜底标题。
const TITLE_TIMEOUT: Duration = Duration::from_secs(15);

/// 喂给标题生成的上下文字符上限：粘了一大段报错日志进来时，取头尾各一段
/// 就够认出主题，不必把整段日志再发一遍。
const TITLE_INPUT_HEAD: usize = 500;
const TITLE_INPUT_TAIL: usize = 300;
const TITLE_INPUT_LIMIT: usize = TITLE_INPUT_HEAD + TITLE_INPUT_TAIL;

/// 生成出的标题最多留多少个字符，防模型无视字数约束写出一整句。
const MAX_TITLE_CHARS: usize = 28;

/// 关闭思考时的输出上限。Anthropic 接口必填 `max_tokens`，给 128 足够短标题。
const NO_THINKING_MAX_TOKENS: u64 = 128;

/// 只能开着思考的推理模型至少给这么多输出上限，避免全耗在思考上吐不出正文。
const THINKING_MIN_MAX_TOKENS: u64 = 1024;

const TITLE_PREAMBLE: &str = "\
Generate a very short, concise title for an SSH / server operations chat session \
based on the user's message.
Rules:
- Use the same language as the user's message.
- Keep it brief: 4 to 14 Chinese characters, or 2 to 6 English words.
- Output ONLY the title text: no quotes, no markdown, no prefixes (like \"Title:\"), \
and no trailing punctuation.
- Capture the concrete action and target (e.g., \"排查 Nginx 502 超时\", \
\"清理根分区磁盘空间\", \"Check Docker memory usage\").";

/// 为对话生成一个简短标题。必须在 tokio runtime 上运行。
///
/// 任何错误或超时交回给调用方决定如何记日志；调用方只需保留建档时的默认标题，
/// 绝不打断主对话。
pub async fn generate_title(target: ModelTarget, excerpt: String) -> Result<Option<String>> {
    if !target.ready() {
        return Ok(None);
    }
    let clipped = clip_excerpt(&excerpt);
    if clipped.is_empty() {
        return Ok(None);
    }
    let model = crate::agent::completion_model(&target)?;
    match tokio::time::timeout(TITLE_TIMEOUT, generate_with_model(model, &target, &clipped)).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!("title generation timed out"),
    }
}

/// 协议无关的单轮标题归纳；独立出来方便单测注入假模型。
async fn generate_with_model(
    model: DynModel<Completion>,
    target: &ModelTarget,
    excerpt: &str,
) -> Result<Option<String>> {
    let mut builder = AgentBuilder::new(model).preamble(TITLE_PREAMBLE);
    if let Some(params) =
        thinking::request_params(target.protocol, target.thinking_switch, target.effort)
    {
        builder = builder.additional_params(params);
    }
    let max_tokens = match target.effort {
        None | Some(ThinkingEffort::None) => NO_THINKING_MAX_TOKENS,
        Some(_) => target
            .request_max_tokens()
            .unwrap_or(THINKING_MIN_MAX_TOKENS)
            .max(THINKING_MIN_MAX_TOKENS),
    };
    let agent = builder.max_tokens(max_tokens).build();
    let result = agent.prompt(excerpt).max_turns(1).run().await?;
    Ok(sanitize_title(&result.output()))
}

/// 裁剪喂给标题模型的文本：短文本原样保留；超长文本保留开头与结尾（用户常把
/// 日志贴在前面、真正的问题写在末尾）。
fn clip_excerpt(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let count = trimmed.chars().count();
    if count <= TITLE_INPUT_LIMIT {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(TITLE_INPUT_HEAD).collect();
    let tail: String = trimmed.chars().skip(count - TITLE_INPUT_TAIL).collect();
    format!("{head}\n…\n{tail}")
}

/// 把模型吐出的原始文本规整成一行干净的标题；提不出有效内容时返回 `None`。
pub(crate) fn sanitize_title(raw: &str) -> Option<String> {
    let stripped = strip_think_blocks(raw);
    let line = stripped
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;

    let mut text = line.to_owned();
    // 剥掉常见前缀（模型偶尔会写 "Title: xxx" 或 "标题：xxx"）、外层引号/括号与末尾标点。
    // 末尾标点放进循环里：像 `「排查 Nginx 502」。` 这种标点落在引号外的情况，先剥
    // 句号才能在下一拍剥掉整对引号。
    loop {
        let before = text.clone();
        text = text
            .trim()
            .trim_start_matches(['#', '-', '*', '>', '•'])
            .trim()
            .to_owned();
        text = strip_known_prefix(&text).trim().to_owned();
        text = text
            .trim_end_matches([
                '。', '.', '！', '!', '？', '?', '：', ':', '；', ';', '，', ',',
            ])
            .trim()
            .to_owned();
        text = strip_wrapping_delimiters(&text).trim().to_owned();
        if text == before {
            break;
        }
    }

    // 合并内部连续空白。
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }

    if collapsed.chars().count() <= MAX_TITLE_CHARS {
        return Some(collapsed);
    }
    let mut clipped: String = collapsed.chars().take(MAX_TITLE_CHARS).collect();
    clipped.push('…');
    Some(clipped)
}

/// 剥掉兼容网关偶发混进正文的 `<think>…</think>` 标签块。
fn strip_think_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find("<think>") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after_open = &rest[start + "<think>".len()..];
        let after_lower = &lower[start + "<think>".len()..];
        match after_lower.find("</think>") {
            Some(end) => rest = &after_open[end + "</think>".len()..],
            // 没闭合：后面全是未完的思考，丢掉。
            None => break,
        }
    }
    out
}

fn strip_known_prefix(text: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "session title:",
        "chat title:",
        "title:",
        "标题：",
        "标题:",
        "会话标题：",
        "会话标题:",
    ];
    let lower = text.to_ascii_lowercase();
    for prefix in PREFIXES {
        if lower.starts_with(prefix) {
            return &text[prefix.len()..];
        }
    }
    text
}

fn strip_wrapping_delimiters(text: &str) -> &str {
    const PAIRS: &[(&str, &str)] = &[
        ("**", "**"),
        ("__", "__"),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("“", "”"),
        ("「", "」"),
        ("『", "』"),
        ("《", "》"),
    ];
    for &(open, close) in PAIRS {
        if let Some(inner) = text.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            return inner;
        }
    }
    text
}

#[cfg(test)]
#[path = "tests/assistant/title.rs"]
mod tests;
