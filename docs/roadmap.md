# CopiaGo 文件传输与无线连接路线图

**已完成 · [CopiaGo 1.4.1](https://github.com/xgod1862/CopiaGo/releases/tag/v1.4.1) 已发布**

从 1.4.0 升级后，已配对的设备可以沿用原配对。要使用逐个保存和保存回执，请按[文件发送指南](../copiago-rs/docs/qa/windows-to-iphone.md)添加新版「CopiaGo传文件」。旧版快捷指令仍可使用。

## 本期交付

- [x] **关闭历史也能发文件**。从托盘面板点「发送文件」选择本机文件，可以查看进度、取消和重试，无需开启剪贴板历史。
- [x] **自动保存小文件时保留 iPhone 剪贴板**。新版快捷指令通过配对隧道下载文件。手动粘贴和旧版保存方式仍使用各自原有流程。
- [x] **加快无线发现和恢复**。发现已配对设备后即可尝试连接，同时继续收集其他可用地址。手机重新上线后会自动重连。
- [x] **区分传输完成与保存成功**。电脑收到当前文件的有效保存回执后才显示「已保存」。结果未确认时，先在手机核对，再决定是否重试。
- [x] **批量逐项保存与单项重试**。新版快捷指令每次支持 1 至 128 个文件，逐个保存原文件。中途断开后，可只重试缺少的项目。

## 验证记录

[Windows 与 iPhone 联调记录](../copiago-rs/docs/qa/windows-20261216.md)涵盖文件发送、保存回执和批量重试。[无线恢复记录](../copiago-rs/docs/qa/windows-20261217-reconnect.md)记录了原配对升级、手动开关手机 Wi-Fi 和受控故障测试。

上面的勾选表示功能已交付。各项真机测试、模拟测试和未覆盖场景以联调记录为准。[原方案与验收清单](https://github.com/xgod1862/CopiaGo/blob/v1.4.1/docs/roadmap.md)保留在发布标签中。

## 后续需求

新的界面需求在 GitHub Issues 中单独跟踪。

- [#68 支持浅色和深色主题](https://github.com/xgod1862/CopiaGo/issues/68)
- [#69 主面板支持划选并复制部分文本](https://github.com/xgod1862/CopiaGo/issues/69)
- [#70 主面板点击图片可展开大图预览](https://github.com/xgod1862/CopiaGo/issues/70)
- [#71 主面板单击文件卡片直接打开文件](https://github.com/xgod1862/CopiaGo/issues/71)
- [#72 文件悬停操作增加「在文件资源管理器中显示」](https://github.com/xgod1862/CopiaGo/issues/72)
