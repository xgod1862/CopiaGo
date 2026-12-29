//! Plan from checked handles before reading. Only inline ZIPs live in memory.
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Seek, os::windows::ffi::OsStrExt, ptr::null_mut};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME, Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE,
    System::SystemInformation::GetLocalTime,
};

struct Entry {
    file: fs::File,
    name: String,
    size: u64,
    modified: u64,
    expected_digest: Option<[u8; 32]>,
}

use crate::file_task::unique_name;

pub(super) fn prepare_payload(
    request: &Request<HistoryRowId>,
    id: u64,
    cancelled: impl Fn() -> bool,
    progress: impl FnMut(u64, u64) -> Result<(), PrepareError>,
) -> Prepared {
    let trial = std::env::var("COPIAGO_SMALL_TUNNEL").as_deref() == Ok("1");
    prepare(request, id, trial, cancelled, progress)
}

#[cfg(test)]
pub(super) fn prepare_with_policy(
    paths: &[PathBuf],
    shortcut: bool,
    zip_single: bool,
    small_tunnel: bool,
    id: u64,
    progress: impl FnMut(u64, u64) -> Result<(), PrepareError>,
) -> Prepared {
    let request = Request::new(None, paths.to_vec(), Mode::new(shortcut, zip_single));
    prepare(&request, id, small_tunnel, || false, progress)
}

pub(super) fn prepare(
    request: &Request<HistoryRowId>,
    id: u64,
    small_tunnel: bool,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(u64, u64) -> Result<(), PrepareError>,
) -> Prepared {
    let paths = &request.paths;
    let shortcut = request.mode == Mode::Shortcut;
    let check = || {
        if cancelled() {
            Err(PrepareError::Cancelled)
        } else {
            Ok(())
        }
    };
    if !(1..=128).contains(&paths.len()) {
        return Err(PrepareError::Unsupported);
    }
    let single = paths.len() == 1;
    let force_stream = single && shortcut && small_tunnel;
    let direct = single && request.mode == Mode::Manual;
    let mut stamps = Vec::with_capacity(paths.len());
    let mut names = HashSet::new();
    let mut entries = Vec::with_capacity(paths.len());
    let mut renamed = 0;
    let mut total = 0u64;
    // Stored ZIP without extras: EOCD + one pair of headers per entry.
    // ZIP64 adds bytes only for archives that already exceed the inline budget.
    let mut overhead = 22u64;
    for (index, path) in paths.iter().enumerate() {
        check()?;
        let base = path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or(PrepareError::Unsupported)?;
        let name = unique_name(base, &mut names);
        if name != base {
            renamed += 1;
        }
        overhead += crate::file_task::zip_entry_overhead(&name);
        let limit = if !single {
            u64::MAX
        } else if direct {
            MAX_OUTBOUND_BYTES as u64
        } else {
            MAX_OUTBOUND_BYTES as u64 - overhead
        };
        // ZIP entries must keep the same write/delete protection as raw
        // downloads, including while earlier entries are being copied. Size
        // and last-write time alone cannot detect every concurrent edit.
        let (file, stamp) = open_local(path, limit, !direct).inspect_err(|err| {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=open item={} small_tunnel={small_tunnel} result={err:?}",
                index + 1
            ));
        })?;
        check()?;
        let size = stamp.size;
        stamps.push(stamp);
        if stamps.len() == paths.len() && !request.verify_sources(std::mem::take(&mut stamps)) {
            return Err(PrepareError::Changed);
        }
        if single && shortcut {
            let route = if size > limit {
                "stream_over_limit"
            } else if force_stream {
                "stream_trial"
            } else {
                "clipboard_zip"
            };
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=route mode={route} input_bytes={size}"
            ));
        }
        if force_stream || size > limit {
            if !shortcut {
                return Err(PrepareError::NeedsShortcut);
            }
            return Ok(Payload::Stream {
                file,
                name,
                size,
                bundle: false,
            });
        }
        total = total.checked_add(size).ok_or(PrepareError::Archive)?;
        entries.push(Entry {
            file,
            name,
            size,
            modified: stamp.modified,
            expected_digest: request.direct_digest.get().copied(),
        });
    }
    check()?;
    if direct {
        if total == 0 {
            return Err(PrepareError::Empty);
        }
        let ext = paths[0]
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let uti = copiago_core::clip::FILE_TYPES
            .iter()
            .find_map(|&(suffix, ty)| ext.eq_ignore_ascii_case(suffix).then_some(ty))
            .unwrap_or("public.data");
        let mut data = Vec::with_capacity(total as usize);
        copy_checked(&mut entries[0], &mut data, &mut vec![0; 256 * 1024], |_| {
            check()
        })?;
        let _ = request.direct_digest.set(Sha256::digest(&data).into());
        return Ok(Payload::Inline(data, FileDelivery::Direct(uti)));
    }
    let predicted = total.checked_add(overhead).ok_or(PrepareError::Archive)?;
    // Shortcuts extracts clipboard ZIPs but saves downloads intact. Always
    // download a multi-selection as one ZIP, independent of the inline limit.
    let stream = !single && shortcut;
    if !shortcut && predicted > MAX_OUTBOUND_BYTES as u64 {
        return Err(PrepareError::NeedsShortcut);
    }
    diagnostic::event(format_args!(
        "event=file_push id={id} stage=archive count={} input_bytes={total} renamed={renamed} stream={stream}",
        entries.len()
    ));
    if !stream {
        let buffer = Cursor::new(Vec::with_capacity(predicted as usize));
        let data = write_zip(buffer, &mut entries, id, |_| check())?.into_inner();
        if data.len() > MAX_OUTBOUND_BYTES {
            return Err(PrepareError::Archive);
        }
        return Ok(Payload::Inline(
            data,
            if shortcut {
                FileDelivery::Shortcut
            } else {
                FileDelivery::Zip
            },
        ));
    }
    // A batch of empty files still has a valid archive, but no bytes to pack.
    if total != 0 {
        progress(0, total)?;
    }
    let name = bundle_name();
    let path = std::env::temp_dir().join(format!("copiago-{}-{id}-{name}.tmp", std::process::id()));
    let started = Instant::now();
    let mut last = started;
    let file = temporary(&path, predicted).inspect_err(|err| {
        diagnostic::event(format_args!(
            "event=file_push id={id} stage=temporary required_bytes={predicted} result={err:?}"
        ));
    })?;
    let mut file = write_zip(file, &mut entries, id, |done| {
        check()?;
        if last.elapsed().as_secs() >= 5 {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=packing bytes={done} total={total} pack_ms={}",
                started.elapsed().as_millis()
            ));
            last = Instant::now();
        }
        progress(done, total)
    })?;
    let size = file.metadata()?.len();
    file.rewind().map_err(|_| PrepareError::Storage)?;
    diagnostic::event(format_args!(
        "event=file_push id={id} stage=packed bytes={size} pack_ms={}",
        started.elapsed().as_millis()
    ));
    Ok(Payload::Stream {
        file,
        name,
        size,
        bundle: true,
    })
}

fn temporary(path: &Path, needed: u64) -> Result<fs::File, PrepareError> {
    check_local_drive(path).map_err(|_| PrepareError::Storage)?;
    let parent = path.parent().ok_or(PrepareError::Storage)?;
    let wide: Vec<u16> = parent.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: The directory is NUL terminated and the single output is writable.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, null_mut(), null_mut()) };
    if ok != 0 && free < needed {
        return Err(PrepareError::NoSpace(needed));
    }

    // Exclusive creation and sharing. Windows removes the staging file when
    // the last handle closes, even if the process exits during packaging.
    fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| PrepareError::Storage)
}

fn bundle_name() -> String {
    let mut time = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
    // SAFETY: GetLocalTime initializes the writable SYSTEMTIME before we read it.
    let time = unsafe {
        GetLocalTime(time.as_mut_ptr());
        time.assume_init()
    };
    format!(
        "CopiaGo-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}.zip",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

fn write_zip<W: Write + Seek>(
    out: W,
    entries: &mut [Entry],
    id: u64,
    mut progress: impl FnMut(u64) -> Result<(), PrepareError>,
) -> Result<W, PrepareError> {
    let mut zip = ZipWriter::new(out);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut buffer = vec![0; 256 * 1024];
    let mut done = 0;
    for (index, entry) in entries.iter_mut().enumerate() {
        zip.start_file(
            &entry.name,
            options.large_file(entry.size >= u32::MAX as u64),
        )
        .map_err(zip_error)?;
        let mut copied = 0;
        copy_checked(entry, &mut zip, &mut buffer, |n| {
            copied = n;
            progress(done + n)
        })
        .inspect_err(|err| {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=pack_item item={} item_bytes={} copied={copied} result={err:?}",
                index + 1, entry.size
            ));
        })?;
        done += entry.size;
    }
    zip.finish().map_err(zip_error)
}

fn zip_error(error: zip::result::ZipError) -> PrepareError {
    match error {
        zip::result::ZipError::Io(_) => PrepareError::Storage,
        _ => PrepareError::Archive,
    }
}

fn copy_checked(
    entry: &mut Entry,
    out: &mut impl Write,
    buf: &mut [u8],
    mut progress: impl FnMut(u64) -> Result<(), PrepareError>,
) -> Result<(), PrepareError> {
    let mut copied = 0;
    let mut digest = entry.expected_digest.map(|_| Sha256::new());
    while copied < entry.size {
        let count = (entry.size - copied).min(buf.len() as u64) as usize;
        let n = entry.file.read(&mut buf[..count])?;
        if n == 0 {
            return Err(PrepareError::Changed);
        }
        out.write_all(&buf[..n])
            .map_err(|_| PrepareError::Storage)?;
        if let Some(hash) = &mut digest {
            hash.update(&buf[..n]);
        }
        copied += n as u64;
        progress(copied)?;
    }
    let after = entry.file.metadata()?;
    if after.len() != entry.size
        || after.last_write_time() != entry.modified
        || digest.map(|hash| <[u8; 32]>::from(hash.finalize())) != entry.expected_digest
    {
        return Err(PrepareError::Changed);
    }
    Ok(())
}
