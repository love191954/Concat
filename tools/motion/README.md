# Concat Personal 0.6 · 动态包装

打开工程，选择「文字 → 动态包装」。模板包括采访人名条、新闻通栏、纪录片章节、数字增长、横向柱状图、关键词强调、片头大标题、关注引导、顶部资讯条、金句卡、三栏数据和促销角标。切换模板会填入示例，请先选模板再改稿。

1. 输入主副标题。数字增长的标题可填 98.6%。柱状图副标题可填 一月:35,二月:62,三月:90。最多五个非负数。三栏数据的副标题填 指标:数值，最多三组，例如 转化率:38%,复购率:62%,好评率:99%。顶部资讯条的主标题是栏目名、副标题是滚动字幕；金句卡的副标题填出处或作者。
2. 选择强调色、字体、节奏、弹簧物理预设（轻柔/标准/回弹/强阻尼）和 2 至 12 秒时长。点“生成并在监视器预览”，生成的透明片段会进入素材库。
3. 选好播放头位置，点“在播放头上方新增图层”。如设置相同会复用文件。导出前检查合成效果和文字可读性。
4. 在时间线选中生成的片段，再点“读取选中片段的参数”。可以改字并另建一层。替换旧版时请自行移除旧片段。

Windows x64 安装包内置 HyperFrames 0.10.44、Node 和音视频工具，需要本机已有 Edge 或 Chrome。不需要 API 密钥。仅渲染内置模板，不执行从工程加载的脚本。图形按工程尺寸和帧率生成，使用 ProRes 4444 透明 MOV，4K 文件较大。工程的 motion 文件夹保存成片和参数，搬迁时请一并复制。单个 MOV 无法还原模板。

渲染器来自 [HeyGen HyperFrames](https://github.com/heygen-com/hyperframes)（Apache-2.0）。弹簧阻尼曲线来自 [Motion](https://motion.dev/)（MIT，npm `motion` 15.0.3），在 HyperFrames 逐帧 seek 时按毫秒时间确定性采样，不依赖实时 `requestAnimationFrame`。模板自行编写。工具依赖版本在 package-lock.json。build 脚本在打包前执行 check.py，以 25 fps 生成两秒样片并检查透明通道。

## Lottie overlay

lottie.mjs + lottie.html render a .json or .lottie animation to a transparent MOV through HyperFrames (index.html listens to hf-seek and seeks lottie-web). lottie.min.js is lottie-web 5.12.2 (MIT, https://github.com/airbnb/lottie-web).
