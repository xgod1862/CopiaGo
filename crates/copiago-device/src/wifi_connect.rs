//! One Wi-Fi attempt. Discovery and TCP overlap, but only one socket can
//! borrow the pairing record. No tasks or address history outlive the attempt.

use std::{collections::VecDeque, io, net::SocketAddr, pin::pin, sync::Mutex, time::Duration};

use futures_util::{StreamExt, future::OptionFuture, stream::FuturesUnordered};
use tokio::time::{Instant, sleep_until, timeout_at};

pub(crate) mod diagnostics;

const STAGGER: Duration = Duration::from_millis(250);
const HANDSHAKE_GRACE: Duration = Duration::from_secs(1);
const PROGRESS_GRACE: Duration = Duration::from_millis(1500);
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
// Let the full stagger window elapse without three silent dials blocking
// the next interface. Stop starting dials once a backup is ready.
const MAX_DIALS: usize = ENDPOINT_TIMEOUT.as_millis().div_ceil(STAGGER.as_millis()) as usize;
const MAX_ADDRESSES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure<E> {
    NoEndpoint,
    Unreachable,
    Connect,
    Timeout,
    Handshake(E),
}

impl<E> Failure<E> {
    // A later TCP failure must not mask a handshake failure.
    fn progress(&self) -> u8 {
        match self {
            Self::NoEndpoint => 0,
            Self::Unreachable => 1,
            Self::Connect => 2,
            Self::Timeout => 3,
            Self::Handshake(_) => 4,
        }
    }
}

#[derive(Default)]
pub(crate) struct Stats {
    pub first_match: Option<Instant>,
    pub last_failure: Option<Instant>,
    /// No socket addresses or error strings in exported diagnostics.
    pub last_tcp_error: Option<(io::ErrorKind, Option<i32>)>,
    pub advertisements: usize,
    pub candidates: usize,
    pub attempts: usize,
    pub connected: usize,
    pub handshakes: usize,
    /// Only the successful candidate. Exclude time waiting for another handshake.
    pub dial_time: Duration,
    pub queued_time: Duration,
    pub handshake_time: Duration,
}

/// Report once even when a network change drops the operation mid-scan or
/// mid-handshake. An absent result means cancellation, not a failed dial.
pub(crate) async fn with_summary<T, E: Copy>(
    operation: impl AsyncFnOnce(&mut Stats) -> Result<T, E>,
    report: impl FnMut(&Stats, Option<Result<(), E>>),
) -> Result<T, E> {
    struct Summary<R, F: FnMut(&Stats, Option<R>)> {
        stats: Stats,
        outcome: Option<R>,
        report: F,
    }
    impl<R, F: FnMut(&Stats, Option<R>)> Drop for Summary<R, F> {
        fn drop(&mut self) {
            (self.report)(&self.stats, self.outcome.take());
        }
    }

    let mut summary = Summary {
        stats: Stats::default(),
        outcome: None,
        report,
    };
    let result = operation(&mut summary.stats).await;
    summary.outcome = Some(result.as_ref().map(|_| ()).map_err(|e| *e));
    result
}

#[derive(Clone, Copy)]
pub(crate) struct Attempt {
    pub endpoint: SocketAddr,
    pub index: usize,
    pub start: Instant,
}

#[derive(Clone, Copy)]
pub(crate) struct Stage {
    pub step: &'static str,
    pub since: Instant,
}

/// The timer can read progress while verification is pending. No lock crosses
/// an await point, and sharing the snapshot keeps the connection future Send.
pub(crate) struct Handshake(Mutex<Stage>);

impl Handshake {
    pub fn enter(&self, step: &'static str) {
        *self.0.lock().unwrap() = Stage {
            step,
            since: Instant::now(),
        };
    }

    fn stage(&self) -> Stage {
        *self.0.lock().unwrap()
    }
}

async fn dial_tcp<S, E>(
    attempt: Attempt,
    deadline: Instant,
    tcp: impl Future<Output = io::Result<S>>,
) -> (Attempt, Result<S, (Failure<E>, io::ErrorKind, Option<i32>)>) {
    use io::ErrorKind::{HostUnreachable, NetworkUnreachable, TimedOut};

    let limit = deadline.min(attempt.start + ENDPOINT_TIMEOUT);
    let result = timeout_at(limit, tcp)
        .await
        .unwrap_or_else(|_| Err(TimedOut.into()))
        .map_err(|error| {
            let failure = match error.kind() {
                TimedOut | HostUnreachable | NetworkUnreachable => Failure::Unreachable,
                _ => Failure::Connect,
            };
            (failure, error.kind(), error.raw_os_error())
        });
    (attempt, result)
}

/// Each discovery result contains only matched addresses, in preference order.
/// Dropping the source stops the native scan. Its next operation must be cancel-safe.
pub(crate) async fn connect<S, T, E: Copy, F: Future<Output = io::Result<S>>>(
    discovery_deadline: Instant,
    quick: bool,
    next: impl AsyncFnMut() -> Option<Vec<SocketAddr>>,
    dial: impl Fn(SocketAddr) -> F,
    mut verify: impl AsyncFnMut(SocketAddr, S, &Handshake) -> Result<T, E>,
    stats: &mut Stats,
    mut failed: impl FnMut(Attempt, &Stage, Failure<E>, &Stats),
) -> Result<(T, Attempt), Failure<E>> {
    *stats = Stats::default();
    let mut source = Some(next);
    let mut addresses = Vec::new();
    let mut dialing = FuturesUnordered::new();
    let mut ready = VecDeque::<(Attempt, S, Instant)>::new();
    let mut next_dial = Instant::now();
    let mut scan_until = discovery_deadline;
    let mut deadline = discovery_deadline;
    let mut best = Failure::NoEndpoint;

    // A single pinned handshake survives discovery and dial events. Its mutable
    // borrow ends before we start another one, including after a timeout.
    'next_socket: loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(best);
        }
        let progress = Handshake(Mutex::new(Stage {
            step: "pair_verify",
            since: now,
        }));
        let active = ready.pop_front();
        let current = active.as_ref().map(|(attempt, _, _)| *attempt);
        // The USB fast path includes the first TCP dial in its four seconds.
        // A queued backup gets its own turn, never charged for time in the queue.
        let verify_start = now;
        let handshake_start = current
            .filter(|_| quick && stats.handshakes == 0)
            .map_or(now, |attempt| attempt.start);
        let mut turn_until = handshake_start + ENDPOINT_TIMEOUT;
        let result = {
            let mut handshake = pin!(OptionFuture::from(active.map(
                |(attempt, socket, connected)| {
                    stats.dial_time = connected - attempt.start;
                    stats.queued_time = now - connected;
                    stats.handshakes += 1;
                    verify(attempt.endpoint, socket, &progress)
                }
            )));

            loop {
                let now = Instant::now();
                if now >= scan_until || addresses.len() >= MAX_ADDRESSES {
                    source = None;
                }
                let waiting = stats.attempts < addresses.len();
                if now >= deadline {
                    if current.is_some() {
                        break Err(Failure::Timeout);
                    }
                    return Err(best);
                }
                let sockets = dialing.len() + ready.len() + usize::from(current.is_some());
                let can_dial = waiting && ready.is_empty() && dialing.len() < MAX_DIALS;
                if can_dial && (sockets == 0 || now >= next_dial) {
                    let endpoint = addresses[stats.attempts];
                    stats.attempts += 1;
                    let attempt = Attempt {
                        endpoint,
                        index: stats.attempts,
                        start: now,
                    };
                    dialing.push(dial_tcp(attempt, deadline, dial(endpoint)));
                    next_dial = now + STAGGER;
                    scan_until = discovery_deadline;
                    continue;
                }

                // A live Wi-Fi scan can yield addresses from another NIC right
                // up to the deadline. Shorten it only for a waiting USB fallback
                // and only after Windows has already resolved IPv4.
                if quick && sockets == 0 && addresses.iter().any(SocketAddr::is_ipv4) {
                    scan_until = scan_until.min(now + STAGGER);
                }

                // Timer extensions must obey the same cap as the original turn.
                // Otherwise the next iteration can rearm an already expired timer.
                let mut extension_cap = deadline.checked_sub(ENDPOINT_TIMEOUT).unwrap_or(now);
                let limit = if quick {
                    deadline.min(turn_until)
                } else if let Some((_, _, connected)) = ready.front() {
                    // A late backup must not retroactively expire a handshake.
                    // Bound the extension so the backup still gets a turn.
                    let grace = HANDSHAKE_GRACE.min((deadline - *connected) / 2);
                    let turn = turn_until.max(*connected + grace);
                    // TCP setup itself may have consumed most of the first turn.
                    // Reserve four seconds for the first already-connected backup.
                    if stats.handshakes == 1 {
                        // A dial finishing after the reservation boundary can
                        // only share the time left, not reclaim elapsed time.
                        turn.min(extension_cap).max(*connected + grace)
                    } else {
                        // Split the remaining budget if a third (or later)
                        // candidate is ready. Do not charge its queue wait.
                        let both_ready = verify_start.max(*connected);
                        let split = both_ready + (deadline - both_ready) / 2;
                        extension_cap = extension_cap.min(split);
                        turn.min(split)
                    }
                } else {
                    deadline
                };
                tokio::select! {
                    biased;
                    Some(result) = &mut handshake, if current.is_some() => break result.map_err(Failure::Handshake),
                    _ = sleep_until(limit), if current.is_some() => {
                        // Recheck after polling the handshake: a stage may have
                        // advanced since the timer was armed. Reserve a full turn
                        // for the backup and never delay a waiting USB fallback.
                        if !quick && !ready.is_empty() {
                            let extended = (progress.stage().since + PROGRESS_GRACE)
                                .min(extension_cap);
                            if extended > limit {
                                turn_until = extended;
                                continue;
                            }
                        }
                        break Err(Failure::Timeout);
                    }
                    Some((attempt, result)) = dialing.next(), if !dialing.is_empty() => {
                        match result {
                            Ok(socket) => {
                                stats.connected += 1;
                                ready.push_back((attempt, socket, Instant::now()));
                                if current.is_none() {
                                    continue 'next_socket;
                                }
                            }
                            Err((error, kind, code)) => {
                                stats.last_tcp_error = Some((kind, code));
                                stats.last_failure = Some(Instant::now());
                                let tcp = Stage { step: "tcp", since: attempt.start };
                                failed(attempt, &tcp, error, stats);
                                if error.progress() >= best.progress() {
                                    best = error;
                                }
                            }
                        }
                    }
                    _ = sleep_until(next_dial), if can_dial => {}
                    item = async {
                        let next = source.as_mut().unwrap();
                        timeout_at(scan_until.min(deadline), next()).await
                    }, if source.is_some() => {
                        let Ok(Some(batch)) = item else {
                            source = None;
                            continue;
                        };
                        stats.advertisements += 1;
                        for endpoint in batch {
                            if addresses.len() < MAX_ADDRESSES && !addresses.contains(&endpoint) {
                                if addresses.is_empty() {
                                    let first = Instant::now();
                                    stats.first_match = Some(first);
                                    deadline = first + CONNECT_TIMEOUT;
                                }
                                addresses.push(endpoint);
                                stats.candidates += 1;
                            }
                        }
                    }
                    else => return Err(best),
                }
            }
        };
        let attempt = current.unwrap();
        match result {
            Ok(tunnel) => {
                stats.handshake_time = verify_start.elapsed();
                return Ok((tunnel, attempt));
            }
            Err(failure) => {
                stats.last_failure = Some(Instant::now());
                failed(attempt, &progress.stage(), failure, stats);
                if failure.progress() >= best.progress() {
                    best = failure;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
