# tools/aebake — 第三方 AE 模板一次性烘焙

把本机 After Effects 里已安装的插件模板（AtomX / FxMonster 等的 `.aep` 标题工程）
转换成 Concat 原生模板包，**只在烘焙时用一次 AE；Concat 使用时不再启动 AE**。

## 用法

```powershell
python tools/aebake/bake.py                # 烘焙 TEMPLATES 里的全部模板
python tools/aebake/bake.py --only fx-lyric-02
python tools/aebake/bake.py --no-ae        # 仅用已有 raw 渲染重新后处理
```

产出写入 `%APPDATA%\app.concat.editor.personal\ae-templates\<id>\`：

| 文件 | 说明 |
| --- | --- |
| `template.json` | id / name / provider / group / seconds / 样式（fontFamily、fontSize、fontWeight、color、offsetY、tracking、shadow、stroke） |
| `decor.mov` | 隐藏全部文字层后渲染的装饰动画，ProRes 4444 带 Alpha，1920×1080 |
| `preview.png` | 插件自带预览图（无则取渲染帧） |

## 工作方式

1. `bake.py` 生成 `D:\ct-tmp\aebake\jobs.tsv` 并启动 `AfterFX.exe -r bake.jsx`。
2. `bake.jsx` 逐项：打开 `.aep` → 找 `comp` → 收集主合成/子合成文字层（记录字号最大的主文字层的
   字号、颜色、字距、经 `sourceRectAtTime` + `toComp` 换算的屏幕位置）→ 禁用全部文字层 →
   加渲染队列（ProRes 4444 带 Alpha）→ `renderQueue.render()` → 写 `<id>.json`。
3. `bake.py` 用 ffmpeg 缩到 1920×1080、重编码为 ProRes 4444（`yuva444p10le`），写 `template.json`。

## 限制

- 仅支持「装饰在非文字层、文字是普通文字层」的模板；文字层动画（逐字弹入等）不会保留。
- 一个模板只生成一行主字幕；第二行/副标题不会生成。
- EasyEdit Viewer 的 `.ev` 是加密的纯文字动画预设，不在此管线支持范围。