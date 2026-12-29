use std::sync::Barrier;

use crate::clip::FileOffer;
use crate::settings::{Settings, SettingsChange};
use crate::test_support::TestDir;

use super::*;

fn history(dir: &TestDir) -> History {
    History::new(&dir.path().join("历史"))
}

fn add(history: &History, source: Source, clip: &Clip) -> bool {
    history
        .add(source, clip, |_, _, _| panic!("unexpected image thumbnail"))
        .unwrap()
}

fn add_text(history: &History, source: Source, text: &str) -> bool {
    add(history, source, &Clip::Text(text.to_owned()))
}

#[test]
fn preview_ranges_restore_only_the_corresponding_source_separators() {
    let text = "\t🦀 \r\n\u{1c}\t  42  中文  ";
    let preview = String::from_utf8(text_preview(text)).unwrap();
    assert_eq!(preview, "🦀 42 中文");
    assert_eq!(
        preview_selection(text, &preview, 4..5),
        Some(" \r\n\u{1c}\t  ")
    );
    assert_eq!(preview_selection(text, &preview, 5..7), Some("42"));
    assert_eq!(
        preview_selection(text, &preview, 5..preview.len()),
        Some("42  中文")
    );
    assert_eq!(preview_selection(text, &preview, 0..1), None);
    assert_eq!(preview_selection(text, &preview, 5..99), None);
    assert_eq!(preview_selection("other", &preview, 5..7), None);
}

fn file(name: &str, data: Option<Vec<u8>>) -> Clip {
    Clip::File(FileOffer {
        name: name.into(),
        uti: "public.data".into(),
        size: 0,
        change: None,
        data,
    })
}

#[test]
fn disabling_recording_preserves_history_and_explicit_deletes_are_scoped() {
    let dir = TestDir::new();
    let history = history(&dir);
    let data_dir = parent_dir(&history.path);
    Settings::update(data_dir, SettingsChange::History(true)).unwrap();
    Settings::update(data_dir, SettingsChange::PcHistory(true)).unwrap();
    add_text(&history, Source::Phone, "one");
    add_text(&history, Source::Phone, "two");
    add_text(&history, Source::Pc, "three");

    let settings = Settings::update(data_dir, SettingsChange::History(false)).unwrap();
    assert!(!settings.history && settings.pc_history);
    assert_eq!(history.entries(Source::Phone).unwrap().len(), 2);
    let settings = Settings::update(data_dir, SettingsChange::PcHistory(false)).unwrap();
    assert!(!settings.pc_history);
    assert_eq!(history.entries(Source::Pc).unwrap().len(), 1);

    let id = history.entries(Source::Phone).unwrap()[0].id;
    history.remove(id).unwrap();
    assert!(history.get(id).unwrap().is_none());
    assert_eq!(history.entries(Source::Phone).unwrap().len(), 1);
    history.clear(Some(Source::Phone)).unwrap();
    assert!(history.entries(Source::Phone).unwrap().is_empty());
    assert_eq!(history.entries(Source::Pc).unwrap().len(), 1);
    history.clear(None).unwrap();
    assert!(history.entries(Source::Pc).unwrap().is_empty());
}

#[test]
fn multi_device_history_can_filter_by_phone_without_rewriting_old_payloads() -> io::Result<()> {
    let dir = TestDir::new();
    let history = history(&dir);
    assert!(add_text(&history, Source::Phone, "legacy"));
    assert!(add_text(&history, Source::Pc, "desktop"));
    let legacy_id = history.entries(Source::Phone)?[0].id;
    for key in [1, 2, 1] {
        assert!(add_text(&history.for_phone(key), Source::Phone, "same"));
    }
    let rows = history.entries(Source::Phone)?;
    assert_eq!(
        rows.iter().map(|r| r.device_key).collect::<Vec<_>>(),
        [2, 1, 0]
    );
    let b = [rows[0].id];
    history.clear_phone(1)?;
    assert_eq!(history.entries(Source::Phone)?.len(), 2);
    assert!(history.get(legacy_id)?.is_some());
    assert!(history.get(b[0])? == Some(StoredClip::Text("same".into())));
    assert_eq!(history.entries(Source::Pc)?.len(), 1);
    Ok(())
}

#[test]
fn concurrent_writes_migrate_the_legacy_schema_once_and_deduplicate() {
    let dir = TestDir::new();
    let history = history(&dir);
    crate::paths::ensure_data_dir(parent_dir(&history.path)).unwrap();
    let legacy = Connection::open(&history.path, true).unwrap();
    legacy.execute(
        c"CREATE TABLE items (id INTEGER PRIMARY KEY, created TEXT NOT NULL, kind TEXT NOT NULL,
                              preview BLOB NOT NULL, payload BLOB NOT NULL)",
        &[],
    ).unwrap();
    let preview = protect_history(b"legacy preview").unwrap();
    let payload = protect_history(b"legacy payload").unwrap();
    legacy
        .execute(
            c"INSERT INTO items VALUES (10, '2025-01-02T03:04', 'text', ?, ?)",
            &[Param::Blob(&preview), Param::Blob(&payload)],
        )
        .unwrap();
    drop(legacy);

    let barrier = Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                barrier.wait();
                assert!(add_text(&history, Source::Pc, "new item"));
            });
        }
    });
    let entries = history.entries(Source::Phone).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, 10);
    assert_eq!(entries[0].created, "2025-01-02T03:04");
    assert_eq!(entries[0].preview, b"legacy preview");
    assert!(history.get(10).unwrap() == Some(StoredClip::Text("legacy payload".into())));
    assert_eq!(history.entries(Source::Pc).unwrap().len(), 1);
}

#[test]
fn secure_delete_is_set_and_a_failed_prune_rolls_back_the_insert() {
    let dir = TestDir::new();
    let history = history(&dir);
    let db = history.connect(true).unwrap();
    let mut pragma = db.prepare(c"PRAGMA secure_delete", &[]).unwrap();
    assert_eq!(pragma.next().unwrap().unwrap().integer(0).unwrap(), 1);
    drop(pragma);
    db.execute(
        c"WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n < ?)
          INSERT INTO items (id, created, kind, preview, payload)
          SELECT n, '', 'image', x'00', x'00' FROM numbers",
        &[Param::Integer(MAX_ITEMS as i64)],
    )
    .unwrap();
    db.execute(c"CREATE TRIGGER reject_delete BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'blocked'); END", &[]).unwrap();
    assert!(
        history
            .add(
                Source::Phone,
                &Clip::Text("new item".into()),
                |_, _, _| unreachable!()
            )
            .is_err()
    );
    assert!(history.get(MAX_ITEMS as i64 + 1).unwrap().is_none());
    assert!(history.entries(Source::Phone).unwrap().is_empty());
}

#[test]
fn files_over_the_item_limit_are_recorded_by_location_until_cleaned_up() {
    let dir = TestDir::new();
    let history = history(&dir);
    let data_dir = parent_dir(&history.path).to_path_buf();
    let size = MAX_ITEM_BYTES + 1;
    let received = files::restore_received(&data_dir, "big.bin", &vec![7; size]).unwrap();
    let path = received.path().to_path_buf();
    assert!(history.add_received("原名.bin".into(), &received).unwrap());
    received.keep();

    let entries = history.entries(Source::Phone).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, "file");
    assert_eq!(entries[0].files.len(), 1);
    assert_eq!(entries[0].preview, format!("原名.bin\n{size}").as_bytes());
    assert_eq!(entries[0].size, size as u64);
    entries[0].files[0]
        .local
        .as_ref()
        .unwrap()
        .with_path(|p| assert_eq!(p, path))
        .unwrap();
    let id = entries[0].id;
    let Some(StoredClip::Received { location }) = history.get(id).unwrap() else {
        panic!("expected a located file");
    };
    assert_eq!(
        files::received_file_path(&data_dir, &location).unwrap(),
        path
    );
    let reopened = files::open_received(&data_dir, &location).unwrap();
    assert_eq!(reopened.path(), path);
    assert_eq!(reopened.bytes(), size as u64);
    drop(reopened);
    assert!(path.exists(), "a reopened transfer stays kept");

    // The empty payload of a located file must not make an empty file a duplicate.
    assert!(add(
        &history,
        Source::Phone,
        &file("empty.bin", Some(Vec::new()))
    ));
    let entries = history.entries(Source::Phone).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].files.is_empty());

    fs::remove_dir_all(path.parent().unwrap()).unwrap();
    let entries = history.entries(Source::Phone).unwrap();
    assert_eq!(entries.len(), 1);
    assert_ne!(entries[0].id, id);
    assert!(history.get(id).unwrap().is_none());
}

#[test]
fn saved_receipts_remain_bound_to_the_published_file_at_any_size() -> io::Result<()> {
    let dir = TestDir::new();
    let history = history(&dir);
    let folder = dir.path().join("文档 副本");
    fs::create_dir(&folder)?;
    let name = "test.bin";
    fs::write(folder.join(name), b"preexisting")?;
    for (index, size) in [(1, 7), (2, MAX_ITEM_BYTES as u64 + 1)] {
        let mut incoming =
            files::save::Incoming::new(&history.data_dir, Some(&folder), name.into())?;
        incoming.writer().set_len(size)?;
        let saved = incoming.sync(size)?.publish()?;
        let leaf = format!("test ({index}).bin");
        let path = folder.join(&leaf);
        assert_eq!(saved.path(), path);
        let original = saved.saved_file().unwrap().clone();
        assert!(history.for_phone(index).add_received(name.into(), &saved)?);
        drop(saved);
        Settings::update(&history.data_dir, SettingsChange::ReceiveFolder(None))?;
        let entries = history.entries(Source::Phone)?;
        let row = entries.iter().find(|e| e.device_key == index).unwrap();
        assert_eq!(row.size, size);
        assert_eq!(row.files[0].name, leaf);
        assert_eq!(row.files[0].local.as_ref(), Some(&original));
        assert_eq!(row.preview, format!("{leaf}\n{size}").as_bytes());
        assert!(history.get(row.id)? == Some(StoredClip::Saved(original.clone())));
        let moved = path.with_extension("moved");
        fs::rename(&path, &moved)?;
        // A removable drive can return; an unavailable path isn't pruned.
        let unavailable = || -> io::Result<()> {
            let entries = history.entries(Source::Phone)?;
            let item = entries.iter().find(|e| e.id == row.id).unwrap();
            // Reading history restores only the recorded identity. Neither a
            // missing drive nor a replacement can change what the worker pins.
            let listed = item.files[0].local.as_ref().unwrap();
            assert_eq!(listed, &original);
            assert!(listed.with_path(|_| panic!("wrong file")).is_err());
            let Some(StoredClip::Saved(copy)) = history.get(row.id)? else {
                panic!("missing saved identity");
            };
            assert_eq!(copy, original);
            assert!(copy.pin().is_err());
            Ok(())
        };
        unavailable()?;
        fs::write(&path, b"replacement")?;
        unavailable()?;
        history.clear_phone(index)?;
        assert_eq!(fs::metadata(&moved)?.len(), size);
        assert_eq!(fs::read(&path)?, b"replacement");
    }
    history.clear(None)?;
    files::cleanup(&history.data_dir)?;
    assert_eq!(fs::read(folder.join(name))?, b"preexisting");
    assert_eq!(folder.read_dir()?.count(), 5);
    Ok(())
}

#[test]
fn received_file_opens_only_the_original_and_retains_the_copy_payload() {
    let dir = TestDir::new();
    let history = history(&dir);
    let received = files::restore_received(&history.data_dir, "a.txt", b"ok").unwrap();
    let path = received.path().to_owned();
    history.add_received("a.txt".into(), &received).unwrap();
    received.keep();
    let rows = history.entries(Source::Phone).unwrap();
    let original = rows[0].files[0].local.as_ref().unwrap();
    original.with_path(|p| assert_eq!(p, path)).unwrap();
    fs::rename(&path, dir.path().join("moved")).unwrap();
    fs::write(&path, "ok").unwrap();
    assert!(original.with_path(|_| panic!()).is_err());
    let rows = history.entries(Source::Phone).unwrap();
    assert!(rows[0].files[0].local.is_none());
    assert!(
        matches!(history.get(rows[0].id).unwrap(), Some(StoredClip::File { bytes, .. }) if bytes == b"ok")
    );
    assert!(add(&history, Source::Phone, &file("a.txt", Some(vec![1]))));
    assert!(history.entries(Source::Phone).unwrap()[0].files.is_empty());
}

#[test]
fn legacy_pc_paths_remain_usable_but_bad_metadata_cannot_enable_opening() {
    let dir = TestDir::new();
    let history = history(&dir);
    let path = dir.path().join("old.txt");
    fs::write(&path, "test").unwrap();
    history.add_pc_files(std::slice::from_ref(&path)).unwrap();
    let db = history.connect(false).unwrap();
    db.execute(c"UPDATE items SET origins = NULL", &[]).unwrap();
    let entries = history.entries(Source::Pc).unwrap();
    entries[0].files[0]
        .local
        .as_ref()
        .unwrap()
        .with_path(|p| assert_eq!(p, path))
        .unwrap();
    db.execute(c"UPDATE items SET origins = x'00'", &[])
        .unwrap();
    let entries = history.entries(Source::Pc).unwrap();
    assert!(entries[0].files.is_empty());
    assert!(matches!(
        history.get(entries[0].id).unwrap(),
        Some(StoredClip::PcFiles(_))
    ));
}

#[test]
fn pc_batch_keeps_order_across_missing_items_and_pins_same_named_files() {
    let dir = TestDir::new();
    let history = history(&dir);
    let paths = [
        dir.path().join("a.txt"),
        dir.path().join("missing"),
        dir.path().join("sub").join("a.txt"),
    ];
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(&paths[0], "a").unwrap();
    fs::write(&paths[2], "b").unwrap();
    assert!(history.add_pc_files(&paths).unwrap());
    assert!(!history.add_pc_files(&paths).unwrap());
    let rows = history.entries(Source::Pc).unwrap();
    let items = &rows[0].files;
    assert_eq!(items.len(), 3);
    for i in [0, 2] {
        items[i]
            .local
            .as_ref()
            .unwrap()
            .with_path(|p| assert_eq!(p, paths[i]))
            .unwrap();
    }
    assert!(items[1].local.is_none());
    fs::rename(&paths[0], &paths[1]).unwrap();
    fs::write(&paths[0], "a").unwrap();
    assert!(history.add_pc_files(&paths).unwrap());
    let rows = history.entries(Source::Pc).unwrap();
    assert!(rows[0].files.iter().all(|f| f.local.is_some()));
    assert!(rows[1].files[0].local.is_none());
    assert!(rows[1].files[1].local.is_none());
    assert!(rows[1].files[2].local.is_some());
}

#[test]
fn pc_file_references_are_encrypted_deduplicated_and_distinct_from_phone_files() {
    let dir = TestDir::new();
    let history = history(&dir);
    let paths = vec![
        PathBuf::from(r"C:\private-sentinel\示例.pdf"),
        PathBuf::from(r"D:\docs\ok.txt"),
    ];
    assert!(history.add_pc_files(&paths).unwrap());
    assert!(!history.add_pc_files(&paths).unwrap());
    let rows = history.entries(Source::Pc).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "pc_files");
    assert_eq!(rows[0].preview, "×2 · 示例.pdf".as_bytes());
    assert!(history.get(rows[0].id).unwrap() == Some(StoredClip::PcFiles(paths)));
    assert!(history.entries(Source::Phone).unwrap().is_empty());
    let db = fs::read(&history.path).unwrap();
    for secret in ["private-sentinel", "示例.pdf", "ok.txt"] {
        assert!(
            !db.windows(secret.len())
                .any(|part| part == secret.as_bytes())
        );
    }
    assert!(!Settings::default().file_shortcut);
    let root = parent_dir(&history.path);
    Settings::update(root, SettingsChange::FileShortcut(true)).unwrap();
    assert!(Settings::read(root).unwrap().file_shortcut);
}

#[test]
fn late_thumbnail_keeps_its_copy_time_and_is_pruned_before_newer_text() {
    let dir = TestDir::new();
    let history = history(&dir);
    let now = Instant::now();
    let earlier = now - std::time::Duration::from_secs(121);
    let a = history.for_phone(1);
    let b = history.for_phone(2);
    assert!(add_text(&b.clone().observed_at(now), Source::Phone, "new"));
    let image = Clip::Image {
        bytes: vec![1, 2],
        uti: String::new(),
    };
    a.observed_at(earlier)
        .add(Source::Phone, &image, |_, _, _| Ok(vec![3]))
        .unwrap();
    let rows = history.entries(Source::Phone).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].device_key, rows[1].device_key), (2, 1));
    assert!(rows[0].id < rows[1].id);
    assert!(rows[0].observed_ns > rows[1].observed_ns);
    assert_eq!(rows[1].created, history_time(earlier).0);
    assert_ne!(rows[0].created, rows[1].created);
    for i in 1..MAX_ITEMS {
        add_text(&b, Source::Phone, &i.to_string());
    }
    let rows = history.entries(Source::Phone).unwrap();
    assert_eq!(rows.len(), MAX_ITEMS);
    assert!(rows.iter().all(|r| r.device_key == 2));
}

#[test]
fn grouped_images_preserve_duplicates_across_reopen_and_delete_independently() -> io::Result<()> {
    let dir = TestDir::new();
    let items: Vec<_> = [1, 2, 1]
        .into_iter()
        .map(|value| crate::clip::ImageItem {
            bytes: vec![value],
            uti: "public.png".into(),
        })
        .collect();
    let db = history(&dir).for_phone(7);
    db.add_image_group(ImageGroup::prepare(&items, None, |b| Ok(b.to_vec()))?)?;
    let rows = history(&dir).entries(Source::Phone)?;
    assert_eq!(rows.len(), 3);
    let group = rows[0].image_group;
    assert_ne!(group, 0);
    assert!(
        rows.iter()
            .all(|r| r.image_group == group && r.kind == "image" && r.device_key == 7)
    );
    for (row, item) in rows.iter().rev().zip(&items) {
        assert!(db.get(row.id)? == Some(StoredClip::Image(item.bytes.clone())));
    }
    db.remove(rows[1].id)?;
    assert_eq!(db.entries(Source::Phone)?.len(), 2);
    // The next independent single must not be deduplicated against the last sibling.
    assert!(db.add(
        Source::Phone,
        &Clip::Image {
            bytes: vec![1],
            uti: "public.png".into()
        },
        |_, _, _| Ok(vec![1])
    )?);
    assert_eq!(db.entries(Source::Phone)?[0].image_group, 0);
    db.add_image_group(ImageGroup::prepare(&items, None, |_| Ok(vec![3]))?)?;
    let rows = db.entries(Source::Phone)?;
    assert_eq!(rows.len(), 6);
    assert_ne!(rows[0].image_group, group);
    db.clear_phone(7)?;
    assert!(db.entries(Source::Phone)?.is_empty());
    Ok(())
}

#[test]
fn grouped_pc_images_keep_references_and_refuse_replacements() -> io::Result<()> {
    use crate::files::local::LocalFile;
    let dir = TestDir::new();
    let db = history(&dir);
    let paths = [dir.path().join("first.png"), dir.path().join("second.png")];
    let items: Vec<_> = paths
        .iter()
        .map(|path| {
            let bytes = vec![5; 2048];
            fs::write(path, &bytes).unwrap();
            crate::clip::ImageItem {
                bytes,
                uti: String::new(),
            }
        })
        .collect();
    let pins: Vec<_> = paths
        .iter()
        .map(|p| LocalFile::capture(p).unwrap().pin().unwrap())
        .collect();
    db.add_image_group(ImageGroup::prepare(&items, Some(&pins), |_| {
        Ok(vec![1, 2, 3])
    })?)?;
    drop(pins);
    let rows = db.entries(Source::Pc)?;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|r| r.size == 2048 && r.preview == [1, 2, 3] && r.kind == "image")
    );
    assert!(matches!(db.get(rows[0].id)?, Some(StoredClip::Saved(_))));
    fs::rename(&paths[1], dir.path().join("other.png"))?;
    fs::write(&paths[1], b"different")?;
    assert!(db.get(rows[0].id).is_err());
    assert!(db.entries(Source::Pc)?[0].files[0].local.is_none());
    Ok(())
}
