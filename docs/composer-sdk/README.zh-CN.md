# Composer 数据扩展接口 v1

在 Composer → 扩展中安装 example.json 或 starter.json，选择包及组合后应用。可以停用、启用或卸载。已套用的动画保存在工程内。安装新版本前请先备份原包并卸载同 ID 的版本。

- 字幕动画适用于文字和唱词。animator 控制逐字、逐词或分行效果。karaoke 使用字幕词级时间，cascade 依次入场，stack 用于动态排版。duration、delay 和 stagger 均以秒计。range_start 和 range_end 为 0 至 1 的相对位置。
- 素材物体动画作用于视频、图片和形状整体。将 animator 设为 null，填写 motion 的 enter、exit 或 repeat。含 animator 的组合只用于文字，可以同时设整段进出场。套用前请确认可以替换当前整段运动。
- motion 使用工程时间单位，每秒 705600000 ticks。enter 和 exit 填 name、len，repeat 填 name、lap、amount。可参照示例或在软件内导出组合后编辑。
- UTF-8 JSON 最大 512 KiB。api 为 1，id 使用 1 至 64 位英文字母、数字、点、短横线或下划线。title 为包名，version 为正整数。presets 数组包含 1 至 128 个名称唯一的组合。个人组合可按“分类/名称”归档。
- 使用 Python 3.10 或以上运行 `python composer_pack.py my-pack.json` 生成示例，输出文件名必须未被占用。安装时由编辑器再次校验。
- v1 仅解释预设数据，不执行脚本、不加载 DLL 或 AE 插件。安装与导入个人组合是两个独立操作。
