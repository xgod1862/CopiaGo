# 2026-12-18 Windows 主面板验收（#68–#72）

五项功能的 Windows 原生交互检查通过。iPhone 未连接，未验证跨设备收发。

- 基线为 `a0d2c597ce9aeec1c17f40221e2142d875165391`，集成测试代码为 `32b8ab05e820bd9900b5eb571adacfeaf740d102`。
- Windows 11 Pro 10.0.26300，Rust 1.100.0，`x86_64-pc-windows-msvc`。
- 本地 Release `copiago.exe` 的 SHA-256 为 `BFCEAA730543D72CF3A8BEE8839362CA8AEA97951E6811AB9FB34AD2A80806B5`。
- 使用独立数据目录和实例名。在测试库中写入合成的电脑和手机来源记录，关闭推送、拉取、历史采集、通知和更新检查。通过原生窗口消息、键盘输入和 UI Automation 操作应用，核对系统剪贴板、记事本和文件资源管理器。

## Windows 实测

| 需求 | 操作和结果 |
| --- | --- |
| #68 主题 | 系统应用主题为深色，默认跟随系统。手动切换浅色、深色时，已打开的设置页立即重绘并保留滚动位置。返回历史和重启后确认外观。检查了中英文连接引导、焦点和错误提示。未切换 Windows 全局主题，未覆盖多屏和不同 DPI。 |
| #69 划选复制 | 对两侧气泡分别正向、反向拖选，展开长文本后跨三行选择。按 Ctrl+C 后从系统剪贴板读回的内容与所选原文一致，包括中文、表情、连续空格、CRLF 和 LF。未误触折叠，悬停复制仍返回整条原文。 |
| #70 图片预览 | 滚动列表后分别打开 1200×360 横图和 275×1600 长图。按 Esc 和点关闭返回后，与预览前的面板截图相比，两次均有 0 个像素变化。剪贴板序号未变。损坏图片有明确提示，返回后仍能选择其他文字。 |
| #71 打开文件 | 依次点击批量记录中第二个文件的名称和第一个文件的图标，记事本每次只打开指定的测试文本。移走文件后点击会提示不可用并取消对应入口。未启动可执行文件或触发系统安全对话框。 |
| #72 定位文件 | 悬停显示定位提示。中文、空格、长文件名和模拟接收的 11 字节文件均能在资源管理器中选中。Tab 聚焦后按 Enter，核对资源管理器选中同目录的两个目标，未启动文件。移走文件后有明确提示。 |

旧版历史库升级使用 4 条合成记录。启动 Release 后新增 `origins` 列，逐项比较原有 7 列，包括加密字段，内容全部一致。电脑文件仍可打开和定位，缺少本地路径的旧接收记录保留复制操作，不提供打开和定位。

## 构建和回归

在 `copiago-rs` 运行以下命令。Debug 和 Release 各通过 302 项，失败 0 项，忽略 11 项。格式、Clippy、Release 构建及 `git diff --check` 均通过。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --release --workspace --locked
cargo build --release --locked --bin copiago --example connection_probe
```

## 原生界面探针

`gallery` 的浅色和深色两轮均完成悬停、按下、不定进度、35%、80%、完成、列表滚动和增删，前台窗口未改变。进度来自合成状态。`keyboard_accessibility` 验证了 6 个控件的名称、类型、调用和失效处理。`settings_page` 用全新配置先选择自动保存，再检查重新添加快捷指令，依次选中深色、浅色和跟随系统。中英文设置、模拟连接引导、错误恢复和页面切换均通过。

```powershell
cargo run --locked -p copiago-ui --example gallery -- --probe
cargo run --locked -p copiago-ui --example gallery -- --probe --dark
cargo run --locked -p copiago-ui --example keyboard_accessibility -- --probe
$previous = $env:ICB_DATA_DIR
try {
    $env:ICB_DATA_DIR = Join-Path $env:TEMP ("copiago-ui04-preview-" + [guid]::NewGuid().ToString("N"))
    cargo run --locked -p copiago-ui --example settings_page -- --probe
} finally {
    $env:ICB_DATA_DIR = $previous
}
```

## iPhone 联调

在隔离目录中沿用已有配对，应用报告 `paired=true`，但无线连接返回 `NoEndpoint`。最后一次 USB 探针报告 `no USB device found`，无线发现结果为 `matched=false`，Release 连接探针在 10 秒内未就绪。未更改配对或网络配置。

连接恢复后，用真实接收的文本、图片和文件复查划选、预览、打开、定位，并在传输中检查两种主题的进度显示和操作区。这里只记录 Windows 侧已完成的测试，合成记录不能证明真实收发成功。
