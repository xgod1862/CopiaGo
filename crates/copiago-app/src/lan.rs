//! One explicitly authorized, short-lived download on a selected private IPv4
//! interface. This is unencrypted HTTP, kept separate from paired transports.
mod http;
#[cfg(test)]
mod tests;

use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

const CLAIM_TTL: Duration = Duration::from_secs(300);
const TRANSFER_TTL: Duration = Duration::from_secs(3600);
const RETRY_GRACE: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    pub address: Ipv4Addr,
    pub prefix: u8,
}

impl Network {
    fn allows(self, client: Ipv4Addr) -> bool {
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix.min(32)))
            .unwrap_or(0);
        (1..=32).contains(&self.prefix)
            && client.is_private()
            && self.address.is_private()
            && (self.address.to_bits() ^ client.to_bits()) & mask == 0
    }
}

#[derive(Default, Clone)]
pub struct Control {
    cancelled: Arc<AtomicBool>,
    allowed: Arc<AtomicBool>,
}

impl Control {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub fn approve(&self) {
        self.allowed.store(true, Ordering::Release);
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Event {
    Ready(String),
    Confirm(Ipv4Addr, String),
    Sending,
    Waiting,
    Sent,
    Closed,
    Expired,
}

pub struct Download<R> {
    pub name: String,
    pub file: R,
    pub size: u64,
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("random source unavailable"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// A single worker owns all claim state. Browser prefetch/HEAD cannot claim
/// anything. The scan URL is insufficient once a browser claims the session.
struct Session {
    host: String,
    root: String,
    cookie: String,
    code: String,
    owner: Option<Ipv4Addr>,
    until: Instant,
    accept_until: Option<Instant>,
    control: Control,
    events: Sender<Event>,
    approved: bool,
    covered: Vec<Range<u64>>,
    sent: bool,
    english: bool,
}

impl Session {
    fn new(
        host: String,
        control: Control,
        events: Sender<Event>,
        english: bool,
    ) -> io::Result<Self> {
        let code = getrandom::u32().map_err(|_| io::Error::other("random source unavailable"))?;
        Ok(Self {
            host,
            root: format!("/{}", random_id()?),
            cookie: format!("cg={}", random_id()?),
            code: format!("{:06}", code % 1_000_000),
            owner: None,
            accept_until: None,
            until: Instant::now() + CLAIM_TTL,
            control,
            events,
            approved: false,
            covered: Vec::new(),
            sent: false,
            english,
        })
    }

    fn active(&self) -> bool {
        self.transfer_active() && self.accept_until.is_none_or(|end| Instant::now() < end)
    }

    /// The retry grace limits new requests, not the body of an admitted download.
    fn transfer_active(&self) -> bool {
        !self.control.stopped() && Instant::now() < self.until
    }

    fn event(&self, event: Event) {
        if self.events.send(event).is_err() {
            self.control.cancel();
        }
    }

    fn update(&mut self) {
        if self.active()
            && self.owner.is_some()
            && !self.approved
            && self.control.allowed.load(Ordering::Acquire)
        {
            self.approved = true;
            self.until = Instant::now() + TRANSFER_TTL;
        }
    }

    /// Count only completed response bodies. Never count HEAD, failed writes
    /// or duplicate byte ranges as completion. Bound fragmented request state.
    fn complete(&mut self, mut part: Range<u64>, size: u64) {
        if self.sent {
            return;
        }
        self.covered.retain(|old| {
            if old.end < part.start || old.start > part.end {
                return true;
            }
            part.start = part.start.min(old.start);
            part.end = part.end.max(old.end);
            false
        });
        if part == (0..size) {
            self.sent = true;
            self.accept_until = Some(Instant::now() + RETRY_GRACE);
            self.event(Event::Sent);
        } else if self.covered.len() < 256 {
            self.covered.push(part);
        }
    }

    fn serve(
        &mut self,
        peer: Ipv4Addr,
        mut socket: TcpStream,
        file: &mut Download<impl Read + Seek>,
    ) -> io::Result<()> {
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_millis(600)))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut buffer = [0; 8192];
        let mut used = 0;
        let start = Instant::now();
        while self.active() && start.elapsed() < Duration::from_secs(3) {
            let n = socket.read(&mut buffer[used..])?;
            if n == 0 {
                return Ok(());
            }
            used += n;
            if buffer[..used].windows(4).any(|x| x == b"\r\n\r\n") {
                break;
            }
        }
        self.update();
        if !self.active() {
            return Ok(());
        }
        let Some(request) = http::parse(&buffer[..used], &self.host, &self.root) else {
            return http::deny(&mut socket);
        };
        if let Some(owner) = self.owner {
            if owner != peer || !request.has_cookie(&self.cookie) {
                return http::deny(&mut socket);
            }
        } else if request.route == http::Route::Claim {
            self.owner = Some(peer);
            self.event(Event::Confirm(peer, self.code.clone()));
            return http::redirect(&mut socket, &self.root, Some(&self.cookie));
        }
        match request.route {
            http::Route::Claim => http::redirect(&mut socket, &self.root, None),
            http::Route::Landing => http::page(
                &mut socket,
                &self.root,
                self.english,
                self.owner.map(|_| self.code.as_str()),
                self.approved,
                request.head,
            ),
            http::Route::File if self.approved => {
                let Ok(range) = http::range(request.range, file.size) else {
                    return http::unsatisfiable(&mut socket, file.size);
                };
                file.file.seek(SeekFrom::Start(range.start))?;
                http::headers(
                    &mut socket,
                    &file.name,
                    file.size,
                    &range,
                    request.range.is_some(),
                )?;
                if request.head {
                    return Ok(());
                }
                if !self.sent {
                    self.event(Event::Sending);
                }
                let result = self.send_body(&mut socket, file, range);
                if !self.sent && self.active() {
                    self.event(Event::Waiting);
                }
                result
            }
            _ => http::deny(&mut socket),
        }
    }
    fn send_body(
        &mut self,
        socket: &mut impl Write,
        file: &mut Download<impl Read + Seek>,
        range: Range<u64>,
    ) -> io::Result<()> {
        let mut left = range.end - range.start;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 && self.transfer_active() {
            let count = left.min(buf.len() as u64) as usize;
            file.file.read_exact(&mut buf[..count])?;
            if !self.transfer_active() {
                return Ok(());
            }
            socket.write_all(&buf[..count])?;
            left -= count as u64;
        }
        if left == 0 && self.transfer_active() {
            socket.flush()?;
            self.complete(range, file.size);
        }
        Ok(())
    }
}

/// Never bind all interfaces, create firewall rules, log the URL or serve paths
/// supplied by the client. Network changes and dialog closure revoke the session.
pub fn run(
    network: Network,
    mut file: Download<impl Read + Seek>,
    control: Control,
    events: Sender<Event>,
    english: bool,
) -> io::Result<()> {
    if !network.allows(network.address) || control.stopped() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let listener = TcpListener::bind((network.address, 0))?;
    listener.set_nonblocking(true)?;
    let mut session = Session::new(listener.local_addr()?.to_string(), control, events, english)?;
    session.event(Event::Ready(format!(
        "http://{}{}",
        session.host, session.root
    )));
    while session.active() {
        session.update();
        match listener.accept() {
            Ok((stream, std::net::SocketAddr::V4(addr))) if network.allows(*addr.ip()) => {
                // A cancelled preview or a failed range request may be retried.
                let _ = session.serve(*addr.ip(), stream, &mut file);
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40))
            }
            Err(e) => return Err(e),
        }
    }
    drop(listener);
    session.event(if session.sent || session.control.stopped() {
        Event::Closed
    } else {
        Event::Expired
    });
    Ok(())
}
