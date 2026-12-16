//! Serve user-selected files to the paired peer. No OS listener or LAN fallback.
use super::{
    RsdPasteboard,
    outbound::{launch_accepted, launch_error_code, launch_request, launch_uri},
};
pub(super) use crate::download::escape;
use crate::{
    Upload, UploadError as Error, UploadProgress, UploadSource, download::Transfer,
    receipt::Endpoint,
};
use copiago_core::diagnostic;
use std::{net::IpAddr, time::Duration};
use tokio::time::timeout;

const PERMISSION: Duration = Duration::from_secs(90);

impl RsdPasteboard<'_> {
    pub(super) async fn stream_upload(
        &mut self,
        upload: Upload,
        id: u64,
        progress: &mut dyn FnMut(UploadProgress),
    ) -> Result<(), Error> {
        let Upload {
            source, mut cancel, ..
        } = upload;
        let unified = matches!(source, UploadSource::Manifest(_));
        let (file, name, size, receipt) = match source {
            UploadSource::Single {
                file,
                name,
                size,
                receipt,
            } => (file, name, size, receipt),
            UploadSource::Batch(files) | UploadSource::Manifest(files) => {
                let count = files.len();
                let start = std::time::Instant::now();
                let result = tokio::select! {
                    biased;
                    _ = &mut cancel => Err(Error::Cancelled),
                    result = self.download_batch(files, id, progress, unified) => result,
                };
                diagnostic::event(format_args!(
                    "event=file_batch id={id} stage=end count={count} duration_ms={} transport_result={result:?}",
                    start.elapsed().as_millis()
                ));
                return result;
            }
        };
        let mut transfer = Transfer::new(id, size, progress);
        transfer.receipt = receipt.clone();
        transfer.log("start");
        let result = tokio::select! {
            biased;
            _ = &mut cancel => {
                if let Some(receipt) = receipt {
                    receipt.cancel();
                }
                Err(Error::Cancelled)
            },
            result = self.download_once(file, &name, &mut transfer) => result,
        };
        transfer.outcome = Some(result);
        result
    }

    async fn download_batch(
        &mut self,
        files: Vec<crate::BatchFile>,
        id: u64,
        progress: &mut dyn FnMut(UploadProgress),
        unified: bool,
    ) -> Result<(), Error> {
        let count = files.len();
        let failed = |step: &str, error: &Error| {
            diagnostic::event(format_args!(
                "event=file_batch id={id} stage=prepare step={step} result={error:?}"
            ));
        };
        let mut service = self
            .fork_for_launch()
            .inspect_err(|e| failed("app_service", e))?;
        let session = timeout(
            Duration::from_secs(5),
            crate::batch::Session::reserve(&self.adapter, files, unified),
        )
        .await
        .unwrap_or(Err(Error::Stalled))
        .inspect_err(|e| failed("reserve", e))?;
        let request = launch_uri(&session.uri)
            .map_err(|_| Error::Shortcut)
            .inspect_err(|e| failed("encode_shortcut", e))?;
        diagnostic::event(format_args!(
            "event=file_batch id={id} stage=launch count={count} unified={unified}"
        ));
        let reply = match timeout(super::super::SET_TIMEOUT, service.request(request)).await {
            Ok(Ok(reply)) => reply,
            failure => {
                let reason = if failure.is_err() {
                    "timeout"
                } else {
                    "transport"
                };
                diagnostic::event(format_args!(
                    "event=file_batch id={id} stage=launch result=failed reason={reason}"
                ));
                return Err(Error::Shortcut);
            }
        };
        if !launch_accepted(&reply) {
            diagnostic::event(format_args!(
                "event=file_batch id={id} stage=launch result=rejected code={:?}",
                launch_error_code(&reply)
            ));
            return Err(Error::Shortcut);
        }
        session.run(id, progress).await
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
        if file.metadata().await.map_err(|_| Error::Read)?.len() != transfer.size {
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
        let endpoint = if let Some(receipt) = transfer.receipt.clone().filter(|r| r.requested()) {
            transfer.step = "reserve_receipt";
            let response_bytes = crate::download::response_bytes(name, transfer.size)?;
            Some(
                timeout(
                    Duration::from_secs(5),
                    Endpoint::reserve(&self.adapter, receipt, &listener, response_bytes),
                )
                .await
                .map_err(|_| Error::Stalled)?
                .map_err(|_| Error::Disconnected)?,
            )
        } else {
            if let Some(receipt) = &transfer.receipt {
                receipt
                    .track(
                        &listener,
                        crate::download::response_bytes(name, transfer.size)?,
                    )
                    .map_err(|_| Error::Disconnected)?;
            }
            None
        };
        transfer.step = "encode_shortcut";
        let request = match &endpoint {
            Some(endpoint) => launch_uri(&endpoint.launch_uri(host, &url, escape)),
            None => launch_request(Some(&url)),
        }
        .map_err(|_| Error::Shortcut)?;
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
        let experimental = endpoint.is_some();
        let download = async move {
            transfer.log("await_download");
            transfer.step = "await_download";
            let (mut stream, acks) = timeout(PERMISSION, listener.accept())
                .await
                .map_err(|_| Error::AuthorizationTimeout)?
                .map_err(|_| Error::Disconnected)?;
            if let Some(receipt) = &transfer.receipt {
                receipt.started();
            }
            transfer.log("connected");
            transfer
                .serve(&mut stream, &path, &mut file, name, acks)
                .await?;
            // Release the file, temporary ZIP and response stream before waiting.
            if experimental {
                transfer.step = "await_receipt";
                transfer.log("await_receipt");
            }
            Ok(())
        };
        match endpoint {
            Some(endpoint) => {
                endpoint
                    .run_with_abort(download, Some((Error::Cancelled, Error::Shortcut)))
                    .await
            }
            None => download.await,
        }
    }

    fn fork_for_launch(&self) -> Result<Self, Error> {
        use super::PasteboardBackend;
        let mut service = self.fork();
        service.port = self.app_port.ok_or(Error::Shortcut)?;
        Ok(service)
    }
}
