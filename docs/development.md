# CopiaGo 开发指南

仓库根目录是 [Cargo 工作区](../Cargo.toml)。以下 PowerShell 命令都从根目录运行。安装和使用说明见[中文首页](../README.zh-CN.md)。

更新旧仓库后，请把编辑器和脚本的工作目录改为仓库根目录。清理旧的 `target/` 前，请先检查其中的测试记录和安装包。

## 构建

在 Windows 上安装 [rustup](https://rustup.rs/)、MSVC Build Tools 和 Windows SDK。[工具链配置](../rust-toolchain.toml)指定了 Rust 1.100.0、rustfmt 和 Clippy。使用默认安装路径时无需手动设置环境变量。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

产物位于 `target/release/copiago.exe`。

默认 MSVC 构建静态链接 C 运行库，安装版和便携版均无需另外安装 Visual C++ Redistributable。

## 安装包与便携版

安装 Inno Setup 6.5 或更新的 6.x 版本，运行 `.\scripts\build.ps1`。[打包脚本](../scripts/build.ps1)依次在 PATH、`toolchain\InnoSetup` 和默认安装目录查找 ISCC。自定义安装路径可用 `-IsccPath` 指定。

```powershell
.\scripts\build.ps1 -IsccPath 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe'
```

默认在 `target\packages` 输出 x64 安装包和便携 ZIP。可用 `-OutputDir` 指定输出目录。安装包默认装到 `%LOCALAPPDATA%\Programs\CopiaGo`，便携版解压后在 `copiago.exe` 旁保留 `portable-data` 文件。两个包的版本取自同一个 Release EXE。`-SignToolCommand` 接收 Inno 签名工具命令模板，后续可由维护者配置证书。模板用 `$f` 指定待签文件。

本机复验时，在 `%TEMP%` 下选用独立路径，传入 `-TestId` 和 `-TestInstallDir` 生成测试安装器。复测同一次升级时，两次编译使用同一测试 ID 和路径。Inno 脚本直接编译时对应 `/DTestId=<32 位十六进制 GUID>` 和 `/DTestDir=<绝对路径>`。测试包使用独立应用 ID 和登录启动测试键，省略开始菜单快捷方式和安装后启动。

```powershell
$testId = [guid]::NewGuid().ToString('N')
$testDir = Join-Path $env:TEMP "CopiaGo-$testId\app"
.\scripts\build.ps1 -TestId $testId -TestInstallDir $testDir
```

运行生成的 `CopiaGo-Test-*.exe` 后，按 `Get-ChildItem -LiteralPath $testDir -File -Recurse | Measure-Object Length -Sum` 的 `Sum` 核对安装占用，包含卸载器，预算 12,000,000 字节。测试应用在独立 `ICB_DATA_DIR` 和 `ICB_INSTANCE_NAMESPACE` 下启动。

### 从 Python 1.2.0 覆盖升级

在原 Windows 账户下运行 Rust 安装包。原来装在默认目录 `%LOCALAPPDATA%\Programs\iPhoneClipboard` 的，改装到 `%LOCALAPPDATA%\Programs\CopiaGo`：安装器关闭旧目录中的程序，把 `data` 整体移到新目录，清理 `iPhoneClipboard.exe`、`_internal` 和旧卸载器，旧目录清空后删除。用户自选的安装目录保持不变，就地升级并清理 Python 程序文件。登录启动选项默认采用该账户当前的开关状态，并把旧的 `iPhoneClipboardPrototype` 启动项换成 `CopiaGo`。

如果 Python 仍在使用 `%LOCALAPPDATA%\iPhoneClipboardPrototype`，且当前账户的安装目录数据为空，Rust 首次启动时会迁移设置、历史和配对记录，并尝试把源目录保留为 `iPhoneClipboardPrototype.before-rust-upgrade` 备份。迁移失败时继续使用原数据目录。卸载时默认保留数据，选择同时删除数据会清理当前账户的备份。

真机复验时，在测试电脑的同一账户用 Python 1.2.0 完成配对并保存设置和两侧历史，保持手机解锁、拔掉 USB，并确认电脑与手机处于同一局域网。从仓库根目录启动已构建的安装器。

```powershell
$version = (Get-Item -LiteralPath '.\target\x86_64-pc-windows-msvc\release\copiago.exe').VersionInfo.ProductVersion
Start-Process -FilePath ".\target\packages\CopiaGo-Setup-$version-x64.exe" -ArgumentList ('/LOG="{0}"' -f (Join-Path $env:TEMP 'CopiaGo-upgrade.log')) -Wait
```

安装后首次打开 CopiaGo，确认直接显示「已连接（无线）」且未出现配对引导。核对 iPhone 和电脑两侧的历史、设置及登录启动开关，再确认旧程序和运行时已清理。

## USB 配对真机复验

请使用专用的 iPhone 和测试电脑，确认电脑正在运行 Apple Mobile Device Service。每个场景都在新的 PowerShell 窗口中指定独立的临时数据目录。CopiaGo 在初次写入时为目录设置仅当前用户和 SYSTEM 可访问的 ACL。`ICB_DATA_DIR` 隔离 CopiaGo 文件，首次信任和无线开关仍作用于测试设备。

```powershell
$env:ICB_DATA_DIR = Join-Path $env:TEMP ('copiago-pair-' + [guid]::NewGuid().ToString('N'))
cargo run --release -p copiago-device --example pairing_probe -- pair
```

- 接入两台测试 iPhone，再运行 `pair`，应提示「请暂时只连接一台 iPhone」。
- 在从未信任测试电脑的单台 iPhone 上点「不信任」，应提示重新插拔并选择「信任」。保持测试手机解锁并重新运行 `pair`，点「信任」并输入锁屏密码。
- 配对输出 `pairing_saved=true` 后拔线，保持在同一 Wi‑Fi 网络。运行 `cargo run --release -p copiago-device --example wifi_probe`，应输出 `pair_verify=true`、RSD 服务数量和 `identifier_migration=AlreadyPresent`。
- 在同一临时目录运行 `cargo run --release -p copiago-device --example pairing_probe -- forget`，应回到 `Setup`，目录里的 `remote_*.plist` 和 `device-info.bin` 应消失。再次运行 `wifi_probe` 应报告没有 RemotePairing 记录，再接 USB 运行 `pair` 可重新配对。

## 工作区结构

| Crate | 职责 |
| --- | --- |
| [`copiago-app`](../crates/copiago-app) | 可执行程序、Windows 资源和各模块的组装 |
| [`copiago-core`](../crates/copiago-core) | 数据模型、设置、持久化和国际化 |
| [`copiago-device`](../crates/copiago-device) | iPhone 配对、连接和剪贴板同步 |
| [`copiago-ddi`](../crates/copiago-ddi) | 开发者镜像下载、校验、签名和挂载 |
| [`copiago-win`](../crates/copiago-win) | Windows 剪贴板、托盘、系统集成和 HTTP |
| [`copiago-ui`](../crates/copiago-ui) | 弹窗、动画、历史和设置界面 |

各模块共用 `copiago-core` 的类型和逻辑。工作区还使用了[带本地补丁的 jktcp](../vendor/jktcp/PATCHES.md)，它不属于上述六个 crate。

## 验证与历史记录

- [Windows 联调](windows-handoff.md)和[多设备验收](multi-device-qa.md)记录了测试步骤与真机结果。
- Rust 重写阶段的[需求](rust-rewrite/REQUIREMENTS.md)、[任务](rust-rewrite/TASKS.md)、[进度](rust-rewrite/PROGRESS.md)、[实测指标](rust-rewrite/METRICS.md)和[交付报告](rust-rewrite/RUN-REPORT.md)保存在 `docs/rust-rewrite/`。
