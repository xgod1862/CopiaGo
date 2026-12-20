# 一台 Windows 电脑同时连接多台 iPhone

**从现有架构看可行，建议先让两台同时在线，只同步选中的一台。** 两台 iPhone 各自维持连接，用户在托盘选择一台参与自动同步，文件只发给指定设备。用户切换到 B 时，A 的连接和已开始的传输继续保留。A 断线时，即使 B 在线，也不把原本发给 A 的内容转给 B。

2026-12-20，基于 CopiaGo 1.4.2（`54e5b3094a81039e0705aec54b4d95cbff193b71`）。本分支只增加研究记录和测试。三个 Windows 实验证实部分底层能力可复用，尚未用两台真实 iPhone 验证同时连接。这里讨论一台电脑带多部手机。同一手机同时连接多台电脑、iPad 兼容性和手机间自动转发都需要独立验证。

| 用户想做的事 | 可行性与建议 |
| --- | --- |
| 记住多台手机，免重新配对切换 | 最小改动。先分开保存配对状态和设置，提供选择与逐台忘记。 |
| 多台同时在线，随时选择一台同步 | 推荐目标。需要并行维护连接，显式绑定任务和事件。 |
| 一次复制发给多台，或多台同时回传 | 可另行选择加入。前者要逐台授权并限制队列，后者要解决相互覆盖和回送，首版不默认开启。 |

## 同类项目怎么做

以下结论来自对应版本的代码和项目自述，未运行第三方程序。

| 项目 | 实际实现 | CopiaGo 可借鉴的部分 |
| --- | --- | --- |
| **iPhoneMirror**，Windows 多台 iOS 设备控制 | [按设备管理会话](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/src/App/ViewModels/MainViewModel.MultiControl.cs#L11-L72)，每台独立启动、停止和恢复。[剪贴板回传](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/src/App/Services/ClipboardSyncState.cs#L114-L168)按设备缓存最新文本，写入前重查选中设备、连接来源及 Windows 剪贴板序号。[验收说明](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/docs/MULTI_DEVICE_CONTROL.md#L17-L41)明确双机真机验收仍待做。 | 最接近所需交互。托盘选择代替窗口焦点，异步结果归原设备。首版建议只同步选中后新复制的内容，省去缓存和补写旧内容的风险。 |
| **pymobiledevice3**，同类 USB 和无线隧道 | [一次浏览匹配多份配对记录](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/remote/tunnel_service.py#L1597-L1657)。[tunneld 分发连接任务](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/tunneld/server.py#L381-L412)，[建隧道前后按 UDID 查重，退出只移除本任务的条目](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/tunneld/server.py#L604-L667)。 | 多网卡、多地址、USB 与 Wi-Fi 可能指向同一部手机。按设备分配会话，旧连接迟到的退出通知不能停掉新连接。保留现有进程内隧道。 |
| **Pantul**，Rust、idevice 和 CoreDevice | [工具栏按窗口 ID 找会话](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/apps/desktop/src/android.rs#L3279-L3292)，[按会话中的 UDID 写入文本](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/apps/desktop/src/android.rs#L3549-L3605)。[多设备演示](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/docs/MULTI_DEVICE.md#L43-L69)使用两份录制样本。 | 点击时就确定目标。已关闭会话的按钮失效，不能退回到列表最后一台。这个例子支持定向操作的设计，不能证明两台 iPhone 自动同步实测通过。 |
| **devicehub_rs**，Rust iOS 设备管理 | [枚举设备、缓存名称、切换时关闭旧会话](https://github.com/jkcoxson/devicehub_rs/blob/5bcd100281bd0afa56a139735f3bf1fa78caf3dd/src/session.rs#L263-L365)。 | 可借鉴设备选择器。它同时只运行一个所选会话，适合先交付快速切换。 |
| **icloud-copy-board**，Windows 与 iPhone 文字同步 | [无线和 USB 都要求选定唯一目标](https://github.com/wyxu95/icloud-copy-board/blob/0532bb1260448509994ea94c15e81153ac3d6cd6/src/phone.rs#L23-L74)，多台可用时传入 `--device`。 | 可参考诊断工具如何明确目标，避免误把多份配对记录当成多台在线。 |
| **KDE Connect**，另一个多端剪贴板方案 | [单个监听器通知各设备插件](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/plugins/clipboard/clipboardplugin.cpp#L32-L69)，[配置按设备分开](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/core/kdeconnectpluginconfig.cpp#L30-L45)，[写入前更新缓存抑制回送](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/plugins/clipboard/clipboardlistener.cpp#L108-L125)。 | 只借鉴桌面端分发。以后如支持从电脑向多台手机发送文字，可逐台启用、过滤和去重。iOS 仍走 CopiaGo 的配对隧道。 |

## CopiaGo 现状与改法

### 1. 配对和忘记设备

- [配对代码](../copiago-rs/crates/copiago-device/src/usb/pairing.rs#L87-L170)按设备写 `remote_<UDID>.plist`，新配对持有主机身份锁。但[连接循环](../copiago-rs/crates/copiago-device/src/connection.rs#L604-L768)只在没有记录时进入配对。多份记录时[优先选插线设备，否则选最近写入的记录](../copiago-rs/crates/copiago-device/src/wifi/record.rs#L235-L294)。在同一数据目录直接启动两个现有 worker，两者可能选中同一台。
- **先改忘记操作。** [现有删除逻辑](../copiago-rs/crates/copiago-device/src/wifi/record.rs#L209-L233)遍历删除全部无线记录，并清除唯一的设备信息缓存。新增「添加设备」入口，逐台串行配对，首次添加仍要求只插目标手机。忘记 A 时先停止 A、撤销 A 的任务，再只删除其无线记录及对应缓存。保留 B、主机身份和系统 USB 信任。
- [名称和系统版本](../copiago-rs/crates/copiago-device/src/device_info.rs#L14-L48)从同一份 `device-info.bin` 补缺，[快捷指令版本及推送偏好](../copiago-rs/crates/copiago-core/src/settings.rs#L66-L81)也共用。按配对分别保存，名称缺失时不借用另一部手机的信息。单记录升级保留原设置。多记录升级要求选择主设备，未确认的设备不继承自动推送、敏感内容或快捷指令权限。旧版能全量删除记录，回退前须提示这一限制。

### 2. 连接和重连

- 在 [DeviceWorker](../copiago-rs/crates/copiago-app/src/worker.rs) 上层管理会话，给每个 [NativeDevice](../copiago-rs/crates/copiago-device/src/connection/native.rs#L30-L89) 绑定一份确定的配对。记录消失时停止对应会话，避免自动换成另一台手机。按设备保留 `DeviceState`、`PasteboardState`、命令队列、重试计时及隧道。桌面和无界面模式都要能在一个 worker 退出后继续服务其他设备。
- 沿用[按序列号找 USB](../copiago-rs/crates/copiago-device/src/usb.rs#L263-L296)和[按记录验证无线连接](../copiago-rs/crates/copiago-device/src/wifi.rs#L227-L256)。同一手机同时出现多条路径时只保留一条同步会话，继续无线优先、同机 USB 回退。首轮双机试验可各自扫描，发布前评估共享 [DNS-SD 浏览](../copiago-rs/crates/copiago-device/src/discovery.rs#L78-L127)，按各自记录匹配并保留 `pair-verify`。网络变化和唤醒通知分发到各会话，拔线只影响对应 USB 连接。
- 复用[开发镜像缓存锁](../copiago-rs/crates/copiago-ddi/src/download.rs#L240-L290)，安装和进度归各自手机。限制同时准备镜像的数量，避免两台同时弹出准备提示。在双机长测中记录内存、唤醒频率与重连时间，尤其要核对[每会话约 64 MiB 的推送队列上限](../copiago-rs/crates/copiago-device/src/connection.rs#L57-L58)叠加后的峰值。

### 3. 由当前选中的手机同步剪贴板

- 继续只监听一次 Windows 剪贴板。将 [ClipboardSync](../copiago-rs/crates/copiago-app/src/clipboard.rs#L12-L20) 的 Windows 序号及自身写入标记保留在全局，连接状态、上次推送指纹和待处理内容按设备隔离。A 的内容写到电脑后不转发给 B。Windows → iPhone 自动推送保留原开关。
- 后台手机保持隧道，默认不拉正文、不写历史、不自动下载文件。[现有监听循环](../copiago-rs/crates/copiago-device/src/pasteboard.rs#L308-L340)会主动读剪贴板，单在界面丢弃结果仍会读取数据。需要在设备侧区分待机和同步，切换时用当前变化编号建立新基线。
- 每次切换增加选择版本。收到读取通知时记录来源会话、选择版本和 Windows 剪贴板序号。写入前重查三者，任一变化就放弃自动覆盖。即便 A → B → A，第一次 A 的慢图片也不能覆盖新内容。切换时不重发电脑现有剪贴板。[旧历史](../copiago-rs/crates/copiago-core/src/history.rs#L37-L50)只分手机和电脑，保留原标记，不把来源不明的旧记录归给某台新手机。

### 4. 文件目标在操作开始时确定

[命令和事件](../copiago-rs/crates/copiago-device/src/contract.rs#L23-L112)没有设备来源。[每个新 worker 的 `target_epoch` 都从 0 开始](../copiago-rs/crates/copiago-device/src/connection.rs#L538-L571)，两个 worker 的第一个任务即使编号相同也必须可区分。

- 任务归属用设备内部 ID、配对版本和任务号。切换 USB/Wi-Fi 保留同机重试资格，忘记再配对则废弃旧任务。异步结果另校验会话实例，防止旧连接迟到的回执影响新任务。日志使用临时编号。
- 首版保留单个文件发送任务，按钮和进度卡片标明接收设备。选择文件时换设备就[使旧对话框失效](../copiago-rs/crates/copiago-app/src/gui/file_send/picker.rs#L86-L95)。已开始的传输继续给原设备，取消、进度、回执和重试都跟随原任务。不能把切换同步对象直接映射成 [switch_target](../copiago-rs/crates/copiago-app/src/gui/file_send.rs#L198-L204)，该调用会取消发送。
- 沿用[当前隧道内的一次性下载和回执](../copiago-rs/crates/copiago-device/src/pasteboard/rsd/upload.rs#L120-L169)。按目标手机确认快捷指令能力，缺回执不自动重发。不增加普通局域网文件服务。

## 本次验证

Windows x64 MSVC，Rust 1.100.0。在 `copiago-rs` 目录执行以下命令。

```powershell
cargo test --locked --offline -p copiago-device --lib multi_device
cargo test --locked --offline -p copiago-device --lib
cargo clippy --locked --offline -p copiago-device --tests -- -D warnings
cargo fmt --all -- --check
```

| 实验 | 观察结果 | 仍未验证 |
| --- | --- | --- |
| [双份配对记录](../copiago-rs/crates/copiago-device/src/wifi/record/tests.rs#L55-L80) | 在临时目录生成并读回两份 DPAPI 保护的模拟记录。主机标识相同，各自的配对公钥和模拟发现数据独立。 | 两部手机实际信任、广播匹配和无线握手 |
| [双连接状态机](../copiago-rs/crates/copiago-device/src/connection/tests.rs#L768-L849) | 两个真实 `run` 循环配模拟后端。A 的 USB 写入阻塞，B 的同号请求成功。拔掉 A 后，A 返回断开并经 Wi-Fi 重连，B 在 A 等待期间再次发送成功，全程只连接一次。 | 原生驱动、生产路由、真实剪贴板和休眠恢复 |
| [双文件隧道](../copiago-rs/crates/copiago-device/src/download/tests.rs#L109-L158) | 两对内存 `jktcp` 适配器同时使用相同 IPv6 地址、端口、路径、任务号和文件名。两个 64 KiB 载荷不同，各自内容和确认字节数正确。 | 真机隧道、快捷指令授权、保存和回执 |

三项新增测试重复 20 轮均通过。设备库共 136 项通过，2 项按原设置忽略（约 4 GiB 写入、专用 USB 真机）。Clippy 和格式检查通过。

## 实施顺序与双机验收

1. **先做多配对和单选。** 用旧版单机数据升级，添加 B，验证重启后仍选 A。模拟两台同名设备、缓存缺失和任一记录损坏。忘记 B 后，A 仍能免配对连接。
2. **再做双机在线。** 用两份明确指定的配对建立两条只读测试隧道，分开记录 RSD 和剪贴板服务是否可用。分别测双 Wi-Fi、双 USB、混合连接，以及同一台同时插线和联网。运行 30 分钟，期间对单台断网、拔线、锁屏，再做整机睡眠和恢复。核对每台最多一条有效同步会话，单台故障不重启另一台。
3. **最后开放自动同步和文件发送。** 用不同的测试文字和图片验证两台同时复制、A → B → A 快切、电脑中途复制、后台手机旧内容及手机间无转发。向 A 发文件时切到 B，再让 A 断开，核对 B 没收到文件、A 的结果未误报保存、手动重试只能回到 A。若双机稳定性不达标，先交付多配对单选。

以上三步为后续建议，尚未实施。双机实测时仅记录脱敏状态、时间和计数，分开记录传输完成、收到回执与手机实际落盘。
