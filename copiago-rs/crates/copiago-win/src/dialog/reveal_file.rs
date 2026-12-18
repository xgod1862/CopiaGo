//! Select files in Explorer without invoking their default verb.

use copiago_core::files::local::PinnedPath;
use std::path::Path;
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, HWND},
        System::Com::CoTaskMemFree,
        UI::Shell::{
            Common::ITEMIDLIST, IShellFolder, SHBindToObject, SHOpenFolderAndSelectItems,
            SHParseDisplayName,
        },
    },
    core::{HSTRING, Result},
};

use super::Apartment;

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: Each successful Shell parse transfers one task-allocated PIDL to us.
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

struct Selection {
    folder: Pidl,
    children: Vec<Pidl>,
}

impl Selection {
    fn parse(directory: &Path, paths: &[&Path]) -> Result<Self> {
        if paths.is_empty() {
            return Err(E_INVALIDARG.into());
        }
        let mut parent = std::ptr::null_mut();
        let folder_name = HSTRING::from(directory.to_str().ok_or(E_INVALIDARG)?);
        // SAFETY: COM is initialized on this thread. The path is NUL-terminated
        // and the output pointer is writable for the duration of the call.
        unsafe { SHParseDisplayName(&folder_name, None, &mut parent, 0, None)? };
        if parent.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let folder = Pidl(parent);
        // SAFETY: The absolute folder PIDL stays alive for the binding.
        let shell: IShellFolder = unsafe { SHBindToObject(None, folder.0, None)? };
        let mut children = Vec::with_capacity(paths.len());
        for path in paths {
            if path.parent() != Some(directory) {
                return Err(E_INVALIDARG.into());
            }
            // Parse the complete UTF-16 leaf relative to the folder, even when
            // the combined path would exceed a fixed MAX_PATH buffer.
            let name = HSTRING::from(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(E_INVALIDARG)?,
            );
            let mut child = std::ptr::null_mut();
            // SAFETY: Both output parameters are writable. The name outlives the call.
            unsafe {
                shell.ParseDisplayName(HWND::default(), None, &name, None, &mut child, &mut 0)?
            };
            if child.is_null() {
                return Err(E_INVALIDARG.into());
            }
            children.push(Pidl(child));
        }
        Ok(Self { folder, children })
    }
}

/// Run on a worker thread with validated local files in a single directory.
pub fn reveal_files(files: &[PinnedPath]) -> Result<()> {
    let _apartment = Apartment::initialize()?;
    let paths: Vec<_> = files.iter().map(PinnedPath::path).collect();
    let directory = paths
        .first()
        .and_then(|path| path.parent())
        .ok_or(E_INVALIDARG)?;
    let selection = Selection::parse(directory, &paths)?;
    let children: Vec<_> = selection
        .children
        .iter()
        .map(|child| child.0.cast_const())
        .collect();
    // SAFETY: The folder and every relative PIDL belong to selection and
    // remain alive through the call. Always pass a nonempty selection.
    unsafe { SHOpenFolderAndSelectItems(selection.folder.0, Some(&children), 0) }
}

#[test]
fn reveal_file_shell_ids_round_trip_long_unicode_names_without_launching_explorer() -> Result<()> {
    use std::fs;
    use windows::Win32::UI::Shell::{
        IShellItem, SHCreateItemWithParent, SIGDN_PARENTRELATIVEPARSING,
    };

    let _apartment = Apartment::initialize()?;
    let directory =
        std::env::temp_dir().join(format!("copiago-reveal-shell-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let paths = [
        directory.join("中文 , & 说明.txt"),
        directory.join(format!("{} 结尾.txt", "长".repeat(230))),
    ];
    for path in &paths {
        fs::write(path, []).unwrap();
    }
    let result = (|| -> Result<Vec<String>> {
        let selection = Selection::parse(&directory, &paths.each_ref().map(|p| p.as_path()))?;
        selection
            .children
            .iter()
            .map(|child| {
                // SAFETY: These are the owned parent and relative child PIDLs
                // that would be passed to Explorer. Only read back the leaf name.
                unsafe {
                    let item: IShellItem =
                        SHCreateItemWithParent(Some(selection.folder.0), None, child.0)?;
                    let name = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?;
                    let text = name.to_string();
                    CoTaskMemFree(Some(name.0.cast()));
                    Ok(text?)
                }
            })
            .collect()
    })();
    for path in &paths {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(directory).unwrap();
    assert_eq!(
        result?,
        paths.map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
    );
    Ok(())
}
