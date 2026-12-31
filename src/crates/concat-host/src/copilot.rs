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

use std::io::BufRead;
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
auto_cut_silence 按响度一键剪除片段里的静音段（无需字幕）；\
scene_detect 用 ffmpeg 检测视频片段的镜头切换点（只读）；\
split_by_scenes 按镜头把视频片段一次切成多段（整批一步撤销）；\
duck_audio 压低选中背景音乐，在其他人声/声音出现时自动生成音量闪避关键帧；\
auto_sfx 一键自动配音效：读取当前时间线的镜头切换、转场、标题/图形/画中画的入场与退场、Logo 登场和推近关键帧，从 Wyzowl SFX Kit 里按每个音效自己的元数据挑音，并按同步点精准落位；有人声或字幕时自动按 under_voiceover_db 压低；再次执行会先清掉上一次自动生成的音效再重来；style 可选 subtle（轻柔）/standard（标准，默认）/energetic（动感），maxCount 可限制数量；\
polish_captions 用内置规则和个人词典 caption-dictionary.txt 智能纠错字幕；\
auto_reframe 把画面自动重构为 9:16 竖屏或 1:1 方形（有主体遮罩时自动跟随）；\
set_clip_matte 把另一个画面片段设为某片段的轨道遮罩（luma/lumaInverted/alpha/alphaInverted）；\
cut_on_beats 按选中音乐片段的节拍点，把其他轨道上的片段自动切分卡点（需先在音频面板开启该音乐文件的节拍检测）；\
clip_roll 在剪接点做滚动编辑（两侧片段同时伸缩，时间线总长不变）；\
clip_slip 滑移片段内容（时间线位置不变，只改素材入点）；\
clip_slide 滑移片段位置（前后相邻片段同步让位或补齐）；\
clip_rate_stretch 变速拉伸片段时长（线性变速片段）；\
color_scope_read 读取当前预览帧或 time 秒处的示波器数据（亮度直方图、波形、矢量示波器统计）；\
audio_loudness 测量选中片段（或 clipId）的响度（LUFS、真峰值、响度范围、是否削波）；这四个专业修剪工具都用 direction=forward/back 与 frames 控制方向和帧数。\n\
cinetic_scenes 列出本机 Cinetic 动效运行时与可用场景（只读，返回场景 id、脚本、默认参数、预览帧）；\n\
cinetic_render 用 Cinetic（Python/Skia 代码动效）渲染整片 MP4，并作为新片段叠加到时间线（可用 sceneId 或 script 指定场景、args 覆盖参数、at 指定时间、name 指定名称、blend 指定叠加混合模式，默认 screen 滤色去掉黑底；渲染可能耗时数分钟，执行前会请用户确认）；\n\
cinetic_review 用 Cinetic v3 的 tempo.py 与 review.py 对导出的成片做只读审片（movie 传成片路径），返回低活动段、体检问题、帧率与音频响度摘要，可据此用 apply_edit 的 addMarker 标出低活动段。\n\
每次会改动工程的工具在真正执行前都会弹窗请用户逐条确认，被拒绝时不要重试同一操作，改为询问用户。\n\
apply_edit 的 command 是 Concat wire 命令对象，用 op 字段标明操作，字段名为 camelCase，例如：\n\
{\"op\":\"splitClips\",\"clipIds\":[\"c1\"],\"time\":2.0}（在时间线 2.0 秒处切开片段）\n\
{\"op\":\"removeClips\",\"clipIds\":[\"c1\"],\"ripple\":true}（删除片段并合拢空隙）\n\
{\"op\":\"trimClip\",\"clipId\":\"c1\",\"edge\":\"start\",\"delta\":1.0,\"ripple\":false}\n\
{\"op\":\"addTextClip\",\"start\":1.0,\"duration\":3.0,\"above\":true}（新增文字片段）\n\
{\"op\":\"setTextAnimator\",\"clipId\":\"c1\",\"animator\":{\"kind\":\"pop\",\"unit\":\"word\",\"duration\":0.35,\"stagger\":0.06,\"strength\":1}}（文字逐词弹入；kind 还可 typewriter、wave；animator:null 取消）\n\
{\"op\":\"setTextBevel\",\"clipId\":\"c1\",\"bevel\":{\"highlight\":\"#fff2b0\",\"shadow\":\"#3a1c00\",\"depth\":0.06,\"angle\":45}}（文字浮雕斜角；bevel:null 取消）\n\
{\"op\":\"setClipExpression\",\"clipId\":\"c1\",\"property\":\"scale\",\"source\":\"1 + 0.05 * sin(t * 6.28)\"}（用表达式驱动画面属性；source:null 清除）\n\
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
                "description": "对当前工程应用一条 Concat wire 编辑命令（如 splitClips、removeClips、trimClip、addTextClip、setTextAnimator、setTextBevel、setClipExpression、batch 等，字段为 camelCase，用 op 字段标明操作）。成功返回 createdId；失败返回错误原因。",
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
        json!({
            "type": "function",
            "function": {
                "name": "scene_detect",
                "description": "用 ffmpeg 场景分数检测视频片段的镜头切换点（只读），返回 cuts（时间线 time、源 source、分数 score）。clipId 省略时取时间线最早的视频片段。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "要检测的视频片段 id，可省略" },
                        "threshold": { "type": "number", "description": "场景分数阈值 0.05-0.95，默认 0.30" },
                        "minScene": { "type": "number", "description": "最短镜头秒数，默认 0.50" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "split_by_scenes",
                "description": "检测视频片段的镜头并在每个切点把它切开，一次切成多段，整批算一步撤销。执行前会请用户确认。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "要切分的视频片段 id，可省略（取最早的视频片段）" },
                        "threshold": { "type": "number", "description": "场景分数阈值 0.05-0.95，默认 0.30" },
                        "minScene": { "type": "number", "description": "最短镜头秒数，默认 0.50" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "duck_audio",
                "description": "音频闪避：压低背景音乐，在其他人声、声音或字幕出现时自动写入音量包络关键帧，整批一步撤销。不传 clipId 时处理当前选中的音频/视频片段。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "要压低音量的背景音频或视频片段 id，可省略" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "auto_sfx",
                "description": "一键自动配音效：按当前时间线的镜头切换、转场、标题/图形/画中画入场退场、Logo 登场和推近关键帧，用 SFX Kit 的元数据自动选音，按同步点落位；有人声/字幕时自动压低音量，并限制数量避免过度添加。再次执行会替换上一次自动生成的音效。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "style": {
                            "type": "string",
                            "enum": ["subtle", "standard", "energetic"],
                            "description": "风格：subtle 轻柔（少而轻）、standard 标准（默认）、energetic 动感（更多更响）"
                        },
                        "maxCount": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 80,
                            "description": "最多放置多少个音效，可省略（默认按风格与时长自动限量）"
                        }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "polish_captions",
                "description": "字幕智能纠错：用内置常见错别字规则和个人词典（配置目录 caption-dictionary.txt，每行 错词=正词）修正字幕轨文字。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "字幕轨上的任一字幕片段 id；省略则处理当前时间线所有字幕轨" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "auto_reframe",
                "description": "自动重构画面为 9:16 竖屏或 1:1 方形，自动放大填满画面，并在有主体遮罩缓存时生成主体跟随关键帧。执行前会请用户确认。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "aspect": { "type": "string", "enum": ["vertical", "square"], "description": "目标比例：vertical = 9:16 竖屏，square = 1:1" },
                        "clipId": { "type": "string", "description": "要重构的视频/图片片段 id，可省略（处理当前选中的片段）" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "set_clip_matte",
                "description": "轨道遮罩：把 matteClipId 对应的画面片段作为 clipId 对应目标片段的遮罩。mode 默认 luma（亮处显示目标），可选 lumaInverted、alpha、alphaInverted。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "被遮罩的目标片段 id" },
                        "matteClipId": { "type": "string", "description": "作为遮罩源的画面片段 id" },
                        "mode": { "type": "string", "enum": ["luma", "lumaInverted", "alpha", "alphaInverted"], "description": "遮罩读取方式，默认 luma" }
                    },
                    "required": ["clipId", "matteClipId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "cut_on_beats",
                "description": "自动卡点：根据选中音乐片段的节拍标记，把它覆盖范围内其他轨道上的片段在每个节拍点切分，整批一步撤销。需要该音乐文件已开启节拍检测。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "音乐/带声音的片段 id，省略则使用当前唯一选中的片段" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "clip_roll",
                "description": "滚动编辑：移动片段与相邻片段紧贴的剪接点一帧或多帧，两侧片段同时伸缩，时间线总长不变。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "剪接点旁的片段 id，省略则使用当前唯一选中的片段" },
                        "direction": { "type": "string", "enum": ["forward", "back"], "description": "forward 向右/变长，back 向左/变短，默认 forward" },
                        "frames": { "type": "integer", "description": "移动帧数，默认 1" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "clip_slip",
                "description": "滑移片段内容：时间线位置和长度不变，只移动素材在源文件中的入出点。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "片段 id，省略则使用当前唯一选中的片段" },
                        "direction": { "type": "string", "enum": ["forward", "back"], "description": "forward 向后看素材，back 向前看素材，默认 forward" },
                        "frames": { "type": "integer", "description": "滑移帧数，默认 1" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "clip_slide",
                "description": "滑移片段位置：把片段整体沿轨道前后移动，并让相邻片段同步伸缩填补空隙。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "片段 id，省略则使用当前唯一选中的片段" },
                        "direction": { "type": "string", "enum": ["forward", "back"], "description": "forward 向右移动，back 向左移动，默认 forward" },
                        "frames": { "type": "integer", "description": "移动帧数，默认 1" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "clip_rate_stretch",
                "description": "变速拉伸：把线性变速的视频或音频片段拉长或缩短，速度按比例反向变化，整条时间线自动合拢。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "片段 id，省略则使用当前唯一选中的片段" },
                        "direction": { "type": "string", "enum": ["forward", "back"], "description": "forward 拉长，back 缩短，默认 forward" },
                        "frames": { "type": "integer", "description": "每次拉伸的帧数，默认 1" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "color_scope_read",
                "description": "读取示波器（只读）：当前预览帧或指定 time 秒处的亮度直方图、亮度波形、矢量示波器，以及平均亮度、饱和度、高光/阴影剪切比例。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "time": { "type": "number", "description": "时间线时间（秒），省略则读取播放头所在帧" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "audio_loudness",
                "description": "读取响度（只读）：用 ffmpeg loudnorm 测量片段的 integrated LUFS、真峰值 dBTP、响度范围 LU 和是否削波，目标 -14 LUFS。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "clipId": { "type": "string", "description": "音频/视频片段 id，省略则使用当前唯一选中的片段" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "cinetic_scenes",
                "description": "列出本机 Cinetic 动效运行时（根目录、Python、FFmpeg）以及可用场景（id、名称、脚本路径、默认参数、预览帧、说明）。只读。",
                "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "cinetic_render",
                "description": "用 Cinetic（Python/Skia 代码动效）渲染一个场景为 MP4，并作为新片段叠加到时间线当前播放头或指定 at 秒处。整片渲染可能耗时数分钟，执行前会请用户确认。用 sceneId 选择 cinetic_scenes 返回的场景，或直接给 script 路径（.py，需接受 --output；单帧参数 --frame 由软件自动处理）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "sceneId": { "type": "string", "description": "cinetic_scenes 返回的场景 id，例如 jump.ink；与 script 二选一" },
                        "script": { "type": "string", "description": "Cinetic 脚本路径（.py），与 sceneId 二选一；必须位于 Cinetic 根目录内" },
                        "args": { "type": "string", "description": "传给脚本的额外参数，例如 --ink Coral；省略时使用场景默认参数" },
                        "at": { "type": "number", "description": "放置到时间线的起点（秒），省略则使用当前播放头" },
                        "name": { "type": "string", "description": "片段名称，省略则用脚本文件名" },
                        "blend": { "type": "string", "description": "叠加混合模式：screen（默认，滤色去黑底，适合暗底发光动效）、normal（直接覆盖）、add、lighten、multiply、darken" }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "cinetic_review",
                "description": "用 Cinetic v3 的 tempo.py 与 review.py 对导出的成片做只读审片：返回中英文摘要、低活动片段列表、体检错误、帧率/尺寸与音频 LUFS/真峰值，报告缓存在工程的 cinetic-review 目录。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "movie": { "type": "string", "description": "导出的成片路径（mp4、mov、mkv 或 webm）" },
                        "fps": { "type": "number", "description": "可选，覆盖 review.py 使用的帧率" },
                        "width": { "type": "integer", "description": "可选，覆盖 review.py 使用的画面宽度" },
                        "height": { "type": "integer", "description": "可选，覆盖 review.py 使用的画面高度" }
                    },
                    "required": ["movie"]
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
    Err(format!("模型回复缺少 choices[0].message：{}", brief(&text)))
}

/// Like [`chat`], but with `"stream": true`: content deltas are handed to
/// `on_delta` as they arrive (SSE) and the assembled assistant message is
/// returned once the server says `[DONE]`. A server that answers with plain
/// JSON instead of a stream is still understood.
pub fn chat_stream(
    config: &Config,
    messages: &[Value],
    tools: &[Value],
    on_delta: &mut dyn FnMut(&str),
) -> Result<Value, String> {
    config.check()?;
    let mut body = json!({ "model": config.model.trim(), "messages": messages, "stream": true });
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
            let request = request
                .set("User-Agent", "Concat-Copilot")
                .set("Accept", "text/event-stream");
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
    let reader = response.into_reader();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: std::collections::BTreeMap<u64, (String, String, String)> =
        std::collections::BTreeMap::new();
    let mut raw = String::new();
    let mut saw_event = false;
    for line in std::io::BufReader::new(reader).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => return Err(format!("读取模型流失败：{error}")),
        };
        if raw.len() < 4096 {
            raw.push_str(&line);
            raw.push('\n');
        }
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() {
            continue;
        }
        saw_event = true;
        if payload == "[DONE]" {
            break;
        }
        let event: Value = match serde_json::from_str(payload) {
            Ok(event) => event,
            Err(_) => continue,
        };
        if let Some(error) = event.pointer("/error/message").and_then(Value::as_str) {
            return Err(format!("模型接口报错：{error}"));
        }
        let Some(delta) = event.pointer("/choices/0/delta") else {
            continue;
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            content.push_str(text);
            on_delta(text);
        }
        if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str)
            && !text.is_empty()
        {
            reasoning.push_str(text);
        }
        if let Some(items) = delta.get("tool_calls").and_then(Value::as_array) {
            for item in items {
                let index = item.get("index").and_then(Value::as_u64).unwrap_or(0);
                let entry = calls.entry(index).or_default();
                if let Some(id) = item.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    entry.0 = id.to_owned();
                }
                if let Some(name) = item.pointer("/function/name").and_then(Value::as_str)
                    && !name.is_empty()
                {
                    entry.1.push_str(name);
                }
                if let Some(arguments) = item.pointer("/function/arguments").and_then(Value::as_str)
                {
                    entry.2.push_str(arguments);
                }
            }
        }
    }
    if !saw_event {
        // The server answered without streaming: plain JSON or an error.
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|error| format!("模型回复不是 JSON：{error}（{}）", brief(&raw)))?;
        if let Some(message) = parsed.pointer("/choices/0/message") {
            if let Some(text) = message.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                on_delta(text);
            }
            return Ok(message.clone());
        }
        if let Some(error) = parsed.pointer("/error/message").and_then(Value::as_str) {
            return Err(format!("模型接口报错：{error}"));
        }
        return Err(format!("模型回复缺少 choices[0].message：{}", brief(&raw)));
    }
    let mut message = json!({
        "role": "assistant",
        "content": if content.is_empty() { Value::Null } else { json!(content) },
    });
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    let tool_calls: Vec<Value> = calls
        .into_values()
        .filter(|(_, name, _)| !name.is_empty())
        .map(|(id, name, arguments)| {
            json!({
                "id": id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": if arguments.is_empty() { "{}".to_owned() } else { arguments },
                },
            })
        })
        .collect();
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    Ok(message)
}

fn describe(failure: Failure) -> String {
    let Failure {
        error,
        cause,
        proxy,
        ..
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

/// [`run_turn`] that streams: content deltas reach `on_delta` as they
/// arrive, and the final assembled answer is still returned.
pub fn run_turn_streaming(
    config: &Config,
    messages: &mut Vec<Value>,
    executor: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let mut ask = |config: &Config,
                   messages: &[Value],
                   tools: &[Value],
                   delta: &mut dyn FnMut(&str)|
     -> Result<Value, String> { chat_stream(config, messages, tools, delta) };
    run_loop(config, messages, executor, &mut ask, on_delta)
}

type ChatRequest<'a> = dyn FnMut(&Config, &[Value], &[Value]) -> Result<Value, String> + 'a;
type StreamingChatRequest<'a> =
    dyn FnMut(&Config, &[Value], &[Value], &mut dyn FnMut(&str)) -> Result<Value, String> + 'a;

/// [`run_turn`] with the transport chosen by the caller: tests pass a fake
/// `ask`, the window passes [`chat`].
pub fn run_turn_with(
    config: &Config,
    messages: &mut Vec<Value>,
    executor: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    ask: &mut ChatRequest<'_>,
) -> Result<String, String> {
    let mut adapter = |config: &Config,
                       messages: &[Value],
                       tools: &[Value],
                       _delta: &mut dyn FnMut(&str)|
     -> Result<Value, String> { ask(config, messages, tools) };
    let mut no_delta = |_: &str| {};
    run_loop(config, messages, executor, &mut adapter, &mut no_delta)
}

fn run_loop(
    config: &Config,
    messages: &mut Vec<Value>,
    executor: &mut dyn FnMut(&str, &Value) -> Result<Value, String>,
    ask: &mut StreamingChatRequest<'_>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    config.check()?;
    let tools = tools();
    let mut said: Vec<String> = Vec::new();
    for _round in 0..MAX_ROUNDS {
        let message = ask(config, messages, &tools, on_delta)?;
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
        assert_eq!(
            full.endpoint(),
            "https://api.example.com/v1/chat/completions"
        );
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
            "auto_sfx",
            "scene_detect",
            "split_by_scenes",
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
        let mut ask =
            |_: &Config, messages: &[Value], tools: &[Value]| -> Result<Value, String> {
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
                        messages.iter().any(|message| message["role"] == "tool"
                            && message["tool_call_id"] == "call_1"),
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

    /// Real provider check: needs `CONCAT_COPILOT_BASE_URL`,
    /// `CONCAT_COPILOT_MODEL` and `CONCAT_COPILOT_API_KEY` in the
    /// environment. Run with `-- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a live OpenAI-compatible provider in CONCAT_COPILOT_*"]
    fn live_provider_streams_and_calls_tools() {
        let config = Config::from_env();
        let mut messages = vec![
            json!({ "role": "system", "content": system_prompt() }),
            json!({
                "role": "user",
                "content": "请调用 project_summary 工具读取工程概况，然后用一句话告诉我你调用了什么工具。"
            }),
        ];
        let mut deltas = String::new();
        let mut called: Vec<String> = Vec::new();
        let answer = run_turn_streaming(
            &config,
            &mut messages,
            &mut |name, _args| {
                called.push(name.to_owned());
                Ok(json!({ "name": "live-test", "clips": [] }))
            },
            &mut |delta| deltas.push_str(delta),
        )
        .expect("live turn");
        eprintln!("live answer: {answer}");
        assert!(!answer.trim().is_empty());
        assert!(
            called.iter().any(|name| name == "project_summary"),
            "tool calls: {called:?}"
        );
        assert!(!deltas.is_empty(), "stream should have delivered deltas");
    }
}
