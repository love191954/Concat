# Wave 1 实施记录（基于 GitHub 最新 0.9.2）

> 日期：2026-12-19
> 基线：`origin/main` = `7a53ed1` Release 0.9.2（transcript rough cuts、linked caption styling、keyboard font browsing、track heights）
> 分支：`feat/wave1-autocut-motion`

## 基线核对后对 Wave 1 的修正

同步最新代码后发现两件事，路线图据此调整：

1. **0.9.2 已经交付「转写文本粗剪」**：口播粗剪可从时间线工具栏启动，按行删减、去口水词、去停顿、应用并可选生成字幕。原 W1-3「文字剪辑」的主体已具备，Wave 1 不再重复建设，只补「实时口播/文稿同步编辑」等增强。
2. **HyperFrames 动态包装从 0.6 起就已集成**：安装包内置 HyperFrames 0.10.44、Node 与 FFmpeg，已有 6 个自研模板（采访人名条、新闻通栏、纪录片章节、数字增长、横向柱状图、关键词强调），渲染 ProRes 4444 透明 MOV。原 W1-6 的「适配器」已存在，Wave 1 改为**扩充模板目录 + 参数能力**。

## 本次 Sprint A 已落地

### 1. 响度自动粗剪 AutoCut 2.0（对标 auto-editor 第一遍粗剪）

- 新增 `src/crates/concat-host/src/autocut.rs`：
  - 读取片段已有波形缓存（不依赖字幕/转写），按 dBFS 阈值找出低于阈值的声音段；
  - 支持 `thresholdDb`（默认 -35，范围 -60..-5）、`minSilence`（默认 0.40 s）、`pad`（默认 0.12 s，保留余量）、`minCut`（默认 0.20 s）；
  - 忽略短于 50 ms 的噪声毛刺；前导、中间、尾部静音都会生成建议；片段头尾至少保留 1 帧；
  - 只读分析，返回时间线与源时间两套坐标；应用时复用现有 `roughcut.apply`（`RoughCut` 命令，一条撤销组，音画字幕同步切）。
- API：新增 `autocut.propose` 请求与 `AutocutReport` 回复（`concat-api`）。
- MCP：新增 `autocut_propose` 工具（`concat-mcp`），可直接配合 `roughcut_apply` 使用。
- 测试：`autocut` 4 个单元测试（前/中/尾静音识别、阈值、毛刺过滤、参数清理）全部通过；`concat-api` 48 项、`concat-mcp` 11 项（含 schema/样例/契约）测试全部通过。

### 2. HyperFrames 动态包装模板 6 → 12

在 `tools/motion/overlay.html` 新增 6 个 Canvas 动效模板，并在 `motion.slint`、`motion_bank.rs`、`tools/motion/README.md` 同步参数、校验与说明：

| kind | 模板 | 主标题 | 副标题 |
|---:|---|---|---|
| 6 | 片头大标题 | 主标题 | 副标题 |
| 7 | 关注引导 | 账号名 | 引导语（按钮文案固定「关注」） |
| 8 | 顶部资讯条 | 栏目名 | 滚动字幕内容 |
| 9 | 金句卡 | 金句 | 出处 / 作者 |
| 10 | 三栏数据 | 总标题 | `指标:数值` 逗号分隔，最多 3 组，可带 `%` |
| 11 | 促销角标 | 主促销语 | 副文案 |

- 校验：kind 范围扩到 `0..12`；三栏数据要求 1–3 组「指标:数值」；新增 3 个单元测试覆盖全部新模板示例与非法输入。
- 渲染复用现有缓存键策略（参数 JSON 的 FNV 哈希），输出透明 MOV 并自动入素材库/叠加轨。

### 3. Live 模式（AI / 外部客户端直接操作窗口当前打开的工程）

窗口内嵌的 `concat-api` 服务现在先询问窗口自己的编辑器：凡是带工程路径的请求（`project.get`、`edit.apply`、`edit.undo`、`edit.redo`）都由 UI 事件循环在窗口当前 `Studio` 上执行，做完立刻 `publish` 刷新界面，再把同一套 `EditorView` 回复给调用方。

- `concat-api`：`Api::share_live(LiveHandler)` 注册窗口处理器，`dispatch` 对带 `path` 的请求先交给它，`None` 再走原有会话 API；能力列表新增 `live`；公开 `live_view(&Session, created)` 供窗口构造回复。新增单测 `live_handler_answers_project_requests_first`（窗口应答 / 放行 / 无路径请求不到窗口 / 能力声明）。
- 窗口（`concat/src/live.rs`）：`slint::invoke_from_event_loop` + 通道把服务器线程的请求送回 UI 线程；仅当请求路径与当前打开工程一致（忽略大小写、斜杠与尾分隔符）才处理，否则放行给服务器；30 秒超时保护。
- 编辑走新 `Studio::apply_remote`：与手动编辑同样的路由、联动锁检查、撤销栈、刷新与自动保存/预览联动，单条命令或 `batch` 为一步撤销，拒绝时把真实错误原样回传。
- 窗口设置里的本地服务启动时挂载 `share_live`，`version` 能力里可见 `live`。目前尚未 live 的接口（导出、转写等）返回明确的 `Refused` 说明。

### 4. AutoCut 的口播面板入口

口播粗剪面板（脚本模式与非脚本模式各一处）新增「按响度自动剪静音（无需字幕）」按钮：一键读取波形、按 -35 dBFS 阈值找静音（0.40s 起、0.12s 呼吸余量），把全部建议作为**一步** `roughcut` 剪除并同步音画字幕，完成后提示剪除段数与预计缩短秒数，可直接点「撤销整批」或 Ctrl+Z 还原。

- `speech_cut.rs` 新增 `start_autocut`：后台调用 `concat_host::autocut::analyze`，成功后组装 `Command::RoughCut` 应用，并写入 `state.applied` 接入现有整批撤销；播放/导出窗口打开时拒绝执行。
- `speech-cut.slint` 两处入口按钮，带 `busy` 状态防重复点击。

### 5. 场景切分（MCP `scene_detect` / API `scene.detect`）

用 ffmpeg 的场景分数检测镜头切换点，供 AI 或脚本按镜头拆分素材：

- `concat-host/src/scene.rs`：解析 ffmpeg `select='gt(scene,THRESHOLD)',metadata=print` 的 `pts_time` 与 `lavfi.scene_score=`，按源时间范围过滤、换算到时间线坐标（支持恒定变速），按 `min_scene` 去抖，返回 `cuts`（时间线 `time`、源 `source`、`score`）；参数清理：`threshold` 0.30（0.05–0.95）、`min_scene` 0.50s。`clipId` 缺省取时间线最早的视频片段。
- `concat-api`：新增 `Request::SceneDetect`（`scene.detect`）与 `SceneReport`/`SceneCut` 回复类型，`contract.rs` 登记；只读，不改工程。
- `concat-mcp`：新增 `scene_detect` 工具（含示例参数），返回的 `time` 直接交给 `clips_split` 即可按镜头切开。
- 验证：`cargo test -p concat-host --lib scene` 3 passed；`cargo test -p concat-api -p concat-mcp` 49 + 11 + 3 (e2e) passed；真机 ffmpeg 合成红→蓝→绿 3 镜头测试片（6s/25fps），滤镜输出 `pts_time:2` 与 `pts_time:4`、score 0.4，与解析器格式一致。

### 6. Concat Copilot 面板（软件内 AI 副驾）

在剪辑软件里内置一个聊天面板，接入任意 OpenAI 兼容接口（OpenAI / DeepSeek / Ollama / LM Studio 等），模型通过工具调用直接读写当前打开的工程：

- `concat-host/src/copilot.rs`：配置（Base URL / API Key / Model，支持 `CONCAT_COPILOT_BASE_URL/API_KEY/MODEL` 环境变量兜底）、系统提示词、5 个工具定义（`project_summary` 读工程、`apply_edit` 应用一条 Concat wire 编辑命令、`undo` / `redo`、`auto_cut_silence` 一键按响度剪静音）、`chat` 请求与 `run_turn` 工具循环（最多 8 轮，工具出错回传给模型自我修正，`reasoning_content` 原样保留）。网络走现有 `net::post_json`（代理回退、证书信任沿用现有机制）。
- `concat/src/copilot.rs`：聊天在后台线程跑，工具调用通过 `slint::invoke_from_event_loop` 回到 UI 线程，复用 Live 模式的 `Studio::apply_remote` + `wire::to_doc`，每次编辑即一步撤销并立刻 `publish` 刷新窗口；对话历史保留最近 40 条并整轮裁剪（不拆散 tool_call 配对）。设置保存在配置目录 `copilot.json`。
- 界面：`ui/workspace/copilot.slint`（消息气泡列表、输入框、发送/清空/设置/「撤销上一步」），挂在素材库第 9 页「字幕/音频」分类下的「AI 副驾 Copilot」入口，与「自动字幕」「AI 编导」并列；设置区可填接口地址、模型名与 API Key（密文显示）。
- 每次工具执行会在对话里留一行「⚙ 已执行 / ⚠ 失败」记录，方便用户核对与回滚。

### 7. Copilot 进阶：流式输出、更多工具、逐条确认

- **SSE 流式输出**：`concat_host::copilot::chat_stream` 以 `stream: true` 请求并逐行解析 `data:` 事件（content 增量、分片 tool_calls 按 index 拼装、`reasoning_content` 保留，兼容服务端退回普通 JSON）；`run_turn_streaming` 在工具循环里把增量交给回调。面板新增 `live-reply` 实时气泡，约每 120ms 或每 24 字节刷新一次，回答完成或进入工具确认时清空。
- **新增工具**：`scene_detect`（ffmpeg 场景检测，只读返回 cuts）与 `split_by_scenes`（按镜头从后往前批量 `splitClips`，一步撤销），系统提示词同步更新。
- **逐条确认弹窗**：所有改动型工具（`apply_edit` / `undo` / `redo` / `auto_cut_silence` / `split_by_scenes`）执行前在面板弹出确认卡片（工具名 + 参数摘要 + 「批准执行 / 拒绝」），后台线程阻塞等待用户选择；拒绝时把「用户拒绝了此操作」回传给模型并提示不要重试。清空对话会取消等待中的确认。
- **DeepSeek 真机接入验证**：用 OpenAI 兼容接口 `https://api.deepseek.com/v1` + `deepseek-chat` 实跑核心链路，模型正确发起 `project_summary` 工具调用、流式增量到达、最终用中文回答；用户配置写入应用配置目录 `copilot.json`（不在仓库内，不随代码提交）。

### 8. Lottie 导入（`.json` / `.lottie` 作为叠加动画）

复用 HyperFrames 透明 MOV 出片管线，把 Lottie 动画接入「动态包装」面板：

- **渲染层**（`tools/motion/`）：新增 `lottie.mjs`、`lottie.html` 并内置 `lottie.min.js`（lottie-web 5.12.2，MIT）。`lottie.mjs` 解析 `.json` 或解包 `.lottie`（zip 里的 `animations/*.json`，也兼容把 JSON 改扩展名的 `.lottie`），按动画 `fr/ip/op` 计算时长（最长 30 秒、短动画自动循环、可选 `seconds` 截断），把动画数据与 lottie-web 内联进遵循 HyperFrames 约定的 `lottie.html`（`data-composition-id` + `hf-seek` 事件驱动 `goToAndStop`），再调用 `hyperframes render --format mov` 输出透明 ProRes MOV。
- **Rust**（`concat/src/lottie_bank.rs` + `ui/workspace/lottie.slint`）：`LottieBank` 面板挂在动态包装页（HyperFrames 模板下方）；「选择…」用系统文件选择器挑 `.json/.lottie`，「预览 Lottie 动画」进监视器，「在播放头上方叠加 Lottie 动画」按当前工程画幅与帧率渲染后 `AddMedia` + `AddTrack` + `AddClip` 入轨。缓存按「配置 + 文件字节」哈希存放在工程 `lottie/<key>/overlay.mov`；校验文件存在、扩展名、画幅 16–8192、帧率格式，文件不超过 20 MB。
- **验证**：`cargo check -p concat` 通过。在暂存运行时（内置 node + HyperFrames + ffmpeg）真机渲染：
  - 合成 `anim.json`（红圆缩放，640×360 / 30fps / 1.0s）→ exit 0、21.1s，`overlay.mov` 467,273 字节，ffprobe：`prores,640,360,yuva444p12le,30/1`（带透明通道）。
  - 打包为 `hello.lottie`（zip：`manifest.json` + `animations/hello.json`，0.5s）→ exit 0、21.7s，`overlay.mov` 204,304 字节，ffprobe：`prores,640,360,yuva444p12le,30/1,0.500000`。

### 9. Wave 1 收尾增强

- **场景切分 UI 入口**：口播粗剪面板新增「按镜头自动切分（场景检测）」按钮；后台线程跑 `scene::analyze`，完成后复用 Copilot 的 `apply_scene_splits` 从后往前批量 `splitClips`，整批一步撤销，状态栏回报切点数或失败原因。
- **Lottie 时长可调**：Lottie 面板新增时长输入（留空=动画原长，允许 0.2–30 秒），非法输入直接提示且不发起渲染；时长参与缓存键。
- **Copilot 对话持久化**：完整 OpenAI 消息（含工具调用）原子写入配置目录 `copilot-history.json`，重开面板自动恢复可见对话（工具进度行不恢复）；「清空对话」同时删除历史文件。

## 验证记录

- `cargo check -p concat-host -p concat-api -p concat-mcp`：通过（仅仓库既有 warning）。
- `cargo test -p concat-host autocut`：4 passed。
- `cargo test -p concat-api -p concat-mcp`：48 + 11 + 3 (e2e) passed。
- `cargo check -p concat`：通过（Slint 模板与 motion_bank 改动）。
- `cargo test -p concat --lib motion_bank`：3 passed。
- 真机渲染验证（内置 Node + HyperFrames + Edge/Chrome，640×360 / 25fps / 2s）：6 个新模板 kind 6–11 全部渲染成功（`overlay.mov` 生成，退出码 0）。
- Live 模式：`cargo test -p concat-api` 47 passed（含新增 live 分发单测）；`cargo test -p concat --lib live::tests` 1 passed；`cargo check -p concat` 通过。
- AutoCut UI 入口：`cargo check -p concat` 通过（Slint 按钮与 `start_autocut`）。
- 场景切分：`cargo test -p concat-host --lib scene` 3 passed；`cargo test -p concat-api -p concat-mcp` 49 + 11 + 3 passed；ffmpeg 真机 3 镜头测试片验证输出格式。
- Copilot：`cargo test -p concat-host --lib copilot` 5 passed；`cargo test -p concat --lib copilot::tests` 2 passed；`cargo check -p concat` 通过（Slint 面板与新模块）。
- Copilot 进阶 + DeepSeek 真机：`cargo test -p concat-host --lib copilot -- --include-ignored --nocapture` 6 passed（含真实 DeepSeek 流式 + 工具调用：模型调用 `project_summary` 并回报「live-test 空工程」）；`cargo check -p concat` 通过（流式气泡、确认卡片、两个新工具）。
- Lottie：`cargo check -p concat` 通过（`LottieBank` 面板与 `lottie_bank.rs`）；暂存运行时真机渲染 `.json` 与 `.lottie` 均 exit 0，输出 ProRes 4444 透明 MOV（ffprobe 核验编码/像素格式/帧率/时长）。
- 收尾增强：`cargo check -p concat` 通过（场景按钮、Lottie 时长、Copilot 历史持久化）。

## 环境事故与处置

构建时 C 盘一度只剩 0.25 GB，导致一次 Edit 写入截断 `motion.slint`（已立即从上下文原文恢复并成功重写）、`cargo check` 内存分配失败。已将本项目旧的 `work\stageAI*`、`stageRelease*` 等中间暂存目录（约 25 GB+）移动到 `D:\Concat-Stage-Archive\`，C 盘恢复到 27 GB+ 可用，随后所有检查通过。后续构建统一把 `TEMP/TMP` 指向 `D:\ct-tmp`。

## Wave 1 剩余事项（下一步）

1. **Live 模式延伸**：把导出、转写、场景检测、预览帧等非编辑接口也纳入 live 通道。
2. **场景切分的 UI 入口**：在时间线或面板提供「按镜头切开」（当前为 API/MCP 工具 + Copilot `split_by_scenes`）。
3. **Copilot 进一步**：接入更多工具（转写、特效目录、导出），对话持久化。
4. **Lottie 进阶**：在 Lottie 面板内直接调整时长/循环次数、把常用 Lottie 加入素材模板库。

## 0.10.1 更新下载热修（2026-12-19）

- **现象**：0.9.2 设置页「切换版本 → 安装 0.10.0」下载约 57 MB 后弹出「无法安装 Concat 0.10.0：…Concat-Personal-Setup.exe stopped partway: peer closed connection without sending TLS close_notify … unexpected-eof」。
- **根因**：`updates::download_package` 只调用一次 `models::download`（单次 `attempt`），连接中途被切断就直接失败；断点分片虽保留，但需用户手动再点安装才会续传。
- **修复**：`models` 新增 `AttemptEnd` 与 `download_once`，区分「网络原因可重试」「本机写盘/服务器明确拒绝不可重试」「取消」；`download_package` 改为带退避的自动重试循环——每次沿用 `.part` 分片经 Range 续传，连续 4 次无新增字节或累计 40 次才失败；重试间隔 1/2/4/5 秒，等待期间可响应取消；下载完成但 SHA-256 不符（旧版本同名残留分片）时删除分片并从零重下一次。
- **验证**：`cargo test --release -p concat-host --lib updates::tests`：10 passed（新增 `a_package_download_cut_partway_takes_up_and_finishes` 与 `a_part_file_from_another_build_is_thrown_away_and_fetched_again`）。真机 live 测试（`--ignored`）直接调用 `download_package` 经本机系统代理拉取 GitHub Release v0.10.0 安装包。
## 0.10.2 入口显眼化（2026-12-20）

用户反馈「Lottie 面板、Copilot 等新功能在最新版里看不到」：代码与二进制里都已有这些功能，但入口藏在二级面板里（Copilot 在「字幕」页窄侧栏的第三行，标签还被截断成「AI 副驾 Copl…」；Lottie 在「文本 → 动态包装」表单最底部；自动粗剪/场景切分只在「口播粗剪」面板里）。本版将入口提到明面：

- **顶栏「AI 副驾」按钮**：`title-bar.slint` 新增 `copilot-clicked` 回调与按钮（导出左侧，`Glyph.sparkle`）；`editor.slint` 新增 `copilot-jump-token`，`seat.slint` 透传给 `MediaPane`；`media-pane.slint` 收到 token 后切到字幕页（tab 9）并打开 `copilot-open`（同时关闭 `director-open`）。
- **「Lottie 动画」独立分类**：`media-pane.slint` 文本页侧栏新增 `text-category == 5` 的「Lottie 动画」行，正文区直接渲染 `LottiePanel`；`motion.slint` 移除原本嵌在表单底部的 `LottiePanel`。
- **时间线快捷按钮**：`timeline-pane.slint` 在时间线标签栏「闭合主轨空隙」旁新增「自动粗剪」「场景切分」两个按钮（`SpeechCut.open = true; SpeechCut.script = false` 后调用 `SpeechCut.run("autocut" / "scene-split")`），点完右侧「口播粗剪」面板直接显示进度与结果。
- **口播粗剪逐词视图**：`speech-cut.slint` 的 `!script` 分支补齐「按镜头自动切分（场景检测）」按钮。
- 版本号 `0.10.2`（`src/Cargo.toml` + `Cargo.lock`）。
