//! A short history of fixed operation names, including work that has no routine log line.
//! No copied log lines, identifiers, input data or per-poll entries.
use std::{fmt::Write, sync::Mutex, time::Instant};

const STEPS: usize = 30;
const AFTER: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Empty,
    Ready,
    Tray,
    Show,
    Popup,
    Hide,
    Slow,
    Stall,
    Resume,
    Connect,
    End,
    Notice,
    Retry,
    Poll,
    Recover,
    Read,
    Prepare,
    Publish,
    Drop,
    Push,
    Pull,
    Hold,
    Usb,
    Pair,
    Repair,
    Driver,
    Error,
}

#[derive(Clone, Copy)]
struct Incident {
    at: Instant,
    step: Step,
    before: [Step; STEPS],
    after: [Step; AFTER],
}

#[derive(Clone, Copy, Default)]
struct History {
    steps: [Step; STEPS],
    incident: Option<Incident>,
}

static HISTORY: Mutex<History> = Mutex::new(History {
    steps: [Step::Empty; STEPS],
    incident: None,
});

impl History {
    fn record(&mut self, step: Step, fault: bool) -> Option<Incident> {
        if fault {
            self.incident = Some(Incident {
                at: Instant::now(),
                step,
                before: self.steps,
                after: [Step::Empty; AFTER],
            });
        } else if let Some(incident) = &mut self.incident
            && let Some(slot) = incident.after.iter_mut().find(|s| **s == Step::Empty)
        {
            *slot = step;
        }
        self.steps.rotate_left(1);
        self.steps[STEPS - 1] = step;
        if fault { self.incident } else { None }
    }
}

/// Used only for significant transitions without a corresponding event.
pub fn mark(step: Step) {
    HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(step, false);
}

// Only these fixed names may enter the history. Read the existing formatted event
// once so CLI and GUI paths have the same context without an extra write.
fn classify(fields: &str) -> Option<(Step, bool)> {
    use Step::*;
    let has = |field| fields.split_ascii_whitespace().any(|word| word == field);
    Some(
        match fields
            .split_ascii_whitespace()
            .next()?
            .strip_prefix("event=")?
        {
            "ready" => (Ready, false),
            "tray_input" => (Tray, false),
            "tray_input_ignored" | "tray_post_failed" | "tray_retry_stopped" => (Tray, true),
            "popup_state" => (Popup, has("activation=denied") || has("visible=false")),
            "popup_hidden" => (Hide, false),
            "ui_slow" => (Slow, true),
            "ui_stall" => (Stall, true),
            "ui_recovered" => (Resume, has("reported=false")),
            "connected" => (Connect, false),
            "session_ended" => (End, !has("error=None")),
            "notification_error" => (Retry, true),
            "metadata_failed" => (Poll, true),
            "notification_ready" | "metadata_recovered" => (Recover, false),
            "image_read_failed" | "pull_unreadable" => (Read, true),
            "image_discarded" => (Drop, false),
            "pull_failed" => (Pull, true),
            "pull_complete" => (Pull, false),
            "pull_held" => (Hold, false),
            "push_failed" | "push_interrupted" => (Push, true),
            "push_complete" | "phone_clipboard_written" => (Push, false),
            "usb_enumeration" => (Usb, !has("error=None")),
            "usb_presence" => (Usb, true),
            "pair_failed" => (Pair, true),
            "usb_repair" => (Repair, false),
            "driver_job_started" | "driver_ready" => (Driver, false),
            "driver_failed" | "driver_job_still_pending" => (Driver, true),
            "driver_job_finished" => (Driver, has("ok=false")),
            "host_error" | "panic" => (Error, true),
            _ => return None,
        },
    )
}

fn write_steps(output: &mut String, steps: impl Iterator<Item = Step>) {
    let mut sep = "";
    for step in steps.filter(|s| *s != Step::Empty) {
        let _ = write!(output, "{sep}{step:?}");
        sep = ",";
    }
    if sep.is_empty() {
        output.push('-');
    }
}

pub(super) fn annotate(line: &mut String) {
    // The timestamp and elapsed_ms precede caller fields.
    let Some((step, fault)) = line.splitn(3, ' ').nth(2).and_then(classify) else {
        return;
    };
    let incident = HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record(step, fault);
    if let Some(incident) = incident {
        // Newest first so even a truncated group sample retains the nearest steps.
        line.push_str(" prev_newest_first=");
        write_steps(line, incident.before.into_iter().rev());
    }
}

pub fn snapshot() -> String {
    let history = *HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::from("recent_steps=");
    write_steps(&mut text, history.steps.into_iter());
    if let Some(incident) = history.incident {
        let _ = write!(
            text,
            "\nlast_incident={:?} age_s={} before=",
            incident.step,
            incident.at.elapsed().as_secs()
        );
        write_steps(&mut text, incident.before.into_iter());
        text.push_str(" after=");
        write_steps(&mut text, incident.after.into_iter());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_retains_both_sides_across_a_flood() {
        let mut h = History::default();
        h.record(Step::Hide, false);
        for _ in 0..29 {
            h.record(Step::Tray, false);
        }
        h.record(Step::Show, false);
        h.record(Step::Stall, true);
        h.record(Step::Resume, false);
        for _ in 0..8000 {
            h.record(Step::Pull, false);
        }
        let saved = h.incident.unwrap();
        assert_eq!(saved.before[0], Step::Tray);
        assert_eq!(saved.before[29], Step::Show);
        assert_eq!(saved.after[0], Step::Resume);
        assert_eq!(h.steps, [Step::Pull; 30]);
    }

    #[test]
    fn ignore_unrecognized_names_and_keep_only_categories() {
        assert_eq!(
            classify("event=popup_state name=private activation=denied"),
            Some((Step::Popup, true))
        );
        assert_eq!(
            classify("event=usb_enumeration error=None"),
            Some((Step::Usb, false))
        );
        assert_eq!(classify("event=sync_health poll_ok=123"), None);
        assert_eq!(classify("event=secret event=panic"), None);
    }
}
