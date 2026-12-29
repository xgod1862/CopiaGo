# 缺少 HEVC 时离线粘贴 HEIC

准备一台缺少 HEVC 的 Windows 电脑和一台系统能正常解码的对照机。无需卸载日常设备的扩展。用真实 iPhone 先完成配对和开发者服务准备，然后保留 USB 并断开外网。打开手机到电脑的图片、文字同步与手机历史，关闭反向自动同步。所有测试使用非隐私样片。

### 判定依据

在退出原实例后，测试用 PowerShell 进程设置 `$env:ICB_DIAGNOSTIC_VERBOSE='1'` 再启动本分支的程序。检查本机数据目录中的 `diagnostic.log`。不要公开诊断原文。每次只传一张，先看实际输入，再看剪贴板转换结果和真实粘贴。

- [ ] **系统环境**　执行 `Get-AppxPackage -Name '*HE*Extension*' | Select-Object Name,Version` 记录 HEIF 和 HEVC 扩展。应用商店扩展列表只作参考，同时记录系统能否打开样片。
- [ ] **本机解码**　开启电脑历史，复制仓库 `crates/copiago-win/src/image/fixtures/two-colors.heic` 文件，再在对应历史卡点「复制」，粘贴到画图。预期 160×96、左红右绿。该项只覆盖电脑本机。
- [ ] **正常手机复制**　iPhone「照片」拷贝相机照片，Windows 画图粘贴并在空文件夹粘贴。检查图片、方向、PNG 内容、缩略图、缩放、拖动及历史重复制。记录实际传来的格式。
- [ ] **仅 HEIC**　用能指定粘贴板类型的测试工具，将上述 HEIC 原始字节以唯一 `public.heic` 类型写入手机剪贴板。核对 `event=pull_complete kind=image` 包含 `format=image/heic`、`jpeg=Absent`、`png=Absent`。缺系统解码器时，详细日志应有同次 `event=clipboard_heic decoder=builtin reason=missing_codec prepared=true`。再做画图及文件夹粘贴。若手机同时提供 JPEG 或 PNG，或者只有 `heic=true`，本项标「未测」。
- [ ] **对照**　系统支持 HEIC 时重复上一项。再传普通截图和带 JPEG 备选的照片，确认原路径可用。关闭自动接收到电脑、保留手机历史，手动复制一张不同照片。
- [ ] **特殊样片**　试 `transpose.heic`（转置后 64×96）、`alpha10.heic`、`alpha-grid.heic`、`cropped-grid.heic` 和 `padded-alpha.heic`，核对方向、透明边缘、深浅背景及局部放大。另用有渐变和高光的 10 位真实样本检查平移时的接缝和亮度。
- [ ] **大图**　分别用 `single-12mp.heic` 和 `hlg-grid-48mp.heic` 做三次，记录从复制到可粘贴的时间、峰值工作集及关闭预览后内存。超出缩略图预算可显示通用图标，仍需能复制原图。分开记录电脑样片和真实传输。
- [ ] **连续操作**　复制大图 A，转换过程中另复制图片 B 或电脑文字。最后应保留最新内容。试暂停、恢复、关闭历史、清空历史和断线，旧任务不能回写。双机互传时验证只转发一次，暂停后不补传。
- [ ] **失败恢复**　先复制一段测试文字，再从仅图片入口传截断数据、超过 64 MiB 或超过 5000 万像素的图片。预期保留原剪贴板，下一次文字同步正常。文件复制回退不算图片解码成功。
- [ ] **安装和清理**　安装版和便携版各复测一次。检查 `licenses/heifer.txt`、可执行文件和安装包各不超过 6,000,000 字节。核对无额外解码 DLL 下载，不更改 PATH。检查升级和卸载后历史、设置及临时 PNG 按选项和文件占用情况处理。
- [ ] **正式分发前**　对照 [Access Advance FAQ](https://accessadvance.com/faq/) 核实具体分发方式适用的许可要求。仓库内附的 MIT 声明对应三个 Heifer 1.9.0 组件。专利许可适用性尚未确定。

### 自动回归

```powershell
cargo test --release --locked -p copiago-win clipboard::tests::jpeg_and_heic_prepare_with_and_without_a_system_decoder -- --exact --nocapture
cargo test --release --locked -p copiago-win heic::tests:: -- --include-ignored --test-threads=1
cargo test --release --locked -p copiago-win image::tests::heic_thumbnail_uses_bounded_memory -- --ignored --exact --nocapture
```

分别记录实际执行数、系统解码路径和模拟解码器缺失路径。真机结果单列。
