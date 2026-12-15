//! Serve one user-selected file to the paired peer. No OS listener or LAN fallback.
use super::{
    RsdPasteboard,
    outbound::{launch_accepted, launch_error_code, launch_request},
};
use crate::{Upload, UploadError as Error, UploadProgress};
use copiago_core::diagnostic;
use std::{fmt::Write, net::IpAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::watch,
    time::{Instant, timeout},
};

const BLOCK: usize = 256 * 1024;
const WINDOW: u64 = 2 * 1024 * 1024;
const STALL: Duration = Duration::from_secs(30);
const PERMISSION: Duration = Duration::from_secs(90);

pub(super) fn escape(input: &str) -> String {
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

struct Transfer<'a> {
    id: u64,
    size: u64,
    started: Instant,
    body_started: Option<Instant>,
    step: &'static str,
    outcome: Option<Result<(), Error>>,
    sent: u64,
    confirmed: u64,
    peak: u64,
    progress: &'a mut dyn FnMut(UploadProgress),
}

impl Transfer<'_> {
    fn new(id: u64, size: u64, progress: &mut dyn FnMut(UploadProgress)) -> Transfer<'_> {
        Transfer {
            id,
            size,
            started: Instant::now(),
            body_started: None,
            step: "preflight",
            outcome: None,
            sent: 0,
            confirmed: 0,
            peak: 0,
            progress,
        }
    }

    fn log(&self, stage: &'static str) {
        diagnostic::event(format_args!(
            "event=file_upload id={} stage={stage} task_ms={} total={} sent={} acknowledged={} peak_pending={}",
            self.id,
            self.started.elapsed().as_millis(),
            self.size,
            self.sent,
            self.confirmed,
            self.peak
        ));
    }

    // Only fixed labels, byte counts and durations. Never format a request or an I/O error.
    fn summary(&self) -> String {
        let outcome = match self.outcome {
            Some(Ok(())) => "ok".to_owned(),
            Some(Err(error)) => format!("{error:?}"),
            None => "session_ended".to_owned(),
        };
        let body = self
            .body_started
            .map_or(Duration::ZERO, |start| start.elapsed());
        let rate = (u128::from(self.confirmed) * 1_000_000)
            .checked_div(body.as_micros())
            .unwrap_or(0);
        format!(
            "event=file_upload id={} stage=end step={} result={outcome} task_ms={} stream_ms={} avg_bytes_per_second={rate} total={} sent={} acknowledged={} peak_pending={} save=unconfirmed",
            self.id,
            self.step,
            self.started.elapsed().as_millis(),
            body.as_millis(),
            self.size,
            self.sent,
            self.confirmed,
            self.peak
        )
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        // The connection manager can drop this future before select! returns.
        diagnostic::event(format_args!("{}", self.summary()));
    }
}

impl RsdPasteboard<'_> {
    pub(super) async fn stream_upload(
        &mut self,
        upload: Upload,
        id: u64,
        progress: &mut dyn FnMut(UploadProgress),
    ) -> Result<(), Error> {
        let Upload {
            file,
            name,
            size,
            mut cancel,
        } = upload;
        let mut transfer = Transfer::new(id, size, progress);
        transfer.log("start");
        let result = tokio::select! {
            biased;
            _ = &mut cancel => Err(Error::Cancelled),
            result = self.download_once(file, &name, &mut transfer) => result,
        };
        transfer.outcome = Some(result);
        result
    }

    async fn download_once(
        &mut self,
        file: std::fs::File,
        name: &str,
        transfer: &mut Transfer<'_>,
    ) -> Result<(), Error> {
        let IpAddr::V6(host) = self.adapter.host_ip() else {
            return Err(Error::Disconnected);
        };
        if !host.is_unique_local() {
            return Err(Error::Disconnected);
        }
        transfer.step = "app_service";
        let mut service = self.fork_for_launch()?;
        transfer.step = "source_metadata";
        let mut file = tokio::fs::File::from_std(file);
        if transfer.size == 0
            || file.metadata().await.map_err(|_| Error::Read)?.len() != transfer.size
        {
            return Err(Error::Read);
        }
        transfer.step = "reserve_stream";
        let listener = timeout(Duration::from_secs(5), self.adapter.listen_once())
            .await
            .map_err(|_| Error::Stalled)?
            .map_err(|_| Error::Disconnected)?;
        // Keep the capability independent of filenames. A URL never enters diagnostics.
        let path = format!("/{}", uuid::Uuid::new_v4().simple());
        let url = format!("http://[{host}]:{}{path}", listener.port());
        transfer.step = "encode_shortcut";
        let request = launch_request(Some(&url)).map_err(|_| Error::Shortcut)?;
        transfer.log("launch");
        transfer.step = "launch_shortcut";
        let reply = timeout(super::super::SET_TIMEOUT, service.request(request))
            .await
            .map_err(|_| Error::Shortcut)?
            .map_err(|_| Error::Shortcut)?;
        transfer.step = "check_launch";
        if !launch_accepted(&reply) {
            diagnostic::event(format_args!(
                "event=file_upload id={} stage=launch result=rejected code={:?}",
                transfer.id,
                launch_error_code(&reply)
            ));
            return Err(Error::Shortcut);
        }
        transfer.log("await_download");
        transfer.step = "await_download";
        let (mut stream, acks) = timeout(PERMISSION, listener.accept())
            .await
            .map_err(|_| Error::AuthorizationTimeout)?
            .map_err(|_| Error::Disconnected)?;
        transfer.log("connected");
        transfer.step = "request_header";
        timeout(Duration::from_secs(8), validate_request(&mut stream, &path))
            .await
            .map_err(|_| Error::InvalidRequest)??;
        transfer.log("request_valid");
        transfer.send(&mut stream, &mut file, name, acks).await
    }

    fn fork_for_launch(&self) -> Result<Self, Error> {
        use super::PasteboardBackend;
        let mut service = self.fork();
        service.port = self.app_port.ok_or(Error::Shortcut)?;
        Ok(service)
    }
}

async fn validate_request(stream: &mut (impl AsyncRead + Unpin), path: &str) -> Result<(), Error> {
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
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (key, val) = line.split_once(':').ok_or(Error::InvalidRequest)?;
        // A partial request can never count as delivery of the whole file.
        if key.trim().eq_ignore_ascii_case("range") && val.trim() != "bytes=0-" {
            return Err(Error::InvalidRequest);
        }
    }
    Ok(())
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
    async fn send(
        &mut self,
        stream: &mut (impl AsyncWrite + Unpin),
        file: &mut (impl AsyncRead + Unpin),
        name: &str,
        mut acks: watch::Receiver<u64>,
    ) -> Result<(), Error> {
        let header = response(name, self.size);
        let overhead = header.len() as u64;
        self.step = "response_header";
        write_block(stream, header.as_bytes()).await?;
        let mut buffer = vec![0; BLOCK];
        let start = Instant::now();
        self.body_started = Some(start);
        let mut last_log = start;
        let mut last_report = start;
        let mut previous = 0;
        (self.progress)(UploadProgress {
            acknowledged: 0,
            bytes_per_second: 0,
        });
        loop {
            let acknowledged = *acks.borrow_and_update();
            self.confirmed = acknowledged.saturating_sub(overhead).min(self.sent);
            let now = Instant::now();
            if now.duration_since(last_report) >= Duration::from_millis(250)
                || self.confirmed == self.size
            {
                let seconds = now.duration_since(last_report).as_secs_f64().max(0.001);
                let bytes_per_second = ((self.confirmed - previous) as f64 / seconds) as u64;
                (self.progress)(UploadProgress {
                    acknowledged: self.confirmed,
                    bytes_per_second,
                });
                previous = self.confirmed;
                last_report = now;
            }
            if now.duration_since(last_log) >= Duration::from_secs(5) || self.confirmed == self.size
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
            write_block(stream, chunk).await?;
            self.sent += next;
            self.peak = self.peak.max(pending + next);
        }
    }
}

async fn write_block(stream: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<(), Error> {
    timeout(STALL, async {
        stream.write_all(bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| Error::Stalled)?
    .map_err(|_| Error::Disconnected)
}

#[cfg(test)]
mod tests;
