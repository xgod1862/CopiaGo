# Windows 与 iPhone 联调清单

适用于[文件传输与无线连接路线图](../../../docs/roadmap.md)的开发版本。先记录 Windows 版本、iOS 版本、连接方式、构建来源及启用的实验。每轮只运行一个 CopiaGo 实例，使用专用测试手机和无敏感信息的样本。手动粘贴和原版小文件路径会改写手机剪贴板。

## 从源码开始

第一次接手先读[分支背景和待验进度](../../../docs/windows-handoff.md)。Windows x64 需要 Git、rustup、MSVC Build Tools 和 Windows SDK。仓库在 `copiago-rs` 锁定 Rust 1.100.0、Clippy、rustfmt 与依赖版本。以下 PowerShell 命令从仓库根目录执行。无需 Inno Setup、安装器或本机以外的测试包。

```powershell
git status --short --branch
git rev-parse HEAD
.\copiago-rs\scripts\roadmap-qa.ps1 -Mode Check
```

检查通过后，记录输出的 `Samples` 和 `Executable` 两个路径。每次检查都建一份全新的样本目录。默认使用 `%LOCALAPPDATA%\CopiaGo-Roadmap-QA\first`，其中 `data` 存放隔离的配对、设置和日志。要另起一套测试，可给下列所有命令附加相同的 `-RunId`，例如 `-RunId wifi2`。不同 run 之间不要复制配对文件。

## 切换测试模式

先从托盘退出所有 CopiaGo 实例，检查任务管理器中进程已结束。首次运行下方命令，换模式时替换最后一个参数。启动器只在启动子进程时设置开关，运行结束后还原调用者环境。出现「已启动」仅说明进程已创建，还需在托盘确认连接和实际发送。

```powershell
.\copiago-rs\scripts\roadmap-qa.ps1 -Mode Baseline
```

| 模式 | 启用的实验变量（值为 `1`，其余为 `0`） | 自动保存使用的快捷指令 |
| --- | --- | --- |
| `Baseline` | 无，保留新托盘入口和无线优化 | 原版「CopiaGo传文件」 |
| `Small` | `COPIAGO_SMALL_TUNNEL` | 原版「CopiaGo传文件」 |
| `Receipt` | `COPIAGO_SMALL_TUNNEL`、`COPIAGO_RECEIPT` | 「CopiaGo保存回执」 |
| `Callback` | `COPIAGO_SMALL_TUNNEL`、`COPIAGO_RECEIPT`、`COPIAGO_X_CALLBACK` | 「CopiaGo回调实验」 |
| `Batch` | `COPIAGO_BATCH` | 托盘主动多选用「CopiaGo逐个保存」，其他发送沿用原版 |

用 USB 线连接解锁的测试 iPhone，按提示信任、启用开发者模式并完成配对。先保持「保留电脑剪贴板历史」关闭。手动粘贴无需快捷指令。需要自动保存时，按[原版指令添加说明](windows-to-iphone.md#1-使用独立的便携版)扫码并在电脑确认，无需为新托盘入口启用历史。保留原版，各实验副本按下文单独建立。核对「文件 → 浏览 → 我的 iPhone → 下载 → CopiaGo」中的实际结果。

## 本机样本

基础样本包含中文名 PDF、TXT、空文件、两个目录下内容不同的 `same.txt`、2/4/20/128 个文件的批次，以及 `limit-0.bin` 到 `limit-2.bin`。保持原名时，三个文件按现有单文件 Stored ZIP 计算分别比 32 MiB 少 1 字节、恰好相等、多 1 字节。每个样本单独发送。

可选的视频样本需要 PATH 中可用的 FFmpeg 和 libx264。以下命令从仓库根目录执行，使用全新目录生成基础样本和 2 MiB、256 MiB、3 GiB 的填充视频。将 `--large` 改为 `--video` 可跳过 3 GiB。先确认两端空间充足，另留临时 ZIP 空间。片长为 5 秒，真实长视频仍需另测。用 `Get-FileHash` 比较原件与从手机独立取回的副本。

```powershell
$samples = Join-Path $env:TEMP ("CopiaGo-video-" + [Guid]::NewGuid().ToString('N'))
Push-Location copiago-rs
try {
    cargo run --locked -p copiago-app --example roadmap_samples -- $samples --large
    if ($LASTEXITCODE -ne 0) { throw 'Sample generation failed' }
} finally { Pop-Location }
$samples
```

## 手动执行或定位失败

脚本受限时，在单独的 PowerShell 窗口执行以下命令。确认 `rustc -vV` 的 host 为 `x86_64-pc-windows-msvc`，每步成功后再继续。手动模式与脚本模式任选一种。

```powershell
Set-Location copiago-rs
rustc -vV
$env:COPIAGO_BATCH = '0'
$env:COPIAGO_RECEIPT = '0'
$env:COPIAGO_X_CALLBACK = '0'
$env:COPIAGO_SMALL_TUNNEL = '0'
$env:ICB_DIAGNOSTIC_FILE = $null
$env:ICB_NO_ACTIVATE = $null
$env:ICB_INSTANCE_NAMESPACE = 'CopiaGoRoadmap-first'
$env:ICB_DATA_DIR = Join-Path $env:LOCALAPPDATA 'CopiaGo-Roadmap-QA\first\data'
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
$env:COPIAGO_SMALL_TUNNEL = '1'
cargo test --locked -p copiago-app --bin copiago file_send::tests
$env:COPIAGO_SMALL_TUNNEL = '0'
cargo build --release --locked --target x86_64-pc-windows-msvc --target-dir target --bin copiago
$exe = (Resolve-Path .\target\x86_64-pc-windows-msvc\release\copiago.exe).Path
$samples = Join-Path $env:TEMP ("CopiaGo-samples-" + [Guid]::NewGuid().ToString('N'))
cargo run --locked -p copiago-app --example roadmap_samples -- $samples
```

手动启动使用 `Start-Process -FilePath $exe`。切换实验时先退出应用，按上表设置四个变量后再启动。原生剪贴板往返测试会使用 Windows 系统剪贴板，请在允许覆盖剪贴板的专用桌面单独执行。

```powershell
cargo test -p copiago-win --locked clipboard::tests::native_clipboard_round_trip -- --ignored --exact --nocapture
```

## 1. 托盘发送和重试

1. 关闭电脑历史，打开托盘的「发送文件」。取消选择后不产生任务。再次打开并发送本机 PDF，确认进度、结果和重开面板后的状态。退出重启，确认电脑历史仍关闭且无新增记录。
2. 关闭自动保存和单文件打包。直发后使用「改发 ZIP」，只对本次生效。再次直发，移走测试副本后再点「改发 ZIP」，应提示重新选择。关闭结果后不能再重试旧文件。
3. 在打包、等待 iPhone、传输中分别取消。检查没有误报成功、原文件可以移动、临时包已释放。尝试断线、另发一份文件、清空无关历史，确认旧结果不会覆盖新任务。
4. 开启电脑历史，普通复制文件不触发发送。从记录发送和改发 ZIP，核对旧入口。切换中英文，检查窄面板、长文件名、鼠标点击和键盘操作。

## 2. 同一台手机对比小文件路径

先用 `Baseline` 开启自动保存并测一次原路径。退出后切换到 `Small`。每个样本使用不同的目标文件名或独立的测试目录，避免同名文件干扰结果。

- iPhone 先复制一段可识别文字，逐个发送 TXT、中文名 PDF、2 MiB MP4、空文件。每次完成后粘贴原文字，核对原名、大小、内容、视频播放和空文件的零字节大小。另测用户在传输中主动复制新内容，确认不会恢复旧剪贴板。
- 在含 ZIP 头开销的 32 MiB 上下各 1 字节及恰好等于边界时，对比两条路径。发送 256 MiB、3 GiB 和另一个小文件。核对是否存在额外授权、速度异常或前台切换。
- 分别测首次连接、复用、断开重连及 USB。插线时应用仍可能优先无线，请查看日志的 `transport=usb` 或 `transport=wifi`。测 USB 时先让手机与电脑离开同一无线网络，再用数据线连接。
- 拒绝连接授权、取消及传输中断后，不得自动写入手机剪贴板或改走普通局域网。手动粘贴和多选 ZIP 均需回归。另起一轮开启电脑向手机的文字、图片同步，长传输期间分别核对双向同步，测完恢复设置。

需要按标记逐个发送测试文件时，参见[真机用例](large-file-transfer.md#复跑真机用例)。该用例读取小文件实验开关，不运行保存回执副本。运行前退出桌面应用，按实际测试目录显式设置 `ICB_DATA_DIR` 和 `ICB_TRIAL_SAMPLES`。

## 3. 无线连接

在同一设备和网络下，分别使用原 1.4.0 和开发构建（本分支的 `Baseline` 已包含无线优化）测试单网卡正常连接、双栈中一路不可用、多网卡、断网重连、换网及 USB 回退。每种情况重复三次，记录从开始发现到实际能同步一段新文字所用的时间，单独标记首次配对和开发者组件安装时间。先确认确实发现多个匹配地址，再判断是否提前尝试下一个地址。未能在实机复现的网络条件标为未测。

## 4. 确认手机已保存

按照[保存回执实验](save-receipt.md)搭建两个副本，先验明确保存、拒绝保存、缺失回执、断线、等待中切换设置，再测系统回调。`Receipt` 和 `Callback` 模式同时打开小文件隧道实验。系统回调不能独立证明保存，手动粘贴也不会产生自动保存回执。

## 5. 逐个保存和单项重试

按[托盘逐个保存实验](batch-save.md)建立独立副本。先做 2 项，确认保存路径、同名行为和回执正确后再扩大。测试第 1 项已保存、第 2 项断线及第 3 项未开始，检查计数与可选重试项。若手机持续弹窗、静默覆盖或无法可靠确认，请停止扩大批次，切回默认 ZIP。

另测同一台手机切换 USB 与无线连接，允许手动重试。若有两台已配对的测试手机，向 A 发送到一半后断开，改连 B。A 的旧重试入口应消失，B 不应收到原文件。最后一份确认丢失时请先查手机，未确认项重试可能产生副本。

## 诊断统计

不接手机时可从仓库根目录运行 `.\copiago-rs\scripts\test-transfer-diagnostics.ps1`。脚本用内存隧道比较 128 项批次在默认和详细模式下的日志量，核对原始序号、确认回执和故障分类。日志写在 `copiago-rs/target/diagnostic-tests` 下。单项传输看 `transport_result`，手机保存看 `save`。即使 `transport_result=ok`，也可能出现 `save=failed` 或 `save=unconfirmed`。

同一进程中分别走一次剪贴板和隧道发送后，执行 `log` 检查脚本 `.\copiago-rs\scripts\test-roadmap-log.ps1`，使用与启动器相同的 `-RunId`。仅测一种路径时指定 `-Expected Inline` 或 `-Expected Upload`。在当前日志最近一次启动后，检查剪贴板的 `file_push stage=prepared` 和隧道的 `file_upload stage=queued` 是否带入队时的连接方式，筛查部分路径、地址和凭据特征。轮换后只能检查保留的片段。脚本只输出计数，不能替代完整隐私检查、实际传输和手机保存验证。

启动器会打印日志路径。以下示例按默认 `RunId` 统计各事件行数，使用其他目录时替换路径。事件行数不能当作任务数或成功率。

```powershell
$log = Join-Path $env:LOCALAPPDATA 'CopiaGo-Roadmap-QA\first\data\diagnostic.log'
$events = Get-Content -LiteralPath $log -Encoding UTF8
$events | ForEach-Object {
    if ($_ -match '\bevent=(file_picker|file_push|file_upload|file_batch|wifi_connect|wifi_endpoint_failed|wifi_tunnel_opened)\b') { $Matches[1] }
} | Group-Object | Select-Object Name,Count
```

| 问题 | 应查看的本地事件 | 统计口径 |
| --- | --- | --- |
| 文件选择与重试 | `file_picker`、`file_push` | 选择结果及耗时、入口、任务编号、准备耗时、重试前后的编号 |
| 实际走了哪条路径 | `file_push stage=route`、`file_upload` | 按单个任务分组，核对模式、连接方式、总量、确认量和耗时 |
| 无线重连慢在哪里 | `wifi_connect`、`wifi_endpoint_failed`、`wifi_tunnel_opened` | 发现首个地址、候选及尝试数、成功地址的拨号、排队和握手耗时 |
| 下载后是否已保存 | `file_upload stage=end` 的 `save` | 正常保存合并到每项结束记录。异常或详细模式另看 `stage=receipt` 的校验、超时及回调统计 |
| 批次是否可重试 | `file_batch stage=finished` 和每项的 `file_upload stage=end` | 异常或详细模式另看 `file_batch stage=item`。重试汇总包含其他文件的历史结果，不可跨任务相加 |

## 记录结果

日常使用默认日志。批次启动前失败查 `stage=prepare`，启动失败查 `stage=launch`，取清单出错查 `stage=manifest` 的 `step`。无线扫描保留每次结果，重复重连等待记录首次、转入慢速重试和每十次的计数。

若需逐步复现，在启动测试进程的 PowerShell 中临时设置 `$env:ICB_DIAGNOSTIC_VERBOSE = '1'`，启动后执行 `Remove-Item Env:ICB_DIAGNOSTIC_VERBOSE`。检查目标进程的 `event=log_opened` 行是否有 `verbose=true`。退出该进程后正常启动即可恢复默认模式。重定向变量 `ICB_DIAGNOSTIC_FILE` 仅指定路径。详细模式沿用相同脱敏规则。

「复制诊断信息」和「反馈问题」共用一份报告。按 UTF-8 计，报告总量上限为 16 KiB，包含系统、设备和设置概况。详细模式也遵守该上限。本机日志仍在约 512 KiB 时轮换，保留当前和上一份。若看到 `log_missed` 或 `log_rotation_failed=true`，说明本地日志存在缺口，需检查存储空间和文件占用。

1. 生成报告时从新到旧扫描两份日志。优先列出最近 20 类异常，按事件、阶段、原因、错误码等稳定字段分组。重复记录的 `occurrences`、`first`、`last` 表示保留范围内的事件次数及首末 UTC 时间，示例取最新一条。一个任务可能产生多种事件，不能直接用事件次数推算失败任务数。
2. 用剩余空间按时间顺序附上最近最多 100 行其他记录。异常长的字段会标注 `...`。旧协议的常规 `save=unconfirmed` 不单独判错。完整批次的逐项统计需查本机日志，离线脚本中的 48 KiB 限制只适用于 128 项样本在本地的日志量。
3. 复验时在 `copiago-rs` 下运行 `cargo test --locked -p copiago-core diagnostic::tests` 和 `cargo test --locked -p copiago-app --bin copiago gui::report`，覆盖轮换、重复异常、脱敏和 UTF-8 边界。

用当前进程的启动记录和任务编号关联日志。不要把跨进程相同编号混成同一任务。正文传输完成、手机保存成功与用户核对内容分别记录。诊断日志最多保留当前和上一份，轮换前及时记录所需阶段。仅汇报固定类别、计数、耗时及复现步骤，勿附文件名、地址、配对记录或原文。

| 构建与实验 | 场景 | 连接方式 | 任务编号 | 授权次数 | 总耗时 | 电脑结果 | 手机核对 | 前台干扰 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| | | | | | | | | |
