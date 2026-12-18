# 2026-12-19 Safari 和快捷指令的文本同步（#74）

Safari 正文、地址栏、网页内链接和快捷指令都可能把纯文本排在其他格式之后。旧版只取每个条目的首选格式，因而能看到有纯文本，却拿不到内容。在同一台 iPhone 上用新旧代码对照，旧版复现了 Safari 正文和快捷指令失败，新版读回了完整文本。

真机测试基线与主线提交 `bec98f93b1c2073350f3e53a8fdb3f161df5bd03` 的文件树一致。以下真机测试均使用 Wi-Fi。

## 真实应用取样（修复前）

用户在手机上分别复制一次，探针对每份样本读取 8 轮。快捷指令开启和关闭「仅本地」时，UTF-8 均排第 3 位。Safari 的正文、地址栏和网页内链接分别排第 5、3、2 位。以上五份样本中，`promiseSecondary` 获取目标正文 0/40，`thresholdData(262144)` 和 `allResolved` 各 40/40。备忘录和微信输入框的纯文本均排第一，原路径命中 16/16。

## 读取规则

- 文件描述符仍优先生成文件接收请求。存在独立图片格式时维持原有图片路径。首选格式为 WebArchive 时先检查内嵌图片。首选纯文本沿用 `promiseSecondary`。
- 纯文本在后续位置时先用 `thresholdData(262144)`。这个阈值按格式计算，等于阈值时也只返回大小。若正文在 256 KiB 至 1 MiB 之间，按正文大小加 1 字节补读一次。超过 1 MiB 且不超过 64 MiB 时改用一次 `allResolved`。
- 只解码已有的三种纯文本类型。核对变更计数、nonce、条目和格式顺序，补读后核对正文长度。内容请求共用 15 秒期限。阈值请求和全量请求仍分别受 2 MiB 和 66 MiB 整体回复限制，超限或超时保留 Windows 原剪贴板。

## iPhone 真机回归（修复后）

在随机命名的 iOS 剪贴板写入合成样本，复现前面实测的格式顺序。独立程序使用项目的 `RsdPasteboard` 和 `read_clip`，仅在测试副本重定向剪贴板名称并记录请求。核对正式读取源码与受测副本内容一致。每批确认测试剪贴板初始为空，结束后清空并复查，同时核对系统剪贴板变更标识未变。

| 新版两轮合计，含重复项 | 通过次数 | 核对内容 |
| --- | ---: | --- |
| 文本 | 24/24 | Safari 三种操作、快捷指令、备忘录、微信、WebArchive、其他纯文本类型、复杂富文本、262143 / 262144 / 262145 字节、1 MiB 和 4 MiB。逐字节比对，覆盖两种补读策略。 |
| 图片和图文混排 | 7/7 | 首选 PNG、次选 PNG、只有网页归档内嵌图、另带独立 PNG 的图文，均读回原始 831128 字节 PNG。 |
| 文件描述符加 TXT，或加文件 URL 与 PDF | 4/4 | 对照名称、类型、大小，调用文件接收流程并核对全部字节。覆盖 1234 字节、512 KiB 的 TXT 和 PDF 类型测试数据。 |
| 文件描述符同时带文件 URL 和 TXT | 0/2 | 旧版也为 0/2。两版都生成文件接收请求，但选中 76 字节的 `public.file-url`，未选中 TXT 数据。 |

最后一项是额外构造的组合。`file_offer::content_type` 按名称排序时，`public.file-url` 排在 `public.utf8-plain-text` 前面。尚未验证真实「文件」App 会否提供这种组合。本次保留原有文件选择策略。

## Windows 验证

Windows 11 专业版 10.0.26300，Rust 1.100.0，`x86_64-pc-windows-msvc`。合成样本测试使用正式编码和内存读回函数核对 UTF-16 文本，检查 PNG 原始数据及 DIB 生成。文件接收写入独立内存缓冲区。此阶段未写入 Windows 系统剪贴板。

在 `copiago-rs` 下，Debug 和 Release 全工作区各通过 318 项，失败 0 项，忽略 11 项。新增 9 项回归测试，覆盖读取策略、图片和文件优先级、临界大小、复制中途变化、非法正文和超时。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo test --workspace --release --locked --offline
cargo build --workspace --release --locked --offline
```

## 真实应用复测（修复后）

切换到本地 Release 后沿用现有配对和设置，本次进程启用脱敏详细日志。00:55:49（UTC+8）应用报告 `monitor_ready` 和 `event=connected transport=wifi`。用户随后在 iPhone 上实际复制，Windows 直接回读系统剪贴板。

| 本地时间 | 操作 | 应用日志 | Windows 回读 |
| --- | --- | --- | --- |
| 00:56:12 | Safari 选中网页正文并拷贝 | `event=pull_complete kind=text bytes=120 while_disconnected=false` | UTF-8 长度为 120 字节。未逐字比对原文。 |
| 00:56:43 | 运行「文本 → 拷贝至剪贴板」快捷指令 | `event=pull_complete kind=text bytes=5 while_disconnected=false` | 与预期的 `CG501` 完全一致。 |

两次复制均未出现 `unsupported`、读取超时或写入失败。此次未区分「仅本地」开关状态，未在修复后的真实 Safari 中复测地址栏或网页内链接，也未覆盖第三方应用粘贴、USB 或反向发送。
