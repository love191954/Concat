// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Copilot: the in-editor assistant. Talks to any OpenAI-compatible chat
//! completions server (a hosted provider or a local model such as Ollama,
//! LM Studio or llama.cpp) with tool calling, so the model can read the open
//! project and edit it through the window's own command path.
//!
//! Nothing here touches the document: [`run_turn`] runs the conversation and
//! hands each tool call to the caller's executor, which is where commands are
//! applied and where an edit becomes an undoable step.

use std::time::Duration;

use serde_json::{Value, json};

use crate::net::{self, Failure, Trust};

const CONNECT: Duration = Duration::from_secs(15);
const READ: Duration = Duration::from_secs(180);
/// How many tool-calling rounds one user message may take before giving up.
pub const MAX_ROUNDS: usize = 8;

/// Where the assistant's model is reached and which model to ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Base URL of an OpenAI-compatible API, such as
    /// `https://api.openai.com/v1` or `http://localhost:11434/v1`.
    pub base_url: String,
    /// Bearer token; empty for local servers that need none.
    pub api_key: String,
    /// Model name, such as `gpt-4o-mini` or `qwen2.5:7b`.
    pub model: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            base_url: "https://api.openai.com/v1".to_owned(),
            api_key: String::new(),
            model: "gpt-4o-mini".to_owned(),
        }
    }
}

impl Config {
    /// What the environment says: `CONCAT_COPILOT_BASE_URL`,
    /// `CONCAT_COPILOT_API_KEY` and `CONCAT_COPILOT_MODEL`, falling back to
    /// [`Config::default`].
    pub fn from_env() -> Config {
        let mut config = Config::default();
        if let Ok(url) = std::env::var("CONCAT_COPILOT_BASE_URL")
            && !url.trim().is_empty()
        {
            config.base_url = url;
        }
        if let Ok(key) = std::env::var("CONCAT_COPILOT_API_KEY") {
            config.api_key = key;
        }
        if let Ok(model) = std::env::var("CONCAT_COPILOT_MODEL")
            && !model.trim().is_empty()
        {
            config.model = model;
        }
        config
    }

    /// The `chat/completions` URL for this base.
    pub fn endpoint(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_owned()
        } else {
            format!("{base}/chat/completions")
        }
    }

    /// Whether the settings are usable, and what is missing when not.
    pub fn check(&self) -> Result<(), String> {
        if self.base_url.trim().is_empty() {
            return Err("请在 Copilot 设置里填写接口地址（Base URL）".to_owned());
        }
        if self.model.trim().is_empty() {
            return Err("请在 Copilot 设置里填写模型名称（Model）".to_owned());
        }
        Ok(())
    }
}

/// The system prompt: who the assistant is and how its tools behave.
pub fn system_prompt() -> String {
    "你是 Concat 剪辑软件内置的 AI 副驾（Copilot）。你可以直接操作当前打开的工程。\
可用工具：project_summary 读取工程概况（轨道/片段 id、起止时间、素材）；\
apply_edit 应用一条 Concat 编辑命令；undo / redo 撤销或重做一步；\
auto_cut_silence 按响度一键剪除片段里的静音段（无需字幕）。\n\
apply_edit 的 command 是 Concat wire 命令对象，用 op 字段标明操作，字段名为 camelCase，例如：\n\
{\"op\":\"splitClips\",\"clipIds\":[\"c1\"],\"time\":2.0}（在时间线 2.0 秒处切开片段）\n\
{\"op\":\"removeClips\",\"clipIds\":[\"c1\"],\"ripple\":true}（删除片段并合拢空隙）\n\
{\"op\":\"trimClip\",\"clipId\":\"c1\",\"edge\":\"start\",\"delta\":1.0,\"ripple\":false}\n\
{\"op\":\"addTextClip\",\"start\":1.0,\"duration\":3.0,\"above\":true}（新增文字片段）\n\
{\"op\":\"batch\",\"commands\":[ ...多条命令... ]}（一次完成多步，算一步撤销）\n\
先用 project_summary 了解工程再动手；命令报错会原样返回原因，可据此修正重试。\n\
每次 apply_edit 都是一步可撤销的编辑；用中文简洁回答，说明你做了什么、结果如何。"
        .to_owned()
}

/// The tools offered to the model, as OpenAI `tools` entries.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "project_summary",
                "description": "读取当前工程的概况：名称、时长、帧率、画面尺寸、播放头、选中的片段，以及每条轨道上的片段（id、类型、轨道、开始秒、时长、素材路径）。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "apply_edit",
                "description": "对当前工程应用一条 Concat wire 编辑命令（如 splitClips、removeClips、trimClip、addTextClip、batch 等，字段为 camelCase，用 op 字段标明操作）。成功返回 createdId；失败返回错误原因。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "object", "description": "Concat wire 命令对象，例如 {\"op\":\"splitClips\",\"clipIds\":[\"c1\"],\"time\":2.0}" }
                    },
                    "required": ["command"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "undo",
                "description": "撤销当前工程的上一步编辑。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "redo",
                "description": "重做当前工程刚刚撤销的一步。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "auto_cut_silence",
                "description": "按响度分析当前工程里一个片段并剪掉静音段（不需要字幕），整批算一步撤销。不传 clipId 时取时间线上最早的有声音片段。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "要处理的片段 id，可省略" },
                        "thresholdDb": { "type": "number", "description": "静音阈值 dBFS，默认 -35，范围 -60 到 -5" }
                    }
                }
            }
        }),
    ]
}

/// One request to a chat completions server: returns the assistant
/// `message` object (with `content` and optional `tool_calls`).
pub fn chat(config: &Config, messages: &[Value], tools: &[Value]) -> Result<Value, String> {
    config.check()?;
    let mut body = json!({ "model": config.model.trim(), "messages": messages });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }
    let body = body.to_string();
    let key = config.api_key.trim().to_owned();
    let response = net::post_json(
        &config.endpoint(),
        CONNECT,
        READ,
        Trust::System,
        &|request| {
            let request = request.set("User-Agent", "Concat-Copilot");
            if key.is_empty() {
                request
            } else {
                request.set("Authorization", &format!("Bearer {key}"))
            }
        },
        &body,
    );
    let response = match response {
        Ok(response) => response,
        Err(failure) => return Err(describe(*failure)),
    };
    let text = response
        .into_string()
        .map_err(|error| format!("无法读取模型回复：{error}"))?;
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|error| format!("模型回复不是 JSON：{error}（{}）", brief(&text)))?;
    if let Some(message) = parsed.pointer("/choices/0/message") {
        return Ok(message.clone());
    }
    if let Some(error) = parsed.pointer("/error/message").and_then(Value::as_str) {
        return Err(format!("模型接口报错：{error}"));
    }
    Err(format!(
        "模型回复缺少 choices[0].message：{}",
        brief(&text)
    ))
}

fn describe(failure: Failure) -> String {
    let Failure {
        error, cause, proxy, ..
    } = failure;
    match error {
        ureq::Error::Status(code, response) => {
            let body = response.into_string().unwrap_or_default();
            let message = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/error/message")
                        .or_else(|| value.pointer("/error"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| brief(&body));
            format!("模型接口返回 {code}：{message}")
        }
        other => {
            let through = proxy
                .map(|proxy| format!("（经代理 {proxy}）"))
                .unwrap_or_default();
            format!("无法连接模型接口：{}{through}：{other}", cause.describe())
        }
    }
}

fn brief(text: &str) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() > 180 {
        clean.chars().take(180).collect::<String>() + "…"
    } else {
        clean
    }
}

/// Runs one user turn: asks the model, executes each tool call it asks for,
/// feeds the results back, and repeats until the model answers in words (or
/// [`MAX_ROUNDS`] is reached).
///
/// `messages` is the whole conversation in OpenAI format and is updated in
/// place: the user message must already be at its end. Returns the final
/// assistant text.
pub fn run_turn(
    config: &Config,
    messages: &mut Vec<Value>,
    executor: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
) -> Result<String, String> {
    run_turn_with(config, messages, executor, &mut chat)
}

/// [`run_turn`] with the transport chosen by the caller: tests pass a fake
/// `ask`, the window passes [`chat`].
pub fn run_turn_with(
    config: &Config,
    messages: &mut Vec<Value>,
    executor: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    ask: &mut dyn FnMut(&Config, &[Value], &[Value]) -> Result<Value, String>,
) -> Result<String, String> {
    config.check()?;
    let tools = tools();
    let mut said: Vec<String> = Vec::new();
    for _round in 0..MAX_ROUNDS {
        let message = ask(config, messages, &tools)?;
        let calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !content.is_empty() {
            said.push(content.clone());
        }
        if calls.is_empty() {
            let answer = if content.is_empty() {
                "已完成。".to_owned()
            } else {
                content
            };
            messages.push(json!({ "role": "assistant", "content": answer }));
            return Ok(answer);
        }
        let mut assistant = json!({
            "role": "assistant",
            "content": message.get("content").cloned().unwrap_or(Value::Null),
            "tool_calls": calls,
        });
        if let Some(reasoning) = message.get("reasoning_content").cloned()
            && !reasoning.is_null()
        {
            assistant["reasoning_content"] = reasoning;
        }
        messages.push(assistant);
        for call in messages
            .last()
            .and_then(|message| message.get("tool_calls"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_owned();
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let raw = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let arguments: Value = if raw.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(raw).unwrap_or_else(|_| json!({}))
            };
            let output = match executor(&name, &arguments) {
                Ok(value) => value,
                Err(why) => json!({ "error": why }),
            };
            messages.push(json!({
                "role": "tool",
                "tool_call_id": id,
                "content": output.to_string(),
            }));
        }
    }
    Err(format!(
        "模型连续 {MAX_ROUNDS} 轮调用工具仍未给出最终回答，已停止。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            base_url: "http://localhost:11434/v1/".to_owned(),
            api_key: String::new(),
            model: "qwen2.5:7b".to_owned(),
        }
    }

    #[test]
    fn endpoint_accepts_base_or_full_url() {
        assert_eq!(
            config().endpoint(),
            "http://localhost:11434/v1/chat/completions"
        );
        let full = Config {
            base_url: "https://api.example.com/v1/chat/completions".to_owned(),
            ..Config::default()
        };
        assert_eq!(full.endpoint(), "https://api.example.com/v1/chat/completions");
    }

    #[test]
    fn tools_cover_the_editor_actions() {
        let names: Vec<String> = tools()
            .iter()
            .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        for expected in [
            "project_summary",
            "apply_edit",
            "undo",
            "redo",
            "auto_cut_silence",
        ] {
            assert!(names.iter().any(|name| name == expected), "{names:?}");
        }
    }

    #[test]
    fn run_turn_executes_tools_until_a_final_answer() {
        let mut messages = vec![
            json!({ "role": "system", "content": system_prompt() }),
            json!({ "role": "user", "content": "把工程读一下" }),
        ];
        let mut rounds = 0;
        let mut ask = |_: &Config, messages: &[Value], tools: &[Value]| -> Result<Value, String> {
            assert!(!tools.is_empty());
            rounds += 1;
            if rounds == 1 {
                Ok(json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "project_summary", "arguments": "{}" }
                    }]
                }))
            } else {
                assert!(
                    messages
                        .iter()
                        .any(|message| message["role"] == "tool" && message["tool_call_id"] == "call_1"),
                    "tool result must be fed back"
                );
                Ok(json!({ "role": "assistant", "content": "工程里有两个片段。" }))
            }
        };
        let mut executed = Vec::new();
        let answer = run_turn_with(
            &config(),
            &mut messages,
            &mut |name, _args| {
                executed.push(name.to_owned());
                Ok(json!({ "ok": true }))
            },
            &mut ask,
        )
        .expect("turn");
        assert_eq!(answer, "工程里有两个片段。");
        assert_eq!(executed, vec!["project_summary"]);
        assert_eq!(messages.last().expect("last")["role"], "assistant");
    }

    #[test]
    fn a_failing_tool_is_reported_to_the_model_not_raised() {
        let mut messages = vec![json!({ "role": "user", "content": "切一下" })];
        let mut rounds = 0;
        let mut ask = |_: &Config, messages: &[Value], _: &[Value]| -> Result<Value, String> {
            rounds += 1;
            if rounds == 1 {
                Ok(json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_9",
                        "type": "function",
                        "function": { "name": "apply_edit", "arguments": "{\"command\":{\"op\":\"nope\"}}" }
                    }]
                }))
            } else {
                let tool = messages.last().expect("tool message");
                assert_eq!(tool["role"], "tool");
                assert!(tool["content"].as_str().expect("text").contains("未知命令"));
                Ok(json!({ "role": "assistant", "content": "命令不被支持。" }))
            }
        };
        let answer = run_turn_with(
            &config(),
            &mut messages,
            &mut |_, _| Err("未知命令".to_owned()),
            &mut ask,
        )
        .expect("turn");
        assert_eq!(answer, "命令不被支持。");
    }

    #[test]
    fn check_names_what_is_missing() {
        let empty = Config {
            base_url: " ".to_owned(),
            api_key: String::new(),
            model: "m".to_owned(),
        };
        assert!(empty.check().unwrap_err().contains("Base URL"));
        let nameless = Config {
            base_url: "http://x".to_owned(),
            api_key: String::new(),
            model: String::new(),
        };
        assert!(nameless.check().unwrap_err().contains("Model"));
    }
}