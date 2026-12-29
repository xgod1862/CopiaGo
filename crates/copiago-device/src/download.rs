//! One HTTP response on an already accepted paired tunnel stream.
use crate::receipt::{SaveReceipt, SaveResult};
use UploadError as Error;
#[cfg(windows)]
pub(crate) use copiago_core::diagnostic::{event, verbose};
#[cfg(all(test, not(windows)))]
pub(crate) fn verbose() -> bool {
    false
}
use std::{fmt::Write, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::watch,
    time::{Instant, timeout},
};

// The production log is Win32-only. Native tests capture the same events.
#[cfg(all(test, not(windows)))]
pub(crate) fn event(details: std::fmt::Arguments<'_>) {
    eprintln!("{details}");
}

const BLOCK: usize = 256 * 1024;
const WINDOW: u64 = 2 * 1024 * 1024;
const STALL: Duration = Duration::from_secs(30);
pub(crate) const MANIFEST_PREFIX: &str = "/copiago/v2/";

/// Body bytes only. An empty response emits a single zero-valued stage
/// update. Only the terminal result signals transport completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadProgress {
    /// Zero-based batch item, absent for a single response.
    pub item: Option<usize>,
    pub acknowledged: u64,
    pub bytes_per_second: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadError {
    Busy,
    Disconnected,
    Cancelled,
    Shortcut,
    ShortcutVersion,
    PhotosUnavailable,
    /// No valid initial request arrived (manifest or legacy download).
    AuthorizationTimeout,
    /// The manifest arrived, but the shortcut never requested this file.
    DownloadTimeout,
    InvalidRequest,
    Read,
    Stalled,
}

pub(crate) fn escape(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
}

/// One fresh instance per download, with ACK counters relative to its stream.
pub(crate) struct Transfer<'a> {
    pub(crate) id: u64,
    /// Original one-based batch position, including during a single-item retry.
    pub(crate) item: Option<usize>,
    pub(crate) size: u64,
    started: Instant,
    body_started: Option<Instant>,
    pub(crate) receipt: Option<SaveReceipt>,
    pub(crate) step: &'static str,
    pub(crate) outcome: Option<Result<(), Error>>,
    sent: u64,
    confirmed: u64,
    peak: u64,
    progress: &'a mut dyn FnMut(UploadProgress),
}

impl Transfer<'_> {
    pub(crate) fn new(
        id: u64,
        size: u64,
        progress: &mut dyn FnMut(UploadProgress),
    ) -> Transfer<'_> {
        Transfer {
            id,
            item: None,
            size,
            started: Instant::now(),
            body_started: None,
            receipt: None,
            step: "preflight",
            outcome: None,
            sent: 0,
            confirmed: 0,
            peak: 0,
            progress,
        }
    }

    /// Refresh the tray at batch item boundaries, even without more body data.
    pub(crate) fn notify_item_change(&mut self, acknowledged: u64) {
        (self.progress)(UploadProgress {
            item: None,
            acknowledged,
            bytes_per_second: 0,
        });
    }

    fn item_field(&self) -> String {
        self.item.map_or_else(String::new, |i| format!(" item={i}"))
    }

    pub(crate) fn log(&self, stage: &'static str) {
        if !verbose()
            && matches!(
                stage,
                "request_valid" | "await_header_ack" | "connected" | "start"
            )
        {
            return;
        }
        event(format_args!(
            "event=file_upload id={} stage={stage}{} task_ms={} total={} sent={} acknowledged={} peak_pending={}",
            self.id,
            self.item_field(),
            self.started.elapsed().as_millis(),
            self.size,
            self.sent,
            self.confirmed,
            self.peak
        ));
    }

    fn clean_save_summary(&self) -> Option<String> {
        if self.outcome != Some(Ok(())) {
            return None;
        }
        let receipt = self.receipt.as_ref()?;
        let wait = receipt.clean_save_wait()?;
        let sent = receipt.sent_at()?;
        let stream = self.body_started.map_or(Duration::ZERO, |start| {
            sent.saturating_duration_since(start)
        });
        Some(format!(
            "event=file_upload id={} stage=end transport_result=ok{} task_ms={} stream_ms={} total={} acknowledged={} save=saved receipts=1 receipt_ms={} response=confirmed",
            self.id,
            self.item_field(),
            self.started.elapsed().as_millis(),
            stream.as_millis(),
            self.size,
            self.size,
            wait.as_millis()
        ))
    }

    // Only fixed labels, byte counts and durations. Never format a request or an I/O error.
    fn summary(&self) -> String {
        let outcome = match self.outcome {
            Some(Ok(())) => "ok".to_owned(),
            Some(Err(error)) => format!("{error:?}"),
            None => "session_ended".to_owned(),
        };
        let end = self
            .receipt
            .as_ref()
            .and_then(SaveReceipt::sent_at)
            .unwrap_or_else(Instant::now);
        let save = match self.receipt.as_ref().and_then(SaveReceipt::result) {
            Some(SaveResult::Saved) => "saved",
            Some(SaveResult::Failed) => "failed",
            _ => "unconfirmed",
        };
        let body = self
            .body_started
            .map_or(Duration::ZERO, |start| end.duration_since(start));
        let confirmed = if self.receipt.as_ref().is_some_and(SaveReceipt::sent) {
            self.size
        } else {
            self.confirmed
        };
        let rate = (u128::from(confirmed) * 1_000_000)
            .checked_div(body.as_micros())
            .unwrap_or(0);
        format!(
            "event=file_upload id={} stage=end step={} transport_result={outcome}{} task_ms={} stream_ms={} avg_bytes_per_second={rate} total={} sent={} acknowledged={} peak_pending={} save={save}",
            self.id,
            self.step,
            self.item_field(),
            self.started.elapsed().as_millis(),
            body.as_millis(),
            self.size,
            self.sent.max(confirmed),
            confirmed,
            self.peak
        )
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        if !verbose()
            && let Some(line) = self.clean_save_summary()
        {
            event(format_args!("{line}"));
            return;
        }
        // The connection manager can drop this future before select! returns.
        if let Some(receipt) = &self.receipt
            && receipt.requested()
        {
            event(format_args!(
                "event=file_upload id={} stage=receipt{} {}",
                self.id,
                self.item_field(),
                receipt.summary()
            ));
        }
        event(format_args!("{}", self.summary()));
    }
}

pub(crate) async fn validate_request(
    stream: &mut (impl AsyncRead + Unpin),
    path: &str,
) -> Result<Option<[u32; 3]>, Error> {
    let mut header = [0; 8192];
    let mut n = 0;
    loop {
        let read = stream
            .read(&mut header[n..])
            .await
            .map_err(|_| Error::Disconnected)?;
        if read == 0 {
            return Err(Error::InvalidRequest);
        }
        n += read;
        if header[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = std::str::from_utf8(&header[..n]).map_err(|_| Error::InvalidRequest)?;
    let mut lines = text.split("\r\n");
    if lines.next() != Some(format!("GET {path} HTTP/1.1").as_str()) {
        return Err(Error::InvalidRequest);
    }
    let mut version = None;
    let mut revision = None;
    let mut duplicate = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (key, val) = line.split_once(':').ok_or(Error::InvalidRequest)?;
        if key.eq_ignore_ascii_case("X-CopiaGo-Protocol") && version.replace(val.trim()).is_some() {
            return Err(Error::InvalidRequest);
        }
        // An optional revision can narrow available features but never
        // invalidate the existing file protocol. Ambiguous means unknown.
        if key.eq_ignore_ascii_case("X-CopiaGo-Shortcut-Version") {
            duplicate |= revision.replace(val.trim()).is_some();
        }
        // A partial request can never count as delivery of the whole file.
        if key.trim().eq_ignore_ascii_case("range") && val.trim() != "bytes=0-" {
            return Err(Error::InvalidRequest);
        }
    }
    // The original shortcut saves any GET response as a file. Never send
    // manifest JSON to that client, even if the user selected V2 by mistake.
    if path.starts_with(MANIFEST_PREFIX) && version != Some("2") {
        return Err(Error::ShortcutVersion);
    }
    Ok(if !duplicate && path.starts_with(MANIFEST_PREFIX) {
        revision.and_then(copiago_core::shortcut::version)
    } else {
        None
    })
}

/// The paired receipt is valid only after the peer ACKs this whole response.
pub(crate) fn response_bytes(name: &str, size: u64) -> Result<u64, Error> {
    size.checked_add(response(name, size).len() as u64)
        .ok_or(Error::Read)
}

fn response(name: &str, size: u64) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '/' | '%') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mime = match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("heic") => "image/heic",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    };
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Disposition: attachment; filename=\"{fallback}\"; filename*=UTF-8''{}\r\nContent-Length: {size}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        escape(name)
    )
}

impl Transfer<'_> {
    /// Validate this single-use GET before writing any response bytes. Success
    /// confirms transport only, independently of any later save receipt.
    pub(crate) async fn serve(
        &mut self,
        stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        path: &str,
        file: &mut (impl AsyncRead + Unpin),
        name: &str,
        acks: watch::Receiver<u64>,
    ) -> Result<(), Error> {
        self.step = "request_header";
        timeout(Duration::from_secs(8), validate_request(stream, path))
            .await
            .map_err(|_| Error::InvalidRequest)??;
        self.log("request_valid");
        self.send(stream, file, name, acks).await
    }

    pub(crate) async fn send(
        &mut self,
        stream: &mut (impl AsyncWrite + Unpin),
        file: &mut (impl AsyncRead + Unpin),
        name: &str,
        mut acks: watch::Receiver<u64>,
    ) -> Result<(), Error> {
        let header = response(name, self.size);
        let overhead = header.len() as u64;
        self.step = "response_header";
        write_block(
            stream,
            header.as_bytes(),
            self.receipt.as_ref().filter(|_| self.size == 0),
        )
        .await?;
        (self.progress)(UploadProgress {
            item: None,
            acknowledged: 0,
            bytes_per_second: 0,
        });
        if self.size == 0 {
            // Body counters are already equal. Only a cumulative TCP ACK of
            // the entire response header proves delivery of the empty file.
            self.step = "await_header_ack";
            self.peak = overhead;
            self.log("await_header_ack");
            timeout(STALL, acks.wait_for(|&n| n >= overhead))
                .await
                .map_err(|_| Error::Stalled)?
                .map_err(|_| Error::Disconnected)?;
            if let Some(receipt) = &self.receipt {
                // No body progress event follows an empty response. Wake the
                // tray as soon as it can offer to stop waiting for the receipt.
                receipt.mark_sent();
                self.notify_item_change(0);
            }
            self.step = "header_confirmed";
            return Ok(());
        }
        let mut buffer = vec![0; BLOCK];
        let start = Instant::now();
        self.body_started = Some(start);
        let mut last_log = start;
        let mut last_report = start;
        let mut previous = 0;
        loop {
            let acknowledged = *acks.borrow_and_update();
            self.confirmed = acknowledged.saturating_sub(overhead).min(self.sent);
            if self.confirmed == self.size
                && let Some(receipt) = &self.receipt
            {
                receipt.mark_sent();
            }
            let now = Instant::now();
            if now.duration_since(last_report) >= Duration::from_millis(250)
                || self.confirmed == self.size
            {
                let seconds = now.duration_since(last_report).as_secs_f64().max(0.001);
                let bytes_per_second = ((self.confirmed - previous) as f64 / seconds) as u64;
                (self.progress)(UploadProgress {
                    item: None,
                    acknowledged: self.confirmed,
                    bytes_per_second,
                });
                previous = self.confirmed;
                last_report = now;
            }
            if now.duration_since(last_log) >= Duration::from_secs(if verbose() { 5 } else { 30 })
                || (self.confirmed == self.size && verbose())
            {
                self.log("streaming");
                last_log = now;
            }
            if self.confirmed == self.size {
                self.step = "body_confirmed";
                return Ok(());
            }
            let next = (self.size - self.sent).min(BLOCK as u64);
            let pending = self.sent + overhead - acknowledged.min(self.sent + overhead);
            if next == 0 || pending + next > WINDOW {
                self.step = "await_ack";
                timeout(STALL, acks.changed())
                    .await
                    .map_err(|_| Error::Stalled)?
                    .map_err(|_| Error::Disconnected)?;
                continue;
            }
            let chunk = &mut buffer[..next as usize];
            self.step = "source_read";
            timeout(STALL, file.read_exact(chunk))
                .await
                .map_err(|_| Error::Read)?
                .map_err(|_| Error::Read)?;
            self.step = "body_write";
            let final_block = self
                .receipt
                .as_ref()
                .filter(|_| self.sent + next == self.size);
            write_block(stream, chunk, final_block).await?;
            self.sent += next;
            self.peak = self.peak.max(pending + next);
        }
    }
}

pub(crate) async fn write_block(
    stream: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
    final_block: Option<&SaveReceipt>,
) -> Result<(), Error> {
    // A write can enqueue bytes before write_all returns. Resolve cancellation
    // before the first poll, including the header of an empty response.
    if final_block.is_some_and(|receipt| !receipt.begin_final_write()) {
        return Err(Error::Cancelled);
    }
    timeout(STALL, async {
        stream.write_all(bytes).await.inspect_err(|_| {
            if let Some(receipt) = final_block {
                receipt.reject_final_write();
            }
        })?;
        stream.flush().await
    })
    .await
    .map_err(|_| Error::Stalled)?
    .map_err(|_| Error::Disconnected)
}

#[cfg(test)]
mod tests;
