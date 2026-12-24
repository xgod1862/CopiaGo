//! Bound the exported UTF-8 text, including the host and device summary.
use super::redact_port_owner;
use std::fmt::Write as _;

const REPORT_BYTES: usize = 16 * 1024;
const ISSUES: usize = 20;
const RECENT: usize = 100;
const HEADER_BYTES: usize = REPORT_BYTES / 4;
const ISSUE_BYTES: usize = 512;
const RECENT_LINE_BYTES: usize = 1024;
const ISSUES_HEADER: &str = "--- recent issues (UTC, latest sample per group) ---\n";
const LOG_HEADER: &str = "--- recent log ---\n";
const _: () = assert!(
    HEADER_BYTES + 1 + ISSUES_HEADER.len() + ISSUE_BYTES * ISSUES + LOG_HEADER.len() < REPORT_BYTES
);

struct Issue {
    key: String,
    latest: String,
    first: String,
    last: String,
    occurrences: usize,
}

fn positive_counter(name: &str, value: &str) -> bool {
    matches!(
        name,
        "failed"
            | "unconfirmed"
            | "invalid"
            | "early"
            | "header_timeouts"
            | "disconnected"
            | "log_missed"
    ) && value.parse::<u64>().is_ok_and(|n| n > 0)
}

// Interpret fixed fields, never arbitrary substrings of device or service text.
// In particular, legacy transfers normally have no save receipt.
fn is_issue(line: &str) -> bool {
    let mut event = "";
    let mut item = false;
    let mut unconfirmed = false;
    for field in line.split_ascii_whitespace() {
        let Some((name, value)) = field.split_once('=') else {
            if matches!(field, "developer_menu_failed" | "timeout") {
                return true;
            }
            continue;
        };
        let problem = match name {
            "event" => {
                event = value;
                value.ends_with("_failed")
                    || value.ends_with("_error")
                    || value.ends_with("_timeout")
                    || matches!(
                        value,
                        "panic"
                            | "error"
                            | "warning"
                            | "tcp_rst"
                            | "pull_unreadable"
                            | "ui_slow"
                            | "ui_stall"
                            | "ui_recovered"
                            | "push_interrupted"
                            | "push_result_unmatched"
                            | "tray_retry_stopped"
                            | "developer_services_missing"
                            | "pasteboard_missing"
                            | "usb_ios_unsupported"
                            | "usb_presence"
                            | "tray_input_ignored"
                            | "driver_job_still_pending"
                    )
            }
            "level" => matches!(value, "warn" | "warning" | "error" | "WARN" | "ERROR"),
            "error" | "failure" => !matches!(value, "None" | "none" | "0"),
            "diagnosis" => value != "Listening",
            "visible" if event == "popup_state" => value == "false",
            "activation" if event == "popup_state" => value == "denied",
            "state" => matches!(value, "Error" | "Hold" | "Unsupported"),
            "success" | "ok" | "digest_match" | "copied" | "opened" => value == "false",
            "enumeration_failed" | "delivery_uncertain" | "log_rotation_failed" => value == "true",
            "transport_result" => {
                !matches!(value, "ok" | "Ok(())" | "Cancelled" | "Err(Cancelled)")
            }
            "result" if matches!(event, "file_push" | "file_batch" | "file_upload") => !matches!(
                value,
                "ok" | "Ok(())"
                    | "cancelled"
                    | "Cancelled"
                    | "Err(Cancelled)"
                    | "started"
                    | "listing"
                    | "readback"
                    | "matched"
                    | "accepted"
                    | "writing"
                    | "committed"
                    | "type_matched"
                    | "picker"
                    | "busy"
                    | "already_writing"
            ),
            "result" => {
                value.ends_with("_failed")
                    || value.starts_with("Err(")
                    || matches!(value, "failed" | "Failed" | "timeout" | "rejected")
            }
            "reason" => matches!(
                value,
                "Timeout"
                    | "Disconnected"
                    | "Invalid"
                    | "Early"
                    | "Failed"
                    | "XError"
                    | "no_request"
                    | "failed"
                    | "disconnected"
            ),
            "response" => matches!(value, "timeout" | "failed" | "interrupted"),
            "item" => {
                item = true;
                false
            }
            "save" => {
                unconfirmed = matches!(value, "unconfirmed" | "Unconfirmed");
                matches!(value, "failed" | "Failed")
            }
            _ => positive_counter(name, value),
        };
        if problem {
            return true;
        }
    }
    item && unconfirmed
}

// Task IDs, item numbers, timings and byte counts vary between occurrences.
// Keep the latest example for correlation with the local files.
fn issue_key(line: &str) -> String {
    let mut key = String::new();
    for word in line.split_ascii_whitespace() {
        let (name, value) = word.split_once('=').unwrap_or((word, ""));
        // A failed save and a missing receipt can share the same batch status.
        // Keep the kind of counter, but ignore the varying number of files.
        if positive_counter(name, value) {
            key.push_str(name);
            key.push(' ');
        }
        if matches!(
            name,
            "event"
                | "level"
                | "stage"
                | "discovery_stage"
                | "tcp_kind"
                | "step"
                | "phase"
                | "mode"
                | "transport"
                | "kind"
                | "state"
                | "reason"
                | "error"
                | "failure"
                | "cause"
                | "code"
                | "os_code"
                | "presence"
                | "pnp_code"
                | "timed_out"
                | "format"
                | "result"
                | "transport_result"
                | "save"
                | "response"
                | "diagnosis"
                | "activation"
                | "visible"
                | "action"
                | "job"
                | "file"
                | "line"
                | "developer_menu_failed"
                | "timeout"
        ) {
            key.push_str(word);
            key.push(' ');
        }
    }
    key
}

// Include the line break in the budget. Mark exceptionally long fields.
fn append_line(text: &mut String, line: &str, budget: usize) {
    if line.len() < budget {
        text.push_str(line);
    } else {
        text.push_str(&line[..line.floor_char_boundary(budget - 4)]);
        text.push_str("...");
    }
    text.push('\n');
}

pub(super) fn compose(mut text: String, lines: Vec<String>) -> String {
    let mut issues: Vec<Issue> = Vec::new();
    let mut recent = Vec::new();
    // Newest first fixes the set of groups once 20 have been seen. Continue
    // through the previous file for earlier occurrences of those same issues.
    for raw in lines.iter().rev() {
        if raw.contains("event=pasteboard_types names=") || raw.contains('\0') {
            continue;
        }
        let line = redact_port_owner(raw);
        if !is_issue(&line) {
            if recent.len() < RECENT {
                recent.push(line);
            }
            continue;
        }
        let key = issue_key(&line);
        let timestamp = line
            .split_ascii_whitespace()
            .next()
            .filter(|s| s.len() == 20 && s.ends_with('Z'))
            .unwrap_or("unknown");
        if let Some(issue) = issues.iter_mut().find(|issue| issue.key == key) {
            issue.occurrences += 1;
            timestamp.clone_into(&mut issue.first);
        } else if issues.len() < ISSUES {
            issues.push(Issue {
                key,
                first: timestamp.to_owned(),
                last: timestamp.to_owned(),
                occurrences: 1,
                latest: line.into_owned(),
            });
        }
    }
    // Bound pathological fields while leaving normal headers and events intact.
    if text.len() > HEADER_BYTES {
        text.truncate(text.floor_char_boundary(HEADER_BYTES - 3));
        text.push_str("...");
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !issues.is_empty() {
        text.push_str(ISSUES_HEADER);
        for issue in issues {
            let start = text.len();
            if issue.occurrences > 1 {
                let _ = write!(
                    text,
                    "occurrences={} first={} last={} ",
                    issue.occurrences, issue.first, issue.last
                );
            }
            let budget = ISSUE_BYTES - (text.len() - start);
            append_line(&mut text, &issue.latest, budget);
        }
    }
    text.push_str(LOG_HEADER);
    let mut remaining = REPORT_BYTES - text.len();
    let keep = recent
        .iter()
        .take_while(|line| {
            let Some(left) = remaining.checked_sub((line.len() + 1).min(RECENT_LINE_BYTES)) else {
                return false;
            };
            remaining = left;
            true
        })
        .count();
    for line in recent[..keep].iter().rev() {
        append_line(&mut text, line, RECENT_LINE_BYTES);
    }
    text
}

#[cfg(test)]
mod tests;
