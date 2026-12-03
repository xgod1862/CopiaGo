use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{MaybeUninit, size_of};
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;

use copiago_core::paths::DEVICE_DATA_DIR;
use idevice::remote_pairing::RpPairingFile;
use uuid::Uuid;
use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileIdInfo,
    GetFileInformationByHandleEx,
};

pub(super) const IDENTITY_FILE: &str = "wireless-host.id";

pub(crate) struct WirelessIdentity {
    _lock: File,
    identifier: String,
}

impl WirelessIdentity {
    /// Used only for a new USB pairing. Reconnects use the ID in the remote record.
    pub(crate) fn acquire(data_root: &Path) -> io::Result<Self> {
        let directory = data_root.join(DEVICE_DATA_DIR);
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(directory.join(IDENTITY_FILE))?;

        // The seed is public. It survives forgetting a phone and is committed before
        // pairing starts. Retry interrupted initialization before using the seed.
        let mut bytes = [0; 16];
        if file.metadata()?.len() == bytes.len() as u64 {
            file.read_exact(&mut bytes)?;
        } else {
            bytes = Uuid::new_v4().into_bytes();
            file.write_all(&bytes)?;
            file.set_len(bytes.len() as u64)?;
        }
        file.sync_all()?;
        let scope = directory_scope(&directory)?;
        let identifier = Uuid::new_v3(&Uuid::from_bytes(bytes), &scope)
            .to_string()
            .to_ascii_uppercase();
        Ok(Self {
            _lock: file,
            identifier,
        })
    }

    pub(crate) fn new_pairing(&self, hostname: &str) -> RpPairingFile {
        let mut pairing = RpPairingFile::generate(hostname);
        pairing.identifier.clone_from(&self.identifier);
        pairing
    }
}

// A copied portable folder carries the seed, but has a different directory ID.
// Restoring the seed file in place must not change the directory's identity.
fn directory_scope(directory: &Path) -> io::Result<Vec<u8>> {
    let handle = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory)?;
    let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: handle remains open, and the output buffer has the requested size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        // SAFETY: the successful FileIdInfo query initialized the entire structure.
        let info = unsafe { info.assume_init() };
        if info.FileId.Identifier != [0; 16] {
            let mut scope = info.VolumeSerialNumber.to_le_bytes().to_vec();
            scope.extend_from_slice(&info.FileId.Identifier);
            return Ok(scope);
        }
    } else {
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(
                ERROR_INVALID_FUNCTION
                    | ERROR_NOT_SUPPORTED
                    | ERROR_INVALID_PARAMETER
                    | ERROR_CALL_NOT_IMPLEMENTED
            )
        ) {
            return Err(error);
        }
    }
    // A provider without file IDs can still distinguish two locations.
    Ok(directory
        .canonicalize()?
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect())
}
