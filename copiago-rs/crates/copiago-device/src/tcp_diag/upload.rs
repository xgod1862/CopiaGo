//! Observe the image-mounter stream used by one setup attempt, including a reconnect
//! after a ticket cache miss. Never infer upload progress from an unrelated TCP stream.

use idevice::{
    IdeviceError, ReadWrite, RsdService,
    mobile_image_mounter::ImageMounter,
    provider::RsdProvider,
    rsd::RsdHandshake,
    tcp::{adapter::TcpDiagnosticSnapshot, handle::AdapterHandle},
};
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::oneshot,
    time::timeout,
};

/// The local protocol operation. During the pinned ReceiveBytes exchange the client writes
/// the request, reads an ACK, writes and flushes the image, then reads Complete. Only a change
/// in I/O direction advances the phase; repeated polls and partial I/O stay in the same phase.
/// Starting to read Complete does not imply TCP delivery or success.
#[derive(Debug, Default)]
pub(crate) struct UploadPhase(AtomicU8);

impl UploadPhase {
    const REQUEST: u8 = 1;
    const ACK: u8 = 2;
    const BODY: u8 = 3;
    const COMPLETE: u8 = 4;

    pub(crate) fn start(&self) {
        self.0.store(Self::REQUEST, Ordering::Relaxed);
    }

    fn reading(&self) {
        match self.0.load(Ordering::Relaxed) {
            Self::REQUEST => self.0.store(Self::ACK, Ordering::Relaxed),
            Self::BODY => self.0.store(Self::COMPLETE, Ordering::Relaxed),
            _ => {}
        }
    }

    fn writing(&self) {
        if self.0.load(Ordering::Relaxed) == Self::ACK {
            self.0.store(Self::BODY, Ordering::Relaxed);
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self.0.load(Ordering::Relaxed) {
            Self::REQUEST => "send_request",
            Self::ACK => "read_receive_bytes_ack",
            Self::BODY => "write_image",
            Self::COMPLETE => "read_complete",
            _ => "unknown",
        }
    }
}

#[derive(Debug)]
struct Observed<S> {
    stream: S,
    phase: Arc<UploadPhase>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Observed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.phase.reading();
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Observed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.phase.writing();
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[derive(Debug)]
pub(crate) struct SetupTransport<'a> {
    adapter: &'a mut AdapterHandle,
    mounter: Option<u16>,
    pub(crate) phase: Arc<UploadPhase>,
    receipt: Option<oneshot::Receiver<TcpDiagnosticSnapshot>>,
}

impl<'a> SetupTransport<'a> {
    pub(crate) fn new(adapter: &'a mut AdapterHandle, rsd: &RsdHandshake) -> Self {
        Self {
            adapter,
            mounter: rsd
                .services
                .get(ImageMounter::rsd_service_name().as_ref())
                .map(|s| s.port),
            phase: Arc::default(),
            receipt: None,
        }
    }

    /// The failed operation has dropped its stream. Give its close message a bounded
    /// chance to run. A missing receipt is unknown, regardless of other tunnel traffic.
    pub(crate) async fn final_snapshot(&mut self) -> Option<TcpDiagnosticSnapshot> {
        timeout(Duration::from_millis(200), self.receipt.take()?)
            .await
            .ok()?
            .ok()
    }
}

impl RsdProvider for SetupTransport<'_> {
    async fn connect_to_service_port(
        &mut self,
        port: u16,
    ) -> Result<Box<dyn ReadWrite>, IdeviceError> {
        if Some(port) != self.mounter {
            return self.adapter.connect_to_service_port(port).await;
        }
        self.receipt = None;
        let (stream, receipt) = self.adapter.connect_tracked(port).await?;
        self.receipt = Some(receipt);
        Ok(Box::new(Observed {
            stream,
            phase: self.phase.clone(),
        }))
    }
}

#[cfg(test)]
mod tests;
