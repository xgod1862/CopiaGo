use super::*;
mod paired;

fn prepare_payload(
    paths: &[PathBuf],
    shortcut: bool,
    zip_single: bool,
    id: u64,
    progress: impl FnMut(u64, u64) -> Result<(), PrepareError>,
) -> Prepared {
    let request = Request::new(None, paths.to_vec(), Mode::new(shortcut, zip_single));
    archive::prepare_payload(&request, id, || false, progress)
}

fn prepare(
    paths: &[PathBuf],
    shortcut: bool,
    zip_single: bool,
    id: u64,
) -> Result<(Vec<u8>, FileDelivery), PrepareError> {
    match archive::prepare_with_policy(paths, shortcut, zip_single, false, id, |_, _| Ok(()))? {
        Payload::Inline(bytes, delivery) => Ok((bytes, delivery)),
        Payload::Stream { .. } | Payload::Batch(_) => panic!("expected inline payload"),
    }
}

#[test]
fn saved_receipt_rechecks_identity_when_the_send_worker_opens_it() {
    let fixture = Fixture::new();
    let path = fixture.sample("file.txt", b"first");
    let original = copiago_core::files::local::LocalFile::capture(&path).unwrap();
    let queued = Request::from_saved(original.clone());
    let mut request = queued.clone();
    resolve_saved(&mut request).unwrap();
    assert_eq!(&*request.paths, std::slice::from_ref(&path));
    fs::rename(&path, fixture.0.join("moved.txt")).unwrap();
    fs::write(&path, b"other").unwrap();
    let mut retry = queued.clone();
    assert!(resolve_saved(&mut retry).is_err());
    assert_eq!(&*queued.paths, &[PathBuf::from("file.txt")]);
    let mut sender = FileSender::new(WindowWaker::default());
    sender
        .track
        .start(1, &queued, None, None, copiago_core::i18n::Language::ZhCn);
    assert_eq!(
        sender.refresh_card(false).unwrap().rows[0]
            .local_file
            .as_ref(),
        Some(&original)
    );
    assert!(matches!(
        archive::prepare_payload(&request, 1, || false, |_, _| Ok(())),
        Err(PrepareError::Changed)
    ));
}

pub(super) struct Fixture(PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "copiago-send-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    pub(super) fn sample(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn file_delivery_preserves_names_and_blocks_non_local_input() {
    let dir = Fixture::new();
    let pdf = dir.sample("行程.PDF", b"%PDF-1.4");
    let (data, mode) = prepare(std::slice::from_ref(&pdf), false, false, 1).unwrap();
    assert_eq!(mode, FileDelivery::Direct("com.adobe.pdf"));
    assert_eq!(data, b"%PDF-1.4");
    let (data, mode) = prepare(std::slice::from_ref(&pdf), true, false, 1).unwrap();
    assert_eq!(mode, FileDelivery::Shortcut);
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).unwrap();
    assert_eq!(zip.by_index(0).unwrap().name(), "行程.PDF");
    let file = dir.sample("样本.txt", b"hello");
    for name in ["test.yaml", "test.YML"] {
        let sample = dir.sample(name, b"key: value");
        let (data, mode) = prepare(std::slice::from_ref(&sample), false, false, 2).unwrap();
        assert_eq!(mode, FileDelivery::Direct("public.yaml"));
        assert_eq!(data, b"key: value");
        let (_, retry) = prepare(&[sample], false, true, 3).unwrap();
        assert_eq!(retry, FileDelivery::Zip);
    }
    assert_eq!(
        prepare(std::slice::from_ref(&file), false, false, 1).unwrap(),
        (b"hello".to_vec(), FileDelivery::Direct("public.plain-text"))
    );
    let (zipped, mode) = prepare(std::slice::from_ref(&file), false, true, 1).unwrap();
    assert_eq!(mode, FileDelivery::Zip);
    assert!(zipped.starts_with(b"PK"));
    let empty = dir.sample("empty.bin", b"");
    assert_eq!(prepare(&[empty], false, false, 1), Err(PrepareError::Empty));
    let (data, mode) = prepare(&[file.clone(), file.clone(), pdf], false, false, 1).unwrap();
    assert_eq!(mode, FileDelivery::Zip);
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).unwrap();
    assert_eq!(zip.len(), 3);
    let mut contents = String::new();
    zip.by_name("样本 (2).txt")
        .unwrap()
        .read_to_string(&mut contents)
        .unwrap();
    assert_eq!(contents, "hello");
    let large = dir.sample("size-check.bin", b"");
    fs::OpenOptions::new()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(238663304)
        .unwrap();
    let Payload::Stream {
        file: handle,
        size,
        name,
        bundle: false,
    } = prepare_payload(std::slice::from_ref(&large), true, true, 1, |_, _| Ok(())).unwrap()
    else {
        panic!()
    };
    assert_eq!(name, "size-check.bin");
    assert_eq!(size, 238663304);
    assert!(fs::OpenOptions::new().write(true).open(&large).is_err());
    drop(handle);
    assert!(matches!(
        prepare_payload(
            &[large.clone(), file.clone()],
            false,
            true,
            1,
            |_, _| panic!("must not stage before setup")
        ),
        Err(PrepareError::NeedsShortcut)
    ));
    fs::OpenOptions::new()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(MAX_OUTBOUND_BYTES as u64)
        .unwrap();
    assert!(matches!(
        prepare_payload(&[large], true, true, 1, |_, _| Ok(())),
        Ok(Payload::Stream { .. })
    ));
    for path in [
        r"\\host\file",
        r"C:\test\..\secret",
        r"C:\file:stream",
        r"\\?\C:\path",
        r"relative",
    ] {
        assert!(!normal_path(Path::new(path)));
    }
    assert_eq!(
        prepare(std::slice::from_ref(&dir.0), false, false, 1),
        Err(PrepareError::Directory)
    );
    fs::remove_file(&file).unwrap();
    assert!(matches!(
        prepare(&[file], true, false, 1),
        Err(PrepareError::Io(io::ErrorKind::NotFound, _))
    ));
    let error = PrepareError::from(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private-name.txt",
    ));
    assert!(!format!("{error:?}").contains("private-name"));
}

#[test]
fn trial_streams_originals_with_write_and_delete_protection() {
    let dir = Fixture::new();
    for (name, bytes) in [("行程.PDF", b"%PDF".as_slice()), ("空白.txt", b"")] {
        let path = dir.sample(name, bytes);
        let paths = std::slice::from_ref(&path);
        for zip_single in [false, true] {
            let Payload::Stream {
                mut file,
                name: original,
                size,
                bundle: false,
            } = archive::prepare_with_policy(paths, true, zip_single, true, 1, |_, _| {
                panic!("unexpected ZIP")
            })
            .unwrap()
            else {
                panic!("automatic trial must only download")
            };
            assert_eq!(original, name);
            assert_eq!(size, bytes.len() as u64);
            assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
            assert!(fs::remove_file(&path).is_err());
            let mut content = Vec::new();
            file.read_to_end(&mut content).unwrap();
            assert_eq!(content, bytes);
        }
        // A writer already holding the file must fail the trial, never
        // trigger a second open with relaxed sharing for a clipboard ZIP.
        let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(matches!(
            archive::prepare_with_policy(paths, true, false, true, 1, |_, _| Ok(())),
            Err(PrepareError::Io(..))
        ));
        drop(writer);
        let manual = |zip| archive::prepare_with_policy(paths, false, zip, true, 1, |_, _| Ok(()));
        assert!(matches!(
            manual(true),
            Ok(Payload::Inline(_, FileDelivery::Zip))
        ));
        if bytes.is_empty() {
            assert!(matches!(manual(false), Err(PrepareError::Empty)));
        } else {
            assert!(matches!(
                manual(false),
                Ok(Payload::Inline(_, FileDelivery::Direct(_)))
            ));
        }
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn single_auto_download_boundary_includes_utf8_zip_headers() {
    let dir = Fixture::new();
    let name = "边界.bin";
    let paths = [dir.sample(name, b"")];
    let limit = MAX_OUTBOUND_BYTES as u64;
    let max_inline = limit - (22 + 30 + 46 + 2 * name.len() as u64);
    for len in [max_inline, max_inline + 1] {
        fs::OpenOptions::new()
            .write(true)
            .open(&paths[0])
            .unwrap()
            .set_len(len)
            .unwrap();
        for trial in [false, true] {
            let payload =
                archive::prepare_with_policy(&paths, true, false, trial, 1, |_, _| Ok(())).unwrap();
            if trial || len > max_inline {
                assert!(
                    matches!(payload, Payload::Stream { size, bundle: false, .. } if size == len)
                );
            } else {
                assert!(
                    matches!(payload, Payload::Inline(data, FileDelivery::Shortcut) if data.len() as u64 == limit)
                );
            }
        }
    }
}

#[test]
#[ignore = "requires explicit ICB_FILE_TRIAL and an unlocked paired iPhone; changes the phone clipboard"]
fn paired_file_send() {
    use copiago_core::history::{History, Source, StoredClip};
    use copiago_device::{ConnState, DeviceCommand, DeviceEvent, DeviceRunOptions, run_device};
    use std::{cell::Cell, env, ops::ControlFlow, time::Duration};
    let root = PathBuf::from(env::var_os("ICB_DATA_DIR").unwrap());
    let mode = env::var("ICB_FILE_TRIAL").unwrap();
    let (sample, automatic, zip_single) = match mode.as_str() {
        "shortcut" => ("CopiaGo-自动保存-7312.txt", true, true),
        "manual" => ("CopiaGo-手动粘贴-7311.txt", false, true),
        "yaml" => ("CopiaGo-直发-7411.yaml", false, false),
        "yaml-zip" => ("CopiaGo-直发-7411.yaml", false, true),
        "text" => ("CopiaGo-直发-7412.txt", false, false),
        _ => panic!("choose manual, shortcut, yaml, yaml-zip or text"),
    };
    let dir = Fixture::new();
    let file = dir.sample(sample, b"CopiaGo: 7411\nstatus: ok\n");
    let history = History::new(&dir.0.join("history"));
    history.add_pc_files(&[file]).unwrap();
    let id = history.entries(Source::Pc).unwrap()[0].id;
    let Some(StoredClip::PcFiles(paths)) = history.get(id).unwrap() else {
        panic!()
    };
    let Payload::Inline(bytes, delivery) =
        prepare_payload(&paths, automatic, zip_single, 1, |_, _| Ok(())).unwrap()
    else {
        panic!("use merged_shortcut_on_device for tunnel trials")
    };
    let item = Cell::new(Some(Clip::OutboundFile {
        bytes,
        delivery,
        write: FileWrite::default(),
    }));
    let result = Cell::new(None);
    let options = DeviceRunOptions {
        persist_device_data: false,
        allow_developer_setup: false,
        ..Default::default()
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let worker = run_device(&root, options, &mut rx, (), |event| {
            match event {
                DeviceEvent::Status(ConnState::Connected { wireless }, _) => {
                    if let Some(clip) = item.take() {
                        println!("connected wireless={wireless} delivery={delivery:?}");
                        assert!(tx.try_send(DeviceCommand::Push(clip, Some(1))).is_ok());
                    }
                }
                DeviceEvent::PushResult(Some(1), r) => {
                    result.set(Some(r));
                    return ControlFlow::Break(());
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        tokio::time::timeout(Duration::from_secs(45), worker)
            .await
            .unwrap();
    });
    assert_eq!(result.get(), Some(Ok(())));
}

#[test]
fn small_auto_batches_keep_one_zip_even_with_empty_files() {
    let dir = Fixture::new();
    let first = dir.sample("说明.txt", b"hello");
    let empty = dir.sample("empty.bin", b"");
    for (id, paths, expected) in [
        (11, [first.clone(), empty.clone()], "hello"),
        (12, [dir.sample("blank.txt", b""), empty], ""),
    ] {
        let Payload::Stream {
            file,
            size,
            name,
            bundle: true,
        } = archive::prepare_with_policy(&paths, true, id == 11, id == 12, id, |n, total| {
            assert!(total > 0 && n <= total);
            Ok(())
        })
        .unwrap()
        else {
            panic!("auto-save must download a ZIP even for tiny batches")
        };
        assert!(name.starts_with("CopiaGo-") && name.ends_with(".zip"));
        assert!(size > 0 && size < MAX_OUTBOUND_BYTES as u64);
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 2);
        let mut text = String::new();
        archive
            .by_index(0)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, expected);
        assert_eq!(archive.by_name("empty.bin").unwrap().size(), 0);
        let (_, mode) = prepare(&paths, false, false, id).unwrap();
        assert_eq!(mode, FileDelivery::Zip);
    }
    let single = prepare_payload(&[first], true, false, 13, |_, _| Ok(())).unwrap();
    if std::env::var("COPIAGO_SMALL_TUNNEL").as_deref() == Ok("1") {
        assert!(matches!(single, Payload::Stream { bundle: false, .. }));
    } else {
        assert!(matches!(single, Payload::Inline(_, FileDelivery::Shortcut)));
    }
}

#[test]
fn multi_file_zip_crosses_the_inline_boundary_with_headers_and_releases_storage() {
    let dir = Fixture::new();
    let first = dir.sample("a.bin", b"hello");
    let second = dir.sample("b.bin", b"world");
    let paths = [first.clone(), second.clone()];
    // Two stored entries, each with a five-byte name.
    let limit = MAX_OUTBOUND_BYTES as u64;
    let overhead = 22 + 2 * (30 + 46 + 2 * 5);
    let resize = |path: &Path, len| {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(len)
            .unwrap()
    };
    resize(&first, limit / 2);
    resize(&second, limit / 2 - overhead);
    // The boundary matters only for manual paste. Auto-save always keeps the ZIP.
    let (data, delivery) = prepare(&paths, false, false, 2).unwrap();
    assert_eq!(delivery, FileDelivery::Zip);
    assert_eq!(data.len() as u64, limit);
    drop(data);
    assert!(matches!(
        prepare_payload(&paths, true, false, 2, |_, _| Ok(())),
        Ok(Payload::Stream {size, bundle:true, ..}) if size == limit
    ));
    resize(&second, limit / 2 - overhead + 1);
    assert!(matches!(
        prepare_payload(&paths, false, false, 2, |_, _| Ok(())),
        Err(PrepareError::NeedsShortcut)
    ));
    let mut last = 0;
    let Payload::Stream {
        file,
        size,
        name,
        bundle: true,
    } = prepare_payload(&paths, true, false, 3, |done, total| {
        assert!(done >= last && done <= total && done - last <= 256 * 1024);
        last = done;
        Ok(())
    })
    .unwrap()
    else {
        panic!("one byte over should stream")
    };
    assert_eq!(size, limit + 1);
    assert_eq!(last, size - overhead);
    assert!(name.starts_with("CopiaGo-") && name.ends_with(".zip"));
    let temp = std::env::temp_dir().join(format!("copiago-{}-3-{name}.tmp", std::process::id()));
    assert!(temp.exists());
    assert!(fs::File::open(&temp).is_err());
    assert_eq!(file.metadata().unwrap().len(), size);
    let mut file = file;
    use std::io::Seek;
    assert_eq!(file.stream_position().unwrap(), 0);
    let mut zip = zip::ZipArchive::new(file).unwrap();
    assert_eq!(zip.len(), 2);
    for (index, prefix) in [b"hello", b"world"].iter().enumerate() {
        let mut entry = zip.by_index(index).unwrap();
        assert_eq!(
            entry.name(),
            paths[index].file_name().unwrap().to_str().unwrap()
        );
        let mut start = [0; 5];
        entry.read_exact(&mut start).unwrap();
        assert_eq!(&start, *prefix);
        let expected = entry.size() - 5;
        assert_eq!(io::copy(&mut entry, &mut io::sink()).unwrap(), expected);
    }
    drop(zip);
    assert!(!temp.exists());
}

#[test]
fn big_bundle_cancels_and_checks_sources_before_upload() {
    let dir = Fixture::new();
    let large = dir.sample("示例.mp4", b"");
    let second = dir.sample("readme.txt", b"sample");
    fs::OpenOptions::new()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len((MAX_OUTBOUND_BYTES + 1) as u64)
        .unwrap();
    let paths = [large.clone(), second.clone()];
    let prefix = format!("copiago-{}-4444-CopiaGo-", std::process::id());
    let staged = || {
        std::env::temp_dir()
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    };
    let cancelled = prepare_payload(&paths, true, false, 4444, |n, _| {
        if n > 0 {
            assert!(staged());
            return Err(PrepareError::Cancelled);
        }
        Ok(())
    });
    assert!(matches!(cancelled, Err(PrepareError::Cancelled)));
    assert!(!staged());
    let mut checked = false;
    let Payload::Stream {
        file, bundle: true, ..
    } = prepare_payload(
        &[large.clone(), large, second.clone()],
        true,
        true,
        4444,
        |done, _| {
            // During the first entry every source, even an unread sibling, must
            // already deny same-length edits and path replacement.
            if done > 0 && !checked {
                assert!(fs::write(&second, b"edited").is_err());
                assert!(fs::rename(&second, second.with_extension("old")).is_err());
                checked = true;
            }
            Ok(())
        },
    )
    .unwrap()
    else {
        panic!()
    };
    assert!(checked);
    fs::write(&second, b"edited").unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    assert_eq!(
        zip.file_names().collect::<HashSet<_>>(),
        HashSet::from(["示例.mp4", "示例 (2).mp4", "readme.txt"])
    );
    let mut original = String::new();
    zip.by_name("readme.txt")
        .unwrap()
        .read_to_string(&mut original)
        .unwrap();
    assert_eq!(original, "sample");
    drop(zip);
    assert!(!staged());
}

#[test]
fn zip_sources_with_an_open_writer_are_rejected_before_packing() {
    let dir = Fixture::new();
    let a = dir.sample("a.txt", b"hello");
    let b = dir.sample("b.txt", b"world");
    let writer = fs::OpenOptions::new().write(true).open(&b).unwrap();
    for (paths, automatic) in [
        (vec![b.clone()], false),
        (vec![a.clone(), b.clone()], false),
        (vec![a, b], true),
    ] {
        assert!(matches!(
            archive::prepare_with_policy(&paths, automatic, true, true, 4445, |_, _| panic!()),
            Err(PrepareError::Io(..))
        ));
    }
    drop(writer);
}

#[test]
#[ignore = "requires 9 GiB of free space in the Windows temp folder"]
fn zip64_bundle_round_trip() {
    let dir = Fixture::new();
    let large = dir.sample("movie.bin", b"leading");
    let size = (1u64 << 32) + 731;
    fs::OpenOptions::new()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(size)
        .unwrap();
    let note = dir.sample("tail.txt", b"end");
    let Payload::Stream {
        file,
        size: zipped,
        bundle: true,
        ..
    } = prepare_payload(&[large, note], true, true, 9090, |_, _| Ok(())).unwrap()
    else {
        panic!()
    };
    assert!(zipped > size);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let file = runtime.block_on(async {
        let file = tokio::fs::File::from_std(file);
        assert_eq!(file.metadata().await.unwrap().len(), zipped);
        file.into_std().await
    });
    let mut zip = zip::ZipArchive::new(file).unwrap();
    assert_eq!(zip.len(), 2);
    let mut tail = String::new();
    zip.by_name("tail.txt")
        .unwrap()
        .read_to_string(&mut tail)
        .unwrap();
    assert_eq!(tail, "end");
    let mut entry = zip.by_name("movie.bin").unwrap();
    assert_eq!(entry.size(), size);
    assert_eq!(io::copy(&mut entry, &mut io::sink()).unwrap(), size);
}

#[test]
fn zip_first_send_rejects_same_length_edit_with_restored_write_time() {
    let dir = Fixture::new();
    let path = dir.sample("edited.txt", b"original");
    for (mode, paths) in [
        (Mode::Zip, vec![path.clone()]),
        (
            Mode::Shortcut,
            vec![dir.sample("other.txt", b"other"), path.clone()],
        ),
    ] {
        fs::write(&path, b"original").unwrap();
        let request = Request::new(None, paths, mode);
        let run = || archive::prepare(&request, 7, false, || false, |_, _| Ok(()));
        assert!(run().is_ok());
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, b"modified").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(matches!(run(), Err(PrepareError::Changed)));
    }
}

#[test]
fn zip_retry_reopens_the_selection_and_rejects_missing_or_replaced_sources() {
    use copiago_core::i18n::Language;
    let dir = Fixture::new();
    let path = dir.sample("临时.pdf", b"original");
    let request = Request::new(None, vec![path.clone()], Mode::Manual);
    let run = |request: &Request<HistoryRowId>| {
        archive::prepare_payload(request, 7, || false, |_, _| Ok(()))
    };
    assert!(matches!(
        run(&request),
        Ok(Payload::Inline(_, FileDelivery::Direct(_)))
    ));
    let mut task = Task::Active {
        id: 7,
        request,
        phase: (),
    };
    assert!(task.finish(7, Some(Retry::Zip), ()));
    let retry = task.retry(7).unwrap();
    assert!(matches!(
        run(&retry),
        Ok(Payload::Inline(_, FileDelivery::Zip))
    ));
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, b"modified").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(matches!(run(&retry), Err(PrepareError::Changed)));
    fs::rename(&path, dir.0.join("moved.pdf")).unwrap();
    let error = run(&retry).err().unwrap();
    assert!(matches!(
        error,
        PrepareError::Io(io::ErrorKind::NotFound, _)
    ));
    assert!(error.notice().render(Language::ZhCn).contains("重新选择"));
    assert!(error.notice().render(Language::En).contains("Select"));
    fs::write(&path, b"replaced").unwrap();
    assert!(matches!(run(&retry), Err(PrepareError::Changed)));
}

#[test]
fn cancellation_stops_opening_sources_and_reading_inline_payloads() {
    use std::cell::Cell;
    let dir = Fixture::new();
    let first = dir.sample("first.pdf", &vec![0; 1024 * 1024]);
    let request = Request::new(
        None,
        vec![first.clone(), dir.0.join("missing.pdf")],
        Mode::Manual,
    );
    let (tx, rx) = unbounded_channel::<JobMessage>();
    let receiver = Cell::new(Some(rx));
    let cancelled = || {
        let closed = tx.is_closed();
        drop(receiver.take());
        closed
    };
    // The second source must not be opened once the GUI drops its receiver.
    assert!(matches!(
        archive::prepare_payload(&request, 1, cancelled, |_, _| Ok(())),
        Err(PrepareError::Cancelled)
    ));
    for mode in [Mode::Manual, Mode::Zip, Mode::Shortcut] {
        let request = Request::new(None, vec![first.clone()], mode);
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() == 4
        };
        assert!(matches!(
            archive::prepare(&request, 2, false, cancelled, |_, _| Ok(())),
            Err(PrepareError::Cancelled)
        ));
    }
    let trial = Request::new(None, vec![first.clone()], Mode::Shortcut);
    let seen = Cell::new(false);
    assert!(matches!(
        archive::prepare(&trial, 3, true, || seen.replace(true), |_, _| Ok(())),
        Err(PrepareError::Cancelled)
    ));
    fs::File::options()
        .read(true)
        .share_mode(0)
        .open(first)
        .unwrap();
}

#[test]
fn unified_checks_final_names_before_opening_any_file() {
    for name in [
        " leading.txt",
        "x\u{202e}.txt",
        "NUL.txt",
        "COM¹",
        &"x".repeat(256),
    ] {
        let request = Request::new(None, vec!["first.txt".into(), name.into()], Mode::Unified);
        let batch = Host::plan_batch(&request).unwrap();
        assert!(matches!(
            batch::prepare(&request, &batch, || false),
            Err(PrepareError::InvalidShortcutName)
        ));
        assert_eq!(batch.rejected_source(), Some(1));
    }
}

#[test]
fn unified_single_and_history_retry_pin_the_source_and_request_a_fresh_receipt() {
    let dir = Fixture::new();
    for name in ["空.txt", "report.pdf"] {
        let path = dir.sample(
            name,
            if name.ends_with(".pdf") {
                b"sample"
            } else {
                b""
            },
        );
        let row = (name == "report.pdf").then_some(HistoryRowId {
            source: copiago_core::history::Source::Pc,
            id: 7,
        });
        let request = Request::new(row, vec![path.clone()], Mode::Unified);
        let prepare = |r: &Request<HistoryRowId>| {
            let plan = Host::plan_batch(r).unwrap();
            let Payload::Batch(files) = batch::prepare(r, &plan, || false).unwrap() else {
                panic!()
            };
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].size(), fs::metadata(&path).unwrap().len());
            let receipt = files[0].receipt();
            assert!(receipt.requested() && !receipt.is_probe() && !receipt.sent());
            receipt
        };
        let first = prepare(&request);
        first.cancel();
        let mut task = Task::Active {
            id: 1,
            request,
            phase: (),
        };
        assert!(task.finish(1, Some(Retry::Same), ()));
        let retry = task.retry(1).unwrap();
        assert_eq!(retry.mode, Mode::Unified);
        let second = prepare(&retry);
        assert!(second.prevent_final_write());
        fs::write(&path, b"replaced file").unwrap();
        let plan = Host::plan_batch(&retry).unwrap();
        assert!(matches!(
            batch::prepare(&retry, &plan, || false),
            Err(PrepareError::Changed)
        ));
    }
}

#[test]
fn batch_reopens_only_selected_source_and_keeps_the_assigned_name() {
    let dir = Fixture::new();
    let a = dir.sample("例.txt", b"");
    fs::create_dir(dir.0.join("second")).unwrap();
    let b = dir.sample(r"second\例.txt", b"other");
    let paths = [a, b];
    let batch =
        Batch::new(crate::file_task::batch_names(&paths, Mode::Shortcut, true, true).unwrap())
            .unwrap();
    let request = Request::new(None, paths.to_vec(), Mode::Shortcut);
    let Payload::Batch(files) = batch::prepare(&request, &batch, || false).unwrap() else {
        panic!()
    };
    assert_eq!(files.len(), 2);
    assert!(fs::write(&paths[0], b"changed").is_err());
    drop(files);
    batch.cancel();
    fs::remove_file(&paths[0]).unwrap();
    let single = batch.retry(1).unwrap();
    assert_eq!(single.results().nth(1).unwrap().0, "例 (2).txt");
    assert!(
        matches!(batch::prepare(&request, &single, || false), Ok(Payload::Batch(files)) if files.len() == 1)
    );
    let missing = batch.retry(0).unwrap();
    assert!(matches!(
        batch::prepare(&request, &missing, || false),
        Err(PrepareError::Io(io::ErrorKind::NotFound, _))
    ));
    assert_eq!(missing.results().next().unwrap().1, ItemResult::Failed);
    let modified = fs::metadata(&paths[1]).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&paths[1], b"alter").unwrap();
    fs::File::options()
        .write(true)
        .open(&paths[1])
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(matches!(
        batch::prepare(&request, &single, || false),
        Err(PrepareError::Changed)
    ));
}

#[test]
fn open_file_keeps_original_card_paths_independent_of_retry_and_zip_status() {
    use copiago_core::i18n::Language;
    let dir = Fixture::new();
    let paths = vec![
        dir.sample("first.txt", b"1"),
        dir.sample("second.txt", b"2"),
    ];
    let mut sender = FileSender::new(WindowWaker::default());
    let mut request = Request::new(None, paths.clone(), Mode::Unified);
    let batch = Batch::new(vec!["first.txt".into(), "renamed.txt".into()]).unwrap();
    sender
        .track
        .start(1, &request, Some(&batch), None, Language::ZhCn);
    std::sync::Arc::make_mut(&mut request.paths)[0].clear();
    sender
        .track
        .start(2, &request, Some(&batch), Some(1), Language::ZhCn);
    let card = sender.refresh_card(false).unwrap();
    for (row, expected) in card.rows.iter().zip(&paths) {
        row.local_file
            .as_ref()
            .unwrap()
            .with_path(|p| assert_eq!(p, expected))
            .unwrap();
    }
    let bundle = Request::new(None, paths.clone(), Mode::Shortcut);
    sender.track.start(3, &bundle, None, None, Language::ZhCn);
    assert!(
        sender.refresh_card(false).unwrap().rows[0]
            .local_file
            .is_none()
    );
    let single = Request::new(None, vec![paths[1].clone()], Mode::Manual);
    sender.track.start(4, &single, None, None, Language::ZhCn);
    sender.refresh_card(false).unwrap().rows[0]
        .local_file
        .as_ref()
        .unwrap()
        .with_path(|p| assert_eq!(p, paths[1]))
        .unwrap();
}

#[test]
fn manual_delivery_offers_zip_even_after_the_clipboard_changes() {
    use copiago_core::i18n::Language;
    use copiago_ui::stream::batch::RowState;
    let mut sender = FileSender::new(WindowWaker::default());
    let request = Request::new(None, vec!["report.txt".into()], Mode::Manual);
    sender.track.start(1, &request, None, None, Language::ZhCn);
    sender.task = Task::Finished {
        id: 1,
        row: None,
        retry: Some((Retry::Zip, request)),
        notice: (
            message!("已写入 iPhone 剪贴板，请在「文件」中粘贴"),
            StatusTone::Success,
        ),
    };
    let first = sender.refresh_card(true).unwrap();
    assert_eq!(first.rows[0].state, RowState::Delivered);
    if let Task::Finished { notice, .. } = &mut sender.task {
        *notice = (message!("iPhone 剪贴板内容已变化"), StatusTone::Muted);
    }
    let updated = sender.refresh_card(true).unwrap();
    assert_eq!(updated.rows[0].state, RowState::Delivered);
    for card in [first, updated] {
        let action = card.row_action(0).expect("Send as ZIP");
        assert!(card.action_enabled(action));
        assert_eq!(action.label().render(Language::ZhCn), "改发 ZIP");
    }
    assert_eq!(sender.task.retry(1).unwrap().mode, Mode::Zip);
}

#[test]
fn saved_zip_keeps_the_instructions_but_a_regular_file_needs_no_note() {
    use copiago_core::i18n::Language;
    use copiago_ui::stream::batch::RowState;
    let mut sender = FileSender::new(WindowWaker::default());
    for bundle in [true, false] {
        let request = Request::new(None, vec!["report.txt".into()], Mode::Shortcut);
        sender.track.start(1, &request, None, None, Language::ZhCn);
        sender.track.received(SaveResult::Saved, bundle);
        let unzip = message!("ZIP 已保存，请在 iPhone 上轻点解压");
        let notice = if bundle {
            unzip.clone()
        } else {
            message!("已保存到 iPhone")
        };
        sender.task = Task::Finished {
            id: 1,
            row: None,
            retry: None,
            notice: (notice, StatusTone::Success),
        };
        let card = sender.refresh_card(true).unwrap();
        assert_eq!(card.rows[0].state, RowState::Saved);
        assert_eq!(card.note, bundle.then_some(unzip));
    }
}

#[test]
fn live_batch_progress_wins_over_the_interruption_result_until_finished() {
    use copiago_core::i18n::Language;
    use copiago_ui::stream::batch::RowState;
    let dir = Fixture::new();
    let request = Request::new(
        None,
        vec![dir.sample("a", b""), dir.sample("b", b"test")],
        Mode::Unified,
    );
    let batch = Batch::new(vec!["a".into(), "b".into()]).unwrap();
    batch::prepare(&request, &batch, || false).unwrap();
    let mut sender = FileSender::new(WindowWaker::default());
    sender
        .track
        .start(1, &request, Some(&batch), None, Language::ZhCn);
    // A zero-byte source with the started marker set but no receipt yet.
    // This is also the snapshot produced by rejecting a source before upload.
    batch.reject(0);
    sender.batch = Some(batch.clone());
    sender.task = Task::Active {
        id: 1,
        request,
        phase: Phase::Upload(ActiveUpload {
            size: 0,
            started: Instant::now(),
            bundle: false,
            receipt: None,
            progress: Some(UploadProgress {
                item: Some(0),
                acknowledged: 0,
                bytes_per_second: 0,
            }),
            cancel: None,
        }),
    };
    let card = sender.refresh_card(true).unwrap();
    assert!(matches!(card.rows[0].state, RowState::Sending { .. }));
    assert_eq!(card.rows[1].state, RowState::Queued);
    assert!(card.row_action(0).is_none());
    batch.cancel();
    let reason = message!("请更新「CopiaGo传文件」，或在设置中选择旧版");
    sender.track.finish_batch(None, Some(reason.clone()), false);
    sender.task.finish(
        1,
        Some(Retry::Item(0)),
        (message!("发送失败"), StatusTone::Warning),
    );
    let finished = sender.refresh_card(true).unwrap();
    assert_eq!(finished.rows[0].state, RowState::Failed);
    assert_eq!(finished.rows[1].state, RowState::NotStarted);
    assert_eq!(finished.note, Some(reason));
    assert!(finished.can_act);
    sender.batch = None;
    assert_eq!(sender.refresh_card(false).unwrap().note, finished.note);
    let retry = sender.task.retry(1).unwrap();
    sender
        .track
        .start(2, &retry, Some(&batch), Some(1), Language::ZhCn);
    assert_eq!(sender.track.batch_reason, None);
}

#[test]
fn empty_tunnel_progress_publishes_a_stage_without_a_percentage() {
    let dir = Fixture::new();
    let path = dir.sample("empty.bin", b"");
    let id = 17;
    let request = Request::new(None, vec![path], Mode::Shortcut);
    let Payload::Stream { size, bundle, .. } =
        archive::prepare(&request, id, true, || false, |_, _| Ok(())).unwrap()
    else {
        panic!("expected an uncompressed stream");
    };
    assert_eq!(size, 0);
    let mut sender = FileSender::new(WindowWaker::default());
    sender.task = Task::Active {
        id,
        request,
        phase: Phase::Upload(ActiveUpload {
            size,
            started: Instant::now(),
            bundle,
            receipt: None,
            progress: None,
            cancel: Some(oneshot::channel().0),
        }),
    };
    sender.update_upload(
        id,
        UploadProgress {
            item: None,
            acknowledged: 0,
            bytes_per_second: 0,
        },
    );
    assert_eq!(
        sender.upload_status(),
        Some((Some(id), message!("正在发送到 iPhone…"), None))
    );
}

#[test]
fn explorer_selection_is_pinned_before_confirmation_including_offline_waits() {
    let fixture = Fixture::new();
    let first = fixture.sample("甲 1.txt", b"one");
    let second = fixture.sample("乙 2.txt", b"second");
    let request = Request::new(None, vec![first.clone(), second.clone()], Mode::Manual);
    assert_eq!(inspect_selection(&request.clone()).unwrap(), 9);
    assert_eq!(request.source_sizes(), Some(vec![3, 6]));
    fs::rename(&second, fixture.0.join("moved")).unwrap();
    fs::write(&second, b"forged").unwrap();
    assert!(inspect_selection(&request).is_err());
    assert!(matches!(
        archive::prepare_payload(&request, 1, || false, |_, _| Ok(())),
        Err(PrepareError::Changed)
    ));
    let partial = Request::new(None, vec![first.clone(), fixture.0.clone()], Mode::Manual);
    assert!(inspect_selection(&partial).is_err());
    assert!(partial.source_sizes().is_none());
    let excess = Request::new(None, vec![first; 129], Mode::Manual);
    assert!(inspect_selection(&excess).is_err());
    assert!(excess.source_sizes().is_none());
}

#[test]
fn clipboard_photos_are_prepared_without_resolving_display_names() {
    let mut request = Request::new(None, vec!["1.png".into(), "2.png".into()], Mode::Unified);
    request.images = Some(
        [
            std::sync::Arc::from(&b"\x89PNG\r\n\x1a\nfirst"[..]),
            std::sync::Arc::from(&b"\x89PNG\r\n\x1a\nsecond"[..]),
        ]
        .into(),
    );
    let files_only = Host::plan_batch(&request).unwrap();
    assert!(matches!(
        batch::prepare(&request, &files_only, || false),
        Err(PrepareError::Unsupported)
    ));
    request.save_photos = true;
    let photos = Host::plan_batch(&request).unwrap();
    let Payload::Batch(entries) = batch::prepare(&request, &photos, || false).unwrap() else {
        panic!("expected memory images")
    };
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.receipt().to_photos()));
    assert_eq!(request.source_sizes().unwrap(), vec![13, 14]);
    let mut task = Task::Active {
        id: 77,
        request: request.clone(),
        phase: (),
    };
    assert!(task.finish(77, Some(Retry::Item(1)), ()));
    let pinned = task.retry(77).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        pinned.images.as_ref().unwrap(),
        request.images.as_ref().unwrap()
    ));
    photos.cancel();
    let single = photos.retry(1).unwrap();
    assert_eq!(single.indices(), 1..2);
    let Payload::Batch(retry) = batch::prepare(&pinned, &single, || false).unwrap() else {
        panic!()
    };
    assert_eq!(retry.len(), 1);
    assert!(retry[0].receipt().to_photos());
    let fallback = photos.retry_as_file(1).unwrap();
    let Payload::Batch(entries) = batch::prepare(&pinned, &fallback, || false).unwrap() else {
        panic!()
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].size(), 14);
    assert!(!entries[0].receipt().to_photos());
    assert!(matches!(
        batch::prepare(&request, &photos, || true),
        Err(PrepareError::Cancelled)
    ));
}

#[test]
fn one_photo_can_retry_as_a_file_only_on_the_original_device_and_source() {
    use copiago_core::i18n::Language;
    let dir = Fixture::new();
    let path = dir.sample("clip.mp4", b"video");
    let mut request = Request::new(None, vec![path.clone()], Mode::Unified);
    request.save_photos = true;
    let album = Host::plan_batch(&request).unwrap();
    batch::prepare(&request, &album, || false).unwrap();
    let mut sender = FileSender::new(WindowWaker::default());
    sender
        .track
        .start(1, &request, Some(&album), None, Language::ZhCn);
    sender.batch = Some(album.clone());
    let prepare = |id, request| Task::Active {
        id,
        request,
        phase: Phase::Preparing(Job {
            start: SendStart::Local,
            started: Instant::now(),
            rx: unbounded_channel().1,
            packing: None,
        }),
    };
    sender.task = prepare(1, request);
    // No download ever started, e.g. a manifest request came from an older V2.
    album.cancel();
    assert!(sender.task.finish(
        1,
        Some(Retry::Item(0)),
        (message!("发送失败"), StatusTone::Warning),
    ));
    let card = sender.refresh_card(true).unwrap();
    assert!(card.can_act && card.offers_file_retry(0));
    assert_eq!(card.rows[0].name, "相册 · clip.mp4");
    assert!(!sender.refresh_card(false).unwrap().can_act);
    let retry = sender.task.retry(1).unwrap();
    let fallback = album.retry_as_file(0).unwrap();
    sender
        .track
        .start(2, &retry, Some(&fallback), Some(1), Language::ZhCn);
    sender.task = prepare(2, retry.clone());
    sender.batch = Some(fallback.clone());
    let card = sender.refresh_card(false).unwrap();
    assert_eq!(card.id, 1);
    assert!(!card.finished);
    assert_eq!(card.rows[0].name, "文件 · clip.mp4");
    assert!(!card.offers_file_retry(0));
    let Payload::Batch(entries) = batch::prepare(&retry, &fallback, || false).unwrap() else {
        panic!()
    };
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].receipt().to_photos());
    drop(entries);
    fs::rename(&path, dir.0.join("moved.mp4")).unwrap();
    fs::write(path, b"other").unwrap();
    assert!(matches!(
        batch::prepare(&retry, &fallback, || false),
        Err(PrepareError::Changed)
    ));
    fallback.cancel();
    assert!(sender.task.finish(
        2,
        Some(Retry::Item(0)),
        (message!("发送失败"), StatusTone::Warning),
    ));
    sender.switch_target(42);
    assert!(sender.task.retry(2).is_none() && sender.batch.is_none());
}

#[test]
fn disconnect_during_packaging_only_retains_the_first_local_send() {
    let dir = Fixture::new();
    let files = Request::new(
        None,
        vec![dir.sample("a.txt", b"a"), dir.sample("b.txt", b"b")],
        Mode::Zip,
    );
    assert_eq!(inspect_selection(&files), Ok(2));
    for start in [SendStart::Local, SendStart::Private, SendStart::Retry(9)] {
        let mut sender = FileSender::new(WindowWaker::default());
        let (tx, rx) = unbounded_channel();
        sender.task = Task::Active {
            id: 10,
            request: files.clone(),
            phase: Phase::Preparing(Job {
                start,
                started: Instant::now(),
                rx,
                packing: Some((1, 2)),
            }),
        };
        assert!(sender.disconnected().is_none());
        if start == SendStart::Local {
            assert!(tx.is_closed());
            assert!(matches!(sender.task, Task::Idle));
            assert_eq!(sender.interrupted.as_ref().unwrap().paths, files.paths);
            assert!(sender.preparing());
            sender.switch_target(1);
            assert!(sender.interrupted.is_none());
        } else {
            assert!(!tx.is_closed());
            assert!(sender.interrupted.is_none());
        }
    }
}

#[test]
fn qr_selection_keeps_original_stamps_and_rechecks_the_entire_batch() {
    let dir = Fixture::new();
    let one = dir.sample("空文件.txt", b"");
    let two = dir.sample("copy.txt", b"second");
    let request = Request::new(None, vec![one, two.clone()], Mode::Shortcut);
    assert_eq!(inspect_selection(&request), Ok(6));
    fs::rename(&two, dir.0.join("old.txt")).unwrap();
    fs::write(&two, b"edited").unwrap();
    assert_eq!(
        inspect_selection(&request),
        Err(PrepareError::Changed.notice())
    );
    assert!(matches!(
        archive::prepare(&request, u64::MAX, true, || false, |_, _| Ok(())),
        Err(PrepareError::Changed)
    ));
    let too_many = Request::new(None, vec![two; 129], Mode::Shortcut);
    assert!(inspect_selection(&too_many).is_err());
}

#[test]
fn mixed_history_album_send_has_a_revision_bound_card_before_any_retry() {
    use copiago_core::{history::Source, i18n::Language};
    let mut sender = FileSender::new(WindowWaker::default());
    let row = HistoryRowId {
        source: Source::Pc,
        id: 31,
    };
    let mut request = Request::new(
        Some(row),
        vec!["pic.jpg".into(), "doc.pdf".into()],
        Mode::Unified,
    );
    request.save_photos = true;
    let batch = Host::plan_batch(&request).unwrap();
    sender.track.history_revision = Some(7);
    sender
        .track
        .start(10, &request, Some(&batch), None, Language::ZhCn);
    let card = sender.refresh_card(false).unwrap();
    assert_eq!(card.origin, Some((row, 7)));
    assert_eq!(card.rows.len(), 2);
    assert!(card.rows[0].photos && !card.rows[1].photos);
    assert!(card.rows.iter().all(|r| r.local_file.is_none()));
}
