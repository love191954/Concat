# 剪映美颜美体对标（2026-12）

剪映专业版的人像能力通常分为「美颜」和「美体」两页。本版 0.28.0 先复刻用户使用频率最高的滑块与一键风格，在 Concat 里以**内置视频特效**的形式提供；它们挂到选中片段的特效链上，GPU 实时预览与导出，离线、无水印，也不依赖 8GB 显存外的重模型。

## 已实现（0.28.0）

| 剪映能力 | Concat 实现 | 说明 |
| --- | --- | --- |
| 磨皮 | `concat.beauty` → Skin smoothing | YCbCr 肤色遮罩 + 5×5 保边模糊，默认 30% |
| 美白 | `concat.beauty` → Whitening | 肤色中间调向白提升并轻微降饱和 |
| 红润 / 好气色 | `concat.beauty` → Rosy glow | 肤色中间调叠加暖粉 |
| 质感 | `concat.beauty` → Texture | 磨皮后回补高频细节，防止塑料感 |
| 清晰度 | `concat.beauty` → Clarity | 全画面局部反差，可单独关闭 |
| 亮眼 | `concat.beauty` → Brighten eyes | 双眼椭圆内提亮 + 轻度锐化 |
| 白牙 | `concat.beauty` → Whiten teeth | 嘴部椭圆内亮、低饱和像素去黄增白 |
| 瘦脸 | `concat.beauty` → Face slimming | 脸颊两侧局部向外的液体采样，默认 0%，可调 |
| 尖下巴 | `concat.beauty` → Chin taper | 下半脸局部收窄 |
| 大眼 | `concat.beauty` → Eye size | 双眼中心放大 |
| 瘦鼻 | `concat.beauty` → Nose slimming | 鼻梁两侧局部收窄 |
| 小头 | `concat.beauty` → Head size | 脸部中心区域缩小 + 边缘渐隐 |
| 脸部定位 | `concat.beauty` → Face centre X / Y / Face size | 适配不居中或远近不同的人像 |
| 一键风格 | `concat.beauty-fresh` 清透美颜、`concat.beauty-studio` 精致美颜 | 默认参数即一键预设，可继续微调 |
| 瘦身 | `concat.body-shape` → Body slimming | 肩到膝横向挤压 |
| 瘦腰 | `concat.body-shape` → Waist | 腰线附近局部收窄 |
| 长腿 | `concat.body-shape` → Leg length | 分界线以下纵向拉伸 |
| 身体定位 | `concat.body-shape` → Body centre X / Waist line / Leg split | 适配偏中或画面比例不同的人像 |

## 仍未实现（后续）

| 剪映能力 | 原因与建议 |
| --- | --- |
| 黑眼圈、法令纹、鱼尾纹 | 需要面部关键点定位眼周/嘴周；后续接入轻量人脸关键点模型或提供手动区域 |
| 分区域肤色/肤质（T 区控油、脸颊提亮等） | 依赖人脸分割或关键点 |
| 直角肩、天鹅颈、天鹅臂、丰胸、翘臀、瘦大腿/小腿 | 依赖人体关键点/人体分割，纯几何近似容易影响背景 |
| 自动人脸/人体跟踪 | 当前以可调中心与大小近似；后续可接 ONNX 轻量关键点模型并缓存逐帧跟踪结果 |
| 视频逐帧美颜时域稳定 | 当前每帧局部计算，运动较大时高强度的形变可能轻微抖动；建议先使用默认/中低强度 |

## 用法

1. 选中时间线中的视频或图片片段。
2. 打开素材库 → **特效** → **美颜** 分类，点击「人像美颜」「清透美颜」「精致美颜」或「美体塑形」。
3. 在右侧片段检查器的「特效」页签调节参数；每个参数均带剪映式重置按钮。
4. 人像不居中时，先调「脸部水平位置 / 脸部垂直位置 / 脸部大小」；全身画面再调「身体中心位置 / 腰线位置 / 长腿分界」。

## 技术备注

- 全部为格式 2 WGSL，显示空间（`space = "display"`），与现有 `concat.adjust` 同一管线；无需新增下载模型。
- 颜色探针已用 GPU 固定：`concat-render` 的 `every_package_probe_holds` 共 494 项通过。
- CPU 参考合成器按既有规则跳过 GPU 效果；预览/导出在可用 GPU 上运行。无 GPU 时沿用 Concat 原有降级逻辑。