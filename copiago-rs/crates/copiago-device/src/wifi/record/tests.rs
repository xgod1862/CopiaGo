use std::sync::atomic::{AtomicU32, Ordering};

use copiago_core::paths::ensure_data_dir;
use tokio::net::TcpListener;

use super::identity::{IDENTITY_FILE, WirelessIdentity};
use super::*;
use crate::{WifiProbeOptions, probe_wifi};

#[test]
fn fresh_pairing_reuses_its_identity_after_save_failure_and_forget() {
    let fixture = TestRecord::new();
    let hostname = "SampleHost";
    let first_id = {
        let identity = WirelessIdentity::acquire(&fixture.root).unwrap();
        let mut pairing = identity.new_pairing(hostname);
        let id = pairing.identifier.clone();
        assert_ne!(id, host_identifier(hostname));
        assert!(WirelessIdentity::acquire(&fixture.root).is_err());
        pairing.alt_irk = Some(vec![3; 16]);
        // The phone could already have accepted this key when the destination fails.
        fs::create_dir(&fixture.path).unwrap();
        assert!(save_remote_record(&fixture.path, pairing).is_err());
        fs::remove_dir(&fixture.path).unwrap();
        id
    };
    {
        let identity = WirelessIdentity::acquire(&fixture.root).unwrap();
        let mut retry = identity.new_pairing(hostname);
        assert_eq!(retry.identifier(), first_id);
        retry.alt_irk = Some(vec![3; 16]);
        save_remote_record(&fixture.path, retry).unwrap();
        assert!(forget_remote_records(&fixture.root).is_err());
        assert!(fixture.path.is_file());
    }
    assert_eq!(
        RemoteRecord::read(&fixture.path)
            .unwrap()
            .pairing
            .identifier(),
        first_id
    );
    forget_remote_records(&fixture.root).unwrap();
    assert!(!fixture.path.exists());
    // Restore the same seed as a different file in the same directory.
    let seed = fixture.identity_path();
    let backup = seed.with_extension("bak");
    fs::rename(&seed, &backup).unwrap();
    fs::copy(&backup, &seed).unwrap();
    fs::remove_file(backup).unwrap();
    let reopened = WirelessIdentity::acquire(&fixture.root).unwrap();
    assert_eq!(reopened.new_pairing("RenamedPC").identifier(), first_id);
}

#[test]
fn independent_and_copied_data_directories_pair_separately_on_one_pc() {
    let installed = TestRecord::new();
    let portable = TestRecord::new();
    let copied = TestRecord::new();
    let hostname = "SampleHost";
    let installed_id = {
        let identity = WirelessIdentity::acquire(&installed.root).unwrap();
        let mut pairing = identity.new_pairing(hostname);
        let id = pairing.identifier.clone();
        pairing.alt_irk = Some(vec![3; 16]);
        save_remote_record(&installed.path, pairing).unwrap();
        id
    };
    let portable_identity = WirelessIdentity::acquire(&portable.root).unwrap();
    let portable_id = portable_identity.new_pairing(hostname).identifier;
    assert_ne!(installed_id, portable_id);

    fs::copy(installed.identity_path(), copied.identity_path()).unwrap();
    fs::copy(&installed.path, &copied.path).unwrap();
    assert_eq!(
        RemoteRecord::read(&copied.path)
            .unwrap()
            .pairing
            .identifier(),
        installed_id
    );
    forget_remote_records(&copied.root).unwrap();
    let copy_identity = WirelessIdentity::acquire(&copied.root).unwrap();
    let mut new_pairing = copy_identity.new_pairing(hostname);
    assert_ne!(new_pairing.identifier(), installed_id);
    assert_ne!(new_pairing.identifier(), portable_id);
    new_pairing.alt_irk = Some(vec![3; 16]);
    save_remote_record(&copied.path, new_pairing).unwrap();
    assert_eq!(
        RemoteRecord::read(&installed.path)
            .unwrap()
            .pairing
            .identifier(),
        installed_id
    );
}

#[test]
fn identifier_uses_saved_value_then_python_host_id_then_dns_uuid() {
    let mut fields = Dictionary::new();
    let derived = record_identifier(&fields, || Ok("SampleHost".into())).unwrap();
    assert_eq!(
        derived,
        ("E8F86EDB-0DE0-3813-9377-A7E55F2AC177".into(), true)
    );

    fields.insert("host_identifier".into(), "OriginalHostId".into());
    let from_python = record_identifier(&fields, || panic!("host name was queried")).unwrap();
    assert_eq!(from_python, ("OriginalHostId".into(), true));

    fields.insert("identifier".into(), "StoredId".into());
    let stored = record_identifier(&fields, || panic!("host name was queried")).unwrap();
    assert_eq!(stored, ("StoredId".into(), false));
}

#[test]
fn legacy_record_is_sealed_with_all_fields_and_migrates_once() {
    let fixture = TestRecord::new();
    let mut fields = sample_record();
    let legacy_plist = Value::Dictionary(fields.clone());
    let mut initial = Vec::new();
    legacy_plist.to_writer_xml(&mut initial).unwrap();
    fs::write(&fixture.path, &initial).unwrap();

    let mut record = RemoteRecord::read(&fixture.path).unwrap();
    assert_eq!(record.peer_alt_irk(), Some(&[3; 16]));
    assert!(!fixture.identity_path().exists());
    assert_eq!(
        record.persist_identifier(false),
        IdentifierMigration::ReadOnly
    );
    assert_eq!(fs::read(&fixture.path).unwrap(), initial);
    assert_eq!(
        record.persist_identifier(true),
        IdentifierMigration::Written
    );

    let after = fs::read(&fixture.path).unwrap();
    assert!(after.starts_with(dpapi::MAGIC));
    let plaintext = dpapi::unprotect(&after).unwrap();
    let stored = Value::from_reader(Cursor::new(plaintext)).unwrap();
    fields.insert("identifier".into(), "OriginalHostId".into());
    assert!(stored == Value::Dictionary(fields));

    let mut reopened = RemoteRecord::read(&fixture.path).unwrap();
    assert_eq!(reopened.pairing.identifier(), "OriginalHostId");
    assert!(!fixture.identity_path().exists());
    assert_eq!(
        reopened.persist_identifier(true),
        IdentifierMigration::AlreadyPresent
    );
    assert_eq!(fs::read(&fixture.path).unwrap(), after);
}

#[test]
fn automatic_discovery_requires_the_python_peer_irk_field() {
    let fixture = TestRecord::new();
    let mut fields = sample_record();
    fields.remove("peer_alt_irk");
    fixture.write_sealed(fields);

    let record = RemoteRecord::read(&fixture.path).unwrap();
    assert!(record.peer_alt_irk().is_none());
}

#[test]
fn new_usb_record_is_sealed_in_the_format_used_for_automatic_wifi() {
    let fixture = TestRecord::new();
    let signing_key = SigningKey::from_bytes(&[7; 32]);
    let pairing = RpPairingFile {
        e_public_key: signing_key.verifying_key(),
        e_private_key: signing_key,
        identifier: "USBTestHost".into(),
        alt_irk: Some(vec![3; 16]),
    };
    save_remote_record(&fixture.path, pairing).unwrap();
    let sealed = fs::read(&fixture.path).unwrap();
    assert!(sealed.starts_with(dpapi::MAGIC));
    let mut record = RemoteRecord::read(&fixture.path).unwrap();
    assert_eq!(record.peer_alt_irk(), Some(&[3; 16]));
    assert_eq!(record.pairing.identifier(), "USBTestHost");
    assert_eq!(
        record.persist_identifier(false),
        IdentifierMigration::AlreadyPresent
    );
    let fields = record.fields.0.as_dictionary().unwrap();
    assert!(fields.get("remote_unlock_host_key").is_none());
    assert!(fields.get("alt_irk").is_none());
}

#[test]
fn forgetting_removes_all_remote_records_and_cached_info_only() {
    let fixture = TestRecord::new();
    let directory = fixture.path.parent().unwrap();
    let another = directory.join("REMOTE_another.PLIST");
    let other_file = directory.join("00008030-001234567890ABCD.plist");
    let assets = directory.join("Xcode_iOS_DDI_Cryptex");
    fixture.write_sealed(sample_record());
    fs::write(&another, b"invalid remote record").unwrap();
    fs::write(&other_file, b"lockdown test fixture").unwrap();
    fs::create_dir(&assets).unwrap();
    DeviceInfo {
        model: "iPhone".into(),
        ..DeviceInfo::default()
    }
    .save(&fixture.root)
    .unwrap();
    assert!(matches!(
        find_paired_device(&fixture.root),
        Err(WifiProbeError::MultiplePairingRecords)
    ));

    forget_remote_records(&fixture.root).unwrap();
    forget_remote_records(&fixture.root).unwrap();
    assert!(matches!(
        find_paired_device(&fixture.root),
        Err(WifiProbeError::NoPairingRecord)
    ));
    assert!(!fixture.path.exists());
    assert!(!another.exists());
    assert!(!directory.join("device-info.bin").exists());
    assert_eq!(fs::read(&other_file).unwrap(), b"lockdown test fixture");
    assert!(assets.is_dir());
    fs::remove_file(other_file).unwrap();
    fs::remove_dir(assets).unwrap();
}

#[test]
fn refreshed_or_removed_record_is_preserved() {
    let fixture = TestRecord::new();
    fixture.write_sealed(sample_record());
    let mut record = RemoteRecord::read(&fixture.path).unwrap();

    let mut updated = sample_record();
    updated.insert("identifier".into(), "NewId".into());
    fixture.write_sealed(updated);
    let after = fs::read(&fixture.path).unwrap();
    assert_eq!(
        record.persist_identifier(true),
        IdentifierMigration::WriteFailed
    );
    assert_eq!(fs::read(&fixture.path).unwrap(), after);

    fs::remove_file(&fixture.path).unwrap();
    assert_eq!(
        record.persist_identifier(true),
        IdentifierMigration::WriteFailed
    );
    assert!(!fixture.path.exists());
}

#[tokio::test]
async fn failed_pair_verify_leaves_the_record_unchanged() {
    let fixture = TestRecord::new();
    fixture.write_sealed(sample_record());
    let before = fs::read(&fixture.path).unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let phone = tokio::spawn(async move {
        let _ = listener.accept().await.unwrap();
    });

    let result = probe_wifi(
        &fixture.root,
        WifiProbeOptions {
            address: Some(address),
            write_identifier: true,
            ..WifiProbeOptions::default()
        },
    )
    .await;
    assert_eq!(result, Err(WifiProbeError::PairVerify));
    phone.await.unwrap();
    assert_eq!(fs::read(&fixture.path).unwrap(), before);
}

fn sample_record() -> Dictionary {
    let key = SigningKey::from_bytes(&[1; 32]);
    Dictionary::from_iter([
        (
            "public_key",
            Value::Data(key.verifying_key().to_bytes().to_vec()),
        ),
        ("private_key", Value::Data(key.to_bytes().to_vec())),
        ("peer_alt_irk", Value::Data(vec![3; 16])),
        ("alt_irk", Value::Data(vec![4; 16])),
        ("remote_unlock_host_key", Value::Data(vec![5; 16])),
        ("host_identifier", "OriginalHostId".into()),
        ("unknown", Value::Array(vec![true.into(), "extra".into()])),
    ])
}

struct TestRecord {
    root: PathBuf,
    path: PathBuf,
}

impl TestRecord {
    fn identity_path(&self) -> PathBuf {
        self.root.join(DEVICE_DATA_DIR).join(IDENTITY_FILE)
    }

    fn new() -> Self {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("copiago-rp-test-{}-{seq}", std::process::id()));
        let directory = root.join(DEVICE_DATA_DIR);
        ensure_data_dir(&root).unwrap();
        ensure_data_dir(&directory).unwrap();
        Self {
            root,
            path: directory.join("remote_test.plist"),
        }
    }

    fn write_sealed(&self, fields: Dictionary) {
        let mut plaintext = Zeroizing::new(Vec::new());
        Value::Dictionary(fields)
            .to_writer_binary(&mut *plaintext)
            .unwrap();
        fs::write(&self.path, dpapi::protect(&plaintext).unwrap()).unwrap();
    }
}

impl Drop for TestRecord {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.identity_path());
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.root.join(DEVICE_DATA_DIR));
        let _ = fs::remove_dir(&self.root);
    }
}

#[test]
fn rsd_identity_never_exposes_the_udid_and_names_format_differences() {
    const SAVED: &str = "00008030-001234567890ABCD";
    assert_eq!(identity_fields(SAVED, Some(SAVED)), "identity=Same");
    assert_eq!(
        identity_fields(SAVED, Some("00008030-001234567890abcd")),
        "identity=Same"
    );
    assert_eq!(identity_fields(SAVED, None), "identity=Absent");
    assert_eq!(
        identity_fields(SAVED, Some("00008030001234567890ABCD")),
        "identity=SeparatorOnly saved=len25/dash1 reported=len24/dash0"
    );
    let different = identity_fields(SAVED, Some("00008110-000000000000FFFF"));
    assert_eq!(
        different,
        "identity=Different saved=len25/dash1 reported=len25/dash1"
    );
    assert!(!different.contains("0000803"));
}

#[test]
fn several_records_prefer_the_phone_on_usb_then_the_newest() {
    let record = |serial: &str| PairedDevice {
        serial: serial.into(),
        path: PathBuf::from(format!("remote_{serial}.plist")),
    };
    let newest_first = || vec![record("NEW"), record("OLD")];

    let (chosen, reason) = choose_paired_device(newest_first(), &["OLD".into()]).unwrap();
    assert_eq!((chosen.serial.as_str(), reason), ("OLD", "usb"));

    let (chosen, reason) = choose_paired_device(newest_first(), &["IPAD".into()]).unwrap();
    assert_eq!((chosen.serial.as_str(), reason), ("NEW", "newest"));

    let (chosen, reason) = choose_paired_device(newest_first(), &[]).unwrap();
    assert_eq!((chosen.serial.as_str(), reason), ("NEW", "newest"));

    assert!(choose_paired_device(Vec::new(), &[]).is_none());
}

#[test]
fn paired_devices_lists_records_newest_first() {
    let fixture = TestRecord::new();
    let directory = fixture.path.parent().unwrap().to_owned();
    let older = directory.join("remote_OLDER.plist");
    let newer = directory.join("remote_NEWER.plist");
    fs::write(&older, b"older").unwrap();
    fs::write(&newer, b"newer").unwrap();
    let base = std::time::SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&older)
        .unwrap()
        .set_modified(base - std::time::Duration::from_secs(60))
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&newer)
        .unwrap()
        .set_modified(base)
        .unwrap();

    let serials: Vec<_> = paired_devices(&fixture.root)
        .unwrap()
        .into_iter()
        .map(|device| device.serial)
        .collect();
    assert_eq!(serials, ["NEWER", "OLDER"]);
    fs::remove_file(older).unwrap();
    fs::remove_file(newer).unwrap();
}
