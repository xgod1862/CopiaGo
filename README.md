# CopiaGo

**English** · [简体中文](README.zh-CN.md)

Copy on your iPhone and paste directly into Windows apps. Pair once over USB, then sync wirelessly on the same local network. Your iPhone needs no companion app.

**[Download the Windows x64 installer or portable ZIP](https://github.com/xgod1862/CopiaGo/releases/latest)**

**CopiaGo 1.5.0 lets you pause automatic sync, choose where to save incoming files and zoom in on image previews.** Copy a photo once on your iPhone, then paste it into Paint or as a file in File Explorer. You can also enable PC clipboard history without pairing an iPhone.

One Windows PC can connect to multiple iPhones. Copy text or an image on any connected iPhone to paste it on Windows. Turn on **Auto-sync to iPhone** to send permitted text and images from Windows to all connected iPhones. Sync between phones is optional.

When several iPhones are online, select **Send files** and choose one or more recipients. Filter clipboard history by device and content type together.

| Clipboard history | Sync settings | First-time pairing |
| --- | --- | --- |
| [![Copy, send and delete actions beside a file](docs/images/clipboard-history-en.png)](docs/images/clipboard-history-en.png) | [![Sync settings with an iPhone connected over Wi-Fi](docs/images/tray-popup-en.png)](docs/images/tray-popup-en.png) | [![Four steps to connect an iPhone for the first time](docs/images/first-pairing-en.png)](docs/images/first-pairing-en.png) |

Select a screenshot to see the full-size Windows interface in 1.4.1. The first two views were captured with a real iPhone connected over Wi-Fi. The device name is anonymized. The history entries and hover state are examples.

## Requirements

| | Requirement |
| --- | --- |
| iPhone | **iOS 17.4 or later** (iPhone XS / XR and newer). Developer Mode must be on; CopiaGo walks you through it. If the switch is not in Settings yet, CopiaGo makes it appear once the phone is connected by USB; turning it on and restarting still happen on the phone. **Versions before iOS 17.4 are not supported**, and connecting tells you to update iOS first. |
| Windows | **Windows 10 21H2 (build 19044) or later, including Windows 11**, x64. Apple Mobile Device Support is required to connect an iPhone, but not to use PC history alone. If they are missing, select **Install Apple support** in CopiaGo to install them with the Windows Package Manager (winget). On PCs without winget or Microsoft Store (such as LTSC or trimmed editions), select **Download manually** to get [Apple Devices](https://support.apple.com/en-us/118290) from Microsoft Store, or iTunes from apple.com. |
| Network | First-time pairing needs a USB cable. Wireless sync then needs the PC and iPhone on the same local network, able to discover each other; a VPN or a proxy "TUN mode" on the PC can block local connections. The first developer-service setup downloads about 18 MB and requests a signature from Apple. |

## Size and memory use

The [1.4.1 Windows x64 build](https://github.com/xgod1862/CopiaGo/actions/runs/50088083958) is about **3.9 MB** for the installer or **2.2 MB** for the portable ZIP. The extracted `copiago.exe` is about 4.1 MB. Developer components download separately to the data folder on first connection.

| State with iPhone connected over Wi-Fi | Process private bytes |
| --- | ---: |
| Started in the background, before opening the panel | 3.8 MB |
| Clipboard history open | 9.0 MB |
| Settings open | 13.3 MB |
| After closing the panel | 5.9 MB |

Measured with a real iPhone connected over Wi-Fi on an isolated Windows 11 x64 desktop without the Explorer tray. Automatic sync in both directions and history recording were off. No file transfer was in progress. Each value is the median of 41 private commit samples taken 250 ms apart after the view settled. One MB is 1,000,000 bytes. Usage varies with history, images and active transfers.

## Quick start

**PC history only:** Select **Use PC history** on the setup screen. CopiaGo starts recording new copies only after you select **Enable PC clipboard history**. Turning recording off keeps existing entries. To connect an iPhone later, go to **Settings → This PC → View setup steps**.

**Connect an iPhone:**

1. Run the installer on Windows.
2. Connect your iPhone with a USB cable and unlock it. Tap **Trust** if your iPhone prompts you, and enable [Developer Mode](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device) when CopiaGo asks.
3. Select **Connect iPhone** in CopiaGo. You can sync via USB once paired. Unplug to try Wi-Fi. The tray panel shows **Connected (Wi-Fi)** when wireless sync is ready.
4. Copy some text on your iPhone and press `Ctrl+V` in a Windows app.

The installer and CopiaGo use your Windows display language to choose English or Simplified Chinese. In CopiaGo, open **Settings → Language** to follow Windows or choose a language manually.

### Connect another iPhone

1. Open CopiaGo in the Windows tray and select **Settings → My devices → ＋ Add device**. Connect the new iPhone by USB, unlock it and follow the pairing steps.
2. To relay text and images through the PC, turn on **Sync between iPhones** in Settings. It is off by default. Both phones must be connected to the PC.
3. Select **All devices** in history to show entries from the PC or one iPhone. This filter only changes what you see. Sync continues for all connected devices.

Files stay out of automatic relay. To forward a file from an iPhone, hover over its history entry, click **Send to iPhone** and select the recipients. You can include the source phone. No phone is selected by default.

### If connecting fails

When a step fails, CopiaGo shows the reason and what to do next. These problems can be fixed from inside the app:

- **The Apple connection service is stopped, disabled, or not responding**: select **Repair connection service**. After administrator approval, CopiaGo starts or restarts Apple Mobile Device Service and sets it back to start with Windows (Apple's default). It then has Windows re-detect an attached iPhone, as if you reconnected the cable. If another program uses port 27015, CopiaGo names it.
- **Windows sees the iPhone, but the Apple USB driver is not working**: select **Repair Apple driver**. After administrator approval, CopiaGo uses the built-in `pnputil` to reinstall the USB driver that Apple's components placed in the Windows driver store (`appleusb.inf`, or `usbaapl64.inf` with older components).
- **You use the Microsoft Store edition of Apple Devices, but its device connection process is not running** (common right after installing it): select **Open Apple Devices**. No administrator approval is needed. The Store edition has no Apple Mobile Device Service, and CopiaGo no longer asks you to install a second copy of the components.
- **The iPhone is disabled in Device Manager**: CopiaGo tells you to enable it again in Device Manager.
- **Windows does not see the iPhone**: usually a charge-only cable or a port problem. Try another cable, or plug directly into the PC.

If it still does not connect, select **Copy diagnostics** in the guide or Settings and send the text to the developer. Or select **Report a problem**: CopiaGo copies the diagnostics and opens a prefilled GitHub issue (a GitHub account is required), where you paste them into the description.

### Upgrading

**If you paired one iPhone, CopiaGo keeps that pairing on upgrade.** If your old data folder contains several pairing records, connect each iPhone by USB in turn to confirm it. Run the new installer under the same Windows account. For a portable upgrade, extract the ZIP over your existing folder and keep the data folder. CopiaGo keeps your pairing, history and settings and reconnects on the same Wi-Fi network. Installations in the old default folder `%LOCALAPPDATA%\Programs\iPhoneClipboard` move to `%LOCALAPPDATA%\Programs\CopiaGo`. Custom install paths stay unchanged.

If Wi-Fi drops, the panel shows **Reconnecting**. CopiaGo retries automatically. You can also select **Retry now**. Some workplace or campus networks restrict device discovery or communication. Try another network or connect via USB.

## What syncs

Right-click the tray icon to pause auto-sync for 15 minutes, an hour, or until you resume it. This pauses automatic transfers in both directions, relay between phones and recording of iPhone history. You can still send files manually. Restarting CopiaGo keeps the pause, and resuming skips copies made during the pause. **PC history still records copies if enabled.** Turn off **Keep PC clipboard history** separately to stop recording.

| Direction | Content | Default behavior |
| --- | --- | --- |
| iPhone → Windows | Text, images, and files copied in the Files app | Syncs automatically; asks before files over 20 MB (adjustable in Settings); up to about 4 GB per file |
| Windows → iPhone | Text and images | Turn on automatic sync in Settings, or send items from PC history |
| Windows → iPhone | Local files | Click Send files in the tray panel with history off or on. You can also enable PC history, copy files and click Send on the corresponding history entry. |

**Test branch** · [Windows and iPhone test guide](docs/qa/windows-enhancements.md). The following changes apply to this branch. The published 1.5.0 installer and shortcut links remain unchanged.

- Turn on the File Explorer menu in Settings → General. Right-click a selection and choose Send to phone. Check the files, iPhone and save method before confirming. The classic menu on Windows 11 is under Show more options.
- Before pairing, choose Share via QR on the setup screen. When disconnected, keep the selection for reconnection or explicitly choose a QR download. **QR downloads use unencrypted HTTP on a trusted LAN only.** Request on the phone and confirm the matching code on the PC. A single file keeps its name. Multiple files download as a ZIP. See [QR downloads](docs/qa/qr-download.md).
- After installing the [test shortcut](docs/qa/shortcut-revision.md), send a file to check the version reported by each phone. Opt into Photos in that phone’s auto-save settings. Documents still go to Files. Saving automatically synced images is a separate option, off by default.
- Copy multiple iPhone photos and paste the group in File Explorer. On Windows, sending multiple selected image files automatically requires a separate opt-in. Each group allows up to 50 images, with a 64 MiB limit each for the total original data and the total PNG data. Paste support varies by app. Explorer paste stages an unencrypted PNG for each image in the temporary folder described below.

In **Settings → My devices**, expand the iPhone and look for **How files are saved on iPhone**. Choose a save method for each phone. **Zip single files too** applies to all phones.

- **Paste manually**. Keep your iPhone unlocked. Touch and hold an empty area in Files, tap Paste, then tap the ZIP to extract it. Turn off “Zip single files too” in Settings to send a single file directly. iOS may rename it. If Paste is missing, select **Send as ZIP** on the file card or history entry to retry once without changing your settings. Manual paste always uses one ZIP for multiple files, limited to 32 MiB after packing.
- **Auto-save**. In Settings, under **How files are saved on iPhone**, select **Save automatically (recommended)**. Scan the QR code with the iPhone Camera or add [CopiaGo传文件 V2](https://www.icloud.com/shortcuts/774e8d2061d14a9197c4d320588b9b17). Rename any older copy first to keep it as a backup. Keep the new shortcut’s original name and click Added on the PC. Keep your iPhone unlocked and allow connection and saving when you recognize the transfer.
- **Batches and large files**. V2 saves 1 to 128 local files individually over the paired tunnel. It leaves the iPhone clipboard intact and opens no separate LAN listener. Use the tray panel to check progress and results or cancel the transfer. Use auto-save for transfers over the 32 MiB manual paste limit.
- **Check the result**. Windows marks each file saved only after a valid save receipt. After a disconnect or an unconfirmed result, check Files → Browse → On My iPhone → Downloads → CopiaGo before retrying only the missing files. If the folder is unavailable, reselect the local Downloads folder in the shortcut’s Create Folder action.
- **Legacy mode**. Existing auto-save settings stay on the previous protocol. Click Add again to upgrade or Use legacy shortcut to keep the 1.4.0 behavior. Legacy small files replace the phone clipboard. A batch arrives as one ZIP to extract. Windows cannot confirm a legacy save.
- PC history stores encrypted file references and encrypted thumbnails for multi-image selections. CopiaGo rechecks the original files when you send them. Manual paste replaces the phone clipboard. Folders, network paths and reparse points are unsupported.
- **Receive folder**. Under **Settings → From iPhone to PC → Receive folder**, choose **Save to a folder** to keep future files accepted from the Files app on any paired iPhone, even with history off. Duplicate names get a number. **Open folder** selects the latest available receipt from this session. Changing folders or switching back to **Temporary** leaves existing files in place. Clipboard screenshots are not archived. Choose a writable local folder outside app data, not a network path or link. If saving fails, check the drive or change folders, then copy again on iPhone.
- History for both directions is off by default. Once on, hover over an entry in the tray panel for actions. History stores only encrypted references and file identities for files saved to your folder. Moved or replaced files cannot be opened from history. In temporary mode, entries for files over 32 MiB point to the `received` folder and disappear once those files are cleaned up.
- When auto-sync to iPhone is on, it includes copies from password managers by default and sends them to all connected iPhones. Turn off **Include password manager copies** in Settings to stop this. PC clipboard history never records them.
- Click an image in history to preview it. Scroll to zoom, drag to pan, and double-click to switch between fit and actual pixels. Press Esc to return to the same history position.
- Paste a single synced or history image into Paint or Explorer. CopiaGo reuses an existing photo file when available. For image data alone, even with history off, it keeps an unencrypted PNG in `%LOCALAPPDATA%\CopiaGo-Paste`. CopiaGo normally deletes it when the clipboard changes or the app exits. If the clipboard is busy at exit, CopiaGo keeps the file so you can still paste it. After a crash or failed cleanup, CopiaGo retries at startup, on the next image copy and during uninstall. If file creation fails, image pasting still works.
- For HEIC-only photos, CopiaGo tries Windows first. Both the installer and portable builds can decode HEIC offline without installing an HEVC extension.
- Image pasting depends on what the source app puts on the clipboard. If an app provides only text or a file name, save the image to Photos first and copy it there. Copying videos from the Photos app is not supported yet.
- When your iPhone leaves the network, CopiaGo reconnects as soon as it is back, without opening the panel.

## Privacy

- Wireless sync between paired devices uses an encrypted tunnel. Temporary QR downloads use unencrypted local HTTP. CopiaGo does not relay clipboard data through a cloud service.
- [Windows DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) protects pairing records and, when history is on, history content and previews. By default, received files are staged in the `received` folder in the data directory for 24 hours; when they exceed 2 GB in total, the oldest go first. Files saved to your own folder inherit its permissions. CopiaGo does not encrypt them or delete them during cache cleanup, history clearing or uninstall.
- Pair only with a Windows PC you trust. When you stop using CopiaGo, select **Forget this iPhone** in Settings.
- About 15 seconds after each launch, CopiaGo checks GitHub separately for app updates and the shortcut installation link. The link only updates the QR codes, never the shortcut on your iPhone. Offline, the codes use the cached or built-in link. If an app update is available, the tray panel shows a notice and Settings shows an update card. Nothing is downloaded or installed until you click: the installed version downloads the setup program, checks it against the SHA-256 that GitHub publishes, and runs it after you confirm (CopiaGo closes and reopens when setup finishes); the portable version saves the ZIP where you choose, and you extract it over the current folder. Setup programs are kept in the data folder and removed after the update. GitHub can see this PC's IP address and the CopiaGo version. Turn off **Check for updates at startup** in Settings to disable it.
- During the first developer-service setup, CopiaGo tries raw.githubusercontent.com, ghfast.top (a third-party GitHub mirror) and fastly.jsdelivr.net in turn, and checks every file against a fixed SHA-256. It then requests a signature from Apple's signing server. These services can see this PC's IP address.
- CopiaGo keeps `diagnostic.log` on this PC, rotating it at about 512 KiB and retaining about 1 MiB in total. It records event types, stages, error categories and measurements. It omits clipboard content, transferred file names, the iPhone’s name, serial numbers and paths. For port 27015 it records only whether the listener appears to be an Apple component, another program or unknown. Normal clipboard polls update counters in memory. A sync summary is logged every 10 minutes.
- **Copy diagnostics** and **Report a problem** copy a report of up to 16 KiB. It includes Windows and CopiaGo versions, the iPhone model and iOS version, USB driver status, sync counters and up to 30 recent operation names. A separate summary for the selected phone shows the last successful connection type, the number of Wi-Fi sessions and the last completed wireless attempt in this run. Discovery and connection details exclude IP addresses, Wi-Fi names and adapter names. For the latest tracked failure in this session, it also includes up to five subsequent steps. It groups repeated errors and warnings, gives priority to the 20 most recent groups and adds up to 100 lines of recent activity. Copy it soon after a problem and review it before deciding whether to send it.
- Administrator approval is requested only after you select the matching button, and Windows always confirms it. If **Connect iPhone** finds a problem with the Apple service, CopiaGo only explains it and points you to **Repair connection service**. These actions are: installing Apple's components (through winget, which accepts Apple's license on your behalf), starting the Apple connection service and setting it back to start automatically, and reinstalling the Apple USB driver.
- Developer Mode relaxes some iPhone security restrictions and must stay on while you use CopiaGo. When you no longer need it, turn it off in **Settings → Privacy & Security → Developer Mode** on the iPhone.
- Uninstalling asks whether to delete the data directory, including pairing records, history, settings and the diagnostic log.

## Building from source

On Windows, install [rustup](https://rustup.rs/), MSVC Build Tools and the Windows SDK. Run these commands from the repository root. [rust-toolchain.toml](rust-toolchain.toml) selects the Rust version.

```powershell
cargo test --workspace --locked
cargo build --release --locked
```

To build the installer and portable ZIP, install [Inno Setup](https://jrsoftware.org/isinfo.php) 6.5 or a later 6.x release and run the packaging script.

```powershell
.\scripts\build.ps1
```

The executable is in `target\release\copiago.exe` and the packages are in `target\packages`. The [development guide (in Chinese)](docs/development.md) covers the [workspace crates](crates), packaging options, upgrade tests and iPhone pairing checks.

The Python code for 1.2.0 and earlier remains in Git history and at the [`v1.2.0`](https://github.com/xgod1862/CopiaGo/tree/v1.2.0) tag.

## Feedback and license

Select **Report a problem** in the app, or report through [GitHub Issues](https://github.com/xgod1862/CopiaGo/issues/new) directly. Include the text from **Copy diagnostics** and steps to reproduce the issue. Do not attach pairing record files, clipboard contents, or other personal information.

CopiaGo is licensed under [GPL-3.0-or-later](LICENSE). Third-party notices distributed with the installer are installed in the `licenses` folder of the program directory. Thanks to [idevice](https://github.com/jkcoxson/idevice), [pymobiledevice3](https://github.com/doronz88/pymobiledevice3), [Relais](https://github.com/williamcachamwri/Relais), and the [Inno Setup Simplified Chinese translation](https://github.com/kira-96/Inno-Setup-Chinese-Simplified-Translation).
