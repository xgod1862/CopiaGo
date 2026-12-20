# 一台 Windows 电脑与多台 iPhone 自动同步

**两台 iPhone 已通过双无线剪贴板互传与文件转发测试。** 电脑只监听一次本机剪贴板。每部已连接的 iPhone 都有独立会话，常规复制无需指定手机，只有电脑手动发文件时才选接收方。见[双机测试步骤](multi-device-qa.md)。

2026-12-20。初始调研基于 CopiaGo 1.4.2（`54e5b3094a81039e0705aec54b4d95cbff193b71`）。多设备分支已包含主分支上的 #86 修复。以下行为表描述预期，后半部分保留动工前的调研与实验记录。

## 首版实现

- [设备身份](../copiago-rs/crates/copiago-device/src/profiles.rs)给每部手机分配本地编号。旧目录只有一份无线记录时自动关联，多份无编号的记录需要逐台用 USB 确认。忘记操作限定在所选设备。已确认的文件快捷指令按设备保存。
- [桌面会话](../copiago-rs/crates/copiago-app/src/gui/phones.rs)各自维护连接、发送队列、待收文件和重试任务。[同步处理](../copiago-rs/crates/copiago-app/src/gui/sync.rs)只把文本和图片广播给符合条件的在线手机，排除原始来源。手机互传默认关闭。后台图片结果会复核来源、电脑剪贴板序号与更新顺序。
- [历史库](../copiago-rs/crates/copiago-core/src/history.rs)给旧数据增加默认来源编号 0，保留原有加密载荷。按设备去重和清理。历史列表按本机首次观察到复制的时间合并，旧条目保留原顺序，在[面板](../copiago-rs/crates/copiago-ui/src/panel/chrome/devices.rs)可叠加来源和类型筛选。历史总开关可同时启用两端记录，原来的来源开关仍可单独调整。
- [文件选择](../copiago-rs/crates/copiago-app/src/gui/file_send/picker.rs)面向当前在线设备。手机文件历史的「发到 iPhone」列出所有在线手机，包括来源手机。没有预选项，忙碌目标不可选。选文件过程中在线设备集合变化会提示重选，确认后按设备跟踪结果，掉线不会改投其他手机。

## 用户看到的行为

下表假设 A、B、C 都在线，两个方向的自动同步都开启，内容是已允许同步的文字或图片。

| 操作 | 手机间自动同步关闭 | 手机间自动同步开启 | 开启历史时的来源 |
| --- | --- | --- | --- |
| Windows 复制 | 发给 A、B、C | 发给 A、B、C | Windows 一条 |
| A 复制 | 写入 Windows | 写入 Windows，同时发给 B、C | A 一条 |
| B 复制 | 写入 Windows | 写入 Windows，同时发给 A、C | B 一条 |
| C 复制 | 写入 Windows | 写入 Windows，同时发给 A、B | C 一条 |
| 电脑手动发文件 | 仅发给选定设备 | 仅发给选定设备 | 进度、结果和重试归各接收方 |

- 保留「手机 → 电脑」和「电脑 → 手机」两个方向开关，新增「手机之间自动同步」，默认关闭。手机互传由 Windows 中转，电脑需要在线。转发独立于 Windows 的剪贴板读写，遵守允许的收发内容类型。沿用已有的历史和敏感内容设置。新增配对时说明共享范围，避免把允许发给原手机的敏感内容静默扩展到新手机。
- 历史默认混合呈现已开启记录的来源。可筛选「全部设备 / Windows / 所有 iPhone / 具体手机」，再叠加「全部类型 / 文本 / 图片 / 文件」。筛选只影响查看，不改变同步目标。
- 电脑复制本地文件不自动发送。手动发电脑文件时可选一台或多台接收，只有一台在线时直接发送。手机复制的文件沿用接收到电脑的大小阈值和确认规则，文件不参加手机间广播。转发手机历史文件时，即使只有一台在线也要勾选确认。

## 验证记录

2026-12-20 完成双无线联调。实测范围、结果与未覆盖场景见[双机测试记录](multi-device-qa.md#双机实测记录)。

### 首轮 Windows 测试

2026-12-20，Windows x64 MSVC，代码提交 `c839cf6`。Debug 和 Release 各通过 353 项，默认各忽略 13 项。各包含 19 项名含 `multi_device` 的用例。另行运行了默认忽略的 1200 万像素合成图测试，WIC 后台处理期间隐藏窗口持续接收托盘消息。小隧道配置下文件发送测试通过 17 项，忽略 3 项。格式检查和全工作区 Clippy 通过。

上述首轮自动化测试未操作真实手机、原安装目录或用户的系统剪贴板。模拟 USB 列表、配对目录、内存隧道、临时历史库、Windows 原生离屏控件与图片转换的测试结果不能代替真机验收。下一步重点核对同网双机、iOS 实际粘贴、相册照片、接力共存、拔线重连和逐台文件保存回执。

在 `copiago-rs` 下可以复查。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo test --workspace --release --locked --offline
cargo test -p copiago-app --offline --locked large_photo_does_not_block_the_pump -- --ignored --nocapture
$env:COPIAGO_SMALL_TUNNEL = '1'
cargo test --offline --locked -p copiago-app --bin copiago 'file_send::tests'
Remove-Item Env:COPIAGO_SMALL_TUNNEL
cargo build --locked --offline --release -p copiago-app
```

## 动工前的难度和工作量估算

假设由一名熟悉仓库的开发者实施，沿用现有界面和配对隧道，且两部测试手机随时可用。包含开发、Windows 回归及双机联调，不含等待设备、发布和新增平台。以下是排期估算，尚未测得真机开发耗时。

| 工作 | 难度 | 人日 | 关键验收点 |
| --- | --- | ---: | --- |
| 添加和逐台忘记，独立连接与重连 | 高 | 3–5 | 一台断线或重新配对时，其他设备继续同步 |
| 双向文字广播、可选手机互传 | 中 | 2–3 | 同一次复制只分发一轮，排除来源，单台队列满不阻塞其他设备 |
| 图片转换、回传识别和并发顺序 | 高 | 2–4 | 慢图不覆盖新文本，真实重复复制仍可识别 |
| 历史迁移、来源标记及组合筛选 | 中 | 2–3 | A、B 各自复制相同文字时，仍能按两台手机分别查到 |
| 电脑手动发文件和接收状态隔离 | 中高 | 2–4 | 多选接收方，逐台显示结果，仅对失败设备重试 |
| 双机真测、升级回归、休眠恢复和性能 | 高 | 3–5 | 无串发、持续回传和跨设备误删，单机升级行为稳定 |
| **合计** | **中高** | **14–24** | 首个双机文字原型约 5–8 人日，包含在总量中 |

先验证两个独立隧道和双向文字广播，再接图片、历史与文件。若真机上出现通知丢失、无线并发失稳或图片重新编码导致的回传，需要重新估算。原工作分支 `codex/fix-83-84-connection-and-tray` 已另行调整通知重订阅和后台图片处理。开始产品开发前应与其核对，避免重复改动读取和过期结果判断。

## 可借鉴的实现

以下结论来自对应版本源码和项目文档，未运行第三方程序。最值得复用的是 pymobiledevice3 的写入识别、CrossPaste 的来源过滤和 Clipp 的独立发送队列。

| 项目 | 代码依据 | 适合 CopiaGo 的做法 |
| --- | --- | --- |
| **pymobiledevice3** | [一次扫描匹配多份记录](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/remote/tunnel_service.py#L1597-L1657)，[按设备检查重复隧道并清理旧任务](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/tunneld/server.py#L604-L667)。剪贴板监控[记录最近写入编号](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/remote/core_device/pasteboard_service.py#L444-L458)并[结合短时内容指纹抑制回传](https://github.com/doronz88/pymobiledevice3/blob/b6e6fe98216c3c69542147ff49bf4a2027f5bd61/pymobiledevice3/remote/core_device/pasteboard_service.py#L482-L510)。 | 同一手机多地址只维护一个有效会话。对连续多次写入保留有限的确认记录，解决通知早于写入回复的问题。 |
| **iPhoneMirror** | [独立管理设备会话](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/src/App/ViewModels/MainViewModel.MultiControl.cs#L11-L72)，[写入前重查来源及 Windows 序号](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/src/App/Services/ClipboardSyncState.cs#L114-L168)。[双机真机验收仍待做](https://github.com/RayrenSX/iPhoneMirror/blob/7f40c1355d82877ca7e974d67c3560665ce1db49/docs/MULTI_DEVICE_CONTROL.md#L17-L41)。 | 可复用独立重连和防旧数据覆盖的思路。其剪贴板跟随选中设备的策略不适合本方案。 |
| **CrossPaste** | [按在线状态、来源和已接收设备筛选接收方，再按设备处理结果](https://github.com/CrossPaste/crosspaste-desktop/blob/76b25c70f43f5fd9262978dc1c9fd0387e01f5e2/app/src/commonMain/kotlin/com/crosspaste/task/SyncPasteTaskExecutor.kt#L109-L161)。 | 直接从原始复制事件计算目标。CopiaGo 只有一个 Windows 中转点，排除来源即可。iOS 系统剪贴板不会替我们维护应用自定义的转发记录。 |
| **Clipp** | [同一个只读载荷发给所有连接](https://github.com/martona/clipp/blob/d79b7bf841e1d7564a8c19e167f5ee84838975fa/src/PeerManager.cpp#L217-L223)，[每个连接独立入队](https://github.com/martona/clipp/blob/d79b7bf841e1d7564a8c19e167f5ee84838975fa/src/Peer.cpp#L238-L241)。 | 图片只转码一次，队列共享只读数据。网络传输量仍随接收设备数增加。 |
| **clipboard-sync** | [协议区分本次发送者和原始来源](https://github.com/chendx-github/clipboard-sync/blob/64f219ae23858d106371c0a2a2a57db61752eab2/protocol/messages.go#L52-L66)，[接收时丢弃自己发出或源自本机的消息](https://github.com/chendx-github/clipboard-sync/blob/64f219ae23858d106371c0a2a2a57db61752eab2/internal/app/agent.go#L265-L282)。 | Windows 内部保留真实来源，避免把 A 的复制再次记为 Windows 复制。 |
| **KDE Connect** | [单个监听器通知各设备插件](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/plugins/clipboard/clipboardplugin.cpp#L32-L69)，[配置按设备分开](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/core/kdeconnectpluginconfig.cpp#L30-L45)，[写入前更新缓存抑制回送](https://github.com/KDE/kdeconnect-kde/blob/7c150e50d4e9bf657d7394649bfacc1aaac79fed/plugins/clipboard/clipboardlistener.cpp#L108-L125)。 | 只借鉴桌面端分发。按每台设备的状态过滤和去重。iOS 仍走 CopiaGo 的配对隧道。 |

### 其他同类项目的边界

| 项目 | 已实现的行为 | 借鉴范围 |
| --- | --- | --- |
| **Pantul**，Rust、idevice 和 CoreDevice | [工具栏按窗口 ID 找会话](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/apps/desktop/src/android.rs#L3279-L3292)，[按会话中的 UDID 写入文本](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/apps/desktop/src/android.rs#L3549-L3605)。[多设备演示](https://github.com/rsmnarts/pantul/blob/5f47ac2ee586b4d7c49902503b90cbdcca830300/docs/MULTI_DEVICE.md#L43-L69)使用两份录制样本。 | 点击时就确定目标。已关闭会话的按钮失效，不能退回到列表最后一台。这个例子支持定向操作的设计，不能证明两台 iPhone 自动同步实测通过。 |
| **devicehub_rs**，Rust iOS 设备管理 | [枚举设备、缓存名称、切换时关闭旧会话](https://github.com/jkcoxson/devicehub_rs/blob/5bcd100281bd0afa56a139735f3bf1fa78caf3dd/src/session.rs#L263-L365)。 | 只借鉴枚举和缓存。单会话切换不能满足同时广播。 |
| **icloud-copy-board**，Windows 与 iPhone 文字同步 | [无线和 USB 都要求选定唯一目标](https://github.com/wyxu95/icloud-copy-board/blob/0532bb1260448509994ea94c15e81153ac3d6cd6/src/phone.rs#L23-L74)，多台可用时传入 `--device`。 | 可参考诊断工具如何明确目标，避免误把多份配对记录当成多台在线。 |

## 原单机版本的改动位置分析

以下引用的文件行号、单机限制与实验结论对应调研提交 `7d760d9`，可用 `git show 7d760d9:docs/multi-device.md` 回看。当前分支的实现见文首。

### 1. 配对和忘记设备

- [配对代码](../copiago-rs/crates/copiago-device/src/usb/pairing.rs#L87-L170)按设备写 `remote_<UDID>.plist`，新配对持有主机身份锁。但[连接循环](../copiago-rs/crates/copiago-device/src/connection.rs#L604-L768)只在没有记录时进入配对。多份记录时[优先选插线设备，否则选最近写入的记录](../copiago-rs/crates/copiago-device/src/wifi/record.rs#L235-L294)。在同一数据目录直接启动两个现有 worker，两者可能选中同一台。
- **先改忘记操作。** [现有删除逻辑](../copiago-rs/crates/copiago-device/src/wifi/record.rs#L209-L233)遍历删除全部无线记录，并清除唯一的设备信息缓存。新增「添加设备」入口，逐台串行配对，首次添加仍要求只插目标手机。忘记 A 时先停止 A、撤销 A 的任务，再只删除其无线记录及对应缓存。保留 B、主机身份和系统 USB 信任。
- [名称和系统版本](../copiago-rs/crates/copiago-device/src/device_info.rs#L14-L48)从同一份 `device-info.bin` 补缺，[快捷指令版本及推送偏好](../copiago-rs/crates/copiago-core/src/settings.rs#L66-L81)也共用。按配对分别保存，名称缺失时不借用另一部手机的信息。单记录升级保留原设置。旧目录有多份记录时，首次确认要启用的设备，避免自动连上闲置旧手机。快捷指令确认按手机保存。旧版能全量删除记录，回退前须提示这一限制。

### 2. 连接和重连

- 在 [DeviceWorker](../copiago-rs/crates/copiago-app/src/worker.rs) 上层管理会话，给每个 [NativeDevice](../copiago-rs/crates/copiago-device/src/connection/native.rs#L30-L89) 绑定一份确定的配对。记录消失时停止对应会话，避免自动换成另一台手机。按设备保留 `DeviceState`、`PasteboardState`、命令队列、重试计时及隧道。桌面和无界面模式都要能在一个 worker 退出后继续服务其他设备。
- 沿用[按序列号找 USB](../copiago-rs/crates/copiago-device/src/usb.rs#L263-L296)和[按记录验证无线连接](../copiago-rs/crates/copiago-device/src/wifi.rs#L227-L256)。同一手机同时出现多条路径时只保留一条同步会话，继续无线优先、同机 USB 回退。首轮双机试验可各自扫描，发布前评估共享 [DNS-SD 浏览](../copiago-rs/crates/copiago-device/src/discovery.rs#L78-L127)，按各自记录匹配并保留 `pair-verify`。网络变化和唤醒通知分发到各会话，拔线只影响对应 USB 连接。
- 复用[开发镜像缓存锁](../copiago-rs/crates/copiago-ddi/src/download.rs#L240-L290)，安装和进度归各自手机。限制同时准备镜像的数量，避免两台同时弹出准备提示。在双机长测中记录内存、唤醒频率与重连时间，尤其要核对[每会话约 64 MiB 的推送队列上限](../copiago-rs/crates/copiago-device/src/connection.rs#L57-L58)叠加后的峰值。

### 3. 一次复制，按来源分发

1. **读一次，记一次。** [Windows 监听入口](../copiago-rs/crates/copiago-app/src/gui/sync.rs#L237-L281)负责过滤应用自己的写入、敏感标记及文件。每台手机都运行自己的剪贴板监听。手机内容到达后，直接分给历史、Windows 剪贴板和可选的其他手机。历史关闭或写入 Windows 暂时失败时，其他允许的分发仍能继续。关闭手机互传后，Windows 自写事件也不能绕过这个开关。
2. **按手机去重。** [ClipboardSync::queue_push](../copiago-rs/crates/copiago-app/src/clipboard.rs#L77-L101)只有一份 `last_sent`。实验证明用同一个实例依次发给 A、B 时，B 会被判为重复。Windows 自写序号全局维护，发送指纹、待发送内容、连接状态和失败恢复按手机管理。A 复制的内容只记 A 一条，B 的写入回报不再分发。真正由 B 再次复制的相同内容属于新事件。
3. **区分写入回报和新复制。** 现有代码已使用[手机变化编号和近期指纹](../copiago-rs/crates/copiago-device/src/pasteboard.rs#L476-L525)。[写入回复中的变化编号可能缺失](../copiago-rs/crates/copiago-device/src/pasteboard/rsd.rs#L313-L324)。当前每台手机只保留最近一次推送的指纹，[窗口为 120 秒](../copiago-rs/crates/copiago-device/src/pasteboard.rs#L40-L44)。建议优先用同一台手机的 `nonce + changeCount` 与自己的写入回复核对，保留少量近期写入，指纹仅作补充。需要真机测清连续写入、同文再复制和图片重编码的表现。
4. **旧内容不覆盖新内容。** Windows 按首次观察到有效变化的顺序分配序号，正文读取、转码完成和发出前重新核对。慢图晚到仍可按设置入历史，不能覆盖其后已确认的新文本。断线期间的旧值不自动广播。用 [Windows 剪贴板序号](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclipboardsequencenumber)辅助检测电脑中途复制。跨手机没有共同的可靠复制时钟，不能保证物理时间上最后按下复制的一定胜出。已经发出的写入也不能撤回。
5. **图片一次转换。** [手机可读多种图片格式](../copiago-rs/crates/copiago-device/src/pasteboard/content.rs#L38-L44)，[现有手机写入路径只收 PNG](../copiago-rs/crates/copiago-device/src/pasteboard.rs#L188-L220)。复用 [png_for_device](../copiago-rs/crates/copiago-win/src/image.rs#L397-L408)。原型用 `Clip::clone` 复制字节，生产版要限制总内存，避免每个慢设备都积压多张大图。未发送的自动同步只保留最新有效项，文件与显式操作不合并。

### 4. 统一历史和按设备筛选

- [历史表](../copiago-rs/crates/copiago-core/src/history.rs#L385-L411)目前区分 `phone` 和 `pc`，`origins` 已用于文件身份。保留原字段，新增可空的本地随机 `device_key` 和索引。手机名称可改，设备标识不随重命名改变。旧手机记录显示为「历史 iPhone」，不强行归到 A 或 B。
- [去重和清理](../copiago-rs/crates/copiago-core/src/history.rs#L505-L550)目前按来源大类处理。相同文字由两台手机独立复制时，去重必须按设备计算。逐台清理只删除对应记录，保留总体容量限制，防止设备数放大磁盘占用。忘记设备与删除历史分开处理。
- [界面已有合并列表和类型筛选](../copiago-rs/crates/copiago-ui/src/history.rs#L762-L804)。保留按来源分侧的布局，手机条目标明设备名。筛选范围扩展到设备 ID，按 Windows 观察顺序展示。若转码与写库异步完成，需要保存排序依据，不能仅依赖[当前插入行号](../copiago-rs/crates/copiago-ui/src/stream.rs#L123-L140)。

### 5. 手动发文件时选接收设备

[命令和事件](../copiago-rs/crates/copiago-device/src/contract.rs#L23-L112)没有设备来源。[每个新 worker 的 `target_epoch` 都从 0 开始](../copiago-rs/crates/copiago-device/src/connection.rs#L538-L571)，两个 worker 的第一个任务即使编号相同也必须可区分。

- 任务归属用设备内部 ID、配对版本和任务号。切换 USB/Wi-Fi 保留同机重试资格，忘记再配对则废弃旧任务。异步结果另校验会话实例，防止旧连接迟到的回执影响新任务。日志使用临时编号。
- [托盘文件选择器](../copiago-rs/crates/copiago-app/src/gui/file_send/picker.rs#L86-L95)和[电脑历史中的文件发送](../copiago-rs/crates/copiago-app/src/gui/sync.rs#L364-L396)共用接收方选择。确认时锁定设备集合。多个目标可先逐台发送，按各自快捷指令版本准备文件。A 失败只重试 A，B 已保存的文件不能重发。重试仍按原逻辑复核文件身份，掉线不改投其他设备。
- [当前只有一份发送任务](../copiago-rs/crates/copiago-app/src/gui/file_send.rs#L151-L175)和[一份等待接收的文件状态](../copiago-rs/crates/copiago-app/src/gui/sync.rs#L721-L769)。后者也要按来源分开，避免 A 的复制清掉 B 的确认框。传统手动粘贴会写手机剪贴板，需防止后续自动广播悄悄覆盖待粘贴的文件。
- 沿用[当前隧道内的一次性下载和回执](../copiago-rs/crates/copiago-device/src/pasteboard/rsd/upload.rs#L120-L169)。按目标手机确认快捷指令能力，缺回执不自动重发。不增加普通局域网文件服务。

## 早期 Windows 实验记录

Windows x64 MSVC，Rust 1.100.0。以下为实现前的分层实验，双机联调结果见[实测记录](multi-device-qa.md#双机实测记录)。命令在 `copiago-rs` 目录执行。

```powershell
cargo test --workspace --locked --offline multi_device
cargo test --workspace --locked --offline
cargo clippy --workspace --locked --offline --tests -- -D warnings
cargo fmt --all -- --check
```

| 实验 | 观察结果 | 未覆盖 |
| --- | --- | --- |
| [Windows 广播对照](../copiago-rs/crates/copiago-app/src/clipboard/broadcast.rs#L74-L106) | 复用同一份发送状态时只有首台入队。改用独立状态后 A、B、C 三个通道都收到同一条文字。 | 真实 Windows 剪贴板回调、设备实际收到内容 |
| [三台手机轮流复制](../copiago-rs/crates/copiago-app/src/clipboard/broadcast.rs#L108-L131) | 各来源均返回写入 Windows 的决定。开互传时只给另外两台入队，关闭时均不转发。模拟自身写入的 Windows 序号没有再次触发同步。 | 手机写入后通知、实际回传和并发冲突 |
| [队列隔离](../copiago-rs/crates/copiago-app/src/clipboard/broadcast.rs#L133-L145) | A 队列满、B 离线时 C 正常入队。再次提交同一内容时，A 可以接收，C 不重复入队。 | 满载持续时间、实际丢弃和重试策略 |
| [图片与文件](../copiago-rs/crates/copiago-app/src/clipboard/broadcast.rs#L147) | 用 Windows 图片转换函数将测试 JPEG 转为 PNG，两个接收通道得到相同字节。文件不会进入自动广播通道。 | HEIC、大图峰值、iOS 粘贴和多目标文件发送 |
| [临时历史库](../copiago-rs/crates/copiago-core/src/history/tests.rs#L82-L145) | 增列建索引，直接插入带设备标记的加密测试行。A、B 的同文记录可分开筛选，按设备和类型组合查询后单独清理 A，B、旧手机及电脑记录仍可读。 | 正式写入去重逻辑、界面和实际用户库升级 |
| [双份配对记录](../copiago-rs/crates/copiago-device/src/wifi/record/tests.rs#L55-L80) | 在临时目录生成并读回两份 DPAPI 保护的模拟记录。主机标识相同，各自的配对公钥和模拟发现数据独立。 | 两部手机实际信任、广播匹配和无线握手 |
| [双连接状态机](../copiago-rs/crates/copiago-device/src/connection/tests.rs#L768-L849) | 两个真实 `run` 循环配模拟后端。A 的 USB 写入阻塞，B 的同号请求成功。拔掉 A 后，A 返回断开并经 Wi-Fi 重连，B 在 A 等待期间再次发送成功，全程只连接一次。 | 原生驱动、生产路由、真实剪贴板和休眠恢复 |
| [双文件隧道](../copiago-rs/crates/copiago-device/src/download/tests.rs#L109-L158) | 两对内存 `jktcp` 适配器同时使用相同 IPv6 地址、端口、路径、任务号和文件名。两个 64 KiB 载荷不同，各自内容和确认字节数正确。 | 真机隧道、快捷指令授权、保存和回执 |

8 项多设备实验连续运行 20 轮，全部通过。完整工作区共 326 项通过（含 2 项文档测试）、11 项按原设置忽略，格式及 Clippy 通过。未修改用户历史库、系统剪贴板或手机配对数据。

## 最初的双机验收清单

1. **连接。** 从现有单机数据升级并添加 B，覆盖双 Wi-Fi、双 USB、混合连接、同名设备和同机双路径。双机保持在线 30 分钟，单台拔线、断网、解锁、重连，再测试整机休眠恢复。确认另一台不受单台故障影响。逐台忘记并检查另一台能免配对重连。
2. **同步。** 分别关闭和开启互传，按表逐项复制文本、PNG、相册照片。测试 A、B 同文再复制，A 大图未到时 B 复制短文，电脑同时复制，断线设备带旧内容回来。记录每次实际写入、成功入历史及回传次数，不记录正文或设备标识。
3. **Apple 通用剪贴板。** [同账户且启用接力的附近设备可能自行共享内容](https://support.apple.com/zh-cn/102430)。先关闭接力或使用不同账户隔离测试，再启用接力做共存测试。关闭 CopiaGo 的互传只控制本程序。保留对 [iOS 远程剪贴板提示](../copiago-rs/crates/copiago-device/src/contract.rs#L53-L57)的处理，避免把系统接力内容识别为一次新的手机复制。
4. **历史与文件。** 验证混合列表、来源及类型筛选、重命名、单台清理、关闭历史后仍同步。选择 A 和 B 发同一份文件，中断 A，B 仍能完成。区分传输完成、回执和手机落盘，只允许重试 A。重新配对后旧任务应失效。
