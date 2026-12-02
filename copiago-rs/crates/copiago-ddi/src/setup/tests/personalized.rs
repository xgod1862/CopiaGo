use super::*;

pub(super) const IMAGE: &[u8] = b"personalized simulation";

#[tokio::test]
async fn personalized_reuses_cached_ticket_or_prepares_tss_after_cache_miss() {
    let root = TempRoot::new();
    fs::write(root.0.join("Image.dmg"), IMAGE).unwrap();
    fs::write(root.0.join("Image.trustcache"), b"trust").unwrap();
    let identity = fields([
        ("ApBoardID", "0x01".into()),
        ("ApChipID", "0x02".into()),
        ("Manifest", Value::Dictionary(Dictionary::new())),
    ]);
    Value::Dictionary(fields([(
        "BuildIdentities",
        Value::Array(vec![Value::Dictionary(identity)]),
    )]))
    .to_file_xml(root.0.join("BuildManifest.plist"))
    .unwrap();
    let ticket = b"synthetic ticket".to_vec();
    let missing_manifest = fields([
        ("Error", "InternalError".into()),
        (
            "DetailedError",
            concat!(
                "Failed to copy personalization manifest. Failed to find a cached manifest ",
                "(im4m) for variant DeveloperDiskImage (personalization required)."
            )
            .into(),
        ),
    ]);
    for (version, cached, manifest_reply) in [
        (
            "26.4",
            true,
            fields([("ImageSignature", Value::Data(ticket.clone()))]),
        ),
        ("26.4", false, Dictionary::new()),
        ("18.5", false, missing_manifest),
        // A future iOS may word the cache miss differently; it must still reach signing.
        (
            "18.6",
            false,
            fields([
                ("Error", "InternalError".into()),
                ("DetailedError", "Unrecognized manifest failure".into()),
            ]),
        ),
    ] {
        let mut steps = mounter_steps(true);
        let mut rsd = handshake(version);
        rsd.properties
            .insert("UniqueChipID".into(), Value::from(3u64));
        let (upload, complete) = (
            (
                "ReceiveBytes",
                fields([("Status", "ReceiveBytesAck".into())]),
            ),
            ("MountImage", fields([("Status", "Complete".into())])),
        );
        steps.push(("QueryPersonalizationManifest", manifest_reply));
        if cached {
            steps.extend([upload.clone(), complete.clone()]);
        }
        let (mut provider, initial) = mounter(steps);
        let mut reopened = None;
        if !cached {
            let identifiers = fields([
                ("BoardId", 1u64.into()),
                ("ChipID", 2u64.into()),
                ("Ap,PersonalizationTag", "synthetic".into()),
            ]);
            let (mut extra, script) = mounter(vec![
                (
                    "QueryPersonalizationIdentifiers",
                    fields([("PersonalizationIdentifiers", Value::Dictionary(identifiers))]),
                ),
                (
                    "QueryNonce",
                    fields([("PersonalizationNonce", Value::Data(vec![0x10]))]),
                ),
                upload,
                complete,
            ]);
            provider.streams.append(&mut extra.streams);
            reopened = Some(script);
        }
        let mut updates = Vec::new();
        let mut log = SetupLog::new(&root.0);
        let result = install_image(
            &mut provider,
            &mut rsd,
            ImageKind::Personalized,
            &root.0,
            &mut log,
            |update| {
                updates.push(update);
                ControlFlow::Continue(())
            },
            async |request, kind| {
                assert!(!cached);
                assert_eq!(kind, ImageKind::Personalized);
                assert_eq!(request["@ApImg4Ticket"].as_boolean(), Some(true));
                assert_eq!(request["ApECID"].as_unsigned_integer(), Some(3));
                assert_eq!(request["ApNonce"].as_data(), Some([0x10].as_slice()));
                assert_eq!(
                    request["Ap,PersonalizationTag"].as_string(),
                    Some("synthetic")
                );
                Ok(ticket.clone())
            },
        );
        timeout(Duration::from_secs(5), result)
            .await
            .unwrap()
            .unwrap();
        if cached {
            assert_eq!(updates, [SetupUpdate::Preparing, SetupUpdate::Installing]);
        } else {
            assert_eq!(
                updates,
                [
                    SetupUpdate::Preparing,
                    SetupUpdate::Signing,
                    SetupUpdate::Installing
                ]
            );
        }
        assert!(provider.streams.is_empty());
        initial.await.unwrap();
        if let Some(reopened) = reopened {
            reopened.await.unwrap();
        }
    }
}

#[tokio::test]
async fn actionable_manifest_errors_stop_and_log_the_failed_command() {
    for (reply, expected, cause) in [(
        fields([("Error", "DeviceLocked".into())]),
        "PasswordRequiredError",
        DdiCause::DeviceLocked,
    )] {
        let root = TempRoot::new();
        fs::write(root.0.join("Image.dmg"), IMAGE).unwrap();
        fs::write(root.0.join("Image.trustcache"), b"trust").unwrap();
        let mut steps = mounter_steps(true);
        steps.push(("QueryPersonalizationManifest", reply));
        let (mut provider, script) = mounter(steps);
        let mut rsd = handshake("18.5");
        let result = install_image(
            &mut provider,
            &mut rsd,
            ImageKind::Personalized,
            &root.0,
            &mut SetupLog::new(&root.0),
            |update| {
                assert_eq!(update, SetupUpdate::Preparing);
                ControlFlow::Continue(())
            },
            async |_, _| panic!("a device error must stop before signing"),
        )
        .await;
        assert_eq!(
            result,
            Err(SetupError::Failed {
                step: "QueryPersonalizationManifest",
                stage: DdiStage::Install,
                timed_out: false,
                cause,
            })
        );
        let saved = fs::read_to_string(root.0.join("developer-setup.log")).unwrap();
        assert!(saved.contains(&format!(
            "error={expected} step=QueryPersonalizationManifest"
        )));
        script.await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn signing_budget_is_isolated_from_install_timeout() {
    for sign_succeeds in [false, true] {
        let root = TempRoot::new();
        fs::write(root.0.join("Image.dmg"), IMAGE).unwrap();
        fs::write(root.0.join("Image.trustcache"), b"trust").unwrap();
        let identity = fields([
            ("ApBoardID", "0x01".into()),
            ("ApChipID", "0x02".into()),
            ("Manifest", Value::Dictionary(Dictionary::new())),
        ]);
        Value::Dictionary(fields([(
            "BuildIdentities",
            Value::Array(vec![Value::Dictionary(identity)]),
        )]))
        .to_file_xml(root.0.join("BuildManifest.plist"))
        .unwrap();

        let (mut provider, initial) = mounter(vec![
            ("LookupImage", fields([("ImagePresent", false.into())])),
            (
                "CopyDevices",
                fields([("EntryList", Value::Array(Vec::new()))]),
            ),
            (
                "QueryDeveloperModeStatus",
                fields([("DeveloperModeStatus", true.into())]),
            ),
            ("QueryPersonalizationManifest", Dictionary::new()),
        ]);

        let (client, mut device) = duplex(4096);
        let reopened = task::spawn(async move {
            let request = read_plist(&mut device).await;
            assert_eq!(request["Request"].as_string(), Some("RSDCheckin"));
            send_plist(&mut device, fields([("Request", "RSDCheckin".into())])).await;
            send_plist(&mut device, fields([("Request", "StartService".into())])).await;

            let identifiers = fields([
                ("BoardId", 1u64.into()),
                ("ChipID", 2u64.into()),
                ("Ap,PersonalizationTag", "synthetic".into()),
            ]);
            let req = read_plist(&mut device).await;
            assert_eq!(
                req["Command"].as_string(),
                Some("QueryPersonalizationIdentifiers")
            );
            send_plist(
                &mut device,
                fields([("PersonalizationIdentifiers", Value::Dictionary(identifiers))]),
            )
            .await;

            let req = read_plist(&mut device).await;
            assert_eq!(req["Command"].as_string(), Some("QueryNonce"));
            tokio::time::sleep(Duration::from_secs(210)).await;
            send_plist(
                &mut device,
                fields([("PersonalizationNonce", Value::Data(vec![0x10]))]),
            )
            .await;

            if sign_succeeds {
                let req = read_plist(&mut device).await;
                assert_eq!(req["Command"].as_string(), Some("ReceiveBytes"));
                send_plist(&mut device, fields([("Status", "ReceiveBytesAck".into())])).await;
                let mut bytes = vec![0; req["ImageSize"].as_unsigned_integer().unwrap() as usize];
                device.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes, IMAGE);
                send_plist(&mut device, fields([("Status", "Complete".into())])).await;

                let req = read_plist(&mut device).await;
                assert_eq!(req["Command"].as_string(), Some("MountImage"));
                send_plist(&mut device, fields([("Status", "Complete".into())])).await;
            }
        });
        provider.streams.push_back((123, client));

        let mut rsd = handshake("26.4");
        rsd.properties
            .insert("UniqueChipID".into(), Value::from(3u64));
        let mut log = SetupLog::new(&root.0);
        let result = install_image(
            &mut provider,
            &mut rsd,
            ImageKind::Personalized,
            &root.0,
            &mut log,
            |_| ControlFlow::Continue(()),
            async move |_, _| {
                if sign_succeeds {
                    tokio::time::sleep(Duration::from_secs(40)).await;
                    Ok(b"synthetic ticket".to_vec())
                } else {
                    pending().await
                }
            },
        )
        .await;

        if sign_succeeds {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(
                result,
                Err(SetupError::Failed {
                    step: "RequestSigningTicket",
                    stage: DdiStage::Sign,
                    timed_out: true,
                    cause: DdiCause::Unknown,
                })
            );
        }
        initial.await.unwrap();
        reopened.await.unwrap();
    }
}

#[tokio::test]
async fn upload_failure_records_written_chunk_progress() {
    use std::sync::atomic::Ordering;

    for fail_before_ack in [true, false] {
        let root = TempRoot::new();
        let image = vec![0x42u8; 64 * 1024 + 123];
        fs::write(root.0.join("Image.dmg"), &image).unwrap();
        fs::write(root.0.join("Image.trustcache"), b"trust").unwrap();

        let (client, mut device) = duplex(256 * 1024);
        let script = task::spawn(async move {
            let request = read_plist(&mut device).await;
            assert_eq!(request["Request"].as_string(), Some("RSDCheckin"));
            send_plist(&mut device, fields([("Request", "RSDCheckin".into())])).await;
            send_plist(&mut device, fields([("Request", "StartService".into())])).await;

            for (command, reply) in [
                ("LookupImage", fields([("ImagePresent", false.into())])),
                (
                    "CopyDevices",
                    fields([("EntryList", Value::Array(Vec::new()))]),
                ),
                (
                    "QueryDeveloperModeStatus",
                    fields([("DeveloperModeStatus", true.into())]),
                ),
                (
                    "QueryPersonalizationManifest",
                    fields([("ImageSignature", Value::Data(b"cached-ticket".to_vec()))]),
                ),
            ] {
                let req = read_plist(&mut device).await;
                assert_eq!(req["Command"].as_string(), Some(command));
                send_plist(&mut device, reply).await;
            }

            let req = read_plist(&mut device).await;
            assert_eq!(req["Command"].as_string(), Some("ReceiveBytes"));
            if fail_before_ack {
                drop(device);
                return;
            }
            send_plist(&mut device, fields([("Status", "ReceiveBytesAck".into())])).await;
            let mut bytes = vec![0; req["ImageSize"].as_unsigned_integer().unwrap() as usize];
            device.read_exact(&mut bytes).await.unwrap();
            drop(device);
        });

        let mut provider = ScriptedRsd {
            streams: VecDeque::from([(123, client)]),
        };
        let mut rsd = handshake("18.5");
        let mut log = SetupLog::new(&root.0);
        let result = install_image(
            &mut provider,
            &mut rsd,
            ImageKind::Personalized,
            &root.0,
            &mut log,
            |_| ControlFlow::Continue(()),
            async |_, _| panic!("cached ticket should skip signing"),
        )
        .await;
        assert!(matches!(
            result,
            Err(SetupError::Failed {
                step: "UploadImage",
                stage: DdiStage::Install,
                ..
            })
        ));
        assert_eq!(log.step, "UploadImage");
        let upload = log.upload.as_ref().expect("upload progress recorded");
        assert_eq!(upload.image_bytes, image.len());
        assert_eq!(upload.ticket_bytes, b"cached-ticket".len());
        assert_eq!(upload.total_chunks, 2);
        assert_eq!(
            upload.chunks_queued.load(Ordering::Relaxed),
            if fail_before_ack { 0 } else { 2 }
        );
        script.await.unwrap();
    }
}
