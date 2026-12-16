//! A separate, one-shot capability for one file (or one ZIP) on the paired tunnel.
//! The experimental shortcut reports storage explicitly. System callbacks only
//! describe shortcut execution and can never confirm storage.
#[cfg(windows)]
use idevice::tcp as jktcp;
use jktcp::handle::{AckThreshold, AdapterHandle, IncomingStream, StreamHandle};
use std::{
    net::Ipv6Addr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
    time::{Instant, timeout, timeout_at},
};

const WAIT: Duration = Duration::from_secs(60);
const HEADER_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveResult {
    Saved,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Saved,
    Failed,
    XSuccess,
    XCancel,
    XError,
    Invalid,
    Early,
    Timeout,
    NotSent,
    Disconnected,
    Cancelled,
}

impl Report {
    fn result(self) -> SaveResult {
        match self {
            Self::Saved => SaveResult::Saved,
            Self::Failed => SaveResult::Failed,
            _ => SaveResult::Unconfirmed,
        }
    }
}

/// Shared by the host and its upload only. The session can drop the entire
/// upload future before delivering its last progress event or transport result.
#[derive(Clone)]
pub struct SaveReceipt(Arc<State>);

struct State {
    requested: bool,
    submitted: OnceLock<()>,
    started: OnceLock<()>,
    probe: bool,
    required: OnceLock<AckThreshold>,
    sent: OnceLock<Instant>,
    report: OnceLock<(Report, Instant)>,
    response: OnceLock<&'static str>,
    invalid: AtomicUsize,
    early: AtomicUsize,
    disconnected: AtomicUsize,
    header_timeouts: AtomicUsize,
}

impl SaveReceipt {
    /// Snapshot the experiment at enqueue time. Neither switch affects inline sends.
    pub fn from_env() -> Self {
        let enabled = |key| std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1"));
        Self::configured(enabled("COPIAGO_RECEIPT"), enabled("COPIAGO_X_CALLBACK"))
    }

    pub(crate) fn new(probe: bool) -> Self {
        Self::configured(true, probe)
    }

    fn configured(requested: bool, probe: bool) -> Self {
        Self(Arc::new(State {
            requested,
            submitted: OnceLock::new(),
            started: OnceLock::new(),
            probe: requested && probe,
            required: OnceLock::new(),
            sent: OnceLock::new(),
            report: OnceLock::new(),
            response: OnceLock::new(),
            invalid: AtomicUsize::new(0),
            early: AtomicUsize::new(0),
            disconnected: AtomicUsize::new(0),
            header_timeouts: AtomicUsize::new(0),
        }))
    }

    /// Transport-only transfers observe ACKs without starting a receipt listener.
    pub fn requested(&self) -> bool {
        self.0.requested
    }

    pub(crate) fn track(
        &self,
        download: &IncomingStream,
        bytes: u64,
    ) -> std::io::Result<AckThreshold> {
        let required = download.ack_threshold(bytes)?;
        self.0
            .required
            .set(required.clone())
            .map_err(|_| std::io::ErrorKind::InvalidInput)?;
        Ok(required)
    }

    /// Handing off the final response bytes is insufficient proof of delivery.
    pub(crate) fn submitted(&self) {
        let _ = self.0.submitted.set(());
    }

    pub(crate) fn may_have_arrived(&self) -> bool {
        self.0.submitted.get().is_some()
    }

    pub(crate) fn started(&self) {
        let _ = self.0.started.set(());
    }

    pub(crate) fn response_confirmed(&self) -> bool {
        self.0.response.get() == Some(&"confirmed")
    }

    /// The callback probe records execution only, never storage.
    pub fn is_probe(&self) -> bool {
        self.0.probe
    }

    /// True after the complete download has received transport ACKs.
    pub fn sent(&self) -> bool {
        self.sent_at().is_some()
    }

    /// None means the download has not been confirmed. After confirmation even
    /// a torn-down session must not prompt the user to resend automatically.
    pub fn result(&self) -> Option<SaveResult> {
        self.sent().then(|| {
            self.0
                .report
                .get()
                .map_or(SaveResult::Unconfirmed, |(report, _)| report.result())
        })
    }

    /// Seal this task against late receipts without undoing an accepted report.
    pub fn cancel(&self) {
        let _ = self.0.report.set((Report::Cancelled, Instant::now()));
    }

    /// Prefer the adapter's timestamp even when the upload task resumes late.
    /// A transfer driven directly by a mock ACK stream has no adapter timestamp.
    pub(crate) fn mark_sent(&self) -> Instant {
        self.sent_at()
            .unwrap_or_else(|| *self.0.sent.get_or_init(Instant::now))
    }

    pub(crate) fn sent_at(&self) -> Option<Instant> {
        self.0
            .required
            .get()
            .and_then(AckThreshold::reached_at)
            .or_else(|| self.0.sent.get().copied())
    }

    pub(crate) fn summary(&self) -> String {
        let (report, observed) = self.0.report.get().copied().unwrap_or_else(|| {
            let reason = if self.sent() {
                Report::Disconnected
            } else {
                Report::NotSent
            };
            (reason, Instant::now())
        });
        let wait = self
            .sent_at()
            .map_or(Duration::ZERO, |t| observed.saturating_duration_since(t));
        let count = usize::from(matches!(report, Report::Saved | Report::Failed));
        let response = self.0.response.get().copied().unwrap_or(match report {
            Report::Saved
            | Report::Failed
            | Report::XSuccess
            | Report::XCancel
            | Report::XError => "interrupted",
            _ => "none",
        });
        format!(
            "probe={} receipt_ms={} receipts={count} reason={report:?} invalid={} early={} disconnected={} header_timeouts={} response={response}",
            self.is_probe(),
            wait.as_millis(),
            self.0.invalid.load(Ordering::Relaxed),
            self.0.early.load(Ordering::Relaxed),
            self.0.disconnected.load(Ordering::Relaxed),
            self.0.header_timeouts.load(Ordering::Relaxed)
        )
    }
}

pub(crate) struct Endpoint {
    adapter: AdapterHandle,
    listener: IncomingStream,
    required: AckThreshold,
    first_byte: oneshot::Receiver<bool>,
    path: String,
    receipt: SaveReceipt,
}

impl Endpoint {
    /// Bind each report to the complete HTTP response, including its headers.
    pub(crate) async fn reserve(
        adapter: &AdapterHandle,
        receipt: SaveReceipt,
        download: &IncomingStream,
        response_bytes: u64,
    ) -> std::io::Result<Self> {
        let required = receipt.track(download, response_bytes)?;
        let (listener, first_byte) = adapter.listen_with_ack_check(None, &required).await?;
        Ok(Self {
            adapter: adapter.clone(),
            listener,
            required,
            first_byte,
            path: format!("/{}", uuid::Uuid::new_v4().simple()),
            receipt,
        })
    }

    pub(crate) fn url(&self, host: Ipv6Addr) -> String {
        format!("http://[{host}]:{}{}", self.listener.port(), self.path)
    }

    pub(crate) fn launch_uri(
        &self,
        host: Ipv6Addr,
        download: &str,
        escape: fn(&str) -> String,
    ) -> String {
        let url = self.url(host);
        if self.receipt.is_probe() {
            let base = escape(&url);
            format!(
                "shortcuts://x-callback-url/run-shortcut?name={}&input=text&text={}&x-success={base}%2Fsuccess&x-cancel={base}%2Fcancel&x-error={base}%2Ferror",
                escape("CopiaGo回调实验"),
                escape(download)
            )
        } else {
            format!(
                "shortcuts://run-shortcut?name={}&input=text&text={}",
                escape("CopiaGo保存回执"),
                escape(&format!("{download}\n{url}"))
            )
        }
    }

    /// Own both futures, so cancellation and session teardown also close the
    /// listener. Never consume a pre-download request as evidence of a save.
    pub(crate) async fn run<E>(
        self,
        download: impl Future<Output = Result<(), E>>,
    ) -> Result<(), E> {
        self.run_with_abort(download, None).await
    }

    /// A probe can report user cancellation before asking for the download.
    /// Do not interrupt a download already accepted by the paired peer.
    pub(crate) async fn run_with_abort<E>(
        self,
        download: impl Future<Output = Result<(), E>>,
        aborted: Option<E>,
    ) -> Result<(), E> {
        let receipt = self.receipt.clone();
        let mut receive = std::pin::pin!(self.receive());
        let mut download = std::pin::pin!(download);
        let (incoming, pending_download) = tokio::select! {
            // Publish a queued ACK promptly. The adapter independently checks wire order.
            biased;
            sent = &mut download => {
                sent?;
                let deadline = receipt.mark_sent() + WAIT;
                let received = timeout_at(deadline, receive).await.unwrap_or(Err(Report::Timeout));
                (received, false)
            }
            incoming = &mut receive => (incoming, true),
        };
        let observed = Instant::now();
        // Both futures can be queued for longer than the entire receipt window.
        // Check both branches, including a readable request with a pending download.
        let incoming = if receipt.sent_at().is_some_and(|at| observed >= at + WAIT) {
            Err(Report::Timeout)
        } else {
            incoming
        };
        match incoming {
            Err(reason) => {
                let _ = receipt.0.report.set((reason, observed));
            }
            Ok((mut stream, acks, report)) => {
                // A lost HTTP response cannot undo a valid report or extend its measured wait.
                if receipt.0.report.set((report, observed)).is_ok() {
                    let _ = receipt
                        .0
                        .response
                        .set(confirm_report(&mut stream, acks).await);
                }
            }
        }
        if pending_download {
            if let Some(error) = aborted
                && receipt.0.started.get().is_none()
                && matches!(
                    receipt.0.report.get(),
                    Some((Report::XCancel | Report::XError, _))
                )
            {
                return Err(error);
            }
            download.await?;
            receipt.mark_sent();
        }
        Ok(())
    }

    /// A stale URL can land on a reused port. Drop that stream and reserve
    /// the same port again under the original deadline and capability.
    async fn receive(
        self,
    ) -> Result<(StreamHandle, tokio::sync::watch::Receiver<u64>, Report), Report> {
        let port = self.listener.port();
        let mut listener = self.listener;
        let mut first_byte = self.first_byte;
        loop {
            let (mut stream, acks) = listener.accept().await.map_err(|_| Report::Disconnected)?;
            // A stale or incomplete connection must not consume the full task deadline.
            let read = read_report(&mut stream, &self.path, self.receipt.is_probe(), first_byte);
            let rejected = match timeout(HEADER_WAIT, read).await {
                Ok(Ok(report)) => return Ok((stream, acks, report)),
                Ok(Err(Report::Early)) => &self.receipt.0.early,
                Ok(Err(Report::Invalid)) => &self.receipt.0.invalid,
                Ok(Err(Report::Disconnected)) => &self.receipt.0.disconnected,
                Ok(Err(other)) => return Err(other),
                Err(_) => &self.receipt.0.header_timeouts,
            };
            rejected.fetch_add(1, Ordering::Relaxed);
            drop(stream);
            (listener, first_byte) = self
                .adapter
                .listen_with_ack_check(Some(port), &self.required)
                .await
                .map_err(|_| Report::Disconnected)?;
        }
    }
}

/// The next batch item is safe to request only after the whole 204 response
/// was acknowledged. A timeout here does not revoke an accepted save report.
async fn confirm_report(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    mut acks: tokio::sync::watch::Receiver<u64>,
) -> &'static str {
    const RESPONSE: &[u8] =
        b"HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    match timeout(Duration::from_secs(2), async {
        stream.write_all(RESPONSE).await?;
        stream.flush().await?;
        acks.wait_for(|n| *n >= RESPONSE.len() as u64)
            .await
            .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok::<_, std::io::Error>(())
    })
    .await
    {
        Ok(Ok(())) => "confirmed",
        Ok(Err(_)) => "failed",
        Err(_) => "timeout",
    }
}

async fn read_report(
    stream: &mut (impl AsyncRead + Unpin),
    path: &str,
    probe: bool,
    mut first_byte: oneshot::Receiver<bool>,
) -> Result<Report, Report> {
    let mut buf = [0; 8192];
    let mut n = 0;
    while n < buf.len() {
        let read = stream
            .read(&mut buf[n..])
            .await
            .map_err(|_| Report::Disconnected)?;
        if read == 0 {
            return Err(Report::Disconnected);
        }
        // A shortcut callback can precede the download. For a save, require
        // positive evidence from the adapter before processing any headers.
        if n == 0 && !probe && !matches!(first_byte.try_recv(), Ok(true)) {
            return Err(Report::Early);
        }
        n += read;
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(end) =
            request.parse(&buf[..n]).map_err(|_| Report::Invalid)?
        else {
            continue;
        };
        if end != n
            || request.method != Some("GET")
            || request.version != Some(1)
            || !buf[..n].ends_with(b"\r\n\r\n")
        {
            return Err(Report::Invalid);
        }
        let mut result = None;
        for h in request.headers {
            if h.name.eq_ignore_ascii_case("X-CopiaGo-Save") {
                if result.replace(h.value).is_some() {
                    return Err(Report::Invalid);
                }
            } else if h.name.eq_ignore_ascii_case("Transfer-Encoding")
                || h.name.eq_ignore_ascii_case("Range")
                || (h.name.eq_ignore_ascii_case("Content-Length") && h.value != b"0")
            {
                return Err(Report::Invalid);
            }
        }
        let suffix = request
            .path
            .and_then(|p| p.strip_prefix(path))
            .ok_or(Report::Invalid)?;
        if probe {
            // Never decode, retain or log result/errorMessage from Shortcuts.
            return match suffix.split('?').next() {
                Some("/success") => Ok(Report::XSuccess),
                Some("/cancel") => Ok(Report::XCancel),
                Some("/error") => Ok(Report::XError),
                _ => Err(Report::Invalid),
            };
        }
        return match (suffix, result) {
            ("", Some(b"saved")) => Ok(Report::Saved),
            ("", Some(b"failed")) => Ok(Report::Failed),
            _ => Err(Report::Invalid),
        };
    }
    Err(Report::Invalid)
}

#[cfg(test)]
#[path = "receipt/tests.rs"]
mod tests;
