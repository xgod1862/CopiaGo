use std::{
    fs,
    future::pending,
    io::Read,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, sync::Notify};

use crate::pasteboard::file_transfer::{Method, simulation};

use super::*;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("copiago-file-test-{}-{id}", std::process::id()));
        copiago_core::paths::ensure_data_dir(&path).unwrap();
        Self(path)
    }

    fn is_empty(&self) -> bool {
        self.0.join("received").read_dir().map_or_else(
            |error| error.kind() == io::ErrorKind::NotFound,
            |mut dirs| dirs.next().is_none(),
        )
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn offer(size: u64) -> FileOffer {
    FileOffer {
        name: "test.zip".to_owned(),
        uti: "public.zip-archive".to_owned(),
        size,
        change: None,
        data: None,
    }
}

#[tokio::test]
async fn publishes_the_complete_streamed_file_after_validating_and_syncing() {
    check_streamed_file(300_001).await;
}

#[tokio::test]
#[ignore = "writes and verifies about 4 GiB of synthetic data in the temporary directory"]
async fn streamed_file_accepts_the_exact_file_size_limit() {
    check_streamed_file(MAX_FILE_BYTES).await;
}

async fn check_streamed_file(size: u64) {
    let root = TestRoot::new();
    let mut digest = None;
    let started = Instant::now();
    let received = receive(&root.0, None, offer(size), async |offer, dest| {
        let (bytes, sha) =
            simulation::run(Method::Threshold, offer.size, dest, &mut |_| {}).await?;
        digest = Some(sha);
        Ok(bytes)
    })
    .await
    .unwrap();
    let receive_ms = started.elapsed().as_millis();
    let mut file = File::open(received.path()).unwrap();
    assert_eq!(received.bytes(), size);
    assert_eq!(file.metadata().unwrap().len(), size);
    let mut sha = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let read = file.read(&mut chunk).unwrap();
        if read == 0 {
            break;
        }
        sha.update(&chunk[..read]);
    }
    assert_eq!(<[u8; 32]>::from(sha.finalize()), digest.unwrap());
    println!(
        "bytes={size} receive_ms={receive_ms} total_ms={}",
        started.elapsed().as_millis()
    );
}

#[tokio::test]
async fn blocked_file_types_are_not_reported_as_destination_failures() {
    let root = TestRoot::new();
    let destination = TestRoot::new();
    copiago_core::files::save::check_folder(&root.0, &destination.0).unwrap();
    for name in ["site.uRL", "shortcut.LnK"] {
        let mut file = offer(1);
        file.name = name.to_owned();
        let result = receive(&root.0, Some(&destination.0), file, async |_, _| {
            panic!("must reject before reading")
        })
        .await;
        assert!(matches!(
            result,
            Err(FileTransferError::UnsupportedFileType)
        ));
    }
    assert_eq!(destination.0.read_dir().unwrap().count(), 0);
    for folder in [root.0.as_path(), Path::new(r"\\server\share")] {
        let result = receive(&root.0, Some(folder), offer(1), async |_, _| {
            panic!("must reject before reading")
        })
        .await;
        assert!(matches!(result, Err(FileTransferError::Destination)));
    }
}

#[tokio::test]
async fn selected_folder_streams_without_a_cache_copy_and_cleans_up_failures() {
    let root = TestRoot::new();
    let destination = TestRoot::new();
    let folder = Some(destination.0.as_path());
    let result = receive(&root.0, folder, offer(10), async |_, dest| {
        dest.write_all(b"partial").await.unwrap();
        Err(FileTransferError::OfferExpired)
    })
    .await;
    assert!(matches!(result, Err(FileTransferError::OfferExpired)));
    assert_eq!(destination.0.read_dir().unwrap().count(), 0);
    let started = Notify::new();
    tokio::select! {
        _ = receive(&root.0, folder, offer(10), async |_, dest| {
            dest.write_all(b"partial").await.unwrap();
            started.notify_one();
            pending().await
        }) => panic!("unexpected completion"),
        () = started.notified() => {}
    };
    assert_eq!(destination.0.read_dir().unwrap().count(), 0);
    let size = 32 * 1024 * 1024 + 1;
    let path = destination.0.join("test.zip");
    let mut digest = None;
    let saved = receive(&root.0, folder, offer(size), async |offer, dest| {
        let (bytes, sha) =
            simulation::run(Method::Threshold, offer.size, dest, &mut |_| {}).await?;
        digest = Some(sha);
        assert!(!path.exists());
        Ok(bytes)
    })
    .await
    .unwrap();
    assert!(saved.is_saved());
    assert_eq!(saved.path(), path);
    drop(saved);
    let mut sha = Sha256::new();
    assert_eq!(
        std::io::copy(&mut File::open(path).unwrap(), &mut sha).unwrap(),
        size
    );
    assert_eq!(<[u8; 32]>::from(sha.finalize()), digest.unwrap());
    assert!(root.is_empty());
}

#[tokio::test]
async fn failed_or_cancelled_transfer_never_leaves_a_partial_file() {
    let root = TestRoot::new();
    let result = receive(&root.0, None, offer(10), async |_, dest| {
        dest.write_all(b"partial").await.unwrap();
        Err(FileTransferError::OfferExpired)
    })
    .await;
    assert!(matches!(result, Err(FileTransferError::OfferExpired)));
    assert!(root.is_empty());

    let started = Notify::new();
    tokio::select! {
        result = receive(&root.0, None, offer(10), async |_, dest| {
            dest.write_all(b"partial").await.unwrap();
            started.notify_one();
            pending().await
        }) => panic!("transfer unexpectedly completed with {}", if result.is_ok() { "success" } else { "an error" }),
        () = started.notified() => {}
    };
    assert!(root.is_empty());
}
