# Windows 与 iPhone 联调 · 文件发送和多图同步

本分支沿用 1.5.0 的版本资源。记录 `git rev-parse HEAD` 区分测试版和已发布版本。使用独立测试目录，不覆盖现有安装、配对数据和快捷指令。

## 取得代码和样本

在 Windows 上打开 CopiaGo 仓库的 PowerShell，确认当前目录没有需要保留的改动。下列命令在同级新建工作目录，不切换原工作区。已有该分支的测试目录可在其中执行 `git pull --ff-only`。

```powershell
git fetch origin feat/windows-transfer
git worktree add -b feat/windows-transfer ..\CopiaGo-transfer-test origin/feat/windows-transfer
Set-Location ..\CopiaGo-transfer-test
git rev-parse HEAD
cargo build --locked --release -p copiago-app --bin copiago
if ($LASTEXITCODE -ne 0) { throw 'Build failed' }
$samples = Join-Path $env:TEMP ('CopiaGo-samples-' + [guid]::NewGuid().ToString('N'))
cargo run --locked -p copiago-app --example roadmap_samples -- $samples
if ($LASTEXITCODE -ne 0) { throw 'Sample generation failed' }
Write-Output $samples
```

使用项目锁定的 Rust、Visual Studio x64 MSVC C++ 工具和 Windows SDK。样本包括中文 PDF、同名文件、空文件、32 MiB 边界文件、2 至 129 项的文件夹、10 张编号 PNG 和图文混合目录。生成器只接受新目录。若有 FFmpeg，可另选新目录加 `--video` 生成可播放的 MP4。

托盘中退出已运行的 CopiaGo，避免重复启动时唤醒旧版。右键菜单需要真实的 Windows 当前用户注册。建议使用测试账户，不设置 `ICB_INSTANCE_NAMESPACE`，该隔离模式会禁用菜单注册。独立目录中启动本次构建。

```powershell
$env:ICB_DIAGNOSTIC_VERBOSE = '1'
Start-Process .\target\release\copiago.exe
```

普通测试无需安装。验证安装、升级、卸载需另用 Inno Setup 按[打包说明](../development.md)构建。便携版要保留同目录 `portable-data` 标记和 `data` 文件夹。独立工作目录只隔离代码，普通构建仍使用当前用户的应用数据。建议用单独 Windows 测试账户，以免改动日常配对、历史或设置。先对照记录原右键开关和指令，测完关闭测试目录注册的菜单，退出测试版，再按原配置恢复。

## 建议真机顺序

| 阶段 | 内容 | 观察重点 |
| --- | --- | --- |
| 首次启动，未配对 | [扫码下载](qr-download.md) | 历史保持关闭、未批准前不泄露文件、授权和过期 |
| 连接并配对 | [资源管理器右键](explorer-send.md) | 冷启动、驻留、多选、重连和取消 |
| 保留旧指令对照 | [快捷指令修订与目录](shortcut-revision.md) | 真实请求上报、两台手机、全新目录、旧版兼容 |
| 安装测试指令 | [相册保存](album-save.md) | 图文混合、拒绝授权、逐项回执 |
| 有无 HEVC 对照 | [HEIC 离线解码](heic-offline.md) | 不混淆系统、内置解码和 JPEG 备选 |
| 双向复制 | [多图同步](multiple-images.md) | 数量、顺序、历史、撤销和各 App 粘贴差异 |

手机端测试副本与正式二维码分开。安装前先在快捷指令中给原来的「CopiaGo传文件」改名备份。在 iPhone 导入本分支的[签名测试指令](../../shortcut/CopiaGo传文件-测试.shortcut)，检查动作，确保只有测试版命名为「CopiaGo传文件」。先发一个小文件并核对实际修订号和保存结果，再开相册保存。不要以点过「已添加」或自动化测试成功作为真机通过依据。

## 记录结果

每项分别记录通过、失败或未测。保留提交号、Windows 版本、iOS 版本、安装方式、连接方式、操作、电脑提示、手机实际结果。用唯一的测试文件名区分各轮。无保存回执时先查实际保存位置，避免整批重发。不要上传未脱敏日志、二维码、网络凭据、真实路径、设备标识或私人文件。
