# Concat Personal 开源能力吸收与双引擎路线图

> 版本：v1 · 2026-12-19
> 基线：Concat Personal 0.9.1（Rust / Slint / FFmpeg / WGSL 特效包 / 内置 MCP / 本地 Qwen3-ASR & Qwen3-TTS）
> 目标：让「普通人手动剪辑」和「AI 大模型操作剪辑」两条路径共用同一套引擎、同一套工程文件、同一套导出链路，打通从素材进入到成片交付的完整视频工作流。

---

## 一、结论先行

Concat 已经不是一个空壳剪辑器：0.9.x 已具备多轨时间线、多机位、变速曲线、子草稿、词级字幕、口播粗剪、158 个内置特效/转场/调色包、12 套中文文字模板、4K 代理与硬件编解码、导出 QA、沙盒试剪，以及一个能读写工程的原生 MCP 服务。真正缺的不是「有没有功能」，而是三件事：

1. **AI 还不能直接操作你眼前打开的这个工程。** 目前 MCP 只能改「它自己的工程或窗口外的工程」，「live mode（操作窗口内当前工程）」仍是缺口；也没有软件内的 AI 对话副驾。
2. **包装与动效的上限不够高。** 相对于 EffectCraft 的 308 个 AE 级特效/文本动画器/表达式/3D 摄像机，以及 HyperFrames 的 450+ 个 HTML/GSAP 动态包装积木，Concat 的动态包装更偏「滤镜 + 简单关键帧 + 12 套模板」。
3. **生成式内容与视频理解没有接进时间线。** 文生图、图生视频、文生视频、AI 音乐/音效、参考片拆解、镜头语义检索、场景切分等，目前基本靠外部工具手工搬运。

因此建议的吸收策略不是「把别的软件搬进来」，而是：

> **Concat 内核不动，向外长出三层：Agent 层（会聊天、会拆活、会调用工具）、动效包装引擎适配层（HyperFrames / Lottie / EffectCraft 式能力）、生成与理解层（生图生视频、配乐音效、视频理解）。** 所有外部能力都以「工具 / 适配器 / 可渲染模板」的方式接入，最终仍然落成 Concat 自己的时间线、工程文件和导出。

---

## 二、开源项目全景（按角色分类）

> 星标与许可为 2026-12-19 通过 GitHub API 实测；星标只代表热度，不代表适配度。

### A. 剪辑内核 / NLE（学交互、学数据模型、必要时复用 Rust crate）

| 项目 | 星标 | 许可 | 最强能力 | 对 Concat 的用法 |
|---|---:|---|---|---|
| [storytold/filmcraft](https://github.com/storytold/filmcraft) | 20.1k | MIT / Apache-2.0 | 纯 Rust 专业 NLE：三点剪辑、ripple/roll/slip/slide/rate stretch、Trim Monitor、25/50fps 精确时间、调色面板 + 波形/矢量示波器、音频混音台与自动化、OTIO/FCPXML/EDL/AAF 互操作、650+ 引擎命令、原子保存与崩溃恢复 | **重点借鉴 + 可考虑复用部分纯 Rust 算法/数据模型**（同为 Rust，许可宽松） |
| [KDE/kdenlive](https://github.com/KDE/kdenlive) | 6.3k | GPL-3.0 | MLT 框架、庞大的 OpenFX 效果生态、代理与时间线工作流 | 只借鉴交互与效果分类，不嵌入代码 |
| [mltframework/shotcut](https://github.com/mltframework/shotcut) | 16.0k | GPL-3.0 | 跨平台 MLT 剪辑器，滤镜与导出预设丰富 | 借鉴预设体系，不嵌入 |
| [OpenShot/openshot-qt](https://github.com/OpenShot/openshot-qt) | 7.0k | GPL-3.0 | 简单易用的关键帧与模板 | 借鉴新手引导 |
| [mifi/lossless-cut](https://github.com/mifi/lossless-cut) | 47.3k | GPL-2.0 | 无损切割、段标记、批量导出、时间线缩略图 | 借鉴「无损快剪」交互，必要时用 FFmpeg 自己实现 |
| [OpenCut-app/OpenCut](https://github.com/OpenCut-app/OpenCut) | 100.7k | MIT | 开源 CapCut 替代；正在重写为 Rust 核心 + 插件优先 + 脚本标签页 + MCP + 无头渲染 | 产品形态参考（插件/脚本/无头），代码不直接搬 |
| [NatronGitHub/Natron](https://github.com/NatronGitHub/Natron) | 5.8k | GPL-2.0 | 节点式合成器、OpenFX 宿主 | 借鉴节点图与 OpenFX 插件思路 |
| [OpenTimelineIO](https://github.com/AcademySoftwareFoundation/OpenTimelineIO) | 2.2k | Apache-2.0 | 行业时间线交换格式 | **直接集成**：导入/导出 OTIO，打通与 Premiere/Resolve/FilmCraft |

### B. 特效包装 / 动效 / 合成（学能力清单、接渲染引擎）

| 项目 | 星标 | 许可 | 最强能力 | 对 Concat 的用法 |
|---|---:|---|---|---|
| [storytold/effectcraft](https://github.com/storytold/effectcraft) | 10.0k | MIT / Apache-2.0 | 纯 Rust 的 AE 级合成器：308 个特效、文本动画器 + 范围选择器、表达式、3D 摄像机/灯光、木偶图钉、38 种混合模式、图层样式、Lottie 双向、渲染队列 | **能力清单与命令模型的头号参照**；优先把「文本动画器、图层样式、表达式、Lottie、渲染队列」落进 Concat |
| [heygen-com/hyperframes](https://github.com/heygen-com/hyperframes) | 110.2k | Apache-2.0 | HTML/CSS/GSAP → 确定性 MP4；无构建步骤；450+ 可安装积木（标题、花字、动态图表、地图、3D、转场）；Agent Skills；Studio 可编辑项目；管道内选择 Remotion 或 HyperFrames | **首选外部动态包装渲染引擎**：离线把模板渲染成带 alpha 的叠加素材，接进 Concat 时间线 |
| [remotion-dev/remotion](https://github.com/remotion-dev/remotion) | 80.3k | 源可用（非 OSI） | React 编程式视频、成熟的 Lambda 渲染 | **不嵌入代码**，仅作概念参照；需要时由外部模板产出素材 |
| [GraphiteEditor/Graphite](https://github.com/GraphiteEditor/Graphite) | 28.3k | Apache-2.0 | Rust 节点式程序化 2D 图形引擎（矢量/栅格/动效） | 中长期借鉴：非破坏性节点图作为特效/包装的新内核 |
| [motion-canvas/motion-canvas](https://github.com/motion-canvas/motion-canvas) / [redotvideo/revideo](https://github.com/redotvideo/revideo) | 21.4k / 4.3k | MIT | 代码驱动动画 | 备选渲染引擎，非首选 |
| [3b1b/manim](https://github.com/3b1b/manim) | 97.9k | MIT | 数学/科普动画 | 教育类模板的专项导出器（可选） |
| [synfig/synfig](https://github.com/synfig/synfig) | 2.5k | GPL-3.0 | 开源 2D 矢量动画 | 仅参考 |
| [nikopueringer/CorridorKey](https://github.com/nikopueringer/CorridorKey) | 15.1k | 待核实 | 高质量绿幕抠像 | 抠像算法参照（Concat 已有 chroma key，可做 AI 精细抠像） |

### C. AI 剪辑 / Agent 全流程（学编排、学技能、学质量门）

| 项目 | 星标 | 许可 | 最强能力 | 对 Concat 的用法 |
|---|---:|---|---|---|
| [OpenMontageInc/OpenMontage](https://github.com/OpenMontageInc/OpenMontage) | 89.6k | AGPL-3.0 | 全流程 Agent 制片：10+ 条 pipeline（口播、解说、纪录片混剪、播客切片、本地化配音、屏幕演示、动态图形…）、60+ 供应商评分选择、预算闸门、人工审批门、成片自检、Backlot 分镜看板 | **AI 全流程的头号蓝本**：把 pipeline 定义、阶段技能、审批门、质量门、供应商选择做成 Concat 的 Agent 编排层 |
| [browser-use/video-use](https://github.com/browser-use/video-use) | 32.5k | MIT | 「不让模型看视频，而是读视频」：逐词转写打包、timeline_view 胶片条、EDL、渲染后自评回环、会话记忆 | **直接吸收工作方法**：转写驱动剪辑面板 + timeline_view + 成片自检 |
| [hypit-ai/hypit](https://github.com/hypit-ai/hypit) | 33.1k | Apache-2.0（附条件） | SVML：以「词」为锚点的视频 DSL；参考片一键克隆成可编辑工作流；一套工作流生成 100 个变体 | 借鉴「词锚点」与「参考片克隆」，做 Concat 的包装预设/变体系统 |
| [harry0703/MoneyPrinterTurbo](https://github.com/harry0703/MoneyPrinterTurbo) | 149.7k | MIT | 主题 → 文案 → 配音 → 素材 → 字幕 → 配乐 → 成片；批量任务、多供应商、跨平台发布 | 借鉴「一条龙短视频」流水线与供应商矩阵 |
| [kajisho5/ffmpeg-skill](https://github.com/kajisho5/ffmpeg-skill) | 17.8k | MIT | 41 个 FFmpeg 工具 + MCP 契约：切割、字幕、重构图、响度归一、平台导出 | **对照补齐 Concat MCP 的 FFmpeg 工具面**（响度、平台预设、重构图等） |
| [webadderallorg/Recordly](https://github.com/webadderallorg/Recordly) | 38.6k | AGPL-3.0 | 屏幕录制与演示视频美化（自动缩放、光标强调） | Wave 3 参考：屏幕演示类 pipeline 的自动运镜 |
| [modelscope/FunClip](https://github.com/modelscope/FunClip) | 6.7k | MIT | 基于 ASR 的 LLM 智能切片与字幕 | 与 Concat 现有 RoughCut 互补（已实现，可补 LLM 选段） |

### D. 生成与增强（本地优先，云端可选）

| 项目 | 星标 | 许可 | 最强能力 | 对 Concat 的用法 |
|---|---:|---|---|---|
| [Comfy-Org/ComfyUI](https://github.com/Comfy-Org/ComfyUI) | 152.0k | GPL-3.0 | 本地文生图/图生图/视频生成/音频节点工作流；本机已有 MiniMax H3 / ComfyUI 0.46 环境 | **作为外部生成后端（HTTP/队列）**，Concat 只做客户端，不链接代码 |
| [debpalash/VoiceStudio](https://github.com/debpalash/VoiceStudio) | 130.0k | AGPL-3.0 | 本地配音、声音克隆、译制、多语言 | 功能清单参考；Concat 已有 Qwen3-TTS + 5 音色 + 克隆方向 |
| [ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp) | 56.2k | MIT | 本地语音识别 | Concat 已有本地 Qwen3-ASR；Whisper 作为按需模型已有入口 |
| [danielgatis/rembg](https://github.com/danielgatis/rembg) | 26.3k | MIT | 一键抠图 | 已有背景移除可对照升级（BiRefNet 等更强模型） |
| [xinntao/Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN) | 38.2k | BSD-3-Clause | 超分/修复 | 老片修复、低清素材增强（Wave 3） |
| [storytold/artcraft](https://github.com/storytold/artcraft) | 44.0k | Apache-2.0 | AI 图像/视频创作工作台 | 生成式媒体面板的交互参照 |

---

## 三、Concat 0.9.1 现状与差距

| 能力域 | 已有 | 缺口（最有价值的前 3 项） | 吸收来源 | 优先级 |
|---|---|---|---|---|
| 剪辑交互 | 多轨、主轨闭合、分割/裁切/移动、多机位、变速曲线、子草稿、口播粗剪、批量撤销 | ① 三点剪辑 + ripple/roll/slip/slide/rate stretch + Trim Monitor ② 可自定义快捷键与冲突提示 ③ 崩溃恢复日志 / 自动保存版本 | FilmCraft、Kdenlive | P1 |
| 调色 | 曝光/对比度/饱和度/曲线/色轮/白平衡/LUT/大量 Look | ① 波形图/矢量图/直方图等实时示波器 ② HSL 二次调色 ③ 暗角、电影感 Creative Look 统一面板 | FilmCraft | P1 |
| 特效与合成 | 158 个内置包（调色、模糊、故障、光效、胶片、转场、抠像、音频等），WGSL 着色器 + 参数，关键帧/蒙版 | ① 文本动画器（逐字/逐词/范围选择器，已有词级 Pop/Bounce/Rise/Fade 雏形）② 图层样式（阴影、描边、发光、浮雕）③ 表达式、木偶/粒子、3D 摄像机、Lottie 双向 | EffectCraft、Graphite | P0/P1 |
| 动态包装/花字 | 12 套中文文字模板、贴纸/形状、词级强调、简单入场/出场/循环动画 | ① HTML/GSAP 级动态包装模板库（标题条、数据卡、榜单、地图、片头、字幕条、商品卡）② 模板参数化面板 ③ 带 alpha 叠加轨渲染队列 | HyperFrames、Remotion（概念） | **P0** |
| 字幕 | 本地 ASR、词级时间、字体/描边/阴影/背景、逐词高亮与词级动效 | ① 说话人分离与说话人着色 ② 逐字卡拉 OK/弹簧弹入等风格预设 ③ 双语字幕与译制 | OpenMontage、video-use、MoneyPrinterTurbo | P1 |
| 音频 | 音效库、声道映射、降噪/人声分离、TTS 5 音色、节拍检测 | ① 自动闪避（ducking）② 总线/混音台与响度表 ③ AI 配乐/音效生成 | FilmCraft、OpenMontage | P1 |
| 视频理解 | 转写、口播分析（冗词/停顿）、导出 QA（黑帧/冻帧/响度/接触图） | ① 场景切分与镜头检测 ② 画面语义检索（按描述找素材/镜头）③ timeline_view：把视频「读」给模型（胶片条 + 波形 + 文字） | video-use、OpenMontage | **P0** |
| AI 操控 | 内置 MCP（50 个左右工具）、窗口模式/无头模式、沙盒试剪 edit_preview、qa_check、批量命令 | ① **Live 模式：直接操作窗口内正在编辑的工程**（撤销组 + 预览确认）② 软件内 AI 对话副驾（OpenAI 兼容 / 本地模型）③ Skills 化剪辑知识 + 审批门 + 成片自检回环 | OpenMontage、HyperFrames、FilmCraft | **P0** |
| AI 生成 | 本地 ASR/TTS | ① 文生图 / 图生图 / 图生视频 / 文生视频 ② AI 配乐 / 音效 ③ 生成任务队列与成本闸门，产物自动入素材库 | OpenMontage、ComfyUI、MoneyPrinterTurbo | P1 |
| 全流程 | 模板、口播粗剪、RoughCut、统一导出、QA、MCP 配置 | ① 一条龙 pipeline（主题/素材 → 脚本 → 生成 → 剪辑 → 包装 → 字幕 → 配乐 → 导出）② 参考片拆解复刻 ③ 批量变体（一稿多版） | OpenMontage、hypit、video-use | P1 |
| 互操作 | MP4/M4A/SRT/TXT/GIF、平台发布基础 | OTIO / FCPXML / EDL 导入导出；平台导出预设（抖音/视频号/B站/小红书/YouTube） | FilmCraft、OTIO | P2 |
| 生态/插件 | TOML+WGSL 特效包机制、模板 | 脚本标签页 / 用户宏 / 插件市场 / 社区模板包 | OpenCut、EffectCraft | P2 |

---

## 四、目标架构：一套内核，两条工作流

```
                 ┌──────────────────────────── 人类工作流 ────────────────────────────┐
                 │ 三栏工作区 · 快捷粗剪 · 文字剪辑 · 模板货架 · 调色/示波器 · 音频混音台 │
                 └───────────────────────────────┬───────────────────────────────────┘
                                                 │  同一套 Command / Undo / 工程文件
┌────────────────────────────────────────────────▼────────────────────────────────────────────────┐
│                                    Concat Core（现有内核）                                      │
│  时间线文档 concat-doc · 渲染 concat-render · 特效包 concat-effects · 导出 concat-export        │
│  ASR/TTS concat-speech · 视觉 concat-vision · 调度 concat-sched · API concat-api · MCP concat-mcp │
└────────────────────────────────────────────────▲────────────────────────────────────────────────┘
                                                 │  Live Bridge（窗口内工程 ↔ 工具调用）
                 ┌───────────────────────────────┴───────────────────────────────────┐
                 │                         AI 工作流（Agent 层）                      │
                 │  Concat Copilot 面板（聊天）→ 任务规划 → 工具调用 → 预览/审批 → 自检 │
                 │  Skills（剪辑手艺/包装风格/平台规范）· Pipelines（一条龙/多版变体）    │
                 └───────┬──────────────────────┬──────────────────────┬───────────────┘
                         │                      │                      │
             ┌───────────▼────────┐  ┌──────────▼──────────┐  ┌────────▼─────────────┐
             │ 动效包装适配层      │  │ 生成式媒体层 GenHub  │  │ 理解层 Understanding │
             │ HyperFrames 渲染器  │  │ 文生图/图生视频/视频 │  │ 场景切分 · 语义检索   │
             │ Lottie 导入         │  │ AI 配乐/音效         │  │ timeline_view · QA   │
             │ 叠加素材缓存队列     │  │ 本地 ComfyUI/云端API │  │ 参考片拆解            │
             └────────────────────┘  └─────────────────────┘  └──────────────────────┘
```

### 4.1 关键设计原则

1. **一切能力必须是「命令」**：人类点按钮、MCP 工具、AI 面板、宏脚本最终都走同一个 Command 管道，天然共享撤销/重做与批量事务。
2. **AI 先预演再提交**：现有 `edit_preview`（沙盒试剪）和 `edit_apply`（批量命令一次提交/整批撤销）是差异化优势，继续作为 AI 操作的默认安全阀。
3. **生成与动效全部落成普通素材/叠加轨**：不引入第二套时间线；用户可在时间线上继续手动修改 AI 的产物。
4. **本地优先、云端可选**：模型服务统一走 OpenAI 兼容协议 + 本地后端（Ollama / llama.cpp / ComfyUI），密钥只存在本地配置，不随工程文件传播。
5. **许可边界清晰**：MIT / Apache-2.0 / Unlicense 可直接吸收代码或算法；GPL 系列只调用其外部程序或借鉴交互；Remotion 等源可用协议不嵌入。

### 4.2 需要新增的模块（建议命名）

| 模块 | 位置建议 | 职责 |
|---|---|---|
| Live Bridge | `concat-server` + `concat-host` | 窗口内当前工程对受信客户端开放「读当前状态 / 执行命令（带撤销组）/ 生成预览帧」，解决 #337 live mode |
| Copilot | `concat/src/panes/copilot.rs` + `concat-host/src/agent.rs` | 软件内聊天面板：模型配置、会话、工具调用展示、审阅/回滚、任务进度 |
| Skills & Pipelines | `skills/` + `concat-host/src/pipelines.rs` | 可读的 Markdown 技能卡 + YAML/TOML 流程定义；通过 MCP `skills_list/skill_get` 暴露给外部模型 |
| Motion Adapter | `concat-host/src/motion/` | HyperFrames 模板目录、参数表单、后台渲染队列、带 alpha 产物缓存、自动加入时间线叠加轨 |
| Lottie | `concat-host/src/lottie.rs` 或 `concat-effects` | 解析 Lottie/dotLottie 为叠加序列或图层数据 |
| GenHub | `concat-host/src/genhub.rs` | 生成任务模型（排队/取消/重试/成本）、provider 适配、产物落盘并 media_import |
| Understanding | `concat-vision` 扩展 | 场景切分、镜头检测、人脸跟踪、语义检索索引、timeline_view 图 |
| Interchange | `concat-import` / `concat-export` | OTIO / EDL / FCPXML |

### 4.3 建议新增的 MCP 工具（按波次）

- Wave 1：`live_state`、`live_edit_apply`、`transcript_read`、`transcript_cut`、`auto_cut`、`scene_detect`、`motion_templates_list`、`motion_template_apply`、`lottie_import`
- Wave 2：`caption_animate`、`color_scope_read`、`audio_duck`、`audio_loudness`、`reframe_subject`、`shot_search`
- Wave 3：`generate_image`、`generate_video`、`generate_music`、`generate_sfx`、`video_analyze`（参考片拆解）、`pipeline_run`、`pipeline_status`、`variant_generate`
- Wave 4：`project_export_otio`、`project_import_otio`、`export_platform_preset`

---

## 五、四个波次路线图

### Wave 1 · 双通道打通（P0，建议立即启动）

**主题：AI 能真正操作当前工程；人类获得「一键粗剪 + 文字剪辑 + 动态包装模板 + Lottie」。**

| 编号 | 交付 | 内容 | 验收标准 |
|---|---|---|---|
| W1-1 | Live 模式 | 窗口开启 Automation 后，受信客户端（本机 token）可读取当前工程状态并在当前工程上执行命令；每批操作为一个撤销组；提供 `live.preview` 帧 | 外部 MCP 客户端在窗口打开时完成：切分 3 刀、加字幕、调音量、导出预览；UI 可见且可一次 Ctrl+Z 撤销 |
| W1-2 | Concat Copilot 面板 | 软件内聊天：OpenAI 兼容 API / 本地 Ollama 等；模型可用内置工具；显示计划、调用与结果；危险操作请求确认；失败可回滚 | 用户在面板说「把这段剪成 30 秒竖屏，加字幕和标题」→ AI 调用工具完成并导出 |
| W1-3 | 文字剪辑（Transcript Editing） | 转写文本面板：删词/删句/划选范围 → 自动对应时间线剪切（含「删除选中并闭合」）；改文本→改字幕 | 10 分钟口播：删 5 处冗余后时间线切口准确到词边界，可整批撤销 |
| W1-4 | 智能粗剪 2.0 | 引入 auto-editor 思路：按音频响度阈值 + 画面运动阈值 + 保留余量自动去停顿；参数可调；输出剪切建议可预览后再应用 | 对测试口播素材一键粗剪，静音段检测误差 ≤ 80ms，保留呼吸余量，整批撤销 |
| W1-5 | 场景切分 | 镜头变化检测，输出镜头列表，可一键按镜头切分/生成章节标记 | 5 分钟混剪素材切分准确率主观 ≥ 90%，耗时 < 10 秒 |
| W1-6 | HyperFrames 包装引擎适配 | 内置模板目录首批 30 个（标题条×8、花字×6、数据卡×4、榜单×3、片头×3、转场×3、商品卡×3）；模板参数字段化；渲染为带 alpha 叠加轨；后台任务进度 | 选模板→填文字→3 秒内出现预览；导出 MP4 正确叠加；1080p 5 秒模板渲染 < 15 秒（有缓存后 < 3 秒） |
| W1-7 | Lottie 导入 | 导入 `.json/.lottie` 作为叠加动画，支持颜色/文本覆盖 | 导入一个 5 秒 Lottie 并叠加导出 |

**风险与对策**：HyperFrames 依赖 Node 22 + headless Chrome——采用「可选组件」安装（首次使用时下载/定位，缺失时只禁用模板货架，不影响主程序）；模板渲染失败必须降级为占位提示并可重试。

### Wave 2 · 专业剪辑、调色与混音跃升（P1）

| 编号 | 交付 | 吸收来源 | 验收标准 |
|---|---|---|---|
| W2-1 | 高级修剪套件：三点剪辑、ripple/roll/slip/slide/rate stretch、Trim Monitor、逐帧微调 | FilmCraft | 按快捷键完成 Q/W 波纹修剪、滚动编辑；预览双画面无错帧 |
| W2-2 | 调色升级：实时波形图/矢量图/直方图、HSL 二次调色、暗角、统一 Creative Look 栏 | FilmCraft | 示波器与导出帧一致；4K 代理下 30fps 预览不掉帧 |
| W2-3 | 文本动画器 + 图层样式：逐字/逐词/范围选择器；阴影、描边、发光、浮雕 | EffectCraft | 3 种文字动画模板 + 4 种图层样式，关键帧可编辑 |
| W2-4 | 表达式与程序化参数（先支持 wiggle/loop/随机等常用表达式） | EffectCraft | 表达式错误有提示不崩溃；导出与预览一致 |
| W2-5 | 音频混音台与自动化：轨道推子、闪避（ducking）、响度表（BS.1770）、节拍吸附增强 | FilmCraft | 音乐自动闪避人声：对白期间 -12dB；集成响度读数与 ffmpeg ebur128 误差 < 0.5 LU |
| W2-6 | 字幕增强：说话人分离着色、逐字卡拉 OK/弹簧弹入预设、双语字幕 | MoneyPrinterTurbo、OpenMontage | 双说话人素材自动分色；3 秒动画字幕样式可导出 |
| W2-7 | 画面增强：自动重构竖屏（主体跟踪）、超分、抠像升级 | OpenMontage、Real-ESRGAN、rembg | 16:9→9:16 主体保持在安全框内 |

### Wave 3 · AI 生成式全流程（P1，价值最大）

| 编号 | 交付 | 吸收来源 | 验收标准 |
|---|---|---|---|
| W3-1 | GenHub：生成任务队列（图/视频/音乐/音效），本地 ComfyUI + OpenAI 兼容/云端 provider，成本估算与确认，产物自动入素材库 | OpenMontage、ComfyUI、MoneyPrinterTurbo | 输入提示词生成 1 张图 + 1 条 5 秒视频并出现在素材库，可拖到时间线 |
| W3-2 | 参考片拆解（Reverse-any-video 思路）：分析参考视频的镜头切分、节奏、字幕样式、配色、音乐节拍，生成「可执行复刻方案」 | HyperFrames、hypit、OpenMontage | 给一条 30 秒参考片，输出逐镜头计划 + 自动生成 Concat 工程草稿 |
| W3-3 | 一条龙 Pipelines：口播精剪、主题成片、播客切片、屏幕演示、本地化配音、带货短视频、照片动态视频 | OpenMontage、MoneyPrinterTurbo | 每个 pipeline 有阶段检查点、人工审批门、可恢复继续 |
| W3-4 | 质量门与自检回环：交付承诺校验（避免 PPT 式幻灯片）、渲染后自动抽帧/音频/字幕检查，失败自动修复最多 3 轮 | OpenMontage、video-use | 人为放入黑帧/静音/缺字幕的工程能被 QA 拦截并给出修正建议 |
| W3-5 | 多版变体：同一工程生成多套标题/开场/配色/画幅/配音变体并批量导出 | hypit | 一次生成 5 个变体并分别导出 |
| W3-6 | 译制与配音：字幕翻译 + 本地 TTS 配音（已有 Qwen3-TTS）+ 时间轴对齐 | VoiceStudio、OpenMontage | 中文口播 → 英文字幕 + 英文配音，音画对位 |

### Wave 4 · 专业交付与生态（P2）

| 编号 | 交付 | 说明 |
|---|---|---|
| W4-1 | 互操作 | OTIO 导入/导出，EDL/FCPXML（读）逐步支持；与 FilmCraft/Premiere/Resolve 互通 |
| W4-2 | 平台导出预设 | 抖音/视频号/小红书/B站/YouTube/TikTok 的分辨率、码率、响度、封面试算 |
| W4-3 | 插件与脚本 | 特效包 SDK 文档、脚本标签页、用户宏录制；社区模板包导入 |
| W4-4 | 工程健壮性 | 原子保存、自动保存版本、崩溃恢复日志 |
| W4-5 | 性能 | 模板/代理/GPU 缓存基准，第二台机矩阵实测（对应旧待办 #45） |

---

## 六、各项目「具体吸收什么」

### 6.1 HyperFrames（第一优先，Apache-2.0）

- **吸收**：模板积木思想（标题、花字、数据图表、地图、3D 文字、转场、字幕条）、HTML+GSAP 参数化、确定性渲染、可编辑项目概念、Agent Skills 的写法。
- **接入方式**：Concat 维护一份 `motion-catalog`（每模板：id、参数 schema、时长、分辨率、预览图、HyperFrames 源码目录）。用户选模板 → 填参数 → 后台调用外部渲染器 → 产出带 alpha 的 WebM/ProRes 4444 或 PNG 序列 → 自动放叠加轨并缓存（参数 hash 作为缓存键）。
- **不吸收**：把 HTML 编辑器变成主编辑器；不引入第二套时间线。

### 6.2 EffectCraft（能力清单级参照，MIT/Apache）

- 优先做 **文本动画器**（After Effects 式 range selector：起始/结束/偏移/单位）、**图层样式**（Drop Shadow / Stroke / Outer Glow / Bevel）、**表达式**（安全沙箱子集）、**Lottie 双向**、**渲染队列**。
- 其「每条菜单/滑块都是带 id 的命令」的设计与 Concat 的 Command/MCP 模型天然一致，可直接照此统一已有操作的工具化命名。

### 6.3 FilmCraft（专业 NLE 交互与调色，MIT/Apache）

- 吸收：三种修剪模式 + Trim Monitor、三点剪辑、示波器、HSL 二次调色、混音台/自动化、原子保存与崩溃恢复、OTIO 互操作；其「纯 Rust、可被 AI 逐条命令驱动」的路线与 Concat 完全同构，可复用其公开的算法说明或少量 MIT/Apache 代码（注意保留许可声明）。

### 6.4 OpenMontage（Agent 编排蓝本，AGPL-3.0 与 Concat 同向兼容）

- 吸收：pipeline 的阶段拆解（research → proposal → script → scene_plan → assets → edit → compose）、阶段技能卡写法、人工审批门、交付承诺验证（反幻灯片）、供应商 7 维评分、预算闸门、Backlot 分镜看板。
- 落地为 Concat 的 `skills/` 目录与 `pipeline_defs/`，由 Copilot 与外部 MCP 客户端共用；不强行照搬其 Python 工具实现。

### 6.5 video-use / hypit（AI 剪辑方法论，MIT / Apache-2.0）

- 「读视频而不是看视频」：转写 + 词级时间 + 胶片条 + 标注图 → 把 token 花在决策点。
- 以词为锚点的包装（字幕、B-roll、贴纸、音效对齐到词）。
- 参考片克隆与多变体。

### 6.6 auto-editor（Unlicense）

- 直接实现其思想：响度阈值/运动阈值/多规则标签/保留余量（margin），并做成可视化「粗剪建议」层（先预览哪些段会被剪，再一键应用）。

### 6.7 ComfyUI / 生成生态

- 只以 HTTP/任务方式接入，不链接 GPL 代码；提供「本地 ComfyUI」与「云端 OpenAI 兼容」两类 provider，统一任务模型、统一进度、统一取消与重试、统一落盘入库；密钥进入系统凭据库或本地加密存储，不写入工程文件。

---

## 七、许可与合规底线

- Concat 为 **AGPL-3.0-or-later**。可直接吸收代码的许可：MIT、Apache-2.0、BSD、ISC、Unlicense、CC0；GPLv3 与其后的代码与 AGPLv3 兼容（但会牵涉整包许可说明），GPLv2-only 不兼容，需避免直接复制。
- **不得直接嵌入**：Remotion（源可用 License）、任何未声明许可的仓库；CorridorKey 许可待核实，先只做行为参照。
- 一切借鉴须在 `THIRD_PARTY_NOTICES.md` / 相关文档记录来源、作者、许可与链接；只借鉴思路与交互也尽量记录致谢。
- 模型与模板素材的版权/授权单独标注；模板目录内只收录允许再分发的模板或自研模板。

---

## 八、风险与避坑

1. **范围蔓延**：四个波次不可并行开工；每个波次结束必须有可演示的验收结果与安装包。
2. **外部依赖变重**：Node + Chromium 约数百 MB。必须做成可选组件、按需下载、缺失可降级；渲染失败不阻塞主流程。
3. **性能**：本机 GTX 1660 6GB。模板渲染和生成任务必须后台队列 + 缓存 + 可取消；预览优先用低码率代理。
4. **AI 误操作**：默认「预演→确认→整批撤销」，所有 AI 改动以事务组出现；删除素材等高风险操作单独确认。
5. **模型输出不稳定**：流水线加入结构化输出校验、失败重试、质量门；不让模型直接拼 FFmpeg 命令，必须走 Concat 命令。
6. **中文化与文档**：所有新 UI、模板名、错误提示、技能卡同步简体中文；延续 R18 的汉化机制。
7. **测试**：沿用 `edit_preview` 沙盒 + `qa_check` + 黄金帧回归；模板新增一个进一个快照；新 MCP 工具都要有 API 级单测。

---

## 九、建议立即启动的 Wave 1 任务清单

| 顺序 | 任务 | 关键文件/模块（建议） | 备注 |
|---|---|---|---|
| 1 | Live Bridge：当前工程对外可读写（撤销组） | `concat-server`、`concat-api`、`concat-host` | 解锁一切 AI 操作的前提 |
| 2 | Concat Copilot 面板（聊天 + 工具调用 + 确认/回滚） | `concat/src/panes/copilot.rs`、`concat-host/src/agent.rs` | 先支持 OpenAI 兼容 + 本地 Ollama |
| 3 | 转写文本剪辑面板 | `captions.rs` 延伸 + 新命令 `transcript.cut` | 基于已有词级转写与 RoughCut |
| 4 | 智能粗剪 2.0（响度/运动阈值 + 余量 + 建议层） | `concat-speech`/`concat-host` + 新 MCP `auto_cut` | auto-editor 思路 |
| 5 | 场景切分 | `concat-vision` + 新 MCP `scene_detect` | 镜头列表、按镜头切分 |
| 6 | 模板目录 v1（30 个） + HyperFrames 适配器 | `concat-host/src/motion/` + `motion-catalog/` | 后台队列、缓存、失败降级 |
| 7 | Lottie 导入 | 叠加轨渲染链路 | `.json/.lottie` |
| 8 | 打包与真机验收 | 0.9.2（或 0.10.0） | 真机窗口 + MCP 实测 + Release |

> 建议版本号：Wave 1 完成后发布 **0.10.0**（双模式正式版），此前 Wave 1 内部迭代可用 0.9.x 小版本。

---

## 十、参考链接

- FilmCraft — https://github.com/storytold/filmcraft
- EffectCraft — https://github.com/storytold/effectcraft
- HyperFrames — https://github.com/heygen-com/hyperframes
- OpenMontage — https://github.com/OpenMontageInc/OpenMontage
- video-use — https://github.com/browser-use/video-use
- Hypit — https://github.com/hypit-ai/hypit
- OpenCut — https://github.com/OpenCut-app/OpenCut
- auto-editor — https://github.com/WyattBlue/auto-editor
- LosslessCut — https://github.com/mifi/lossless-cut
- MoneyPrinterTurbo — https://github.com/harry0703/MoneyPrinterTurbo
- ffmpeg-skill — https://github.com/kajisho5/ffmpeg-skill
- ComfyUI — https://github.com/Comfy-Org/ComfyUI
- VoiceStudio — https://github.com/debpalash/VoiceStudio
- Graphite — https://github.com/GraphiteEditor/Graphite
- OpenTimelineIO — https://github.com/AcademySoftwareFoundation/OpenTimelineIO
- Remotion — https://github.com/remotion-dev/remotion
- Recordly — https://github.com/webadderallorg/Recordly