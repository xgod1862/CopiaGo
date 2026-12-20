//! Manual QA only. Each step requires an explicit "send-N" marker after
//! checking the previous item on the phone. Uses one production device session.
use super::*;
use copiago_device::{ConnState, DeviceEvent, DeviceRunOptions, run_device};
use std::{env, ops::ControlFlow, time::Duration};

#[test]
#[ignore = "requires a paired, unlocked iPhone and prepared synthetic samples; writes the phone clipboard"]
fn merged_shortcut_on_device() {
    assert_eq!(env::var("ICB_FILE_TRIAL").as_deref(), Ok("merged"));
    let data = PathBuf::from(env::var_os("ICB_DATA_DIR").unwrap());
    let samples = PathBuf::from(env::var_os("ICB_TRIAL_SAMPLES").unwrap());
    assert!(samples.is_absolute());
    diagnostic::init(&samples, "upload-qa");
    let (tx, mut commands) = tokio::sync::mpsc::channel(4);
    let (events, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let worker = run_device(
            &data,
            DeviceRunOptions {
                persist_device_data: false,
                allow_developer_setup: false,
                ..Default::default()
            },
            &mut commands,
            (),
            |e| {
                match e {
                    DeviceEvent::Status(..)
                    | DeviceEvent::UploadProgress(..)
                    | DeviceEvent::UploadResult(..)
                    | DeviceEvent::PushResult(..) => {
                        let _ = events.send(e);
                    }
                    _ => {}
                }
                ControlFlow::Continue(())
            },
        );
        let driver = async {
            loop {
                if let DeviceEvent::Status(state, _) = rx.recv().await.unwrap() {
                    println!("connection={state:?}");
                    if matches!(state, ConnState::Connected { .. }) {
                        break;
                    }
                }
            }
            for (i, name) in [
                "CopiaGo-check.txt",
                "CopiaGo-small.mp4",
                "CopiaGo-256.mp4",
                "CopiaGo-3072.mp4",
                "CopiaGo-after.mp4",
            ]
            .iter()
            .enumerate()
            {
                let id = i as u64 + 1;
                if samples.join(format!("done-{id}")).is_file() {
                    continue;
                }
                println!("ready={id} sample={name}");
                while !samples.join(format!("send-{id}")).is_file() {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let (cancel, token) = oneshot::channel();
                let command =
                    match prepare_payload(&[samples.join(name)], true, true, id, |_, _| Ok(()))
                        .unwrap()
                    {
                        Payload::Batch(_) => unreachable!(),
                        Payload::Inline(bytes, delivery) => DeviceCommand::Push(
                            Clip::OutboundFile {
                                bytes,
                                delivery,
                                write: FileWrite::default(),
                            },
                            Some(id),
                        ),
                        Payload::Stream {
                            file, name, size, ..
                        } => DeviceCommand::Upload(
                            Upload {
                                target_epoch: 0,
                                source: UploadSource::Single {
                                    file,
                                    name,
                                    size,
                                    receipt: None,
                                },
                                cancel: token,
                            },
                            id,
                        ),
                    };
                let start = Instant::now();
                assert!(tx.try_send(command).is_ok());
                let mut last = 0;
                let mut confirmed = 0;
                loop {
                    match rx.recv().await.unwrap() {
                        DeviceEvent::Status(state, _) => panic!("connection changed: {state:?}"),
                        DeviceEvent::PushResult(Some(n), r) if n == id => {
                            r.unwrap();
                            break;
                        }
                        DeviceEvent::UploadResult(n, r) if n == id => {
                            r.unwrap();
                            assert_eq!(confirmed, samples.join(name).metadata().unwrap().len());
                            break;
                        }
                        DeviceEvent::UploadProgress(n, p) if n == id => {
                            assert!(p.acknowledged >= confirmed);
                            confirmed = p.acknowledged;
                            if start.elapsed().as_secs() >= last + 10 {
                                last = start.elapsed().as_secs();
                                println!(
                                    "elapsed={last} acknowledged={confirmed} bytes_per_second={}",
                                    p.bytes_per_second
                                );
                            }
                        }
                        _ => {}
                    }
                }
                drop(cancel);
                println!(
                    "sent={id} elapsed_ms={} acknowledged={confirmed} save=unconfirmed",
                    start.elapsed().as_millis()
                );
            }
        };
        tokio::time::timeout(Duration::from_secs(1200), async {
            tokio::select! { _=worker=>panic!("worker exited"), _=driver=>{} }
        })
        .await
        .unwrap();
    });
}
