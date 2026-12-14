use super::*;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "copiago-send-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn sample(&self, name: &str, bytes: &[u8]) -> PathBuf {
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
    assert!(matches!(
        read_local(&file, 4),
        Err(PrepareError::TooLarge { multiple: true, .. })
    ));
    let large = dir.sample("size-check.bin", b"");
    fs::OpenOptions::new()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(238663304)
        .unwrap();
    assert_eq!(
        prepare(&[large], true, true, 1),
        Err(PrepareError::TooLarge {
            bytes: 238663304,
            packed: false,
            multiple: false
        })
    );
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
    let (bytes, delivery) = prepare(&paths, automatic, zip_single, 1).unwrap();
    let item = Cell::new(Some(Clip::OutboundFile { bytes, delivery }));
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
