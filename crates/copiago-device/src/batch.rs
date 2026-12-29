//! One Shortcuts launch per explicit selection. All capabilities live on the
//! paired adapter and are dropped together if the upload lane disappears.
use crate::{
    UploadError as Error, UploadProgress,
    download::{Transfer, escape, event, validate_request, write_block},
    receipt::{Endpoint, SaveReceipt, SaveResult},
};
#[cfg(windows)]
use idevice::tcp as jktcp;
use jktcp::handle::{AckThreshold, AdapterHandle, IncomingStream, StreamHandle};
use std::{
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::time::{Instant, timeout};

const PERMISSION: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemResult {
    Saved,
    /// Transfer or preparation failed before the last block left the PC.
    Failed,
    /// A negative save receipt, not an inference from a download error.
    SaveFailed,
    /// The last block may have arrived but its ACK was lost.
    Unconfirmed,
    /// Transport confirmed the entire response; no definitive save receipt.
    SaveUnconfirmed,
    Pending,
}

#[derive(Clone)]
struct Item {
    name: String,
    previous: ItemResult,
    started: Arc<OnceLock<u64>>,
    receipt: SaveReceipt,
    /// True only when the user redirected this Photos item to Files. Retain
    /// that decision if the new attempt itself needs to be retried.
    previous_photo: Option<ItemResult>,
    frozen: Arc<OnceLock<ItemResult>>,
}

impl Item {
    fn new(name: String, previous: ItemResult) -> Self {
        Self {
            name,
            previous,
            started: Arc::default(),
            receipt: SaveReceipt::new(false),
            previous_photo: None,
            frozen: Arc::default(),
        }
    }

    fn result(&self) -> ItemResult {
        if let Some(&result) = self.frozen.get() {
            return result;
        }
        match self.receipt.result() {
            Some(SaveResult::Saved) => ItemResult::Saved,
            // A failed retry cannot disprove a previous save whose report was lost.
            _ if self.previous == ItemResult::SaveUnconfirmed => self.previous,
            Some(SaveResult::Unconfirmed) => ItemResult::SaveUnconfirmed,
            _ if self.previous == ItemResult::Unconfirmed => self.previous,
            Some(SaveResult::Failed) => ItemResult::SaveFailed,
            None if self.receipt.may_have_arrived() => ItemResult::Unconfirmed,
            None if self.started.get().is_some() => ItemResult::Failed,
            None => self.previous,
        }
    }
}

/// Path-free snapshot shared with the UI. Each attempt has fresh receipt state.
/// Dropping a worker or losing a progress event cannot erase completed saves.
#[derive(Clone)]
pub struct Batch {
    items: Vec<Item>,
    only: Option<usize>,
}

impl Batch {
    pub fn new(names: Vec<String>) -> Option<Self> {
        (1..=128).contains(&names.len()).then(|| Self {
            items: names
                .into_iter()
                .map(|n| Item::new(n, ItemResult::Pending))
                .collect(),
            only: None,
        })
    }

    /// Only the initial manifest request can identify the running shortcut.
    /// No request and a valid request with no revision are distinct.
    pub fn observed_revision(&self) -> Option<Option<[u32; 3]>> {
        self.items
            .get(self.indices().start)?
            .receipt
            .observed_revision()
    }

    /// Decide the destination once for each manifest entry and preserve it
    /// across normal retries. The phone must still prove support on every request.
    pub fn with_photos(mut self) -> Self {
        for item in &mut self.items {
            if is_media(&item.name) {
                item.receipt = SaveReceipt::photos();
            }
        }
        self
    }

    pub fn to_photos(&self, index: usize) -> bool {
        self.items
            .get(index)
            .is_some_and(|item| item.receipt.to_photos())
    }

    pub fn results(&self) -> impl ExactSizeIterator<Item = (&str, ItemResult)> {
        self.items
            .iter()
            .map(|item| (item.name.as_str(), item.result()))
    }

    /// Transport confirmation and receipt for the last file in this run only.
    /// On a one-item retry, `results` may still be uncertain about an earlier save.
    pub fn final_download_result(&self) -> Option<SaveResult> {
        let last = self.indices().next_back()?;
        self.items[last].receipt.result()
    }

    /// Keep a failed retry selected so its error appears beside the right name.
    pub fn retry_selection(&self) -> Option<usize> {
        self.only
            .filter(|&i| self.items[i].result() != ItemResult::Saved)
            .or_else(|| {
                self.results()
                    .position(|(_, s)| matches!(s, ItemResult::Failed | ItemResult::SaveFailed))
            })
            .or_else(|| self.results().position(|(_, s)| s != ItemResult::Saved))
    }

    /// Wrap only among items without a confirmed save.
    pub fn next_retry(&self, index: usize, forward: bool) -> Option<usize> {
        let n = self.items.len();
        (1..n)
            .map(|step| (index + if forward { step } else { n - step }) % n)
            .find(|&i| self.items[i].result() != ItemResult::Saved)
    }

    /// Retain the original item number and collision-free name on a single retry.
    pub fn retry(&self, index: usize) -> Option<Self> {
        let item = self.items.get(index)?;
        let previous = *item.frozen.get()?;
        if previous == ItemResult::Saved {
            return None;
        }
        let mut next = self.clone();
        next.items[index] = Item::new(item.name.clone(), previous);
        next.items[index].previous_photo = item.previous_photo;
        if item.receipt.to_photos() {
            next.items[index].receipt = SaveReceipt::photos();
        }
        next.only = Some(index);
        Some(next)
    }

    /// Explicitly send just this unsaved Photos item to Files. Start with a
    /// fresh Files receipt so an old Photos callback cannot confirm this save.
    pub fn retry_as_file(&self, index: usize) -> Option<Self> {
        if !self.to_photos(index) {
            return None;
        }
        let mut next = self.retry(index)?;
        next.items[index].receipt = SaveReceipt::new(false);
        // A previous uncertain Photos transfer says nothing about this
        // first Files attempt. Keep its warning separate from the new result.
        next.items[index].previous_photo = Some(next.items[index].previous);
        next.items[index].previous = ItemResult::Pending;
        Some(next)
    }

    /// The first destination can remain uncertain even after a successful
    /// explicit retry to Files. Preserve its warning across later retries.
    pub fn has_unconfirmed_photos(&self) -> bool {
        self.items.iter().any(|item| {
            matches!(
                item.previous_photo,
                Some(ItemResult::SaveUnconfirmed | ItemResult::Unconfirmed)
            )
        })
    }

    pub fn indices(&self) -> std::ops::Range<usize> {
        self.only.map_or(0..self.items.len(), |i| i..i + 1)
    }

    pub fn file(&self, index: usize, file: std::fs::File, size: u64) -> Option<BatchFile> {
        if !self.indices().contains(&index) {
            return None;
        }
        let item = self.items.get(index)?;
        if item.frozen.get().is_some() || item.result() == ItemResult::Saved {
            return None;
        }
        Some(BatchFile {
            index,
            item: item.clone(),
            file: Source::Disk(file),
            size,
        })
    }

    /// Keep clipboard PNGs in memory. A display-only name is never opened as a path.
    pub fn png(&self, index: usize, bytes: Arc<[u8]>) -> Option<BatchFile> {
        let item = self.items.get(index)?;
        if !self.indices().contains(&index)
            || !(self.to_photos(index) || item.previous_photo.is_some())
            || item.frozen.get().is_some()
            || item.result() == ItemResult::Saved
            || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return None;
        }
        Some(BatchFile {
            index,
            item: item.clone(),
            size: bytes.len() as u64,
            file: Source::Memory(bytes),
        })
    }

    /// A source rejected during preparation never enters the upload lane.
    pub fn reject(&self, index: usize) {
        let _ = self.items[index].started.set(0);
    }

    /// Before a request is queued, only reject() marks an item as started.
    pub fn rejected_source(&self) -> Option<usize> {
        self.indices()
            .find(|&i| self.items[i].started.get().is_some())
    }

    /// Seal pending reports before the UI publishes a terminal snapshot.
    pub fn cancel(&self) {
        for i in self.indices() {
            let item = &self.items[i];
            item.receipt.cancel();
            let _ = item.frozen.set(item.result());
        }
    }

    pub fn current(&self) -> Option<(usize, u64, bool)> {
        self.indices().rev().find_map(|i| {
            let item = &self.items[i];
            if matches!(
                item.receipt.result(),
                Some(SaveResult::Saved | SaveResult::Failed)
            ) {
                return None;
            }
            item.started
                .get()
                .map(|&size| (i, size, item.receipt.sent()))
        })
    }
}

/// Limit Photos routing to explicitly supported media. Other files keep
/// their original download destination even in a mixed batch.
pub fn is_media(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "heic" | "mov" | "mp4"
    )
}

enum Source {
    Disk(std::fs::File),
    Memory(Arc<[u8]>),
}

pub struct BatchFile {
    index: usize,
    item: Item,
    file: Source,
    size: u64,
}

impl BatchFile {
    #[cfg(windows)]
    pub fn receipt(&self) -> SaveReceipt {
        self.item.receipt.clone()
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

struct Entry {
    file: BatchFile,
    download: IncomingStream,
    path: String,
    endpoint: Endpoint,
}

/// The shortcut receives just the manifest capability. It never has to pass
/// 128 names or file URLs through the launch URI.
pub(crate) struct Session {
    adapter: AdapterHandle,
    listener: IncomingStream,
    path: String,
    pub(crate) uri: String,
    json: Vec<u8>,
    entries: Vec<Entry>,
}

impl Session {
    pub(crate) async fn reserve(
        adapter: &AdapterHandle,
        files: Vec<BatchFile>,
        unified: bool,
    ) -> Result<Self, Error> {
        let IpAddr::V6(host) = adapter.host_ip() else {
            return Err(Error::Disconnected);
        };
        if !host.is_unique_local() {
            return Err(Error::Disconnected);
        }
        if !(1..=128).contains(&files.len()) {
            return Err(Error::InvalidRequest);
        }
        let listener = adapter
            .listen_once()
            .await
            .map_err(|_| Error::Disconnected)?;
        let prefix = if unified {
            crate::download::MANIFEST_PREFIX
        } else {
            "/"
        };
        let path = format!("{prefix}{}", uuid::Uuid::new_v4().simple());
        let uri = format!(
            "shortcuts://run-shortcut?name={}&input=text&text={}",
            escape(if unified {
                "CopiaGo传文件"
            } else {
                "CopiaGo逐个保存"
            }),
            escape(&format!("http://[{host}]:{}{path}", listener.port()))
        );
        let mut entries = Vec::new();
        let mut items = Vec::new();
        for file in files {
            let download = adapter
                .listen_once()
                .await
                .map_err(|_| Error::Disconnected)?;
            let path = format!("/{}", uuid::Uuid::new_v4().simple());
            let bytes = crate::download::response_bytes(&file.item.name, file.size)?;
            let endpoint = Endpoint::reserve(adapter, file.item.receipt.clone(), &download, bytes)
                .await
                .map_err(|_| Error::Disconnected)?;
            items.push(serde_json::json!({
                "destination": if file.item.receipt.to_photos() { "photos" } else { "files" },
                "id": file.index + 1, "name": file.item.name, "size": file.size,
                "download": format!("http://[{host}]:{}{path}", download.port()),
                "receipt": endpoint.url(host)
            }));
            entries.push(Entry {
                file,
                download,
                path,
                endpoint,
            });
        }
        let json = serde_json::json!({"items": items}).to_string().into_bytes();
        Ok(Self {
            adapter: adapter.clone(),
            listener,
            path,
            uri,
            json,
            entries,
        })
    }

    pub(crate) async fn run(
        self,
        id: u64,
        progress: &mut dyn FnMut(UploadProgress),
    ) -> Result<(), Error> {
        let start = Instant::now();
        let count = self.entries.len();
        let failed = |step: &str, error: &Error| {
            event(format_args!(
                "event=file_batch id={id} stage=manifest step={step} result={error:?} duration_ms={}",
                start.elapsed().as_millis()
            ));
        };
        let (mut stream, mut acks, revision) =
            accept_request(&self.adapter, self.listener, &self.path, None)
                .await
                .inspect_err(|e| failed("request", e))?;
        if self.path.starts_with(crate::download::MANIFEST_PREFIX) {
            self.entries[0].file.item.receipt.observe_revision(revision);
        }
        // Older V2 shortcuts save every item into Files. Withhold the whole
        // manifest before disclosing any download URL, even for a mixed batch.
        if self.entries.iter().any(|e| e.file.item.receipt.to_photos())
            && revision < Some([1, 2, 0])
        {
            return Err(Error::PhotosUnavailable);
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            self.json.len()
        );
        write_block(&mut stream, header.as_bytes(), None)
            .await
            .inspect_err(|e| failed("header", e))?;
        write_block(&mut stream, &self.json, None)
            .await
            .inspect_err(|e| failed("body", e))?;
        let sent = (header.len() + self.json.len()) as u64;
        timeout(Duration::from_secs(30), acks.wait_for(|n| *n >= sent))
            .await
            .map_or(Err(Error::Stalled), |result| {
                result.map_err(|_| Error::Disconnected)
            })
            .inspect_err(|e| failed("ack", e))?;
        drop(stream);
        event(format_args!(
            "event=file_batch id={id} stage=manifest count={count} duration_ms={}",
            start.elapsed().as_millis()
        ));
        for Entry {
            file,
            download,
            path,
            endpoint,
        } in self.entries
        {
            let BatchFile {
                index,
                item,
                file,
                size,
            } = file;
            if item.frozen.get().is_some() {
                return Err(Error::Cancelled);
            }
            let item_start = Instant::now();
            let mut report = |mut update: UploadProgress| {
                update.item = Some(index);
                progress(update);
            };
            let mut transfer = Transfer::new(id, size, &mut report);
            transfer.item = Some(index + 1);
            transfer.receipt = Some(item.receipt.clone());
            transfer.step = "await_download";
            let threshold = endpoint.download_threshold();
            let result = endpoint
                .run(async {
                    let (mut stream, acks, _) =
                        accept_request(&self.adapter, download, &path, Some(&threshold))
                            .await
                            .map_err(|error| match error {
                                Error::AuthorizationTimeout => Error::DownloadTimeout,
                                other => other,
                            })?;
                    if item.frozen.get().is_some() {
                        return Err(Error::Cancelled);
                    }
                    item.started.set(size).map_err(|_| Error::InvalidRequest)?;
                    item.receipt.started();
                    transfer.notify_item_change(0);
                    transfer.step = "source_metadata";
                    let mut source: Box<dyn tokio::io::AsyncRead + Send + Unpin> = match file {
                        Source::Disk(file) => {
                            let file = tokio::fs::File::from_std(file);
                            if file.metadata().await.map_err(|_| Error::Read)?.len() != size {
                                return Err(Error::Read);
                            }
                            Box::new(file)
                        }
                        Source::Memory(bytes) => Box::new(std::io::Cursor::new(bytes)),
                    };
                    if item.frozen.get().is_some() {
                        return Err(Error::Cancelled);
                    }
                    transfer.log("request_valid");
                    transfer
                        .send(&mut stream, &mut source, &item.name, acks)
                        .await?;
                    transfer.step = "await_receipt";
                    Ok(())
                })
                .await;
            transfer.outcome = Some(result);
            if result.is_ok() {
                transfer.notify_item_change(size);
            }
            if crate::download::verbose()
                || result.is_err()
                || item.result() != ItemResult::Saved
                || !item.receipt.response_confirmed()
            {
                event(format_args!(
                    "event=file_batch id={id} stage=item item={} count={count} duration_ms={} transport_result={result:?} save={:?}",
                    index + 1,
                    item_start.elapsed().as_millis(),
                    item.result()
                ));
            }
            result?;
            // Do not continue a script whose receipt exchange failed. Explicit
            // failed reports, like saved reports, do allow the next download.
            if matches!(
                item.result(),
                ItemResult::Unconfirmed | ItemResult::SaveUnconfirmed
            ) || !item.receipt.response_confirmed()
            {
                break;
            }
        }
        Ok(())
    }
}

// A cancelled shortcut may still have an old URL for a recycled port. Do not
// count a start or consume a capability before validating the current path.
async fn accept_request(
    adapter: &AdapterHandle,
    mut listener: IncomingStream,
    path: &str,
    threshold: Option<&AckThreshold>,
) -> Result<
    (
        StreamHandle,
        tokio::sync::watch::Receiver<u64>,
        Option<[u32; 3]>,
    ),
    Error,
> {
    let port = listener.port();
    let deadline = Instant::now() + PERMISSION;
    tokio::time::timeout_at(deadline, async {
        loop {
            match listener.accept().await {
                Ok((mut stream, acks)) => {
                    let header_deadline = deadline.min(Instant::now() + Duration::from_secs(8));
                    let result = tokio::time::timeout_at(
                        header_deadline,
                        validate_request(&mut stream, path),
                    )
                    .await;
                    if matches!(result, Ok(Err(Error::ShortcutVersion))) {
                        return Err(Error::ShortcutVersion);
                    }
                    if let Ok(Ok(revision)) = result
                        && Instant::now() < header_deadline
                    {
                        return Ok((stream, acks, revision));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof
                    ) => {}
                Err(_) => return Err(Error::Disconnected),
            }
            if Instant::now() >= deadline {
                return Err(Error::AuthorizationTimeout);
            }
            listener = match threshold {
                Some(required) => adapter.relisten_unanswered(port, required).await,
                None => adapter.relisten_once(port).await,
            }
            .map_err(|_| Error::Disconnected)?;
        }
    })
    .await
    .map_err(|_| Error::AuthorizationTimeout)?
}

#[cfg(test)]
mod tests;
