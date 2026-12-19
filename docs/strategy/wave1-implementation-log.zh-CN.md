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

## 验证记录

- `cargo check -p concat-host -p concat-api -p concat-mcp`：通过（仅仓库既有 warning）。
- `cargo test -p concat-host autocut`：4 passed。
- `cargo test -p concat-api -p concat-mcp`：48 + 11 + 3 (e2e) passed。
- `cargo check -p concat`：通过（Slint 模板与 motion_bank 改动）。
- `cargo test -p concat --lib motion_bank`：3 passed。
- 真机渲染验证（内置 Node + HyperFrames + Edge/Chrome，640×360 / 25fps / 2s）：6 个新模板 kind 6–11 全部渲染成功（`overlay.mov` 生成，退出码 0）。

## 环境事故与处置

构建时 C 盘一度只剩 0.25 GB，导致一次 Edit 写入截断 `motion.slint`（已立即从上下文原文恢复并成功重写）、`cargo check` 内存分配失败。已将本项目旧的 `work\stageAI*`、`stageRelease*` 等中间暂存目录（约 25 GB+）移动到 `D:\Concat-Stage-Archive\`，C 盘恢复到 27 GB+ 可用，随后所有检查通过。后续构建统一把 `TEMP/TMP` 指向 `D:\ct-tmp`。

## Wave 1 剩余事项（下一步）

1. **Live 模式**：窗口内当前工程对受信客户端可读写（按批撤销组、预览帧）；这是 Copilot / 外部模型直接操作当前工程的地基。
2. **Concat Copilot 面板**：软件内聊天 + OpenAI 兼容/本地模型 + 工具调用 + 确认/回滚。
3. **AutoCut 的 UI 入口**：在口播粗剪面板增加「按响度自动建议」模式（复用 `autocut_propose` 逻辑与建议列表）。
4. **场景切分**：镜头检测与按镜头切分（MCP `scene_detect`）。
5. **Lottie 导入**：`.json/.lottie` 作为叠加动画。