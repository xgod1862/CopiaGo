use super::*;
use crate::{settings::SettingsChange, test_support::TestDir};
use std::{io::Write, sync::Barrier};

#[test]
fn long_receipts_survive_a_collision_across_max_path() -> io::Result<()> {
    let dir = TestDir::new();
    let data = dir.path().join("app");
    let name = "报告 01📄.txt";
    let mut folder = dir.path().join("测试 接收");
    // Count UTF-16 code units, excluding the trailing NUL. The first receipt
    // fits the legacy limit, but even the first collision suffix exceeds it.
    let len = folder.join(name).as_os_str().encode_wide().count();
    if len < 258 {
        folder.push("长".repeat(258 - len));
    }
    fs::create_dir_all(&folder)?;
    check_folder(&data, &folder)?;
    for (leaf, bytes) in [(name, b"one"), ("报告 01📄 (1).txt", b"two")] {
        let mut incoming = Incoming::new(&data, Some(&folder), name.into()).unwrap();
        incoming.writer().write_all(bytes)?;
        let saved = incoming.sync(3)?.publish()?;
        assert_eq!(saved.path(), folder.join(leaf));
        saved.saved_file().unwrap().with_path(|path| {
            assert_eq!(fs::read(path).unwrap(), bytes);
        })?;
    }
    assert_eq!(fs::read(folder.join(name))?, b"one");
    assert_eq!(folder.read_dir()?.count(), 2);

    let deep = folder.join("深".repeat(64));
    fs::create_dir(&deep)?;
    check_folder(&data, &deep)?;
    let empty = Incoming::new(&data, Some(&deep), "empty.pdf".into())
        .unwrap()
        .sync(0)?
        .publish()?;
    assert_eq!(empty.path(), deep.join("empty.pdf"));
    assert_eq!(fs::metadata(empty.path())?.len(), 0);
    Ok(())
}

#[test]
fn concurrent_receipts_do_not_clobber_files_or_join_retention() -> io::Result<()> {
    let dir = TestDir::new();
    let data = dir.path().join("app");
    let folder = dir.path().join("中文 有空格");
    fs::create_dir(&folder)?;
    let settings = Settings::update(&data, SettingsChange::ReceiveFolder(Some(folder.clone())))?;
    assert!(!settings.history);
    assert_eq!(Settings::read(&data)?, settings);
    check_folder(&data, &folder)?;
    let first = folder.join("报告.pdf");
    fs::write(&first, b"existing")?;
    let other = folder.join(".copiago-123-1.part");
    fs::write(&other, b"unrelated")?;
    // Stage both before starting the race: a setup failure must not leave
    // another worker waiting forever at the barrier.
    let transfers = [b"abc", b"def"].map(|bytes| {
        let mut file =
            Incoming::new(&data, settings.receive_folder.as_deref(), "报告.pdf".into()).unwrap();
        file.writer().write_all(bytes).unwrap();
        (file.sync(3).unwrap(), bytes)
    });
    let barrier = &Barrier::new(2);
    std::thread::scope(|scope| {
        for (ready, bytes) in transfers {
            scope.spawn(move || {
                barrier.wait();
                let received = ready.publish().unwrap();
                assert!(received.is_saved());
                assert!(received.location().is_none());
                received
                    .saved_file()
                    .unwrap()
                    .with_path(|path| assert_eq!(fs::read(path).unwrap(), bytes))
                    .unwrap();
                // No keep call: simulate a discarded result or clipboard failure.
            });
        }
    });
    assert!(!data.join(RECEIVED).exists());
    let temp = restore_received(&data, "temp.png", b"pixels")?;
    assert!(!temp.is_saved());
    temp.keep();
    cleanup_at(
        &data.join(RECEIVED),
        SystemTime::now() + KEEP_FOR + Duration::from_secs(1),
        0,
    )?;
    Settings::update(&data, SettingsChange::ReceiveFolder(None))?;
    assert!(Settings::read(&data)?.receive_folder.is_none());
    fs::remove_dir_all(&data)?;
    assert_eq!(fs::read(&first)?, b"existing");
    assert_eq!(fs::read(&other)?, b"unrelated");
    let mut results = [
        fs::read(folder.join("报告 (1).pdf"))?,
        fs::read(folder.join("报告 (2).pdf"))?,
    ];
    results.sort();
    assert_eq!(results, [b"abc", b"def"]);
    assert_eq!(folder.read_dir()?.count(), 4);
    Ok(())
}

#[test]
fn invalid_or_interrupted_writes_never_publish_or_delete_a_sibling() -> io::Result<()> {
    let dir = TestDir::new();
    let data = dir.path().join("app");
    let folder = dir.path().join("inbox");
    fs::create_dir(&folder)?;
    let start = || Incoming::new(&data, Some(&folder), "pending.zip".into());
    let mut pending = start()?;
    pending.writer().write_all(b"partial")?;
    assert!(!folder.join("pending.zip").exists());
    let part = folder.read_dir()?.next().unwrap()?.path();
    assert!(fs::read(&part).is_err());
    assert!(pending.sync(8).is_err());
    assert!(!part.exists());
    drop(start()?.sync(0)?);
    assert_eq!(folder.read_dir()?.count(), 0);
    let empty = start()?.sync(0)?.publish()?;
    assert_eq!(fs::metadata(empty.path())?.len(), 0);
    fs::rename(&folder, dir.path().join("gone"))?;
    assert!(start().is_err());
    assert!(!folder.exists());
    assert!(!data.exists());
    Ok(())
}

#[test]
fn managed_redirected_and_nonlocal_targets_are_rejected_at_use() -> io::Result<()> {
    let dir = TestDir::new();
    let data = dir.path().join("data");
    let inside = data.join(RECEIVED).join("old");
    fs::create_dir_all(&inside)?;
    for folder in [
        &data,
        &inside,
        &dir.path().join(r"DATA\received"),
        Path::new(r"\\server\share"),
        Path::new(r"C:\..\inbox"),
    ] {
        assert!(check_folder(&data, folder).is_err());
        assert!(Incoming::new(&data, Some(folder), "a.txt".into()).is_err());
        assert!(
            with_folder(&data, folder, |_| -> io::Result<()> {
                panic!("unsafe shell target")
            })
            .is_err()
        );
    }
    let link = dir.path().join("link");
    if std::os::windows::fs::symlink_dir(&data, &link).is_ok() {
        assert!(check_folder(&data, &link.join(RECEIVED)).is_err());
    }
    for invalid in ["..\\a.txt", "a.txt:stream", "AUX.pdf", "a.lnk", "a.url"] {
        assert!(Incoming::new(&data, Some(dir.path()), invalid.into()).is_err());
    }
    assert_eq!(inside.read_dir()?.count(), 0);
    Ok(())
}
