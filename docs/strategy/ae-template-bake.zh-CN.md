# AE 插件模板「一次性烘焙 → Concat 原生模板库」设计与试点记录

日期：2026-12-20　版本：0.11.0

## 1. 缘起与结论

目标：把本机 After Effects 里已经装好的第三方字幕/特效包装插件（AtomX、FxMonster、EasyEdit Viewer）的能力，变成 Concat 自己能用的模板，**使用时全程不启动 AE**。

拆包后的技术事实：

| 插件 | 安装形态 | 实际素材 | 数量 |
| --- | --- | --- | --- |
| AtomX 3.0.9 | CEP 扩展（`Program Files (x86)\Common Files\Adobe\CEP\extensions\AtomX`），引擎是 JSXBIN | `.atom` 预设包；解出的模板工程是 `.aep`：`Atom After Effects` 84 个 + `Main Pack` 104 个（转场），预览在 `Atom Preview Assets`（5545 张 GIF/PNG） | 188 个 `.aep` |
| FxMonster（FX Master） | CEP 扩展，`<ScriptPath>atom_engine.jsx</ScriptPath>` | 31 个素材包，`%APPDATA%\Aniom\FxMonster Extension`，每包 `FxMonster After Effects\**\*.aep` + `FxMonster Preview Assets` 预览 | 3305 个 `.aep` |
| EasyEdit Viewer 3.2.0 | CEP 扩展，JSXBIN 引擎 | 3784 个 `.ev` 文字动画预设（内容加密）+ 若干 `.ffx` 控制器 | 3784 个 `.ev` |

三款插件的执行引擎都只能在 AE 进程里运行，素材是 AE 专属格式（`.aep`）或加密预设（`.ev`），**没有可脱离 AE 直接调用的接口或渲染器**。因此采用路线 A：

> **导入模板时用 AE 一次性烘焙，之后 Concat 原生使用，运行时零 AE。**

## 2. 烘焙管线（`tools/aebake/`）

`bake.py`（调度）→ `bake.jsx`（在 AE 2026 中执行一次）→ `ffmpeg` 后处理：

1. AE 打开模板 `.aep`，定位目标合成（`comp`）。
2. 收集主合成及其子合成里的文字层：记录主文字层的 `font / fontSize / fillColor / tracking / 屏幕位置`（通过 `sourceRectAtTime` + `toComp` 逐级换算到主合成坐标）。
3. **禁用所有文字层**，只留下装饰（线条、色块、飞溅笔触等），用 ProRes 4444 带 Alpha 渲染整段（按需截到设定秒数）。
4. `ffmpeg` 用 lanczos 缩到 1920×1080，重编码为 ProRes 4444（`yuva444p10le`）作为 `decor.mov`。
5. 写模板包到 `%APPDATA%\app.concat.editor.personal\ae-templates\<id>\`：
   - `template.json`：id / name / provider / group / seconds / 字体样式（fontFamily 固定 `Microsoft YaHei` 以保中文可读；fontSize、fontWeight、color、offsetY、tracking 来自烘焙；fontWeight 由原字体粗细推断）
   - `decor.mov`：透明装饰动画
   - `preview.png`：插件自带预览图（没有时取渲染帧）

复现：`python tools/aebake/bake.py`（`--only id1,id2` 只烘焙指定模板）。需要本机装有 AE 2026 —— 仅烘焙阶段使用。

## 3. Concat 原生接入

- Rust：`src/crates/concat/src/ae_templates.rs`
  - 扫描 `<config>/ae-templates/*/template.json`（装饰文件存在才收录），按 来源 → 分组 → 名称 排序。
  - 「叠加到播放头」：把 `decor.mov` 作为素材导入并放到新建的叠加轨；再在其上方用 `AddTextClip` 插入一个**原生可编辑 Title**（字体/字号/粗细/颜色/字距/纵向偏移/阴影/描边取自 `template.json`，内容取输入框文字）。
  - 不调用 AE、不渲染、不需要等待，一次点击完成，可 Ctrl+Z 撤销。
- Slint：`ui/workspace/ae_templates.slint`
  - 文本页新增分类「AE 模板库」；面板含模板下拉选择（来源 · 名称 · 秒数）、详情行、预览图、字幕文字输入框、「叠加到播放头：装饰动画 + 可编辑字幕」按钮、刷新按钮、状态行。
- `lib.rs` 注册 `mod ae_templates; ae_templates::bind(&app);`；`app.slint` / `media-pane.slint` 接线。

## 4. 试点模板（16 个）

- **AtomX · Simple Titles 01–12**（`01 - Simple Titles.aep` 的 `Simple Title_01..12`，预览取 Atom Preview Assets）：线条、色块、下划线、色条等装饰 + 白色/彩色主文字。
- **FxMonster · Lyric Titles 01–04**（`Lyric Titles` 素材包 `MSFF_Lyric_01..04`）：涂鸦/飞溅装饰动画 + 大号歌词文字。

### 已知边界（v1）

1. 一个模板只生成**一行主字幕**：原模板里的副标题/第二行文字层被隐藏，不会生成第二个原生文字片段；主文字层取主合成中字号最大的启用文字层（无主合成文字层时取子合成里最大的）。
2. 字体统一用「微软雅黑」：原模板的装饰字体（Montserrat、Insaniburger 等）大多不含中文字形，直接沿用会让中文字幕变豆腐块。
3. **EasyEdit Viewer 未接入**：`.ev` 是加密的纯文字动画预设（不含可烘焙的 `.aep` 装饰素材），烘焙管线无法离线转换；需要后续单独做文字动画预设的原生引擎。面板中不出现其条目，避免误导。
4. FxMonster `2DFX Generator / Titles` 这类「特效几乎全在文字层动画里」的模板，禁用文字后装饰为空，未纳入试点（烘焙后已在下架：`template.json.off`）。
5. 文字动画（逐字弹入、扭曲等）属于被隐藏的文字层本身，v1 原生文字为静态字幕（可在 Concat 里手动加动画/关键帧）。