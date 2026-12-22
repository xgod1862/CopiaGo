use super::*;

fn row(minute: usize, fields: &str) -> String {
    format!(
        "2026-12-17T12:{minute:02}:00Z elapsed_ms={} {fields}",
        minute * 60_000
    )
}

#[test]
fn diagnostic_context_survives_routine_polls_and_image_ids_do_not_split_groups() {
    let mut lines = [
        "event=usb_presence presence=DriverProblem pnp_code=Some(28) apple_driver=-",
        "event=ui_stall stage=device duration_ms=5980 prev_newest_first=Show,Tray",
        "event=ui_recovered stage=device duration_ms=6350 reported=true",
        "event=pull_failed error=codec code=0xc00d5212 image_id=1 format=image/heic stage=prepare",
        "event=pull_failed error=codec code=0xc00d5212 image_id=2 format=image/heic stage=prepare",
    ]
    .map(|line| row(1, line))
    .to_vec();
    lines.extend((0..8000).map(|i| row(4, &format!("event=sync_health poll_ok={i}"))));
    let report = compose(String::new(), lines);
    assert!(report.len() <= REPORT_BYTES);
    assert!(report.contains("pnp_code=Some(28)"));
    assert!(report.contains("prev_newest_first=Show,Tray"));
    assert!(report.contains("event=ui_recovered"));
    assert!(report.contains("occurrences=2"));
    assert!(report.contains("image_id=2"));
    assert!(!report.contains("image_id=1"));
    assert!(report.contains("poll_ok=7999"));
}

#[test]
fn old_failures_survive_thousands_of_routine_lines_and_repeats_use_latest_sample() {
    let mut lines = vec![
        row(
            1,
            "event=push_failed id=1 reason=Disconnected kind=text duration_ms=40",
        ),
        row(
            2,
            "event=push_failed id=2 reason=RequestTimeout kind=text duration_ms=55",
        ),
        row(
            3,
            "event=push_failed id=3 reason=Disconnected kind=text duration_ms=20",
        ),
    ];
    lines.extend((0..8000).map(|i| row(4, &format!("event=push_complete id={i}"))));
    let report = compose(
        "CopiaGo 诊断信息\niphone=iPhone 15 ios=17.0\n".into(),
        lines,
    );
    assert!(report.starts_with("CopiaGo 诊断信息\niphone=iPhone 15 ios=17.0\n"));
    assert_eq!(report.matches("event=push_failed").count(), 2);
    assert!(report.contains("occurrences=2 first=2026-12-17T12:01:00Z last=2026-12-17T12:03:00Z"));
    assert!(report.contains("id=3 reason=Disconnected"));
    assert!(report.contains("reason=RequestTimeout"));
    assert_eq!(report.matches("event=push_complete").count(), RECENT);
    assert!(report.contains("id=7900\n"));
    assert!(report.ends_with("id=7999\n"));
}

#[test]
fn newest_twenty_categories_win_and_redaction_precedes_grouping() {
    let mut lines: Vec<_> = (1..=22)
        .map(|i| row(i, &format!("event=ui_error code={i}")))
        .collect();
    lines.push(row(23, "event=ui_error code=1"));
    lines.push(row(
        24,
        "event=pasteboard_types names=private-label result=failed",
    ));
    lines.push(row(
        25,
        "event=service_check diagnosis=PortTaken port_owner=private app.exe store_app=false",
    ));
    let report = compose(String::new(), lines);
    assert_eq!(report.matches("event=ui_error").count(), ISSUES - 1);
    assert!(report.contains("occurrences=2"));
    assert!(!report.contains("code=2\n"));
    assert!(report.contains("code=22\n"));
    assert!(report.contains("port_owner=<omitted> store_app=false"));
    assert!(!report.contains("private"));
}

#[test]
fn bounded_utf8_report_keeps_an_error_and_the_newest_context() {
    let mut lines = vec![row(1, "event=panic file=app.rs line=5 column=3")];
    lines.extend((0..128).map(|i| row(2, &format!(
        "event=file_upload id=7 stage=end transport_result=ok item={i} task_ms=1200 stream_ms=838 total=90000 acknowledged=90000 save=saved receipts=1 receipt_ms=120 response=confirmed"
    ))));
    let report = compose("设备与系统信息\n".repeat(40), lines);
    assert!(report.len() <= REPORT_BYTES);
    assert!(report.contains("event=panic"));
    assert!(report.contains("item=127 "));
    assert!(!report.contains("item=0 "));
    assert!(report.ends_with("response=confirmed\n"));
    let oversized = compose("界".repeat(REPORT_BYTES), vec![row(1, "event=panic")]);
    assert!(oversized.len() <= REPORT_BYTES);
    assert!(oversized.contains("event=panic"));
}

#[test]
fn worst_case_multibyte_groups_leave_space_for_recent_activity() {
    let long = "测".repeat(REPORT_BYTES);
    let mut lines = Vec::new();
    for i in 0..ISSUES {
        for minute in [0, 1] {
            lines.push(row(
                minute,
                &format!("event=ui_error code={i} detail={long}"),
            ));
        }
    }
    lines.push(row(2, "event=connected transport=wifi"));
    lines.push(row(3, &format!("event=setup_context detail={long}")));
    let report = compose(long, lines);
    assert!(report.len() <= REPORT_BYTES);
    assert_eq!(report.matches("occurrences=2 ").count(), ISSUES);
    assert!(report.contains("event=connected transport=wifi"));
    assert!(report.ends_with("...\n"));
}

#[test]
fn popup_failures_and_slow_ui_are_grouped_without_flagging_inactive_probes() {
    let active = "event=popup_state visible=true activation=denied focused=false";
    let hidden = "event=popup_state visible=false activation=skipped focused=false";
    let slow = "event=ui_slow stage=device duration_ms=1270";
    let probe = "event=popup_state visible=true activation=skipped focused=false";
    let lines = [active, hidden, slow, probe].map(|fields| row(1, fields));
    let report = compose(String::new(), lines.into());
    let (issues, recent) = report.split_once(LOG_HEADER).unwrap();
    for line in [active, hidden, slow] {
        assert!(issues.contains(line), "{line}");
    }
    assert!(recent.contains(probe));
}

#[test]
fn different_batch_problems_do_not_collapse_into_one_successful_transport() {
    let lines = [(1,0), (0,1), (3,0)].map(|(failed,unknown)| row(1, &format!(
        "event=file_batch stage=finished reason=finished saved=1 failed={failed} unconfirmed={unknown}"
    )));
    let report = compose(String::new(), lines.into());
    assert_eq!(report.matches("event=file_batch").count(), 2);
    assert!(report.contains("occurrences=2 "));
    assert!(report.contains("failed=0 unconfirmed=1"));
    assert!(report.contains("failed=3 unconfirmed=0"));
}

#[test]
fn report_distinguishes_legacy_sends_from_receipt_and_transport_problems() {
    let lines = [
        "event=wifi_connect error=None cancelled=false",
        "event=file_upload id=1 stage=end transport_result=ok save=unconfirmed",
        "event=file_batch stage=finished reason=finished saved=2 failed=0 unconfirmed=0",
        "event=file_upload stage=receipt reason=Saved invalid=0 early=0 response=confirmed",
        "event=file_upload id=2 stage=end transport_result=ok item=1 save=unconfirmed",
        "event=file_batch stage=finished reason=finished saved=1 failed=1 unconfirmed=0",
        "event=file_upload stage=receipt reason=Timeout invalid=1 response=none",
        "event=file_upload stage=end transport_result=Stalled save=unconfirmed",
        "event=wifi_connect error=Some(Connect) cancelled=false",
        "event=file_batch stage=manifest step=request result=ShortcutVersion",
        "event=file_push stage=readback digest_match=false",
        "event=log_write_failed log_missed=3 log_rotation_failed=true",
    ];
    let report = compose(String::new(), lines.iter().map(|s| row(1, s)).collect());
    let (issues, recent) = report.split_once("--- recent log ---").unwrap();
    for line in &lines[..4] {
        assert!(recent.contains(line), "{line}");
        assert!(!issues.contains(line), "{line}");
    }
    for line in &lines[4..] {
        assert!(issues.contains(line), "{line}");
        assert!(!recent.contains(line), "{line}");
    }
}

#[test]
fn discovery_failures_remain_distinct_and_tray_activity_is_retained() {
    let mut lines = [
        "no_announcement",
        "resolve_failed",
        "no_match",
        "no_announcement",
    ]
    .map(|stage| {
        row(
            1,
            &format!("event=wifi_connect error=Some(NoEndpoint) discovery_stage={stage}"),
        )
    })
    .to_vec();
    lines.extend(
        ["tray_input", "popup_state", "popup_close", "popup_hidden"]
            .map(|name| row(2, &format!("event={name}"))),
    );
    let report = compose("recent_steps=Tray,Show,Popup,Hide\n".into(), lines);
    assert_eq!(report.matches("event=wifi_connect").count(), 3);
    assert!(report.contains("occurrences=2"));
    assert!(report.contains("recent_steps=Tray,Show,Popup,Hide"));
    for name in ["tray_input", "popup_state", "popup_close", "popup_hidden"] {
        assert!(report.contains(&format!("event={name}")));
    }
}
