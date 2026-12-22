use super::*;
use std::{cell::Cell, future::pending, rc::Rc};
use tokio::time::{sleep, timeout};

const DISCOVERY: Duration = Duration::from_secs(5);
const QUICK: Duration = Duration::from_millis(1500);
const V4: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);
const V6: SocketAddr = SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), 1);

fn once(batch: Vec<SocketAddr>) -> impl AsyncFnMut() -> Option<Vec<SocketAddr>> {
    let mut first = Some(batch);
    async move || first.take()
}

#[tokio::test(start_paused = true)]
async fn first_connection_and_reconnect_use_fresh_matches_without_waiting_for_tcp_timeout() {
    for (slow, good, delay_ms) in [(V4, V6, 0), (V6, V4, 0), (V4, V6, 850)] {
        let start = Instant::now();
        let mut sent = 0;
        let mut stats = Stats::default();
        let (winner, attempt) = connect(
            start + DISCOVERY,
            false,
            async || match sent {
                0 => {
                    sent += 1;
                    Some(vec![slow])
                }
                1 => {
                    sleep_until(start + Duration::from_millis(delay_ms)).await;
                    sent += 1;
                    Some(vec![slow, good, good])
                }
                _ => pending().await,
            },
            |addr| async move {
                if addr == slow {
                    pending().await
                } else {
                    Ok(addr)
                }
            },
            async |addr, socket, _| {
                assert_eq!(addr, socket);
                sleep(Duration::from_millis(100)).await;
                Ok::<_, ()>(addr)
            },
            &mut stats,
            |_, _, _, _| unreachable!(),
        )
        .await
        .unwrap();
        // Simulate the initial clipboard snapshot after the tunnel is ready.
        sleep(Duration::from_millis(25)).await;
        let expected = delay_ms.max(250);
        assert_eq!(winner, good);
        assert_eq!(attempt.index, 2);
        assert_eq!(attempt.start - start, Duration::from_millis(expected));
        assert_eq!(start.elapsed(), Duration::from_millis(expected + 125));
        assert_eq!(
            (stats.candidates, stats.attempts, stats.handshakes),
            (2, 2, 1)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn handshake_failures_try_the_next_connected_socket_in_order() {
    for stage in ["pair_validate", "tls", "rsd_handshake"] {
        let mut verified = Vec::new();
        let mut stats = Stats::default();
        let start = Instant::now();
        let mut first = Some(vec![V4]);
        let mut second = Some(vec![V6]);
        let (winner, _) = connect(
            start + DISCOVERY,
            false,
            async || {
                if first.is_some() {
                    return first.take();
                }
                sleep_until(start + Duration::from_millis(300)).await;
                second.take()
            },
            |addr| async move { Ok(addr) },
            async |addr, socket, progress| {
                verified.push(addr);
                if addr == V4 {
                    progress.enter(stage);
                    sleep(Duration::from_millis(400)).await;
                    Err(stage)
                } else {
                    Ok(socket)
                }
            },
            &mut stats,
            |attempt, progress, error, stats| {
                assert_eq!(attempt.endpoint, V4);
                assert_eq!(stats.connected, 2);
                assert_eq!(progress.step, stage);
                assert_eq!(error, Failure::Handshake(stage));
            },
        )
        .await
        .unwrap();
        assert_eq!(winner, V6);
        assert_eq!(verified, [V4, V6]);
        assert_eq!(stats.dial_time, Duration::ZERO);
        assert_eq!(stats.queued_time, Duration::from_millis(100));
        assert_eq!(stats.handshake_time, Duration::ZERO);
        assert_eq!(start.elapsed(), Duration::from_millis(400));
    }
}

#[tokio::test(start_paused = true)]
async fn late_single_match_keeps_ten_seconds_even_if_another_tcp_dial_fails() {
    for batch in [vec![V4], vec![V4, V6]] {
        let start = Instant::now();
        let mut batch = Some(batch);
        let mut stats = Stats::default();
        let (_, attempt) = connect(
            start + DISCOVERY,
            false,
            async || {
                sleep_until(start + Duration::from_secs(4)).await;
                if batch.is_some() {
                    batch.take()
                } else {
                    pending().await
                }
            },
            |addr| async move {
                if addr == V6 {
                    pending().await
                } else {
                    sleep(Duration::from_secs(3)).await;
                    Ok(())
                }
            },
            async |_, _, _| {
                sleep(Duration::from_secs(6)).await;
                Ok::<_, ()>(())
            },
            &mut stats,
            |_, progress, error, _| {
                assert_eq!(progress.step, "tcp");
                assert_eq!(error, Failure::Unreachable);
            },
        )
        .await
        .unwrap();
        assert_eq!(stats.first_match, Some(attempt.start));
        assert_eq!(attempt.start - start, Duration::from_secs(4));
        assert_eq!(start.elapsed(), Duration::from_secs(13));
    }
}

#[tokio::test(start_paused = true)]
async fn stalled_handshake_yields_to_ready_backup_or_usb() {
    for quick in [false, true] {
        let start = Instant::now();
        let result = connect(
            start + if quick { QUICK } else { DISCOVERY },
            quick,
            once(if quick { vec![V4] } else { vec![V4, V6] }),
            |_| async { Ok(()) },
            async |addr, _, progress| {
                if addr == V4 {
                    progress.enter("tls");
                    pending().await
                } else {
                    Ok::<_, ()>(addr)
                }
            },
            &mut Stats::default(),
            |_, progress, error, _| {
                assert_eq!(progress.step, "tls");
                assert_eq!(error, Failure::Timeout);
            },
        )
        .await
        .map(|(addr, _)| addr);
        assert_eq!(result, if quick { Err(Failure::Timeout) } else { Ok(V6) });
        assert_eq!(start.elapsed(), ENDPOINT_TIMEOUT);
    }
}

#[tokio::test(start_paused = true)]
async fn no_match_and_tcp_failure_do_not_mask_handshake_errors() {
    for (batch, expected) in [
        (vec![], Failure::NoEndpoint),
        (vec![V6], Failure::Unreachable),
        (vec![V4, V6], Failure::Connect),
    ] {
        let result = connect(
            Instant::now() + QUICK,
            true,
            once(batch),
            |addr| async move {
                if addr == V6 {
                    pending().await
                } else {
                    Err::<(), _>(io::ErrorKind::ConnectionRefused.into())
                }
            },
            async |_, _, _| Err::<(), _>("pair_validate"),
            &mut Stats::default(),
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(result.err(), Some(expected));
    }
    let result = connect(
        Instant::now() + DISCOVERY,
        false,
        once(vec![V4, V6]),
        |addr| async move { if addr == V6 { pending().await } else { Ok(()) } },
        async |_, _, _| Err::<(), _>("pair_validate"),
        &mut Stats::default(),
        |_, _, _, _| {},
    )
    .await;
    assert_eq!(result.err(), Some(Failure::Handshake("pair_validate")));
}

#[tokio::test(start_paused = true)]
async fn success_and_cancellation_release_scan_dials_and_spare_sockets() {
    for cancel in [false, true] {
        let live = Rc::new(());
        let scan = Rc::clone(&live);
        let mut batch = Some(
            (1..20)
                .map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
                .collect(),
        );
        let peak = Cell::new(0);
        let mut stats = Stats::default();
        let result = timeout(
            Duration::from_secs(1),
            connect(
                Instant::now() + DISCOVERY,
                false,
                async move || {
                    let _guard = &scan;
                    if batch.is_some() {
                        batch.take()
                    } else {
                        pending().await
                    }
                },
                |addr| {
                    let socket = Rc::clone(&live);
                    peak.set(peak.get().max(Rc::strong_count(&live) - 2));
                    async move {
                        if addr.port() == 3 {
                            pending().await
                        } else {
                            Ok(socket)
                        }
                    }
                },
                async |_, _socket, _| {
                    if cancel {
                        pending().await
                    } else {
                        sleep(Duration::from_millis(750)).await;
                        Ok::<_, ()>(())
                    }
                },
                &mut stats,
                |_, _, _, _| unreachable!(),
            ),
        )
        .await;
        assert_eq!(result.is_err(), cancel);
        assert_eq!(peak.get(), 2, "one handshake and one connected backup");
        assert_eq!(Rc::strong_count(&live), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn second_handshake_progress_cannot_rearm_an_expired_shared_deadline() {
    let third = SocketAddr::from(([127, 0, 0, 1], 2));
    let start = Instant::now();
    let result = connect(
        start + DISCOVERY,
        false,
        once(vec![V4, V6, third]),
        |addr| async move { Ok(addr) },
        async |addr, socket, progress| {
            if addr == V4 {
                sleep(Duration::from_millis(300)).await;
                return Err(());
            }
            if addr == V6 {
                sleep(Duration::from_millis(3900)).await;
                progress.enter("tls");
                // Bound the regression even when paused time cannot advance.
                let mut polls = 0;
                std::future::poll_fn(|_| {
                    polls += 1;
                    assert!(polls < 32, "expired timer repeatedly polled the handshake");
                    std::task::Poll::<()>::Pending
                })
                .await;
            }
            Ok(socket)
        },
        &mut Stats::default(),
        |_, _, _, _| {},
    )
    .await;
    assert_eq!(result.map(|(addr, _)| addr), Ok(third));
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[tokio::test(start_paused = true)]
async fn a_stalled_second_handshake_leaves_time_for_a_connected_third_address() {
    let third = SocketAddr::from(([127, 0, 0, 1], 2));
    let start = Instant::now();
    let mut stats = Stats::default();
    let result = connect(
        start + DISCOVERY,
        false,
        once(vec![V4, V6, third]),
        |addr| async move { Ok(addr) },
        async |addr, socket, progress| {
            if addr == third {
                return Ok::<_, ()>(socket);
            }
            if addr == V4 {
                sleep(Duration::from_millis(3900)).await;
                progress.enter("tls");
                sleep(Duration::from_millis(1100)).await;
                progress.enter("rsd_handshake");
            }
            pending().await
        },
        &mut stats,
        |_, _, _, _| {},
    )
    .await;
    assert_eq!(result.map(|(addr, _)| addr), Ok(third));
    assert_eq!(stats.handshakes, 3);
    assert!(start.elapsed() < CONNECT_TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn silent_discovery_and_stalled_connections_obey_separate_deadlines() {
    for (batch, expected, limit) in [
        (None, Failure::NoEndpoint, QUICK),
        (Some(vec![V4]), Failure::Timeout, CONNECT_TIMEOUT),
        (
            Some(vec![V4, V6, SocketAddr::from(([127, 0, 0, 1], 2))]),
            Failure::Timeout,
            CONNECT_TIMEOUT,
        ),
    ] {
        let start = Instant::now();
        let mut batch = batch;
        let result = connect(
            start + QUICK,
            limit == QUICK,
            async || match batch.take() {
                Some(addresses) => Some(addresses),
                None => pending().await,
            },
            |_| async { Ok(()) },
            async |_, _, _| pending::<Result<(), ()>>().await,
            &mut Stats::default(),
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(result.err(), Some(expected));
        assert_eq!(start.elapsed(), limit);
    }
}

#[tokio::test(start_paused = true)]
async fn second_interface_can_win_before_three_silent_addresses_time_out() {
    let start = Instant::now();
    let mut groups = 0;
    let (winner, attempt) = connect(
        start + DISCOVERY,
        false,
        async || match groups {
            0 => {
                groups = 1;
                Some(vec![V4, V6])
            }
            1 => {
                sleep_until(start + Duration::from_millis(400)).await;
                groups = 2;
                Some(vec![
                    SocketAddr::new(V4.ip(), 2),
                    SocketAddr::new(V6.ip(), 2),
                ])
            }
            _ => None,
        },
        |address| async move {
            if address.is_ipv6() && address.port() == 2 {
                Ok(())
            } else {
                pending().await
            }
        },
        async |address, _, _| Ok::<_, ()>(address),
        &mut Stats::default(),
        |_, _, _, _| {},
    )
    .await
    .unwrap();
    assert_eq!(winner, SocketAddr::new(V6.ip(), 2));
    assert_eq!(attempt.start - start, 3 * STAGGER);
}

#[tokio::test(start_paused = true)]
async fn a_backup_connected_after_six_seconds_cannot_expire_the_current_turn_retroactively() {
    for stalled in [false, true] {
        let start = Instant::now();
        let mut first = Some(vec![V4]);
        let mut second = Some(vec![V6]);
        let result = connect(
            start + DISCOVERY,
            false,
            async || {
                if first.is_some() {
                    return first.take();
                }
                sleep_until(start + Duration::from_millis(4500)).await;
                second.take()
            },
            |addr| async move {
                if addr == V6 {
                    sleep(Duration::from_millis(2500)).await;
                }
                Ok(addr)
            },
            async |addr, socket, progress| {
                if addr == V6 {
                    return if stalled {
                        Ok(socket)
                    } else {
                        Err("pair_validate")
                    };
                }
                sleep(Duration::from_millis(6800)).await;
                progress.enter("rsd_handshake");
                if stalled {
                    return pending().await;
                }
                sleep(Duration::from_millis(400)).await;
                Ok(socket)
            },
            &mut Stats::default(),
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(
            result.map(|(addr, _)| addr),
            Ok(if stalled { V6 } else { V4 })
        );
        assert!(start.elapsed() <= Duration::from_secs(8));
    }
}

#[tokio::test(start_paused = true)]
async fn late_backup_gives_rsd_time_to_finish_but_takes_over_if_it_stalls() {
    for stalled in [false, true] {
        let start = Instant::now();
        let mut first = Some(vec![V4]);
        let mut second = Some(vec![V6]);
        let mut stats = Stats::default();
        let result = connect(
            start + DISCOVERY,
            false,
            async || {
                if first.is_some() {
                    return first.take();
                }
                sleep_until(start + Duration::from_millis(4500)).await;
                second.take()
            },
            |addr| async move { Ok(addr) },
            async |addr, socket, progress| {
                if addr == V6 {
                    return if stalled {
                        Ok(socket)
                    } else {
                        Err("pair_validate")
                    };
                }
                sleep(Duration::from_secs(4)).await;
                progress.enter("rsd_handshake");
                if stalled {
                    return pending().await;
                }
                sleep(Duration::from_secs(1)).await;
                Ok(socket)
            },
            &mut stats,
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(stats.connected, 2);
        if stalled {
            assert_eq!(result.map(|(addr, _)| addr), Ok(V6));
            assert_eq!(stats.handshakes, 2);
            assert_eq!(start.elapsed(), Duration::from_millis(5500));
        } else {
            assert_eq!(result.map(|(addr, _)| addr), Ok(V4));
            assert_eq!(stats.handshakes, 1);
            assert_eq!(start.elapsed(), Duration::from_secs(5));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn duplicate_ads_cannot_extend_scan_or_delay_usb_fallback() {
    for quick in [false, true] {
        let start = Instant::now();
        let mut first = Some(vec![V4]);
        let mut stats = Stats::default();
        let result = connect(
            start + if quick { QUICK } else { DISCOVERY },
            quick,
            async || {
                if first.is_some() {
                    return first.take();
                }
                // Like a live scan, keep returning duplicate advertisements.
                sleep(Duration::from_millis(100)).await;
                Some(vec![V4])
            },
            |_| async { Err::<(), _>(io::ErrorKind::ConnectionRefused.into()) },
            async |_, _, _| Ok::<_, ()>(()),
            &mut stats,
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(result.err(), Some(Failure::Connect));
        assert_eq!(stats.attempts, 1);
        let expected = if quick { STAGGER } else { DISCOVERY };
        assert_eq!(start.elapsed(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn fast_failure_allows_late_interfaces_and_keeps_the_full_scan_until_ipv4() {
    for (bad, good, quick, delay_ms) in [
        (V4, V6, false, 850),
        (V4, V6, false, 1200),
        (V4, V6, false, 4900),
        (V6, V4, false, 1200),
        (V6, V4, true, 400),
        (V6, V4, false, 4900),
        (V6, V4, true, 1400),
    ] {
        let start = Instant::now();
        let mut first = Some(vec![bad]);
        let mut second = Some(vec![good]);
        let result = connect(
            start + if quick { QUICK } else { DISCOVERY },
            quick,
            async || {
                if first.is_some() {
                    return first.take();
                }
                sleep_until(start + Duration::from_millis(delay_ms)).await;
                second.take()
            },
            |addr| async move {
                if addr == bad {
                    Err(io::ErrorKind::NetworkUnreachable.into())
                } else {
                    Ok(addr)
                }
            },
            async |_, socket, _| Ok::<_, ()>(socket),
            &mut Stats::default(),
            |_, _, _, _| {},
        )
        .await;
        assert_eq!(result.map(|(addr, _)| addr), Ok(good));
        assert_eq!(start.elapsed(), Duration::from_millis(delay_ms));
    }
}

#[tokio::test(start_paused = true)]
async fn advancing_handshake_keeps_its_turn_but_reserves_time_for_backup_and_usb() {
    for (quick, stalled) in [(false, false), (false, true), (true, false)] {
        let start = Instant::now();
        let mut stats = Stats::default();
        let result = connect(
            start + if quick { QUICK } else { DISCOVERY },
            quick,
            once(vec![V4, V6]),
            |addr| async move {
                if addr == V6 {
                    sleep_until(start + Duration::from_secs(2)).await;
                }
                Ok(addr)
            },
            async |addr, socket, progress| {
                if addr == V6 {
                    return if stalled {
                        Ok(socket)
                    } else {
                        Err("pair_validate")
                    };
                }
                for step in ["pair_validate", "create_listener", "tls", "rsd_connect"] {
                    sleep(Duration::from_secs(1)).await;
                    progress.enter(step);
                }
                sleep(Duration::from_secs(1)).await;
                if stalled {
                    progress.enter("rsd_handshake");
                    return pending().await;
                }
                Ok(socket)
            },
            &mut stats,
            |_, _, _, _| {},
        )
        .await;
        let winner = result.map(|(addr, _)| addr);
        if quick {
            assert_eq!(winner, Err(Failure::Handshake("pair_validate")));
            assert_eq!(start.elapsed(), ENDPOINT_TIMEOUT);
        } else if stalled {
            assert_eq!(winner, Ok(V6));
            assert_eq!(stats.handshakes, 2);
            assert_eq!(start.elapsed(), CONNECT_TIMEOUT - ENDPOINT_TIMEOUT);
        } else {
            assert_eq!(winner, Ok(V4));
            assert_eq!(stats.handshakes, 1);
            assert_eq!(start.elapsed(), Duration::from_secs(5));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn summary_runs_once_on_start_error_success_and_cancellation() {
    let mut reports = Vec::new();
    for outcome in [Some(Err("Discovery")), Some(Ok(())), None] {
        let operation = with_summary(
            async |stats| {
                if let Some(result) = outcome {
                    return result;
                }
                connect(
                    Instant::now() + DISCOVERY,
                    false,
                    once(vec![V4]),
                    |_| async { Ok(()) },
                    async |_, _, _| pending::<Result<(), ()>>().await,
                    stats,
                    |_, _, _, _| {},
                )
                .await
                .unwrap();
                unreachable!()
            },
            |stats, result| reports.push((stats.attempts, stats.handshakes, result)),
        );
        assert_eq!(timeout(STAGGER, operation).await.ok(), outcome);
    }
    assert_eq!(
        reports,
        [
            (0, 0, Some(Err("Discovery"))),
            (0, 0, Some(Ok(()))),
            (1, 1, None)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn slow_dial_cannot_take_the_turn_of_a_connected_backup() {
    let started = Instant::now();
    let (winner, _) = connect(
        started + DISCOVERY,
        false,
        once(vec![V6, V4]),
        |addr| async move {
            let delay = if addr.is_ipv6() { 3500 } else { 3600 };
            sleep_until(started + Duration::from_millis(delay)).await;
            Ok(addr)
        },
        async |addr, socket, _| {
            if addr == V6 {
                return pending().await;
            }
            sleep(Duration::from_millis(3200)).await;
            Ok::<_, ()>(socket)
        },
        &mut Stats::default(),
        |_, _, _, _| {},
    )
    .await
    .unwrap();
    assert_eq!(winner, V4);
    assert_eq!(started.elapsed(), Duration::from_millis(9200));
}

#[tokio::test(start_paused = true)]
async fn tcp_summary_distinguishes_refusal_and_deadline_without_recording_addresses() {
    for refused in [false, true] {
        let mut stats = Stats::default();
        let result = connect(
            Instant::now() + DISCOVERY,
            false,
            once(vec![V4]),
            |_| async {
                if refused {
                    Err::<(), _>(io::Error::from(io::ErrorKind::ConnectionRefused))
                } else {
                    pending().await
                }
            },
            async |_, _, _| Ok::<_, ()>(()),
            &mut stats,
            |_, _, _, _| {},
        )
        .await;
        let (expected, kind) = if refused {
            (Failure::Connect, io::ErrorKind::ConnectionRefused)
        } else {
            (Failure::Unreachable, io::ErrorKind::TimedOut)
        };
        assert_eq!(result.err(), Some(expected));
        assert_eq!(stats.last_tcp_error, Some((kind, None)));
    }
}
