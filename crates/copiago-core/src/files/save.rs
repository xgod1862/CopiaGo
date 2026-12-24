//! User-owned receipts are streamed onto the destination volume. Only an
//! exclusive handle to our unpublished file ever has delete disposition.
use super::*;
#[cfg(test)]
mod tests;
use std::{
    env,
    mem::offset_of,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_OFFLINE, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, FileDispositionInfo, FileRenameInfo, GetFinalPathNameByHandleW,
    SetFileInformationByHandle, VOLUME_NAME_GUID,
};

/// Resolve aliases (including short names and substituted drives) before
/// comparing paths. Never allow uninstall, upgrade or cache cleanup to own a
/// receipt. No directory is created, secured, retimed or removed here.
fn resolved(dir: &File) -> io::Result<PathBuf> {
    let mut wide = vec![0u16; 32768];
    // SAFETY: the directory is open and the slice holds the specified WCHAR count.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            dir.as_raw_handle(),
            wide.as_mut_ptr(),
            wide.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    if n >= wide.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let name = String::from_utf16(&wide[..n]).map_err(|_| ErrorKind::InvalidInput)?;
    Ok(PathBuf::from(name.to_lowercase()))
}

fn managed_roots(data_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut roots = vec![data_dir.to_owned()];
    let exe = env::current_exe()?;
    let app = exe.parent().ok_or(ErrorKind::InvalidInput)?;
    roots.extend([
        app.join("data"),
        app.join("_internal"),
        app.join("licenses"),
    ]);
    let local = env::var_os("LOCALAPPDATA")
        .filter(|p| !p.is_empty())
        .ok_or(ErrorKind::NotFound)?;
    let local = PathBuf::from(local);
    for dir in [
        "CopiaGo-Paste",
        "iPhoneClipboardPrototype",
        "iPhoneClipboardPrototype.before-rust-upgrade",
        r"Programs\CopiaGo",
        r"Programs\iPhoneClipboard",
    ] {
        roots.push(local.join(dir));
    }
    Ok(roots)
}

/// Keep plain local ancestors pinned through publication. Recheck the policy
/// on every transfer, not just when the user confirms the folder picker.
fn pin_folder(data_dir: &Path, folder: &Path) -> io::Result<Vec<File>> {
    let invalid = ErrorKind::InvalidInput;
    if !local::local_drive(folder) {
        return Err(invalid.into());
    }
    let mut pins = Vec::new();
    for path in folder.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let pin = File::options()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_TRAVERSE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = pin.metadata()?;
        if !meta.is_dir()
            || is_reparse(&meta)
            || meta.file_attributes() & FILE_ATTRIBUTE_OFFLINE != 0
        {
            return Err(invalid.into());
        }
        pins.push(pin);
    }
    let target = resolved(pins.last().ok_or(invalid)?)?;
    for root in managed_roots(data_dir)? {
        match File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(root)
        {
            Ok(dir) if target.starts_with(resolved(&dir)?) => return Err(invalid.into()),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(pins)
}

/// Check that this is a safe location before opening it in Explorer.
pub fn with_folder<T>(
    data_dir: &Path,
    folder: &Path,
    open: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let _pins = pin_folder(data_dir, folder)?;
    open(folder)
}

/// Check write/delete access with an exclusive, disposable staging file.
pub fn check_folder(data_dir: &Path, folder: &Path) -> io::Result<()> {
    Pending::create(data_dir, folder).map(drop)
}

struct Pending {
    file: File,
    _pins: Vec<File>,
    folder: PathBuf,
}

impl Pending {
    fn create(data_dir: &Path, folder: &Path) -> io::Result<Self> {
        let pins = pin_folder(data_dir, folder)?;
        for _ in 0..1024 {
            let id = NEXT_TRANSFER.fetch_add(1, Ordering::Relaxed);
            let part = folder.join(format!(".copiago-{}-{id}.part", std::process::id()));
            match File::options()
                .create_new(true)
                .write(true)
                .share_mode(0)
                .access_mode(FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE)
                .open(part)
            {
                Ok(file) => {
                    // Even an interrupted process leaves cleanup to Windows. Clear
                    // this only for the final atomic, no-replace rename.
                    disposition(&file, true)?;
                    return Ok(Self {
                        file,
                        _pins: pins,
                        folder: folder.to_owned(),
                    });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn publish(self, name: &str, bytes: u64) -> io::Result<ReceivedFile> {
        unique::publish(name, |leaf| {
            let path = self.folder.join(leaf);
            disposition(&self.file, false)?;
            match rename_exclusive(&self.file, &path) {
                Ok(()) => {
                    // The rename is the commit point. Failure to read metadata
                    // must not turn a completed save into a failed save.
                    let local = local::LocalFile::published(&path, &self.file).ok();
                    Ok(ReceivedFile {
                        path,
                        bytes,
                        storage: Storage::Saved(local),
                    })
                }
                Err(error) => {
                    disposition(&self.file, true)?;
                    // A same-name directory or another in-flight writer may
                    // surface as access denied rather than ERROR_ALREADY_EXISTS.
                    if fs::symlink_metadata(&path).is_ok() {
                        Err(ErrorKind::AlreadyExists.into())
                    } else {
                        Err(error)
                    }
                }
            }
        })
    }
}

fn disposition(file: &File, delete: bool) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO {
        DeleteFile: delete.into(),
    };
    // SAFETY: a live file with DELETE access and a matching fixed-size input.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn rename_exclusive(file: &File, path: &Path) -> io::Result<()> {
    // The folder and leaf were validated as a literal absolute drive path.
    // Use extended syntax only at the Win32 boundary: a collision suffix can
    // push even a short destination past MAX_PATH. Keep normal paths in history.
    let wide: Vec<_> = r"\\?\"
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .collect();
    let bytes = wide.len() * size_of::<u16>();
    // FILE_RENAME_INFO ends in a variable-length WCHAR array. Zeroing the
    // aligned backing storage sets ReplaceIfExists=FALSE and RootDirectory=NULL.
    let len = size_of::<FILE_RENAME_INFO>() + bytes;
    let mut words = vec![0u64; len.div_ceil(size_of::<u64>())];
    let info = words.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the allocation holds the header and all WCHARs (plus a zero).
    // The OS consumes the buffer synchronously and the file is still exclusive.
    unsafe {
        (*info).FileNameLength = bytes as u32;
        let dest = words
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset_of!(FILE_RENAME_INFO, FileName));
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dest.cast(), wide.len());
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            len as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The accepted offer's destination is fixed before the first payload byte.
/// Sync may run on a blocking worker; publishing is separate so cancellation
/// during that wait still discards the incomplete transfer.
pub struct Incoming(Writer);
enum Writer {
    Managed(StagedFile),
    User(Pending, String),
}
pub struct Ready(Destination);
enum Destination {
    Managed(SyncedFile),
    User(Pending, String, u64),
}

/// A rejected name cannot be made safe by choosing a different directory.
#[derive(Debug)]
pub enum IncomingError {
    UnsupportedFileType,
    Destination(io::Error),
}

impl From<IncomingError> for io::Error {
    fn from(error: IncomingError) -> Self {
        match error {
            IncomingError::UnsupportedFileType => ErrorKind::InvalidInput.into(),
            IncomingError::Destination(error) => error,
        }
    }
}

impl Incoming {
    pub fn new(
        data_dir: &Path,
        folder: Option<&Path>,
        name: String,
    ) -> Result<Self, IncomingError> {
        use IncomingError::{Destination, UnsupportedFileType};
        Ok(Self(match folder {
            None => Writer::Managed(StagedFile::new(data_dir, name).map_err(Destination)?),
            Some(folder) => {
                if !local::literal_drive_path(folder) {
                    return Err(Destination(ErrorKind::InvalidInput.into()));
                }
                if safe_name(&name, "bin").as_deref() != Some(&name)
                    || !local::local_syntax(&folder.join(&name))
                {
                    return Err(UnsupportedFileType);
                }
                Writer::User(
                    Pending::create(data_dir, folder).map_err(Destination)?,
                    name,
                )
            }
        }))
    }

    pub fn writer(&mut self) -> &mut File {
        match &mut self.0 {
            Writer::Managed(staged) => staged.writer(),
            Writer::User(pending, _) => &mut pending.file,
        }
    }

    pub fn sync(self, bytes: u64) -> io::Result<Ready> {
        Ok(Ready(match self.0 {
            Writer::Managed(staged) => Destination::Managed(staged.sync(bytes)?),
            Writer::User(pending, name) => {
                if bytes > MAX_FILE_BYTES || pending.file.metadata()?.len() != bytes {
                    return Err(ErrorKind::InvalidData.into());
                }
                pending.file.sync_all()?;
                Destination::User(pending, name, bytes)
            }
        }))
    }
}

impl Ready {
    pub fn publish(self) -> io::Result<ReceivedFile> {
        match self.0 {
            Destination::Managed(synced) => synced.publish(),
            Destination::User(pending, name, bytes) => pending.publish(&name, bytes),
        }
    }
}
