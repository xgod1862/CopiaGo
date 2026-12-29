# 资源管理器「发送到手机」验收

在专用 Windows 测试账户中使用普通用户权限。准备可断开和重新连接的 iPhone、不同大小的本地文件和一个不会传给手机的剪贴板标记。每轮记录 Windows 版本、架构、CopiaGo 构建、安装方式和实际结果。不要附带真实路径、手机标识或文件内容。

## 入口与安装

在「设置 → 通用」打开「右键菜单显示『发送到手机』」。安装版与便携版均默认不注册。两者共享当前 Windows 用户的一项注册，主动开启的副本接管入口。移动或删除便携版前先关闭开关。

| 环境 | 预期入口 |
| --- | --- |
| Windows 10 | 文件右键菜单 |
| Windows 11 普通安装版或便携版 | 右键 → 显示更多选项，也可按 Shift+F10 |
| Windows 11 已安装并成功注册签名扩展 | 右键一级菜单；经典菜单仍可用。每个菜单各一项 |

- [ ] 关闭两个来源的剪贴板历史，分别测试程序已退出、已驻留。单选和多选打开同一个确认窗口，只保留一个托盘实例。检查设备名、文件数、总大小与保存方式。
- [ ] 在资源管理器依次选 1、2、16、101、128 个文件。使用带空格、中文、逗号、百分号和长路径的样本。实际文件数量和内容全部一致，每批只有一个任务。129 个或存在不能读取的项目时整批拒绝。关闭系统通知后仍须看到提示。
- [ ] 关闭设置后菜单消失。覆盖升级开、关两种状态，升级后不重复，卸载清理本副本的入口。若便携版已接管，卸载安装版不移除便携版的注册。隔离测试实例不允许修改此开关。
- [ ] 安装版 A 开启菜单并退出，便携版 B 驻留但不开菜单。文件右键发送时应提示冲突，文件不能交给 B。退出 B 后重试应进入 A 的确认窗口。再反向验证便携版接管的情况。同一副本已启动时不要出现冲突提示。

## 发送和中断

- [ ] 取消或按 Esc 后不发送，不写剪贴板。连接两台手机，分别核对名称、保存方式与实际收到文件的设备。确认前拔线、更换手机或修改保存方式时，不自动发给替代设备。
- [ ] 未配对及断线时选择「保留选择，连接后再确认」。接通后仍需确认。等待时同名替换、删除或改写其中一个文件，整批不得发送。程序退出后不恢复待确认选区。
- [ ] 断线保留 A，再右键选择 B。取消 B 或选择无效文件后，重连仍应确认 A。明确选择替换后只确认 B。未重连时点托盘「发送文件」可重新查看、改扫码或取消保留的选区。
- [ ] 联合扫码下载功能验收时，明确选择「改用扫码下载」才进入共享确认。未选择时不开放下载。网络变化或手机断开不触发自动切换。
- [ ] 单独核对手动粘贴、ZIP、快捷指令自动保存三种结果。模拟任务取消、中途断线、部分保存失败和回执丢失。仅重试一项时，不重复保存其他项。

- [ ] **当前筛选与错误位置**　先将历史切到另一台手机或文字筛选，再右键发送，确认无需清筛选就能看到发送进度和结果。按逐项保存发送三份文件，只替换第二份，整批应停止并指出第 2 项，第一项不应被误标为来源异常。
- [ ] **打包时改写**　选中多份大文件，先让另一程序以可写方式保持第二项打开，应拒绝该批。关闭占用并重选，生成 ZIP 期间尝试覆盖或替换正在打包的源文件，确认操作受阻，结束后恢复正常。对照经扫码下载的 ZIP，解包内容、数量和顺序应与确认时一致。
- [ ] **升级与安装切换**　在测试账户验证签名版原目录升级，模拟升级注册失败仍保留旧注册，再卸载应移除同路径的旧版本，不能移除新版本或其他路径的注册。再测试签名版原地换成普通版，更新一次普通版后卸载。一级菜单只应移除一次，不误报签名失效，经典入口仍受设置控制。

## 原生回归

在 Windows 的仓库根目录运行以下命令。单元测试会使用临时注册表路径和进程内 COM 工厂，不注册实际右键菜单。

```powershell
cargo test -p copiago-win --locked explorer::
cargo test -p copiago-win --locked explorer_conflict
.\scripts\test-explorer-deploy.ps1
cargo test -p copiago-app --locked explorer_selection
cargo test -p copiago-ui --locked explorer_menu
```

## 可选的 Windows 11 一级菜单

普通构建不依赖签名工具。一级菜单使用[微软的 IExplorerCommand 注册方式](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/integrate-packaged-app-with-file-explorer)和[具有外部位置的身份包](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps)。经典菜单使用 [COM Player 多选模型](https://learn.microsoft.com/en-us/windows/win32/shell/how-to-employ-the-verb-selection-model)。两种入口都把完整选区交给同一确认流程。

1. 在匹配目标架构的 Visual Studio 开发者 PowerShell 中使用 Windows SDK。仅在已有受信任签名流程时，给 `scripts/build.ps1` 同时传入 `-ExplorerPublisher` 和 `-SignToolCommand`。前者为证书发布者完整名称，后者沿用发布环境的签名命令，须支持 EXE、DLL 和 MSIX。不要把密钥或口令写进命令。打包不会创建证书或更改证书信任。
2. 安装签名安装包。在相同用户下运行 `Get-AppxPackage -Name Xgod.CopiaGo.Explorer`，核对版本和架构。分别检查包注册成功和失败的情况，失败时仍能从经典入口发送。单独确认开关关闭时一级菜单也隐藏。若资源管理器尚未刷新，在测试账户重新登录后复查。
3. 原目录重装同一版本时应复用原注册。在另一目录安装同一签名版本，确认一级菜单仍能打开新副本，旧目录卸载后新副本的菜单仍在。若便携版已接管，迁移不应抢回右键入口。另测异发布者同名包不受影响。
4. 覆盖安装新版，确认包版本随之更新。卸载当前副本后复查只移除了此用户、此发布者和此目录对应的扩展包。便携版不注册身份包。安装失败时应提示使用「显示更多选项」，静默安装可在安装日志中核对失败记录。
5. 安装脚本的离线回归使用模拟的包和注册表操作。Windows 实测时，用以下命令读取实际外部目录，不能用身份包所在的 `InstallLocation` 代替。

```powershell
$manager = [Windows.Management.Deployment.PackageManager, Windows.Management.Deployment, ContentType=WindowsRuntime]::new()
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
Get-AppxPackage -Name Xgod.CopiaGo.Explorer | ForEach-Object {
    $manager.FindPackageForUser($sid, $_.PackageFullName).UserExternalPath
}
```

编译通过不代表资源管理器已加载菜单。签名注册、Windows 安装升级与卸载、iPhone 收到和保存文件分别记录。

## 本次补测

- [ ] **已有签名证书**　在目标架构的 Visual Studio 开发者 PowerShell 中运行 `.\scripts\build.ps1 -ExplorerCertificateThumbprint $thumbprint`，使用当前用户个人证书库内已有且受信任的代码签名证书指纹。核对安装包、应用、DLL 和 MSIX 签名有效且发布者一致。不提供签名参数时仍可构建经典菜单版。缺少证书、指纹错误、证书无私钥或已过期的构建应停止，不应静默交付经典菜单版。正式发布使用带时间戳的外部签名流程。
- [ ] **没有发布证书的本机联调**　在已开启开发人员模式的 Windows 11 专用账户上，确认未安装正式一级菜单扩展。在原生架构 Visual Studio 开发者 PowerShell 运行下方注册命令，启动测试副本。脚本按[开发注册方式](https://learn.microsoft.com/en-us/powershell/module/appx/add-appxpackage)注册独立的 `Xgod.CopiaGo.Explorer.Dev`，不改开发人员模式和证书信任。确认开关关闭时一级入口隐藏，打开后右键选 2、16、128 个文件各仅出现一次，转交一整批。关闭设置开关并退出测试副本后用移除命令清理。检查该测试包已消失、其他路径的注册不受影响。此项只验证开发注册和真实菜单，不能代替签名安装升级测试。
- [ ] **中途失联**　打开相册保存，右键选择 JPG 和 PDF。在询问保存去向时拔线，再确认。应能复用原选区等待重连或改扫码。修改原文件再继续应遭拒绝，未重新确认时不得送至另一台手机。

```powershell
.\scripts\explorer-development.ps1 -Mode Register
if ($?) { Start-Process .\target\explorer-development\copiago.exe }
Get-AppxPackage -Name Xgod.CopiaGo.Explorer.Dev
```

关闭右键开关、退出测试程序后单独运行以下命令。在移除前保留工作目录，不要直接删除注册所用的文件。

```powershell
.\scripts\explorer-development.ps1 -Mode Remove
Get-AppxPackage -Name Xgod.CopiaGo.Explorer.Dev
```
