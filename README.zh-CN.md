# CopiaGo

[English](README.md) · **简体中文**

在 iPhone 上复制，在 Windows 上直接粘贴。首次用 USB 配对，之后在同一局域网内无线同步。iPhone 无需安装 App。

**[下载 Windows x64 安装包或便携版](https://github.com/xgod1862/CopiaGo/releases/latest)**

**1.4.3 支持同时连接多台 iPhone。** 在任一台手机上复制文字或图片，都能同步到 Windows。开启「自动同步到 iPhone」后，电脑复制的文字和图片会按设置发给所有已连接的手机。手机之间的自动同步可单独开启。

多台手机在线时，点「发送文件」可选择一台或多台接收。历史记录可以按设备和内容类型组合筛选。

| 剪贴板历史 | 同步设置 | 首次配对 |
| --- | --- | --- |
| [![文件旁的复制、发送和删除按钮](docs/images/clipboard-history.png)](docs/images/clipboard-history.png) | [![通过 Wi-Fi 连接 iPhone 后的同步设置](docs/images/tray-popup.png)](docs/images/tray-popup.png) | [![首次连接 iPhone 的四步引导](docs/images/first-pairing.png)](docs/images/first-pairing.png) |

截图来自 1.4.1 的 Windows 原生界面，点击可查看原图。前两张拍摄时已通过 Wi-Fi 连接真实 iPhone。设备名已隐藏，剪贴板内容和悬停状态为演示样例。

## 系统要求

| | 要求 |
| --- | --- |
| iPhone | **iOS 17.4 或更高版本**（iPhone XS / XR 及之后的机型）。需开启开发者模式，CopiaGo 会引导开启；「设置」里还没有这个开关时，用数据线连接后 CopiaGo 会让它出现，开启和重启仍需在手机上操作。**低于 iOS 17.4 的版本不支持**，连接时会提示先更新系统。 |
| Windows | **Windows 10 21H2（版本 19044）或更高版本，含 Windows 11**，x64。连接 iPhone 需要 Apple 的设备连接组件（Apple Mobile Device Support），仅用电脑历史不需要。缺少时可在 CopiaGo 中点「安装连接组件」，通过 Windows 包管理器（winget）安装；没有 winget 或 Microsoft Store 的电脑（如 LTSC、精简版系统）可点「手动下载安装」，从 Microsoft Store 获取 [Apple Devices](https://support.apple.com/zh-cn/118290)，或从 apple.com 下载 iTunes。 |
| 网络 | 首次配对需要数据线。之后无线同步要求电脑和 iPhone 在可互相发现的同一局域网内；电脑上的 VPN 或代理「TUN 模式」可能拦截局域网连接。首次准备开发者服务时需联网下载约 18 MB 的组件并请求 Apple 签名。 |

## 体积与内存

[1.4.1 Windows x64 构建](https://github.com/xgod1862/CopiaGo/actions/runs/50088083958)的安装包约 **3.9 MB**，便携版 ZIP 约 **2.2 MB**。解压后主程序 `copiago.exe` 约 4.1 MB。首次连接时下载的开发者组件单独存放在数据目录。

| 无线连接 iPhone 时的状态 | 进程专用内存 |
| --- | ---: |
| 后台启动，尚未打开面板 | 3.8 MB |
| 打开剪贴板历史 | 9.0 MB |
| 打开设置 | 13.3 MB |
| 关闭面板后 | 5.9 MB |

在 Windows 11 x64 独立测试桌面上通过 Wi-Fi 连接 iPhone。该桌面没有资源管理器托盘，测试时已关闭双向自动同步和历史采集，未传输文件。每个状态稳定后，每 250 毫秒读取一次进程私有提交量，取 41 次采样的中位数。1 MB 按 1,000,000 字节计算。实际占用会随历史条数、图片和传输任务变化。

## 快速开始

**只用电脑历史**：在首次引导中点「使用电脑历史」。进入页面不会开始记录；点「开启电脑剪贴板历史」后才会记录新复制的内容。需要连接手机时，在「设置 → 这台电脑」中点「查看连接步骤」。关闭记录不会清空已有历史。

**连接 iPhone**：

1. 在 Windows 运行安装包。
2. 用数据线连接并解锁 iPhone。按手机提示点「信任」，按 CopiaGo 提示开启 [开发者模式](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device)。
3. 在 CopiaGo 中点击「连接 iPhone」。配对完成后即可通过 USB 同步。拔线后 CopiaGo 会尝试无线连接，面板显示「已连接（无线）」时即可无线同步。
4. 在 iPhone 上复制一段文字，在 Windows 应用中按 `Ctrl+V`。

安装器和 CopiaGo 默认按 Windows 显示语言选择简体中文或英文。在应用的「设置 → 语言」可改为手动选择，也可恢复「跟随系统」。

### 连接遇到问题

每个步骤失败时，CopiaGo 都会显示原因和下一步该做什么。下面这些问题可以在应用内直接处理：

- **Apple 设备连接服务没有运行、被禁用或没有响应**：点「修复连接服务」。CopiaGo 会请求管理员授权，启动或重启 Apple Mobile Device Service，并把它恢复为随 Windows 自动启动（Apple 的默认设置）。修复后会让 Windows 重新识别插着的 iPhone，相当于重新插拔一次数据线。如果端口 27015 被其他程序占用，会提示是哪个程序。
- **电脑检测到了 iPhone，但 Apple USB 驱动没有工作**：点「修复 Apple 驱动」。CopiaGo 会请求管理员授权，用系统自带的 `pnputil` 重新安装 Apple 组件放在 Windows 驱动库里的 USB 驱动（`appleusb.inf`；旧版组件为 `usbaapl64.inf`）。
- **使用 Microsoft Store 版 Apple Devices，但它的设备连接进程没有运行**（刚安装、还没打开过时常见）：点「打开 Apple Devices」即可，不需要管理员授权。Store 版没有 Apple Mobile Device Service，CopiaGo 不会再让你另装一套组件。
- **iPhone 在设备管理器中被禁用**：CopiaGo 会提示在「设备管理器」中重新启用它。
- **电脑没有检测到 iPhone**：多半是只能充电的数据线或接口问题，请换线或直接插在电脑机身的 USB 口。

仍然连不上时，点引导页或设置页里的「复制诊断信息」，把内容发给开发者；或点「反馈问题」，CopiaGo 会复制诊断信息并打开预填模板的 GitHub Issue（需要 GitHub 账号），在问题描述中粘贴即可。

### 连接第二台 iPhone

1. 在 Windows 托盘打开 CopiaGo，点「设置 → 我的设备 → ＋ 添加设备」。用数据线连接并解锁新手机，按引导完成配对。
2. 要让手机之间也能自动同步文字和图片，在「设置 → 自动同步」打开「手机之间自动同步」。默认关闭，开启后由电脑转发。两台手机都要连接到这台电脑。
3. 在历史面板点「全部设备」，选择电脑或某台手机。筛选只改变看到的记录，不影响同步范围。

文件不会自动在手机之间转发。在历史中找到手机发来的文件，把鼠标移到记录上，点「发到 iPhone」并勾选接收方。也可以勾选来源手机，默认不选中任何手机。

### 从旧版升级

**旧版只配对了一台 iPhone 时，升级后会自动沿用配对。** 如果旧目录中有多台手机的配对记录，请依次用 USB 连接确认。 在原 Windows 账户中运行新安装包，或将便携版解压覆盖到原目录并保留 data 文件夹。CopiaGo 会沿用配对、历史和设置，在同一 Wi-Fi 下自动连接。原来装在默认目录 `%LOCALAPPDATA%\Programs\iPhoneClipboard` 的，会自动移到 `%LOCALAPPDATA%\Programs\CopiaGo`。自选的安装目录保持不变。

Wi-Fi 中断时，面板会显示「正在重连」。CopiaGo 会自动重试，也可以点「立即重试」。部分公司或校园 Wi-Fi 会限制设备发现或互访，可以换一个网络或用数据线连接。

## 同步范围

右键单击托盘图标，可暂停自动同步 15 分钟、1 小时或直到手动恢复。所有手机都暂停自动收发、互传和手机历史记录，仍可主动发送文件。暂停状态在重启后保留，恢复时不补传暂停期间的内容。**电脑历史仍按原设置记录**；如需停止记录，请另行关闭「保留电脑剪贴板历史」。

| 方向 | 内容 | 默认行为 |
| --- | --- | --- |
| iPhone → Windows | 文字、图片、「文件」App 中复制的文件 | 自动同步；超过 20 MB 的文件先询问（可在设置中调整），单个文件最大约 4 GB |
| Windows → iPhone | 文字、图片 | 在设置里开启自动同步，或从电脑历史手动发送 |
| Windows → iPhone | 本机文件 | 直接在托盘面板点「发送文件」，无需开启历史。也可开启电脑历史，复制文件后在对应的历史记录上点发送。 |

在「设置 → 我的设备」展开对应的 iPhone，找到「文件怎么存到 iPhone」。每台手机可以选择不同的保存方式，「单个文件也打包成 ZIP」由所有手机共用。

- **手动粘贴**。请保持 iPhone 解锁。在「文件」里长按空白处粘贴，轻点 ZIP 解压。可在设置里关闭「单个文件也打包成 ZIP」。直接粘贴时 iOS 可能改名。若没有「粘贴」选项，在电脑的文件卡片或对应历史记录上点「改发 ZIP」，即可单次重发，不改变设置。手动粘贴多选文件时始终使用 ZIP，打包后上限为 32 MiB。
- **自动保存**。在设置的「文件怎么存到 iPhone」中选「自动存好（推荐）」，用 iPhone「相机」扫码或添加[新版 CopiaGo传文件](https://www.icloud.com/shortcuts/774e8d2061d14a9197c4d320588b9b17)。已有同名旧版时，先给旧版改名备份。新版保留原名，安装后在电脑点「已添加」。请保持手机解锁，确认是本次传输后再允许连接和保存。
- **批量和大文件**。新版每次可选 1 至 128 个本机文件，通过配对隧道逐个保存，不覆盖手机剪贴板，也不另开局域网监听端口。在托盘面板中查看进度和结果，或取消发送。超过手动粘贴的 32 MiB 限额时，请使用自动保存。
- **核对结果**。电脑收到有效保存回执后才显示该项已保存。若断线或结果未确认，先到「文件 → 浏览 → 我的 iPhone → 下载 → CopiaGo」核对，只重试缺少的文件。若目录不可用，在快捷指令的「创建文件夹」中重选本机「下载」。详见[测试说明](docs/qa/windows-to-iphone.md)。
- **兼容旧版**。已有自动保存配置不会自动升级。可在设置里点「重新添加」更新，或选「使用旧版」继续使用 1.4.0 的方式。旧模式的小文件会替换手机剪贴板，多选文件会收到一个需手动解压的 ZIP，电脑无法确认保存结果。
- 电脑历史只保存加密的位置引用，点击发送时读取本机文件。手动粘贴会替换手机剪贴板。暂不支持文件夹、网络路径和重解析点。
- **接收文件夹**。在「设置 → 从 iPhone 到电脑 → 接收文件夹」选择「保存到指定文件夹」，即可将所有已配对手机之后从「文件」App 复制并确认接收的文件保存在本机，即使历史已关闭。重名时自动加序号。「打开文件夹」会选中本次运行中最后收到的可用副本。更改文件夹或切回「临时保存」不会搬移旧文件。普通截图不自动归档。请选择可写的本机目录，不能使用网络路径、链接或应用数据目录。若保存失败，请检查磁盘或更改文件夹，再从手机重新复制。
- 双端历史默认关闭。开启后，把鼠标移到托盘面板中的记录上即可看到操作按钮。指定文件夹里的文件只记录加密的位置和身份，移动或替换后不能再从历史打开。临时保存时，超过 32 MiB 的文件只记录它在 `received` 文件夹中的位置，文件被清理后，这条历史会自动移除。
- 开启电脑到手机的自动同步后，默认也会向所有已连接的手机发送从密码管理器复制的内容。可在设置中关闭「包括密码管理器复制的内容」。电脑剪贴板历史不会记录这类内容。
- 点击历史记录里的图片打开预览。滚轮缩放，按住左键拖动，双击在适应窗口和实际像素之间切换。按 Esc 回到原来的位置。
- 单张图片可以粘贴到画图，也可以粘贴到资源管理器。已有可用图片文件时复用原文件。只有图片数据时，即使关闭历史，CopiaGo 也会在 `%LOCALAPPDATA%\CopiaGo-Paste` 暂存一份未加密的 PNG，剪贴板被替换或程序退出时删除。异常退出或文件被占用时，程序会在下次启动、复制图片或卸载时重试清理。无法创建临时文件时仍可粘贴图片。
- 如果 iPhone 只提供 HEIC 照片，CopiaGo 会优先使用 Windows 解码器。缺少 HEVC 扩展时，安装版和便携版都可以在本机离线解码，无需额外安装组件。
- 能否粘贴图片取决于来源应用提供的剪贴板内容。若应用只提供文字或文件名，可先保存到「照片」再复制。照片 App 中的视频复制暂不支持。
- 手机离开网络后，CopiaGo 会在它重新上线时自动重连，无需打开面板。

## 隐私

- 无线传输走已配对设备的加密隧道。CopiaGo 不使用云端中转剪贴板。
- 配对记录及启用后的历史正文与预览由 [Windows DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) 保护。默认接收的文件暂存在数据目录的 `received` 文件夹，保留 24 小时；总量超过 2 GB 时先删除最早收到的。指定文件夹中的文件由你管理，沿用该文件夹的访问权限，不由 CopiaGo 加密，清理缓存、清空历史和卸载都不会删除它们。
- 仅在可信的 Windows 电脑上配对。停用时可在托盘设置中选「忘记此 iPhone」。
- 每次启动约 15 秒后，CopiaGo 会向 GitHub 查询一次最新版本，有新版时在历史面板中提示，设置页顶部显示更新卡片。点击之前不会下载或安装：安装版下载安装包，按 GitHub 公布的 SHA-256 校验，确认后运行安装程序（CopiaGo 会先关闭，安装完成后重新打开）；便携版把压缩包保存到你选择的位置，由你解压覆盖当前文件夹。安装包保存在数据目录中，更新后自动删除。GitHub 会看到这台电脑的 IP 地址和 CopiaGo 版本号。可在设置中关闭「启动时检查新版本」。
- 首次准备开发者服务时，CopiaGo 依次尝试 raw.githubusercontent.com、ghfast.top（第三方 GitHub 加速镜像）和 fastly.jsdelivr.net 下载开发者组件，每个文件都按固定的 SHA-256 校验；随后向 Apple 的签名服务器请求签名。这些服务会看到这台电脑的 IP 地址。
- CopiaGo 会在数据目录写入诊断日志 `diagnostic.log`，约 512 KiB 时轮换，本机共保留约 1 MiB。日志记录事件、阶段、错误类别和数值，不记录剪贴板内容、传输文件名、iPhone 名称、序列号或文件路径。端口 27015 的占用情况只记录为疑似 Apple 组件、其他程序或未知。正常轮询只在内存中计数，每 10 分钟写一条同步摘要。
- 点「复制诊断信息」或「反馈问题」时，整份报告最多 16 KiB。报告包含 Windows 和 CopiaGo 版本、iPhone 机型和 iOS 版本、USB 驱动状态、同步计数和最近 30 个关键步骤。另附所选手机本次运行的连接摘要，包括上次连接方式、无线连接成功次数和最近一次已完成的无线尝试。搜索和连接只记录阶段、计数、耗时和错误类别或代码，不含 IP 地址、Wi-Fi 名称或网卡名称。本次运行最近一次记录的故障还会附带后续最多 5 步。报告优先列出最近 20 类异常，合并重复记录，再附最多 100 行近期运行日志。遇到问题后尽早复制，发送前请检查内容。是否发送由你决定。
- 需要管理员授权的操作只在你点击对应按钮后发生，并由 Windows 弹窗确认；点「连接 iPhone」时如果是 Apple 服务的问题，只会说明原因并提示点「修复连接服务」。这些操作包括：安装 Apple 组件（通过 winget，会代你接受 Apple 的许可协议）、启动 Apple 设备连接服务并恢复自动启动、重新安装 Apple USB 驱动。
- 开发者模式会放宽 iPhone 的部分安全限制，使用 CopiaGo 期间需要保持开启；不再使用时，可以在 iPhone「设置 → 隐私与安全性 → 开发者模式」中关闭。
- 卸载时会询问是否删除数据目录，包括配对记录、历史、设置和诊断日志。

## 从源码构建

在 Windows 上安装 [rustup](https://rustup.rs/)、MSVC Build Tools 和 Windows SDK。在仓库根目录运行以下命令，[rust-toolchain.toml](rust-toolchain.toml) 会自动选择 Rust 版本。

```powershell
cargo test --workspace --locked
cargo build --release --locked
```

如需生成安装包和便携版 ZIP，请安装 [Inno Setup](https://jrsoftware.org/isinfo.php) 6.5 或更新的 6.x 版本，然后运行打包脚本。

```powershell
.\scripts\build.ps1
```

可执行文件位于 `target\release\copiago.exe`，安装包和便携版位于 `target\packages`。[开发指南](docs/development.md)介绍了[各个 crate](crates) 的职责、打包参数、旧版升级和 iPhone 配对验证步骤。

1.2.0 及更早的 Python 版本代码保留在 Git 历史和 [`v1.2.0`](https://github.com/xgod1862/CopiaGo/tree/v1.2.0) 标签中。

## 反馈与许可

在应用内点「反馈问题」，或直接通过 [GitHub Issues](https://github.com/xgod1862/CopiaGo/issues/new) 反馈。请附上「复制诊断信息」得到的内容和复现步骤；不要附上配对记录文件、剪贴板内容或其他个人信息。

项目采用 [GPL-3.0-or-later](LICENSE)。随安装包分发的第三方许可声明会安装到程序目录的 `licenses` 文件夹。感谢 [idevice](https://github.com/jkcoxson/idevice)、[pymobiledevice3](https://github.com/doronz88/pymobiledevice3)、[Relais](https://github.com/williamcachamwri/Relais) 和 [Inno Setup 简体中文翻译](https://github.com/kira-96/Inno-Setup-Chinese-Simplified-Translation)。
