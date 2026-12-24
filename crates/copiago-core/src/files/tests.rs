use std::io::Write;

use super::*;
use crate::test_support::TestDir;

#[test]
fn matches_file_confirmation_and_limit_boundaries() {
    use Confirmation::*;
    use OfferDecision::*;

    let mut settings = Settings::default();
    let limit = 20 * MIB;
    assert_eq!(decide_offer(&settings, 256 * 1024), Receive);
    assert_eq!(decide_offer(&settings, limit), Receive);
    assert_eq!(decide_offer(&settings, limit + 1), Confirm(OverThreshold));
    assert_eq!(decide_offer(&settings, 0), Confirm(UnknownSize));
    assert_eq!(
        decide_offer(&settings, MAX_FILE_BYTES),
        Confirm(OverThreshold)
    );
    assert_eq!(decide_offer(&settings, MAX_FILE_BYTES + 1), TooLarge);
    settings.file_ask_mb = 0;
    assert_eq!(decide_offer(&settings, 0), Receive);
    assert_eq!(decide_offer(&settings, MAX_FILE_BYTES), Receive);
    settings.pull = false;
    assert_eq!(decide_offer(&settings, 1), Confirm(AutoSyncOff));
    assert_eq!(decide_offer(&settings, MAX_FILE_BYTES + 1), TooLarge);
    settings.pull_types = vec![SyncKind::Text];
    assert_eq!(decide_offer(&settings, MAX_FILE_BYTES + 1), Ignore);
}

#[test]
fn discards_partial_invalid_and_unclaimed_transfers() {
    let root = TestDir::new();
    for invalid in [
        "../file.pdf",
        "C:file.pdf",
        "NUL.tar.gz",
        "file.pdf. ",
        "..",
        "file",
    ] {
        assert!(StagedFile::new(root.path(), invalid.to_owned()).is_err());
    }
    let new_file = || StagedFile::new(root.path(), "example.bin".to_owned()).unwrap();
    let mut partial = new_file();
    partial.writer().write_all(b"partial").unwrap();
    drop(partial);
    assert!(new_file().sync(1).is_err());
    let unclaimed = new_file().sync(0).unwrap().publish().unwrap();
    let path = unclaimed.path().to_path_buf();
    drop(unclaimed);
    assert!(!path.exists());
    assert_eq!(fs::read_dir(root.path().join(RECEIVED)).unwrap().count(), 0);
}

#[test]
fn cleans_up_at_start_after_24h_then_evicts_the_oldest_over_budget() {
    let root = TestDir::new();
    let received = root.path().join(RECEIVED);
    cleanup(root.path()).unwrap();
    assert!(!received.exists());
    fs::create_dir(&received).unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let create = |name, age| {
        let dir = received.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("sample.bin"), [0, 1, 2]).unwrap();
        set_modified(&dir, now - age).unwrap();
        dir
    };
    let old = create("old-python-transfer", KEEP_FOR + Duration::from_secs(1));
    let expired_stage = create(".incoming-abandoned", KEEP_FOR + Duration::from_secs(1));
    let at_cutoff = create("at-24h", KEEP_FOR);
    let newest = create("new", Duration::from_secs(1));
    let staging = create(".incoming-active", Duration::from_secs(1));
    let root_file = received.join("notes.txt");
    fs::write(&root_file, [0; 10]).unwrap();

    cleanup_at(&received, now, 6).unwrap();
    assert!(!old.exists());
    assert!(!expired_stage.exists());
    assert!(at_cutoff.exists());
    cleanup_at(&received, now, 3).unwrap();
    assert!(!at_cutoff.exists());
    assert!(newest.exists());
    assert!(staging.exists());
    assert!(root_file.exists());
}

#[test]
fn copying_a_kept_snapshot_renews_retention_before_the_next_download() {
    let root = TestDir::new();
    let received = restore_received(root.path(), "photo.png", b"pixels").unwrap();
    let path = received.path().to_owned();
    received.keep();
    let file = local::LocalFile::capture(&path).unwrap();
    set_modified(
        path.parent().unwrap(),
        SystemTime::now() - KEEP_FOR - Duration::from_secs(60),
    )
    .unwrap();
    refresh_received(root.path(), &file).unwrap();
    let _next = restore_received(root.path(), "next.txt", b"next").unwrap();
    assert!(path.exists());
    let outside = root.path().join("other.png");
    fs::write(&outside, b"other").unwrap();
    assert!(refresh_received(root.path(), &local::LocalFile::capture(&outside).unwrap()).is_err());
}

#[test]
fn reopens_kept_transfers_only_by_a_plain_location() {
    let root = TestDir::new();
    let received = restore_received(root.path(), "报告.pdf", b"content").unwrap();
    let location = received.location().unwrap();
    let path = received.path().to_path_buf();
    received.keep();

    assert!(received_exists(root.path(), &location));
    let reopened = open_received(root.path(), &location).unwrap();
    assert_eq!((reopened.path(), reopened.bytes()), (path.as_path(), 7));
    drop(reopened);
    assert!(path.exists());

    let title = location.split_once('/').unwrap().0;
    for invalid in [
        "报告.pdf".to_owned(),
        format!("../{title}/报告.pdf"),
        format!("{title}/../报告.pdf"),
        format!("{title}\\x/报告.pdf"),
        format!("{STAGING_PREFIX}{title}/报告.pdf"),
        format!("{title}/a/报告.pdf"),
        format!("{title}/missing.pdf"),
    ] {
        assert!(!received_exists(root.path(), &invalid), "{invalid}");
        assert!(open_received(root.path(), &invalid).is_err(), "{invalid}");
    }

    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    assert!(!received_exists(root.path(), &location));
    assert!(open_received(root.path(), &location).is_err());
}
