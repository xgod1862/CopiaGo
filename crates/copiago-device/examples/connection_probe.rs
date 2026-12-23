//! Observe paired-phone connections without setting either clipboard.

use std::process::ExitCode;

#[cfg(windows)]
fn main() -> ExitCode {
    // Match the app worker: unoptimized CoreDevice futures can exhaust
    // the Windows main thread stack during a real handshake.
    #[cfg(debug_assertions)]
    let result = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(windows::run)
        .expect("start probe worker")
        .join()
        .expect("probe worker panicked");
    #[cfg(not(debug_assertions))]
    let result = windows::run();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("connection_probe: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("connection_probe requires Windows");
    ExitCode::FAILURE
}

#[cfg(windows)]
mod windows {
    use std::{
        cell::{Cell, RefCell},
        env,
        ops::ControlFlow,
        time::{Duration, Instant},
    };

    use copiago_core::{
        clip::FileOffer,
        files::MAX_FILE_BYTES,
        paths::{RunMode, data_dir},
    };
    use copiago_device::{
        ConnState, DeviceCommand, DeviceEvent, DeviceRunOptions, FileTransferError, HostSignal,
        run_device,
    };
    use tokio::sync::mpsc;

    const USAGE: &str = "usage: connection_probe [--seconds N] [--simulate-resume] [--write-device-data] [--install-developer-image] [--check-expired-offer]";

    pub(super) fn run() -> Result<(), &'static str> {
        let mut seconds = 30;
        let mut write = false;
        let mut install_ddi = false;
        let mut resume = false;
        let mut check_expiry = false;
        let mut args = env::args_os().skip(1);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--seconds") => {
                    seconds = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<u32>().ok())
                        .filter(|&seconds| seconds > 0)
                        .ok_or(USAGE)?;
                }
                Some("--write-device-data") => write = true,
                Some("--install-developer-image") => install_ddi = true,
                Some("--simulate-resume") => resume = true,
                Some("--check-expired-offer") => check_expiry = true,
                _ => return Err(USAGE),
            }
        }
        if env::var_os("ICB_DATA_DIR").is_none_or(|path| path.is_empty()) {
            return Err("set ICB_DATA_DIR to a protected copy of the CopiaGo data directory");
        }
        let root =
            data_dir(RunMode::Development).map_err(|_| "could not resolve data directory")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "could not start runtime")?;

        let options = DeviceRunOptions {
            persist_device_data: write || install_ddi,
            allow_developer_setup: install_ddi,
            ..DeviceRunOptions::default()
        };
        let started = Instant::now();
        let connected = Cell::new(0);
        let resume_at = Cell::new(None::<Instant>);
        let first_offer = RefCell::new(None::<FileOffer>);
        let target_epoch = Cell::new(0);
        let expiry_requested = Cell::new(false);
        let expiry_verified = Cell::new(false);
        let (send, mut commands) = mpsc::channel(1);
        let (signal, signals) = mpsc::channel(1);
        let worker = run_device(&root, options.clone(), &mut commands, signals, |event| {
            let elapsed = started.elapsed().as_millis();
            match event {
                DeviceEvent::Status(ConnState::Connected { wireless }, _) => {
                    println!("elapsed_ms={elapsed} connected wireless={wireless}");
                    connected.set(connected.get() + 1);
                    if let Some(requested) = resume_at.take() {
                        println!(
                            "simulated_resume_recovery_ms={}",
                            requested.elapsed().as_millis()
                        );
                    }
                    if resume && connected.get() == 1 {
                        resume_at.set(Some(Instant::now()));
                        if signal.try_send(HostSignal::Resumed).is_ok() {
                            println!("elapsed_ms={elapsed} simulated_resume");
                        }
                    }
                }
                DeviceEvent::Status(state, text) => {
                    *first_offer.borrow_mut() = None;
                    println!(
                        "elapsed_ms={elapsed} state={state:?} {}",
                        text.render(options.language)
                    );
                }
                DeviceEvent::DeveloperServicesMissing { wireless } => {
                    println!("elapsed_ms={elapsed} developer_services_missing wireless={wireless}");
                }
                DeviceEvent::SetupProgress(stage, progress) => {
                    println!(
                        "elapsed_ms={elapsed} setup_progress stage={stage:?} received={} total={:?} bytes_per_second={}",
                        progress.received_bytes, progress.total_bytes, progress.bytes_per_second,
                    );
                }
                DeviceEvent::DeviceInfo(info) => {
                    println!(
                        "elapsed_ms={elapsed} device_info name_present={} model_present={} os_version_present={}",
                        !info.name.is_empty(),
                        !info.model.is_empty(),
                        !info.os_version.is_empty(),
                    );
                }
                DeviceEvent::Clip {
                    while_disconnected, ..
                } => {
                    println!(
                        "elapsed_ms={elapsed} clip_received while_disconnected={while_disconnected}"
                    );
                }
                DeviceEvent::FileTargetChanged(epoch) => {
                    target_epoch.set(epoch);
                    first_offer.borrow_mut().take();
                }
                DeviceEvent::FileOffer(offer, _) => {
                    println!("elapsed_ms={elapsed} file_offered");
                    if check_expiry && !expiry_requested.get() && offer.change.is_some() {
                        let mut first = first_offer.borrow_mut();
                        if first.as_ref().is_some_and(|old| old.change != offer.change) {
                            let old = first.take().unwrap();
                            if send
                                .try_send(DeviceCommand::FetchOffer {
                                    offer: old,
                                    id: 1,
                                    target: target_epoch.get(),
                                    folder: None,
                                    auto: None,
                                })
                                .is_ok()
                            {
                                expiry_requested.set(true);
                                println!("elapsed_ms={elapsed} expired_offer_requested");
                            }
                        } else if first.is_none()
                            && offer.data.is_none()
                            && (1..=MAX_FILE_BYTES).contains(&offer.size)
                        {
                            *first = Some(offer);
                            println!("elapsed_ms={elapsed} first_promised_offer_saved");
                        }
                    }
                }
                DeviceEvent::FileResult(1, Err(FileTransferError::OfferExpired))
                    if check_expiry =>
                {
                    expiry_verified.set(true);
                    println!("elapsed_ms={elapsed} offer_expired");
                }
                DeviceEvent::FileResult(1, Err(error)) if check_expiry => {
                    println!("elapsed_ms={elapsed} file_failed reason={error}");
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        runtime.block_on(async {
            tokio::join!(worker, async {
                tokio::time::sleep(Duration::from_secs(u64::from(seconds))).await;
                let _ = send.send(DeviceCommand::Shutdown).await;
            });
        });
        if connected.get() == 0 {
            return Err("no connection was ready during the probe");
        }
        if resume && connected.get() < 2 {
            return Err("connection was not restored after simulated resume");
        }
        if check_expiry && !expiry_verified.get() {
            return Err("expired file offer was not confirmed");
        }
        Ok(())
    }
}
