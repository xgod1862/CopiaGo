//! The diagnostic report users copy or paste into a GitHub issue.
//!
//! It contains versions, connection states, the Apple service state and recent
//! diagnostic log lines. It never contains clipboard content, the phone's name, serial
//! numbers or file paths, because users paste it into public issues.

use std::fmt::Write as _;

use copiago_core::{
    DeviceInfo, diagnostic,
    i18n::{Message, message},
};
use copiago_ui::settings_page::{ConnectionPhase, ConnectionState};

use super::{Host, driver};
use crate::{VERSION, service};

mod log;

const ISSUE_URL: &str = "https://github.com/xgod1862/CopiaGo/issues/new";

impl Host<'_> {
    /// Copies the report to the clipboard and tells the user how to send it.
    pub(super) fn copy_diagnostics(&mut self) {
        let notice = if self.write_diagnostics() {
            message!("诊断信息已复制。可以直接粘贴发给开发者，或点「反馈问题」提交到 GitHub。")
        } else {
            message!("无法复制诊断信息，请稍后重试。")
        };
        self.phone.settings.set_notice(Some(notice));
    }

    /// Copies the report, then opens a prefilled GitHub issue. Reporting there needs a
    /// GitHub account; the copied report also works for any other channel.
    pub(super) fn report_issue(&mut self) {
        let copied = self.write_diagnostics();
        let phase = self.phone.settings.connection().phase;
        let opened = driver::open_url(&issue_url(phase)).is_ok();
        diagnostic::event(format_args!(
            "event=report_issue copied={copied} opened={opened}"
        ));
        let notice: Message = match (opened, copied) {
            (true, true) => {
                message!("已复制诊断信息并打开 GitHub。登录后在问题描述里按 Ctrl+V 粘贴即可提交。")
            }
            (true, false) => message!(
                "已打开 GitHub，但诊断信息复制失败。请先点「复制诊断信息」，再粘贴到问题描述里。"
            ),
            (false, true) => message!("无法打开浏览器。诊断信息已复制，可以直接粘贴发给开发者。"),
            (false, false) => message!("无法打开浏览器，也无法复制诊断信息，请稍后重试。"),
        };
        self.phone.settings.set_notice(Some(notice));
    }

    fn write_diagnostics(&mut self) -> bool {
        let report = self.diagnostic_report();
        let copied = self.write_local_text(report).is_ok();
        diagnostic::event(format_args!("event=diagnostics_copied ok={copied}"));
        copied
    }

    fn diagnostic_report(&self) -> String {
        let connection = self.phone.settings.connection();
        let service = service::inspect();
        let mut text = String::new();
        let _ = writeln!(text, "CopiaGo 诊断信息");
        let _ = writeln!(text, "version={VERSION} {}", driver::system_summary());
        let _ = writeln!(text, "{}", diagnostic::health::snapshot());
        let _ = writeln!(text, "{}", diagnostic::context::snapshot());
        let _ = writeln!(text, "{}", self.phone.connection.history);
        let _ = writeln!(
            text,
            "usb: {} image_pending={}",
            crate::service::usb_snapshot(),
            self.images.pending()
        );
        write_connection(
            &mut text,
            connection,
            self.phone.connection.vpn_adapter_active,
        );
        // `iphone=` appears only once a phone connected in this run. A phone paired in
        // this run that never connected (issue #21) otherwise leaves no model or iOS.
        if connection.device.is_none() && copiago_device::has_pairing_records(&self.data_dir) {
            let saved = DeviceInfo::load(&self.data_dir);
            let _ = writeln!(
                text,
                "saved_iphone={} ios={}",
                report_model(&saved.model),
                report_version(&saved.os_version)
            );
        }
        if let Some(notice) = self
            .phone
            .settings
            .repair_error()
            .or_else(|| self.phone.settings.notice())
            .or_else(|| self.phone.settings.diagnosis())
            .and_then(Message::literal_text)
        {
            let _ = writeln!(text, "notice={notice}");
        }
        let _ = writeln!(text, "service: {}", service.log_fields());
        let prefs = self.phone.settings.settings();
        let _ = writeln!(
            text,
            "pull={} pull_types={:?} push={} push_types={:?}",
            prefs.pull, prefs.pull_types, prefs.push, prefs.push_types
        );
        let _ = writeln!(
            text,
            "pc_history={} file_shortcut={} unified_file_shortcut={} zip_single={} verbose={}",
            prefs.pc_history,
            prefs.file_shortcut,
            prefs.unified_file_shortcut,
            prefs.zip_single_file,
            diagnostic::verbose()
        );
        log::compose(text, diagnostic::retained_lines())
    }
}

// Unknown product types and version strings can come directly from a peer or an
// old pairing record. Keep model families and numeric versions, never arbitrary text.
fn report_model(value: &str) -> &str {
    // Keep new product types such as iPhone20,1 even before adding a display name.
    if let Some((family, variant)) = value.strip_prefix("iPhone").and_then(|s| s.split_once(','))
        && [family, variant]
            .iter()
            .all(|part| (1..=2).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return value;
    }
    let Some(model) = value.strip_prefix("iPhone ") else {
        return "-";
    };
    let known = |part: &str| {
        matches!(
            part,
            "XR" | "XS"
                | "SE"
                | "Pro"
                | "Max"
                | "Plus"
                | "mini"
                | "(China)"
                | "(US)"
                | "(2nd"
                | "(3rd"
                | "gen)"
                | "Air"
                | "Duo"
        ) || part
            .strip_suffix('e')
            .unwrap_or(part)
            .parse::<u8>()
            .is_ok_and(|n| (10..=99).contains(&n))
    };
    if value.len() <= 32 && model.split(' ').all(known) {
        value
    } else {
        "-"
    }
}

fn report_version(value: &str) -> &str {
    if value.len() <= 11
        && value.split('.').count() <= 3
        && value
            .split('.')
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        value
    } else {
        "-"
    }
}

/// Old builds logged the owner's executable name. Never copy it into a report.
fn redact_port_owner(line: &str) -> std::borrow::Cow<'_, str> {
    const KEY: &str = "port_owner=";
    let Some(start) = line.find(KEY).map(|index| index + KEY.len()) else {
        return line.into();
    };
    // The file name may contain spaces, so the value ends at the next known field.
    let end = line[start..]
        .rfind(" store_app=")
        .map_or(line.len(), |offset| start + offset);
    if &line[start..end] == "-" {
        return line.into();
    }
    format!("{}<omitted>{}", &line[..start], &line[end..]).into()
}

/// Export structured fields and fixed status text. Formatted UI messages can contain names.
fn write_connection(text: &mut String, connection: &ConnectionState, vpn_active: bool) {
    let _ = writeln!(
        text,
        "phase={:?} driver={:?} paired={}",
        connection.phase,
        connection.driver,
        connection.device.is_some()
    );
    if vpn_active && connection.phase == ConnectionPhase::Waiting {
        let _ = writeln!(text, "vpn_adapter_active=true");
    }
    if let Some(detail) = connection.detail.as_ref().and_then(Message::literal_text) {
        let _ = writeln!(text, "detail={detail}");
    }
    if let Some((stage, _)) = connection.progress {
        let _ = writeln!(text, "setup_stage={stage:?}");
    }
    if let Some(device) = &connection.device {
        let _ = writeln!(
            text,
            "iphone={} ios={}",
            report_model(&device.model),
            report_version(&device.os_version)
        );
    }
}

fn issue_url(phase: ConnectionPhase) -> String {
    let title = match phase {
        ConnectionPhase::Connected { .. } => "使用问题：",
        _ => "连接问题：",
    };
    let body = concat!(
        "**遇到的问题**\n",
        "（卡在哪一步、看到什么提示、已经试过哪些办法）\n\n",
        "**诊断信息**\n",
        "（CopiaGo 已把诊断信息复制到剪贴板，请在这里按 Ctrl+V 粘贴）\n"
    );
    format!(
        "{ISSUE_URL}?title={}&body={}",
        percent_encode(title),
        percent_encode(body)
    )
}

/// Percent-encodes everything except RFC 3986 unreserved characters.
fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len() * 3);
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_fields_cannot_insert_private_text_into_the_report() {
        assert_eq!(report_model("iPhone 16 Pro Max"), "iPhone 16 Pro Max");
        assert_eq!(report_version("26.1.2"), "26.1.2");
        assert_eq!(report_model("iPhone20,1"), "iPhone20,1");
        assert_eq!(report_version("10.1.2.3"), "-");
        assert_eq!(report_model("iPhone Private"), "-");
        assert_eq!(report_model("iPhone 17\nname=private"), "-");
        assert_eq!(report_version("26.1.2 private"), "-");
        assert!(
            !redact_port_owner("port_owner=foo store_app=private.exe store_app=true")
                .contains("private")
        );
    }

    #[test]
    fn copied_connection_report_omits_names_from_ui_messages() {
        let connection = ConnectionState {
            phase: ConnectionPhase::Waiting,
            detail: Some(message!("VPN {adapter}", adapter = "private-project")),
            device: Some(copiago_core::DeviceInfo {
                name: "private-phone".into(),
                model: "iPhone 15".into(),
                os_version: "17.0".into(),
            }),
            ..ConnectionState::default()
        };
        let mut text = String::new();
        write_connection(&mut text, &connection, true);
        assert!(text.contains("vpn_adapter_active=true"));
        assert!(text.contains("iphone=iPhone 15 ios=17.0"));
        assert!(!text.contains("private-"));
    }
}
