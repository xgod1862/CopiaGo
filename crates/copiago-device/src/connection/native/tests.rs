use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use copiago_core::i18n::Language;

use super::*;

struct TestTunnel<'a> {
    has_service: bool,
    closed: &'a Cell<usize>,
}

impl PasteboardTunnel for TestTunnel<'_> {
    fn has_pasteboard(&self) -> bool {
        self.has_service
    }

    async fn close(self) {
        self.closed.set(self.closed.get() + 1);
    }
}

#[tokio::test]
async fn missing_pasteboard_installs_then_checks_one_fresh_tunnel() {
    for recovered in [true, false] {
        let states = RefCell::new(VecDeque::from([false, recovered]));
        let closed = Cell::new(0);
        let prepared = Cell::new(0);
        let events = RefCell::new(Vec::new());
        let result = open_pasteboard(
            async || {
                let has_service = states
                    .borrow_mut()
                    .pop_front()
                    .expect("at most one reconnect");
                Ok(Some(TestTunnel {
                    has_service,
                    closed: &closed,
                }))
            },
            async |_: &mut TestTunnel<'_>| {
                prepared.set(prepared.get() + 1);
                Ok(())
            },
            true,
            true,
            &|event| {
                events.borrow_mut().push(event);
                ControlFlow::Continue(())
            },
        )
        .await;
        assert_eq!(prepared.get(), 1);
        assert_eq!(closed.get(), if recovered { 1 } else { 2 });
        assert!(states.borrow().is_empty());
        let events = events.borrow();
        let [
            DeviceEvent::DeveloperServicesMissing { wireless: true },
            DeviceEvent::Status(ConnState::Connecting, reconnect),
        ] = events.as_slice()
        else {
            panic!("expected missing-service and reconnect events")
        };
        assert_eq!(
            reconnect.render(Language::En),
            "Reconnecting and checking the clipboard service…"
        );
        if recovered {
            assert!(result.unwrap().unwrap().has_service);
        } else {
            assert!(matches!(result, Err(error) if error == Failure::setup(DdiStage::Install)));
        }
    }
}

#[tokio::test]
async fn stopping_on_the_attempt_summary_skips_setup_and_fallback() {
    let opened = open_pasteboard(
        async || Ok(None),
        async |_: &mut TestTunnel<'_>| panic!("setup after stop"),
        true,
        true,
        &|_| panic!("event after stop"),
    )
    .await;
    assert!(matches!(opened, Ok(None)));
}
