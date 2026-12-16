//! Inline PC file delivery over the already-authenticated CoreDevice tunnel.
use super::*;
use copiago_core::diagnostic;
use sha2::{Digest, Sha256};
use std::time::Instant;

impl RsdPasteboard<'_> {
    pub(super) async fn send_file(
        &mut self,
        item: SetItem,
        delivery: FileDelivery,
        digest: [u8; 32],
        id: u64,
        accepted: &mut Option<PasteboardChange>,
    ) -> Result<(), PasteboardError> {
        let started = Instant::now();
        let mode = delivery.label();
        let SetItem::File {
            ref bytes,
            ref write,
            ..
        } = item
        else {
            return Err(PasteboardError::UnsupportedPush);
        };
        let write = write.clone();
        let expected = bytes.len();
        diagnostic::detail(format_args!(
            "event=file_push id={id} stage=representation mode={mode} uti={} bytes={expected} fallback={}",
            delivery.diagnostic_type(),
            delivery.uti() == "public.data"
        ));
        let log = |stage: &str, result: &str| {
            if !diagnostic::verbose()
                && matches!(
                    result,
                    "started" | "listing" | "readback" | "matched" | "accepted save=unconfirmed"
                )
            {
                return;
            }
            diagnostic::event(format_args!(
                "event=file_push id={id} mode={mode} stage={stage} result={result} duration_ms={}",
                started.elapsed().as_millis()
            ))
        };
        let launch = if delivery == FileDelivery::Shortcut {
            if self.app_port.is_none() {
                log("shortcut", "service_missing");
                return Err(PasteboardError::ShortcutUnavailable);
            }
            Some(launch_request(None).inspect_err(|_| log("shortcut", "encode_failed"))?)
        } else {
            None
        };
        log("set", "started");
        let reply = self
            .request(set_request(item))
            .await
            .inspect_err(|_| log("set", "transport_failed"))?;
        *accepted = set_reply(&reply).inspect_err(|_| log("set", "invalid_reply"))?;
        drop(reply);
        log("set", "accepted");
        // Verify the current primary representation before asking Shortcuts to
        // unzip it. Never pass a newer copy, including a different ZIP, on purpose.
        log("verify", "listing");
        let listing = pull_snapshot(self, PullPolicy::AllPromised)
            .await
            .inspect_err(|_| log("verify", "listing_failed"))?;
        let uti = delivery.uti();
        if matches!((accepted.as_ref(),&listing.change),(Some(a),Some(b)) if a!=b) {
            log("verify", "superseded");
            return Err(PasteboardError::FileSuperseded);
        }
        if diagnostic::verbose() || !listing.types().eq([uti]) {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=listing types={} primary_match={} change_available={} remote={}",
                listing.types().count(),
                listing.types().next() == Some(uti),
                listing.change.is_some(),
                listing.remote
            ));
        }
        if !listing.types().eq([uti]) {
            log("verify", "type_mismatch");
            return Err(PasteboardError::FileVerificationFailed);
        }
        // A read-back doubles network traffic. Always verify before running the
        // shortcut. For manual paste, check small payloads without penalising
        // large ones or silently turning a listing into proof of delivery.
        if launch.is_some() || expected <= 1024 * 1024 {
            log("verify", "readback");
            let mut snapshot = pull_snapshot(self, PullPolicy::PromiseSecondary)
                .await
                .map_err(|e| {
                    diagnostic::event(format_args!(
                        "event=file_push id={id} stage=verify result=readback_failed reason={e:?}"
                    ));
                    PasteboardError::FileVerificationFailed
                })?;
            if listing.has_different_change(&snapshot) {
                log("verify", "superseded");
                return Err(PasteboardError::FileSuperseded);
            }
            let (actual, matched) = check_payload(&mut snapshot, uti, digest);
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=readback expected_bytes={expected} actual_bytes={actual:?} digest_match={matched} paste=unconfirmed"
            ));
            if !matched {
                log("verify", "mismatch");
                return Err(PasteboardError::FileVerificationFailed);
            }
            log("verify", "matched");
        } else {
            log(
                "verify",
                "type_matched readback=skipped_size paste=unconfirmed",
            );
        }
        if accepted.is_none() {
            *accepted = listing.change;
        }
        if let Some(request) = launch {
            let mut service = self.fork();
            service.port = self.app_port.ok_or(PasteboardError::ShortcutUnavailable)?;
            log("shortcut", "started");
            write.launching_shortcut();
            let result = service.request(request).await.map_err(|_| {
                log("shortcut", "transport_failed");
                PasteboardError::ShortcutUnconfirmed
            })?;
            if !launch_accepted(&result) {
                if result
                    .as_dictionary()
                    .is_some_and(|d| d.contains_key("CoreDevice.error"))
                {
                    write.shortcut_rejected();
                }
                let code = launch_error_code(&result);
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=shortcut result={} code={code:?} duration_ms={}",
                    if write.shortcut_may_have_run() {
                        "unknown"
                    } else {
                        "rejected"
                    },
                    started.elapsed().as_millis()
                ));
                return Err(if write.shortcut_may_have_run() {
                    PasteboardError::ShortcutUnconfirmed
                } else {
                    PasteboardError::ShortcutRejected
                });
            }
            // CoreDevice acknowledges launch, never the Save File action.
            log("shortcut", "accepted save=unconfirmed");
        }
        Ok(())
    }
}

fn check_payload(snapshot: &mut Snapshot, uti: &str, digest: [u8; 32]) -> (Option<usize>, bool) {
    let primary = snapshot.types().eq([uti]);
    let data = snapshot
        .take_entry(uti)
        .and_then(|mut d| d.remove("data"))
        .and_then(Value::into_data);
    (
        data.as_ref().map(Vec::len),
        primary && data.is_some_and(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)) == digest),
    )
}

// The rest of the error object can include the invocation URL.
pub(super) fn launch_error_code(reply: &Value) -> Option<i64> {
    reply
        .as_dictionary()?
        .get("CoreDevice.error")?
        .as_dictionary()?
        .get("code")?
        .as_signed_integer()
}

pub(super) fn launch_accepted(reply: &Value) -> bool {
    reply.as_dictionary().is_some_and(|d| {
        !d.contains_key("CoreDevice.error")
            && d.get("CoreDevice.output")
                .and_then(Value::as_dictionary)
                .is_some()
    })
}

pub(super) fn launch_request(download: Option<&str>) -> Result<XPCObject, PasteboardError> {
    // Exact shared shortcut name: CopiaGo传文件. Never interpolate clipboard data.
    let uri = "shortcuts://run-shortcut?name=CopiaGo%E4%BC%A0%E6%96%87%E4%BB%B6";
    let with_input;
    let uri = if let Some(url) = download {
        with_input = format!("{uri}&input=text&text={}", super::upload::escape(url));
        with_input.as_str()
    } else {
        uri
    };
    launch_uri(uri)
}

pub(super) fn launch_uri(uri: &str) -> Result<XPCObject, PasteboardError> {
    let mut platform = plist::Dictionary::new();
    platform.insert(
        "__ActivateSuspended".to_owned(),
        Value::Integer(1u64.into()),
    );
    platform.insert("StartSuspendedKey".to_owned(), Value::Integer(0u64.into()));
    let mut opts = Vec::new();
    Value::Dictionary(platform)
        .to_writer_xml(&mut opts)
        .map_err(|_| PasteboardError::ShortcutUnavailable)?;
    let args = idevice::xpc!({
        "CoreDevice.CoreDeviceDDIProtocolVersion": XPCObject::Int64(2),
        "CoreDevice.coreDeviceVersion": {
            "components":XPCObject::Array(vec![XPCObject::UInt64(629),XPCObject::UInt64(3)]),
            "originalComponentsCount":XPCObject::Int64(2),
            "stringValue":"629.3"
        },
        "CoreDevice.deviceIdentifier": uuid::Uuid::new_v4().to_string(),
        "CoreDevice.invocationIdentifier": uuid::Uuid::new_v4().to_string(),
        "CoreDevice.action": XPCObject::Dictionary(Dictionary::new()),
        "CoreDevice.featureIdentifier": "com.apple.coredevice.feature.launchapplication",
        "CoreDevice.input":{
            "applicationSpecifier":{"bundleIdentifier":{"_0":"com.apple.shortcuts"}},
            "options":{
               "arguments":XPCObject::Array(vec![]),"environmentVariables":XPCObject::Dictionary(Dictionary::new()),
               "standardIOUsesPseudoterminals":true, "startStopped":false,
               "terminateExisting":false, "user":{"shortName":"mobile"},
               "platformSpecificOptions":XPCObject::Data(opts),
               "payloadURL":{"relative":uri}
            },
            "standardIOIdentifiers":XPCObject::Dictionary(Dictionary::new())
        }
    });
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_direct_content_not_just_the_advertised_type() {
        let uti = "public.yaml";
        use crate::pasteboard::tests::{inline, snapshot};
        let make = |bytes: &[u8]| snapshot(1, &[uti], [(uti, inline(bytes))]);
        let digest = Sha256::digest(b"data").into();
        assert_eq!(
            check_payload(&mut make(b"data"), uti, digest),
            (Some(4), true)
        );
        assert_eq!(
            check_payload(&mut make(b"xxxx"), uti, digest),
            (Some(4), false)
        );
        assert_eq!(
            check_payload(&mut make(b"data"), "public.data", digest),
            (None, false)
        );
        assert_eq!(
            FileDelivery::Direct("not-public").diagnostic_type(),
            "other"
        );
    }
    #[test]
    fn ordinary_download_keeps_the_shared_name_and_one_url() {
        let request = launch_request(Some("http://[fd11::2]:50000/download")).unwrap();
        let options = request.as_dictionary().unwrap()["CoreDevice.input"]
            .as_dictionary()
            .unwrap()["options"]
            .as_dictionary()
            .unwrap();
        assert_eq!(
            options["payloadURL"].as_dictionary().unwrap()["relative"].as_string(),
            Some(
                "shortcuts://run-shortcut?name=CopiaGo%E4%BC%A0%E6%96%87%E4%BB%B6&input=text&text=http%3A%2F%2F%5Bfd11%3A%3A2%5D%3A50000%2Fdownload"
            )
        );
    }

    #[test]
    fn fixed_shortcut_launch_and_file_types() {
        let req = launch_request(None).unwrap();
        let options = req.as_dictionary().unwrap()["CoreDevice.input"]
            .as_dictionary()
            .unwrap()["options"]
            .as_dictionary()
            .unwrap();
        assert_eq!(
            options["payloadURL"].as_dictionary().unwrap()["relative"].as_string(),
            Some("shortcuts://run-shortcut?name=CopiaGo%E4%BC%A0%E6%96%87%E4%BB%B6")
        );
        let XPCObject::Data(b) = &options["platformSpecificOptions"] else {
            panic!()
        };
        let dict = Value::from_reader(std::io::Cursor::new(b)).unwrap();
        let dict = dict.as_dictionary().unwrap();
        assert_eq!(dict["__ActivateSuspended"].as_unsigned_integer(), Some(1));
        assert_eq!(dict["StartSuspendedKey"].as_unsigned_integer(), Some(0));
        for mode in [
            FileDelivery::Direct("com.adobe.pdf"),
            FileDelivery::Zip,
            FileDelivery::Shortcut,
        ] {
            let r = set_request(SetItem::File {
                write: Default::default(),
                bytes: vec![1, 2],
                digest: [0; 32],
                delivery: mode,
                id: 3,
            });
            let item = r.as_dictionary().unwrap()["items"].as_array().unwrap()[0]
                .as_dictionary()
                .unwrap();
            assert_eq!(
                item["types"].as_array().unwrap()[0].as_string(),
                Some(mode.uti())
            );
        }
        let mut d = plist::Dictionary::new();
        d.insert(
            "CoreDevice.output".into(),
            Value::Dictionary(Default::default()),
        );
        assert!(launch_accepted(&Value::Dictionary(d.clone())));
        d.insert("CoreDevice.error".into(), Value::String("private".into()));
        assert!(!launch_accepted(&Value::Dictionary(d)));
    }
}
