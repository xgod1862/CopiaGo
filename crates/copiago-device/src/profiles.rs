//! Stable local identities for the desktop. Serial numbers stay in the pairing
//! directory. A worker may only use a record explicitly linked to its own key.
use crate::wifi::{PairedDevice, WifiProbeError, paired_devices};
use copiago_core::{
    DeviceInfo, atomic,
    paths::{DEVICE_DATA_DIR, ensure_data_dir},
    settings::{Settings, SettingsChange},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn new_phone_key() -> i64 {
    ((Uuid::new_v4().as_u128() >> 65) as i64).max(1)
}

pub fn phone_dir(root: &Path, key: i64) -> PathBuf {
    root.join(DEVICE_DATA_DIR).join(format!("phone-{key:016x}"))
}

fn read_key(phone: &PairedDevice) -> io::Result<Option<i64>> {
    match fs::read(phone.path.with_extension("slot")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(bytes) => {
            let value =
                i64::from_le_bytes(bytes.try_into().map_err(|_| io::ErrorKind::InvalidData)?);
            if value <= 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(Some(value))
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn enroll(path: &Path, key: i64) -> io::Result<()> {
    atomic::write(&path.with_extension("slot"), &key.to_le_bytes())
}

/// Upgrade an unambiguous legacy installation once. Multiple unlabelled
/// records require a USB confirmation before any can receive new content.
pub fn phone_keys(root: &Path) -> io::Result<Vec<i64>> {
    let records = paired_devices(root).map_err(|_| io::ErrorKind::InvalidData)?;
    let folder = root.join(DEVICE_DATA_DIR);
    let marker = folder.join("profiles-v1");
    if !marker.try_exists()? {
        ensure_data_dir(&folder)?;
        if let [phone] = records.as_slice()
            && matches!(read_key(phone), Ok(None))
        {
            let key = new_phone_key();
            let profile = phone_dir(root, key);
            DeviceInfo::load(root).save(&profile)?;
            let settings = Settings::load(root);
            if settings.file_shortcut {
                Settings::update(
                    &profile,
                    if settings.unified_file_shortcut {
                        SettingsChange::ConfirmUnifiedShortcut
                    } else {
                        SettingsChange::FileShortcut(true)
                    },
                )?;
            }
            enroll(&phone.path, key)?;
        }
        atomic::write(&marker, b"1")?;
    }
    let mut keys = Vec::new();
    for phone in records {
        if let Ok(Some(key)) = read_key(&phone)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys.sort_unstable();
    Ok(keys)
}

pub(crate) fn bound(root: &Path, key: i64) -> Result<PairedDevice, WifiProbeError> {
    let mut matched = None;
    for phone in paired_devices(root)? {
        if read_key(&phone).ok().flatten() == Some(key) {
            if matched.is_some() {
                return Err(WifiProbeError::ReadPairingRecord);
            }
            matched = Some(phone);
        }
    }
    matched.ok_or(WifiProbeError::NoPairingRecord)
}

pub(crate) fn enrolled(root: &Path, serial: &str) -> Result<bool, WifiProbeError> {
    for phone in paired_devices(root)? {
        if phone.serial.eq_ignore_ascii_case(serial) {
            return Ok(matches!(read_key(&phone), Ok(Some(_))));
        }
    }
    Ok(false)
}

pub(crate) fn forget(root: &Path, key: i64) -> io::Result<()> {
    let phone = bound(root, key).map_err(|_| io::ErrorKind::NotFound)?;
    crate::wifi::forget_one(root, &phone)?;
    let _ = fs::remove_file(phone.path.with_extension("slot"));
    let _ = DeviceInfo::remove(&phone_dir(root, key));
    let _ = DeviceInfo::remove(root);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_device_old_directory_needs_individual_enrollment() -> io::Result<()> {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = root.join(DEVICE_DATA_DIR);
        fs::create_dir_all(&dir)?;
        let a = dir.join("remote_1111.plist");
        let b = dir.join("remote_2222.plist");
        for path in [&a, &b] {
            fs::write(path, b"fixture")?;
        }
        assert!(phone_keys(&root)?.is_empty());
        enroll(&a, 123)?;
        fs::write(b.with_extension("slot"), b"bad")?;
        assert_eq!(phone_keys(&root)?, [123]);
        assert!(!enrolled(&root, "2222").unwrap());
        forget(&root, 123)?;
        assert!(phone_keys(&root)?.is_empty());
        assert!(b.is_file());
        fs::remove_dir_all(root)
    }
    #[test]
    fn multi_device_bound_records_never_fall_back_or_forget_a_sibling() -> io::Result<()> {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let folder = root.join(DEVICE_DATA_DIR);
        fs::create_dir_all(&folder)?;
        let a = folder.join("remote_aaaa.plist");
        let b = folder.join("remote_bbbb.plist");
        fs::write(&a, b"fixture")?;
        let key = phone_keys(&root)?[0];
        fs::write(&b, b"fixture")?;
        assert_eq!(phone_keys(&root)?, [key]);
        enroll(&b, 123)?;
        assert_eq!(bound(&root, key).unwrap().path, a);
        assert_eq!(bound(&root, 123).unwrap().path, b);
        forget(&root, key)?;
        assert!(bound(&root, key).is_err());
        assert_eq!(phone_keys(&root)?, [123]);
        assert!(b.is_file());
        fs::remove_dir_all(root)
    }
}
