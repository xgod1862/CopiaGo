# Windows 无线重连实测 · 2026-12-17

在 `claude/ui-stream-model` 分支的 `d01b654` 加本地修改上构建 CopiaGo 1.4.0。本轮 Release 的 SHA-256 为 `CEF1E1347A6B87342CF1AA532A61182BC85C30FCB77C9EA990D8847E3911E4F6`。此记录对应版本号调整前的候选代码。

## 隔离环境中的 iPhone 无线连接

在独立的 Windows 桌面使用已配对的测试配置 `first`，关闭双向剪贴板同步、历史采集、通知和更新。每轮结束后退出测试进程，核对测试设置文件与启动前的哈希一致。此组测试未切换系统网络或手机 Wi-Fi。

恢复标准为日志出现 `monitor_ready` 和 `event=connected transport=wifi`，并通过 Windows UI Automation 确认“发送文件”恢复可用、“继续连接”消失。计时取进程日志的 `elapsed_ms`，从断开或指定的起点算到连接成功。自动恢复场景另核对没有 `event=connection_requested`。

| 场景 | 实际操作与注入条件 | 测量结果 | 本机日志 |
| --- | --- | --- | --- |
| 修前基线 | 仅关闭测试进程到真机的 Wi-Fi 数据套接字。调试版临时增加线程栈后运行 | 5.266 秒自动恢复 | `wire-before-7b3d75db.log` |
| 短断线 | 同样关闭一个套接字，使用修复后的默认线程配置 | 两轮分别为 2.900 秒、3.292 秒，均自动恢复 | `wire-after-a1efd801.log`、`wire-after-0396b3f6.log` |
| 断线后握手失败 | 断开后在测试副本中模拟两次 `CreateListener` 失败，随后恢复真实握手 | 10.437 秒、10.980 秒，重试入口出现后持续可用 | `wire-long-81b04ae7.log`、`wire-long-da53d13a.log` |
| 进入低频重试 | 断开后模拟 6 次 `NoEndpoint`，随后正常监听真机广播 | 进入 `previous_misses=6`，收到 `advertisement_seen` 后 2.325 秒恢复，断线共 27.657 秒 | `wire-idle-a1a18f78.log` |
| 已配对启动 | 启动时模拟两次握手失败 | 约 3 秒出现“继续连接”，启动后 9.226 秒自动连上 | `wire-start-5009f598.log` |
| 手动继续 | 分别模拟一次可重试的握手失败和需用户处理的组件准备失败，在隐藏桌面调用一次“继续连接” | 从请求起分别为 1.260 秒、2.316 秒，均连上真机 | `wire-retry-b498b00f.log`、`wire-hold-a0c3f693.log` |
| Release 恢复 | 只向正式构建的测试窗口投递系统唤醒消息，触发重建会话 | 两轮分别为 3.264 秒、3.430 秒，均自动恢复 | `wire-release-12e9a7ac.log`、`wire-release-0e37650d.log` |

断开套接字和模拟错误使用构建目录内的独立源码副本。本轮 Release 直接从项目源码构建，无注入逻辑。原始记录保存在本机 `copiago-rs/target/ui-qa-fixed-d01b654/`。隐藏桌面没有 Explorer 托盘，日志中的 `tray_register` 失败不用于判断无线连接。

## Windows 界面和诊断

- 修前及只缩小异步状态的中间调试版均复现过设备线程栈溢出。将会话移到堆上，并仅为调试版设备线程预留 8 MiB 栈后，通过默认配置下的真机复测。Release 保留原有线程栈配置。
- 最后两轮短断线与握手失败均记录到 `Connected → Reconnecting → Connected`。自动等待和拨号共用“正在重连”。3 秒内不弹横幅，未满一分钟不显示分钟数。已配对启动失败时显示原因，首次连上不追加虚假的断线和恢复记录。
- 向测试副本注入带标记的套接字异常与设备响应异常，日志分别给出 `reason=socket`、`reason=unexpected_response`，均未出现原始错误文本。断开真实数据连接时记录到 `error=NotificationsClosed`。
- 用本轮 Release 和独立样本库测试长文本展开。模拟记录缺失、类型变化、加密数据损坏，分别记录 `missing`、`type_mismatch`、`io`。恢复样本后能正常展开和收起。日志 `wiretext1e964a57/diagnostic.log` 未包含测试正文。

## 验证边界

`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 和 `git diff --check` 通过。工作区 Debug 和 Release 测试各通过 258 项，失败 0 项，各有 11 项默认忽略。沙箱内首次运行时测试用注册表项被拒绝，随后在 Windows 宿主环境完整重跑通过。

隔离测试覆盖 Windows 主机与真实 iPhone 的无线隧道、剪贴板监听就绪以及面板恢复。这组测试没有实际关闭路由器、切换手机网络、让整机睡眠或发送真实剪贴板内容与文件。受控故障的恢复时间随网络环境变化。旧版日志没有保留此前 `CreateListener` 失败的底层错误，无法据此认定当时的断线原因。

## 原配对升级与手动开关 Wi-Fi

随后正常退出 1.3.7，让 1.4.0 候选程序使用同一 Windows 账户原有数据目录。启动后 3.206 秒通过 Wi-Fi 连上原 iPhone，未重新配对。这一步验证已有数据的复用，未运行安装器。

- 在手机设置中手动关开 Wi-Fi。22:48:52（UTC+8）旧会话结束，日志为 `NotificationsClosed`，1.046 秒后开始重新查找设备。
- 前两次扫描均为 `NoEndpoint`。第三次找到两个地址，其中一个 IPv6 地址不可达，另一路成功建立加密隧道。
- 22:49:13 出现 `monitor_ready` 和 `connected transport=wifi`。从断线到恢复共 21.213 秒，包含手机关闭 Wi-Fi 的时间。从再次发现手机到连接就绪约 1.26 秒。
- 全程没有 `connection_requested`，同一进程持续运行。恢复后观察超过 30 秒未再次断开。未单独验证剪贴板内容传输。
