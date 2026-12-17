# Windows 接手指南 · 文件传输与无线连接

2026-12-16 后续统一指令的协议、生成与升级验证见[单指令 V2](../copiago-rs/docs/qa/unified-shortcut.md)。下方的三个实验副本只用于旧实验对照。

[本期路线图](roadmap.md)已随 [CopiaGo 1.4.1](https://github.com/xgod1862/CopiaGo/releases/tag/v1.4.1) 完成。当前版本请参考[文件发送指南](../copiago-rs/docs/qa/windows-to-iphone.md)、[真机联调](../copiago-rs/docs/qa/windows-20261216.md)和[无线恢复记录](../copiago-rs/docs/qa/windows-20261217-reconnect.md)。

## 首次交接归档（2026-12-16）

当时的交接分支为 `xgod/roadmap-windows-qa`，基于 CopiaGo 1.4.0。以下为发布前的原始步骤。

当时的目标是在 Windows x64 上从源码构建，执行原生测试，然后用真实 iPhone 验收。五项功能和交叉修复已集成在同一分支。无需其他工作树、之前的对话、安装包或预生成样本。应用版本号仍为 1.4.0，测试时用 Git 提交号区分构建。

## 首次接手

1. 在 CopiaGo 仓库根目录运行 `git status --short --branch`、`git remote get-url origin` 和 `git log -1 --oneline`。确认远端是 `xgod1862/CopiaGo`。如果本机有未提交改动，保留原目录，使用独立检出。切勿覆盖、清理或强制重置已有工作。
2. 交接分支已包含全部五项。已有分支用 `git merge --ff-only origin/xgod/roadmap-windows-qa` 同步，首次检出见下方命令。若本地已分叉，先检查差异。记录本次 HEAD 与远端是否一致。
3. 读取[原路线图及验收条件](https://github.com/xgod1862/CopiaGo/blob/v1.4.1/docs/roadmap.md)和 [Windows 联调清单](../copiago-rs/docs/qa/roadmap-windows.md)。先做不依赖手机的检查。发现失败时保留原始错误，区分工具链问题和代码问题，按当前授权修复、补回归并复测。没有手机时仍可完成构建、自动化和获授权的桌面测试。

```powershell
git fetch origin xgod/roadmap-windows-qa
git switch --track origin/xgod/roadmap-windows-qa
git rev-parse HEAD origin/xgod/roadmap-windows-qa
.\copiago-rs\scripts\roadmap-qa.ps1 -Mode Check
```

`Check` 使用仓库锁定的 Rust 1.100.0，要求 x64 MSVC Build Tools、Windows SDK、rustfmt 和 Clippy。它依次检查格式、Clippy、工作区测试、小文件开关开启时的发送测试、Release 构建，并在本机生成基础样本。遇到错误会停止，不启动应用、不配对、不打包。若机器限制执行脚本，联调清单提供手动命令。

## 已完成和待验证

目标是在保留 USB 配对、加密隧道、无需额外手机 App 和手动触发文件发送的前提下，解除发送对剪贴板历史的依赖，改善连接及保存结果反馈。开发时每项做过两轮独立审查。以下以当前集成源码为准。

| 顺序 | 本分支已有行为 | Windows 与手机还要确认 |
| --- | --- | --- |
| 1 · P0 | 托盘「发送文件」默认可用。任务独立管理进度、取消和重试。重试重新核对文件身份 | 历史关闭及重启、手动直发改 ZIP、选择窗口、同名替换、取消清理和中英文布局 |
| 2 · P0 | `Small` 实验让自动保存单文件走配对隧道。空文件等待完整响应头确认 | 对照原路径，实测 USB 和无线的剪贴板、原名、空文件、32 MiB 边界、速度、授权次数 |
| 3 · P1 | 默认边发现边连接。多个地址错开拨号，逐个做配对验证 | 单地址延迟、多网卡、首选地址失败、换网、休眠恢复、USB 回退。对照原 1.4.0 |
| 4 · P1 | `Receipt` 验证显式保存回执，`Callback` 单独观测系统回调 | 按[回执实验](../copiago-rs/docs/qa/save-receipt.md)搭建两个副本。核实实际落盘、用户拒绝、回执丢失、超时与前台干扰 |
| 5 · P2 | `Batch` 仅对托盘主动多选及自动保存生效。汇总四类结果，支持选定一项重试 | 按[批量实验](../copiago-rs/docs/qa/batch-save.md)搭建副本。先测 2 项和中断，再测 20、128 项，核对同名不覆盖及换设备不重发 |

### 实测顺序与限制

- 在用户允许操作测试设备后，从托盘退出已有实例，执行 `.\copiago-rs\scripts\roadmap-qa.ps1 -Mode Baseline`。先关闭电脑历史，手动发送生成的中文名 PDF，再用原版「CopiaGo传文件」验证默认自动保存。每次换模式都先退出测试实例，使用相同的 `-RunId` 保留本次配对。脚本不安装指令。
- 分别运行 `Small`、`Receipt`、`Callback`、`Batch`。后三种需要不同名称的快捷指令副本。无线连接可独立测。批量功能依赖保存回执，若两个文件都无法可靠核实保存，先记录失败并保留整包 ZIP，不扩大批量。
- 传输完成、快捷指令运行完成、已保存是三个不同结果。只有当前任务的有效保存回执能显示已保存。缺回执不自动重发。遇到未确认结果先核对手机，避免生成副本。切换配对设备后旧重试应失效。
- 当前默认仍为小文件剪贴板 ZIP、多选整包 ZIP。实验尚未通过真机验收，保留现有默认和失败边界。不得静默改走普通局域网、写入剪贴板或新增常驻监听。

## 证据与进度记录

Mac 上已完成工作区 Debug 和 Release 测试各 60 项、格式、双目标 Clippy、Windows GNU 交叉编译。独立隧道库 28 项通过，另两项创建虚拟网卡时被系统拒绝。含内存隧道和模拟时钟的结果仅证明对应逻辑。**Windows 原生运行、MSVC 构建、真实 iPhone 的保存与授权均待做。** [大文件历史记录](../copiago-rs/docs/qa/large-file-transfer.md)和[旧版发送步骤](../copiago-rs/docs/qa/windows-to-iphone.md)只作为对照。

按[联调清单的记录表](../copiago-rs/docs/qa/roadmap-windows.md#记录结果)输出每轮结果，注明 Git 提交、构建及实验模式、实际连接、用例、预期与实测、失败阶段和未测原因。只使用脱敏统计，不上传诊断原文、手机标识、路径、下载地址、配对记录、样本或构建产物。通过的用例和未完成的实测分开交接。

### 排查入口

| 现象 | 先看本地事件 | 源码 |
| --- | --- | --- |
| 选文件、准备、重试、取消 | `file_picker`、`file_push` | [发送任务](../copiago-rs/crates/copiago-app/src/gui/file_send.rs)、[分流](../copiago-rs/crates/copiago-app/src/gui/file_send/archive.rs) |
| 进度或保存结果不对 | `file_upload` 的任务编号、确认量和回执原因 | [传输](../copiago-rs/crates/copiago-device/src/download.rs)、[回执](../copiago-rs/crates/copiago-device/src/pasteboard/rsd/receipt.rs) |
| 批次进度、丢项、重发 | `file_upload` 的 `end` 和 `file_batch` 的 `finished`，异常或详细模式另查 `item` | [设备侧批次](../copiago-rs/crates/copiago-device/src/batch.rs)、[托盘结果](../copiago-rs/crates/copiago-app/src/gui/file_send/batch.rs) |
| 无线发现或握手慢 | `wifi_connect`、`wifi_endpoint_failed`、`wifi_tunnel_opened` | [连接调度](../copiago-rs/crates/copiago-device/src/wifi_connect.rs)、[实际握手](../copiago-rs/crates/copiago-device/src/wifi.rs) |
