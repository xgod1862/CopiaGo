# #93 · 在 iPhone 相册直接查看电脑发送的照片、视频

## 准备

按 [#101 的安装步骤](shortcut-revision.md)导入测试指令。此分支的 [1.2.0 测试文件](../../shortcut/CopiaGo传文件-测试.shortcut) 已签名，文件名保留「测试」以防覆盖。安装后在快捷指令 App 将测试副本命名为「CopiaGo传文件」。正式二维码和旧版「已添加」不能代替安装。Windows 中选中这台手机，进入「文件怎么存到 iPhone → 自动存好」。先发一份测试文档，授权后确认显示「手机上次上报 1.2.0」。

用不同颜色、编号的 JPG、PNG、HEIC、MOV、MP4 和一份 PDF 测试。不要使用私人照片。相册中的测试内容可能按手机设置同步到 iCloud 照片。逐次记录发送数量、相册新增数、文件新增数、对应回执和出现的授权。确认落盘情况后再重试。

## 实测清单

- [ ] **01 默认关闭**　新配置发送 JPG，只有「文件 → 我的 iPhone → 下载 → CopiaGo」新增文件。切换为「手动粘贴」或「使用旧版」，不出现有效的相册开关。已有用户升级也不自动启用。
- [ ] **02 主动发送**　开启「自动保存到 iPhone 相册」。分别发送 JPG、JPEG、PNG、HEIC、MOV、MP4。预期每项只进「照片」，朝向、颜色正常，视频可播放且有声音。电脑显示相册去向，只有收到本次对应的相册回执后才显示已保存。损坏或不兼容的媒体单独记录，不以扩展名证明能保存。
- [ ] **03 混合分流**　选两张带编号的图片、一段视频和 PDF。确认提示中手机与分类数量正确。选择「是」，照片视频只进相册，PDF 只进「文件」。核对每项状态。再用不同文件名选择「否」，全部按文件保存，原设置不变。选择「取消」则手机不启动指令。
- [ ] **04 选择失效**　在混合确认期间替换文件、关掉相册保存、断线或切换配对设备，分别验证，不得误发新文件、发到别的手机或在重连后自动发送。其他操作与文字同步仍应响应。
- [ ] **05 历史图片**　电脑复制一张图片，在历史点击发送。即使未开启「也保存自动同步的图片」，主动发送仍先写入手机剪贴板，再通过单独的任务存入相册，手机可粘贴。历史中的普通文件选择按 02–03 验证。多图重复图案使用编号核对。
- [ ] **06 自动同步**　开启「自动同步到 iPhone」并勾选图片。只开相册主开关时，普通截图仍只同步剪贴板。再开「也保存自动同步的图片」，复制新截图，在备忘录粘贴，核对相册恰好新增一张。测试副本拒绝权限时仍能粘贴，且不能显示已存入相册。记录快捷指令前台切换。关闭主开关再打开时，自动同步图片的相册授权应重新关闭。
- [ ] **07 暂停、隐私和并发**　暂停后复制内容，恢复不补发。标为私密的复制内容、手机间转发不自动进相册。文件任务繁忙时新截图若已同步，应明确提示本次未存相册，不覆盖在途文件。分别测试单张和多图自动同步。
- [ ] **08 多台手机**　A 开相册，B 不开。两台同时在线时验证媒体、文档和截图的最终去向。重启后确认开关分别保留。旧版 V2 未上报修订号、仅上报 1.1.0 或更早时，相册任务应在发送清单前停止，提示升级或按文件发送。普通文档仍能发送。
- [ ] **09 异常回执**　分别测试首次授权、拒绝「照片」权限、锁屏、取消、传输中断和空间不足。仅在有合适测试设备时验证空间不足，不主动填满日用手机。另用缺回执的测试副本验证已发出但未确认，不能自动重发、不能报告已存入相册。先检查手机再决定是否手动重试。
- [ ] **10 部分完成**　混合任务首项确认后中断，已保存的项目保留原状态。重试只处理所选未完成项，原目标不变。未确认项目可能实际保存成功，核对后仅补缺失项。检查中文、英文、100%/150% DPI 下按钮、说明和任务卡。

## 离线验证

```powershell
Get-FileHash "shortcut/CopiaGo传文件-测试.shortcut" -Algorithm SHA256
python -B scripts/test_shortcut_upgrade.py
cargo test --locked -p copiago-device batch::tests::
cargo test --locked -p copiago-device photos_and_files_accept_only_their_own_receipts
cargo test --locked -p copiago-ui photos_are_opt_in_per_phone
cargo test --locked -p copiago-app clipboard_photos_are_prepared_without_resolving_display_names
```

测试版共 88 个动作。Windows 按这次清单请求中的修订号判断功能，不使用上次记录放行。相册目标为 `destination=photos`，只接受 `X-CopiaGo-Save: photos`，文件目标仍接受 `saved`。没有回执不推断成功。清单模拟测试不会启动 Apple 快捷指令，也不能证明系统相册已写入。

签名测试文件的 SHA-256 为 `f242cf6ec1771b758be35deeaf4ef85d32a2505a79339e8e95d9b67783790365`。如需在 Mac 独立重建，在仓库根目录运行以下命令。签名需要联系 Apple，输出是新的测试副本，不自动安装。

```sh
python3 -B scripts/upgrade_file_shortcut.py target/shortcut-inspect
/usr/bin/plutil -lint "target/shortcut-inspect/CopiaGo传文件.shortcut"
/usr/bin/shortcuts sign --mode anyone --input "$PWD/target/shortcut-inspect/CopiaGo传文件.shortcut" --output "$PWD/target/shortcut-inspect/CopiaGo传文件-测试.shortcut"
```
