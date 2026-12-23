//! Use the displayed file identities for both opening and revealing.
//! Recheck them off the UI thread before asking Explorer for a selection.
use super::Host;
use crate::window::WindowWaker;
use copiago_core::{
    files::local::{LocalFile, PinnedPath},
    i18n::{Message, message},
};
use copiago_ui::history::{FileTarget, HistoryRowId, StatusTone};
use std::{sync::mpsc, thread};

/// Retire an open link only when its original identity failed validation.
#[derive(Debug, PartialEq)]
pub(super) struct ShellNotice(pub Message, pub Option<FileTarget>);

/// A slow Explorer lookup must not prevent opening a different local file.
#[derive(Clone, Copy)]
pub(super) enum ShellAction {
    Reveal,
    Open,
}

pub(super) struct RevealFile {
    wake: WindowWaker,
    pending: [Option<mpsc::Receiver<Option<ShellNotice>>>; 2],
}

impl RevealFile {
    pub(super) fn new(wake: WindowWaker) -> Self {
        Self {
            wake,
            pending: [None, None],
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.iter().any(Option::is_some)
    }

    /// Repeated clicks need feedback in the current viewport. A history tip
    /// can be offscreen and would leave a stale busy status in the tray.
    fn busy_feedback(&self, action: ShellAction) -> Option<Message> {
        self.pending[action as usize]
            .as_ref()
            .map(|_| message!("正在处理上一个文件操作，请稍后重试"))
    }

    /// Drain on each UI tick, including the fallback timer for a lost wakeup.
    pub(super) fn poll(&mut self) -> Option<ShellNotice> {
        for slot in &mut self.pending {
            let Some(rx) = slot else { continue };
            let result = match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => Some(ShellNotice(shell_failed(), None)),
                Ok(notice) => notice,
            };
            *slot = None;
            if result.is_some() {
                return result;
            }
        }
        None
    }
}

impl Host<'_> {
    pub(super) fn run_file_shell(
        &mut self,
        action: ShellAction,
        work: impl FnOnce() -> Option<ShellNotice> + Send + 'static,
    ) {
        if let Some(notice) = self.reveal_file.busy_feedback(action) {
            self.show_feedback(&notice);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let wake = self.reveal_file.wake;
        let worker = thread::Builder::new()
            .name("copiago-file-shell".into())
            .spawn(move || {
                if tx.send(work()).is_ok() {
                    wake.file_answer();
                }
            });
        if worker.is_ok() {
            self.reveal_file.pending[action as usize] = Some(rx);
        } else {
            self.set_status(shell_failed(), StatusTone::Warning);
        }
    }

    pub(super) fn reveal_file(&mut self, row: HistoryRowId) {
        let Some(entry) = self.history_page.entry(row) else {
            return;
        };
        let files = entry.files.iter().map(|item| item.local.clone()).collect();
        self.run_file_shell(ShellAction::Reveal, move || {
            let notice = match select_local_files(files) {
                Err(error) => error,
                Ok(selection) => match copiago_win::dialog::reveal_files(&selection.files) {
                    Err(_) => shell_failed(),
                    Ok(()) if selection.skipped => {
                        message!("仅显示首个可用文件夹中的本机文件，其他文件已跳过")
                    }
                    Ok(()) => return None,
                },
            };
            Some(ShellNotice(notice, None))
        });
    }
}

fn shell_failed() -> Message {
    message!("无法在文件资源管理器中显示文件，请重试")
}

fn unavailable() -> Message {
    message!("找不到原文件或无法访问，请检查文件位置和权限")
}

struct Selection {
    files: Vec<PinnedPath>,
    skipped: bool,
}

// A batch may span many folders. Open just one window and select all
// available siblings of the first usable file, in history order.
fn select_local_files(paths: Vec<Option<LocalFile>>) -> Result<Selection, Message> {
    let total = paths.len();
    let mut files: Vec<PinnedPath> = Vec::new();
    for file in paths.into_iter().flatten() {
        if let Ok(path) = file.pin()
            && files
                .first()
                .is_none_or(|first| first.path().parent() == path.path().parent())
        {
            files.push(path);
        }
    }
    if files.is_empty() {
        return Err(unavailable());
    }
    Ok(Selection {
        skipped: files.len() < total,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use copiago_core::{
        files,
        history::{History, Source},
    };
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    #[test]
    fn repeated_clicks_only_show_feedback_until_the_same_action_finishes() {
        for (busy, available) in [
            (ShellAction::Reveal, ShellAction::Open),
            (ShellAction::Open, ShellAction::Reveal),
        ] {
            let mut task = RevealFile::new(WindowWaker::default());
            let (tx, rx) = mpsc::channel();
            task.pending[busy as usize] = Some(rx);
            for _ in 0..2 {
                assert!(task.busy_feedback(busy).is_some());
                assert!(task.busy_feedback(available).is_none());
            }
            tx.send(None).unwrap();
            assert_eq!(task.poll(), None);
            assert!(task.busy_feedback(busy).is_none());
        }
    }

    #[test]
    fn reveal_file_poll_releases_the_slot_even_without_a_wakeup() {
        let mut task = RevealFile::new(WindowWaker::default());
        let (tx, rx) = mpsc::channel();
        task.pending[ShellAction::Reveal as usize] = Some(rx);
        assert_eq!(task.poll(), None);
        assert!(task.pending());
        // An open result can arrive while Explorer is still waking a drive.
        let (opened, result) = mpsc::channel();
        task.pending[ShellAction::Open as usize] = Some(result);
        opened.send(Some(ShellNotice(unavailable(), None))).unwrap();
        assert_eq!(task.poll(), Some(ShellNotice(unavailable(), None)));
        assert!(task.pending());
        assert!(task.pending[ShellAction::Open as usize].is_none());
        let target = FileTarget::Card { card: 7, index: 0 };
        tx.send(Some(ShellNotice(unavailable(), Some(target))))
            .unwrap();
        assert_eq!(task.poll(), Some(ShellNotice(unavailable(), Some(target))));
        assert!(!task.pending());
        let (tx, rx) = mpsc::channel();
        task.pending[ShellAction::Open as usize] = Some(rx);
        drop(tx);
        assert_eq!(task.poll(), Some(ShellNotice(shell_failed(), None)));
        assert!(!task.pending());
    }

    #[test]
    fn reveal_file_rejects_nonlocal_and_ambiguous_names_before_lookup() {
        for path in [
            r"\\server\share\file.txt",
            r"\\?\UNC\server\share\file.txt",
            r"\\.\PhysicalDrive0",
            r"C:relative.txt",
            r"C:\..\test.txt",
            r"C:\test.txt:stream",
            r"C:\CON.txt",
            r"C:\bad.\file",
            r"C:\foo\*.txt",
            "C:\\file\0.txt",
            "https://example.invalid/",
        ] {
            assert!(LocalFile::capture(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn reveal_file_keeps_each_sibling_pinned_until_shell_selection_finishes() {
        let root =
            std::env::temp_dir().join(format!("copiago-reveal-guard-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let paths = [root.join("first.txt"), root.join("last.txt")];
        let files = paths
            .iter()
            .map(|path| {
                fs::write(path, b"original").unwrap();
                LocalFile::capture(path)
            })
            .collect();
        let selection = select_local_files(files).unwrap();
        assert!(!selection.skipped);
        for path in &paths {
            let err = fs::rename(path, path.with_extension("moved")).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
        }
        drop(selection);
        for path in &paths {
            fs::rename(path, path.with_extension("moved")).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reveal_file_uses_stored_paths_and_only_available_siblings() {
        let root =
            std::env::temp_dir().join(format!("copiago-reveal-history-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let other = root.join("其他位置");
        fs::create_dir(&other).unwrap();
        let first = root.join("文件 1.txt");
        let last = root.join(format!("{} 二.txt", "长".repeat(230)));
        let moved = root.join("已移走.txt");
        let elsewhere = other.join("文件 1.txt");
        for path in [&first, &last, &elsewhere] {
            fs::write(path, []).unwrap();
        }
        let history = History::new(&root);
        history
            .add_pc_files(&[
                PathBuf::from(r"\\server\share\test"),
                moved.clone(),
                first.clone(),
                elsewhere,
                last.clone(),
            ])
            .unwrap();
        let read = |source| {
            history
                .entries(source)
                .unwrap()
                .remove(0)
                .files
                .into_iter()
                .map(|f| f.local)
                .collect::<Vec<_>>()
        };
        let stored = read(Source::Pc);
        let selection = select_local_files(stored.clone()).unwrap();
        assert!(selection.skipped);
        assert_eq!(
            selection
                .files
                .iter()
                .map(PinnedPath::path)
                .collect::<Vec<_>>(),
            [&first, &last]
        );
        drop(selection);
        assert!(
            !select_local_files(vec![stored[2].clone(), stored[4].clone()])
                .unwrap()
                .skipped
        );
        fs::rename(&first, &moved).unwrap();
        fs::write(&first, b"replacement").unwrap();
        assert!(matches!(select_local_files(vec![stored[2].clone()]),Err(m) if m == unavailable()));
        assert!(LocalFile::capture(&other).is_none());
        let received = files::restore_received(&root, "小文件.txt", b"x").unwrap();
        history
            .add_received("小文件.txt".into(), &received)
            .unwrap();
        let phone = select_local_files(read(Source::Phone)).unwrap();
        assert_eq!(phone.files.len(), 1);
        assert_eq!(phone.files[0].path(), received.path());
        drop(phone);
        drop(received);
        fs::remove_dir_all(root).unwrap();
    }
}
