//! Shared connection between the desktop message loop and the device thread.

use std::{
    io,
    ops::ControlFlow,
    path::PathBuf,
    sync::mpsc,
    thread::{self, JoinHandle},
};

use copiago_device::{DeviceCommand, DeviceEvent, DeviceRunOptions, HostSignal, run_device};
use tokio::sync::mpsc as tokio_mpsc;

use crate::window::WindowWaker;

pub(super) struct DeviceWorker {
    pub commands: tokio_mpsc::Sender<DeviceCommand>,
    pub signals: tokio_mpsc::Sender<HostSignal>,
    pub events: mpsc::Receiver<DeviceEvent>,
    thread: JoinHandle<io::Result<()>>,
}

impl DeviceWorker {
    pub fn start(
        data_dir: PathBuf,
        options: DeviceRunOptions,
        waker: WindowWaker,
    ) -> io::Result<Self> {
        let (commands, mut receive_commands) = tokio_mpsc::channel(4);
        let (signals, receive_signals) = tokio_mpsc::channel(2);
        let (send_events, events) = mpsc::channel();
        let builder = thread::Builder::new().name("copiago-device".to_owned());
        // Debug builds keep large temporary copies of nested tunnel futures
        // while polling them. Reserve extra stack only on this worker.
        #[cfg(debug_assertions)]
        let builder = builder.stack_size(8 * 1024 * 1024);
        let thread = builder.spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| {
                    // One timer per process, independent of connection churn. Sleep
                    // rather than catching up missed ticks after a system resume.
                    runtime.spawn(async {
                        loop {
                            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                            use copiago_core::diagnostic;
                            diagnostic::event(format_args!("{}", diagnostic::health::snapshot()));
                        }
                    });
                    runtime.block_on(run_device(
                        &data_dir,
                        options,
                        &mut receive_commands,
                        receive_signals,
                        |event| {
                            if send_events.send(event).is_err() || !waker.device_event() {
                                return ControlFlow::Break(());
                            }
                            ControlFlow::Continue(())
                        },
                    ));
                });
            waker.worker_exited();
            result
        })?;
        Ok(Self {
            commands,
            signals,
            events,
            thread,
        })
    }

    pub fn shutdown(self) -> io::Result<()> {
        let _ = self.commands.try_send(DeviceCommand::Shutdown);
        drop(self.commands);
        drop(self.signals);
        drop(self.events);
        self.thread
            .join()
            .map_err(|_| io::Error::other("device thread panicked"))?
    }
}
