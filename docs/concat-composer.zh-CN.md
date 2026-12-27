# Concat Composer 原生动画组合

选中时间线中的文字、图片或视频，进入右侧「动画 → 组合」。悬停卡片观看三秒示意，单击后在监视器播放原片段。每次选择会替换该片段的入场、出场和循环，可撤销。清除动画会移除这三项，保留原片段的其他关键帧。

选用后可微调时长、循环周期和强度，或切换到单项页更换其中一个动作。组合时长超过片段的 85% 时，首次应用会同比缩短进出场。微调后若不再匹配任何组合，面板会标为自定义。工程保存的是动画参数，打开时无需安装原组合包。

## 本地扩展

把下面的 UTF-8 数组保存为个人版配置目录下的 composer.json，并重新启动编辑器。Windows 通常在 %APPDATA%\app.concat.editor.personal，便携版在程序旁边的 portable。若已有文件，合并数组，不要覆盖。安全模式只加载内置组合。

```json
[
  {"name":"轻推微动","enter":["zoom-in",0.45],"exit":["fade",0.32],"cycle":["float",2.4,0.28]},
  {"name":"侧入上收","enter":["slide-left",0.38],"exit":["slide-up",0.31]}
]
```

- enter 和 exit 均为必填，依次填写动作名、秒数（0.05 至 5）。动作可选 fade、slide-left、slide-right、slide-up、slide-down、zoom-in、zoom-out、pop、drop、rise、spin、flip、swing、squash。
- cycle 可省略，依次填写动作名、周期秒数（0.05 至 10）、强度（0 至 2）。动作可选 pulse、heartbeat、float、wiggle、sway、jitter、spin、flicker、breathe。
- 一个文件最多 64 KiB，可放 1 至 64 个组合。名称最多 24 个字符，不能重名。任一条无效时整包跳过，面板显示提示。组合只接受参数，不运行脚本。
