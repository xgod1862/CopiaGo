//! Owns the native requests and copies callback data before handing it to Tokio.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
use std::ptr::{null, null_mut, without_provenance_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use windows_sys::Win32::Foundation::{
    DNS_REQUEST_PENDING, ERROR_BUFFER_OVERFLOW, ERROR_CANCELLED, ERROR_NO_DATA, ERROR_SUCCESS,
};
use windows_sys::Win32::NetworkManagement::Dns::{
    DNS_QUERY_REQUEST_VERSION1, DNS_RECORDW, DNS_SERVICE_BROWSE_REQUEST,
    DNS_SERVICE_BROWSE_REQUEST_0, DNS_SERVICE_CANCEL, DNS_SERVICE_INSTANCE,
    DNS_SERVICE_RESOLVE_REQUEST, DNS_TYPE_PTR, DnsFree, DnsFreeRecordList, DnsServiceBrowse,
    DnsServiceBrowseCancel, DnsServiceFreeInstance, DnsServiceResolve, DnsServiceResolveCancel,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows_sys::core::PCWSTR;

use super::{Advertisement, ScanLog};

const SERVICE: &str = "_remotepairing._tcp.local";
const MAX_IN_FLIGHT_RESOLVES: usize = 64;
const RESOLVE_COOLDOWN: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct Interface {
    ipv4_index: u32,
    ipv6_index: u32,
}

#[derive(Default)]
struct ResolveTracker {
    in_flight: HashSet<(u32, String)>,
    cooldown: HashMap<(u32, String), Instant>,
}

impl ResolveTracker {
    fn should_start(&mut self, iface: u32, key: &str, now: Instant) -> bool {
        if self.cooldown.len() > MAX_IN_FLIGHT_RESOLVES {
            self.cooldown.retain(|_, expiry| *expiry > now);
        }
        if self.in_flight.len() >= MAX_IN_FLIGHT_RESOLVES {
            return false;
        }
        let entry = (iface, key.to_owned());
        if self.in_flight.contains(&entry) {
            return false;
        }
        if self
            .cooldown
            .get(&entry)
            .is_some_and(|expiry| now < *expiry)
        {
            return false;
        }
        self.in_flight.insert(entry);
        true
    }

    fn finish(&mut self, iface: u32, key: String, had_usable_address: bool, now: Instant) {
        let entry = (iface, key);
        self.in_flight.remove(&entry);
        if had_usable_address {
            self.cooldown.insert(entry, now + RESOLVE_COOLDOWN);
        } else {
            self.cooldown.remove(&entry);
        }
    }

    fn abort(&mut self, iface: u32, key: &str) {
        self.in_flight.remove(&(iface, key.to_owned()));
    }
}

pub(super) struct Scan {
    log: ScanLog,
    browse_rx: Receiver<(Interface, String)>,
    resolve_tx: UnboundedSender<(usize, Option<Advertisement>)>,
    resolve_rx: UnboundedReceiver<(usize, Option<Advertisement>)>,
    browsers: Vec<Query>,
    resolves: BTreeMap<usize, (Query, String)>,
    tracker: ResolveTracker,
}

impl Scan {
    pub(super) fn start(log: ScanLog) -> io::Result<Self> {
        let (browse_tx, browse_rx) = mpsc::channel(64);
        let (resolve_tx, resolve_rx) = mpsc::unbounded_channel();
        let mut browsers = Vec::new();
        let mut first_error = None;
        let interfaces =
            ipv4_interfaces().inspect_err(|e| log.record(|d| d.browse_error = e.raw_os_error()))?;
        log.record(|d| d.interfaces = interfaces.len());
        for interface in interfaces {
            match Query::start(
                Kind::Browse,
                interface,
                SERVICE,
                CallbackTarget::Browse(browse_tx.clone(), log.clone()),
            ) {
                Ok(query) => browsers.push(query),
                Err(error) => {
                    log.record(|d| d.browse_error = error.raw_os_error());
                    first_error.get_or_insert(error);
                }
            }
        }
        log.record(|d| d.browsers = browsers.len());
        if browsers.is_empty()
            && let Some(error) = first_error
        {
            return Err(error);
        }
        Ok(Self {
            log,
            browse_rx,
            resolve_tx,
            resolve_rx,
            browsers,
            resolves: BTreeMap::new(),
            tracker: ResolveTracker::default(),
        })
    }

    pub(super) async fn next(&mut self) -> Option<Advertisement> {
        if self.browsers.is_empty() {
            return None;
        }
        loop {
            tokio::select! {
                biased;
                resolve = self.resolve_rx.recv() => {
                    let (id, result) = resolve?;
                    if let Some((query, key)) = self.resolves.remove(&id) {
                        self.tracker.finish(
                            query.interface.ipv4_index,
                            key,
                            result.is_some(),
                            Instant::now(),
                        );
                    }
                    if result.is_some() {
                        return result;
                    }
                }
                browse = self.browse_rx.recv() => {
                    let (interface, name) = browse?;
                    let key = name.trim_end_matches('.').to_ascii_lowercase();
                    if self.tracker.should_start(interface.ipv4_index, &key, Instant::now()) {
                        self.log.record(|d| d.resolving += 1);
                        match Query::start(
                            Kind::Resolve,
                            interface,
                            &name,
                            CallbackTarget::Resolve(self.resolve_tx.clone(), self.log.clone()),
                        ) {
                            Ok(query) => {
                                self.resolves.insert(query.id, (query, key));
                            }
                            Err(error) => {
                                self.log.record(|d| {
                                    d.failed += 1;
                                    d.resolve_error = error.raw_os_error();
                                });
                                self.tracker.abort(interface.ipv4_index, &key);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Browse,
    Resolve,
}

struct Query {
    id: usize,
    kind: Kind,
    interface: Interface,
    cancel: Box<DNS_SERVICE_CANCEL>,
    name: Vec<u16>,
    pending: bool,
}

// SAFETY: The native handle allocation stays at a stable address and is used by
// this owner only. The DNS-SD APIs have no thread affinity. Callback state is
// accessed separately through the synchronized registry.
unsafe impl Send for Query {}

#[derive(Clone)]
enum CallbackTarget {
    Browse(Sender<(Interface, String)>, ScanLog),
    Resolve(UnboundedSender<(usize, Option<Advertisement>)>, ScanLog),
}

#[derive(Clone)]
struct Callback {
    interface: Interface,
    target: CallbackTarget,
}

// The opaque context is a number, never a dereferenced pointer. A callback
// already in flight can still free its result after cancellation. IDs are not
// reused, so a late callback cannot be dispatched to the next scan.
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static CALLBACKS: Mutex<BTreeMap<usize, Callback>> = Mutex::new(BTreeMap::new());

impl Query {
    fn start(
        kind: Kind,
        interface: Interface,
        query_name: &str,
        target: CallbackTarget,
    ) -> io::Result<Self> {
        let id = NEXT_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| io::Error::other("DNS-SD callback IDs exhausted"))?;
        let mut query = Self {
            id,
            kind,
            interface,
            cancel: Box::new(DNS_SERVICE_CANCEL {
                reserved: null_mut(),
            }),
            name: query_name.encode_utf16().chain([0]).collect(),
            pending: false,
        };
        CALLBACKS
            .lock()
            .unwrap()
            .insert(id, Callback { interface, target });
        let context = without_provenance_mut::<c_void>(id);
        // SAFETY: The request fields are valid for the call. The UTF-16 name and
        // boxed cancellation handle stay allocated for the operation. The
        // callback context is an opaque ID registered before making the call.
        let status = unsafe {
            match kind {
                Kind::Browse => DnsServiceBrowse(
                    &DNS_SERVICE_BROWSE_REQUEST {
                        Version: DNS_QUERY_REQUEST_VERSION1,
                        InterfaceIndex: interface.ipv4_index,
                        QueryName: query.name.as_ptr(),
                        Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
                            pBrowseCallback: Some(browse_callback),
                        },
                        pQueryContext: context,
                    },
                    &mut *query.cancel,
                ),
                Kind::Resolve => DnsServiceResolve(
                    &DNS_SERVICE_RESOLVE_REQUEST {
                        Version: DNS_QUERY_REQUEST_VERSION1,
                        InterfaceIndex: interface.ipv4_index,
                        QueryName: query.name.as_mut_ptr(),
                        pResolveCompletionCallback: Some(resolve_callback),
                        pQueryContext: context,
                    },
                    &mut *query.cancel,
                ),
            }
        };
        query.pending = status == DNS_REQUEST_PENDING;
        if query.pending {
            Ok(query)
        } else {
            Err(io::Error::from_raw_os_error(status))
        }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        let registered = CALLBACKS.lock().unwrap().remove(&self.id).is_some();
        if registered && self.pending {
            // SAFETY: This handle belongs to a request successfully started
            // with the same API. Completion may race with cancellation. Any
            // resulting callback still owns and frees its native result.
            unsafe {
                match self.kind {
                    Kind::Browse => DnsServiceBrowseCancel(&*self.cancel),
                    Kind::Resolve => DnsServiceResolveCancel(&*self.cancel),
                };
            }
        }
    }
}

unsafe extern "system" fn browse_callback(
    status: u32,
    context: *const c_void,
    records: *const DNS_RECORDW,
) {
    let callback = {
        let mut callbacks = CALLBACKS.lock().unwrap();
        if status == ERROR_CANCELLED {
            callbacks.remove(&context.addr());
            None
        } else {
            callbacks.get(&context.addr()).cloned()
        }
    };
    if let Some(callback) = callback
        && let CallbackTarget::Browse(sender, log) = &callback.target
    {
        let mut next = if status == ERROR_SUCCESS {
            records
        } else {
            log.record(|d| d.browse_error = Some(status as i32));
            null()
        };
        // SAFETY: DNS-SD supplies a linked list valid for the callback.
        while let Some(record) = unsafe { next.as_ref() } {
            next = record.pNext;
            if record.wType == DNS_TYPE_PTR && record.dwTtl != 0 {
                // SAFETY: The type designates PTR data. Windows supplies the
                // target as a NUL-terminated UTF-16 name.
                if let Some(name) = unsafe { read_wide(record.Data.PTR.pNameHost) }
                    && is_service_instance(&name)
                {
                    log.record(|d| {
                        d.announcements += 1;
                        if sender.try_send((callback.interface, name)).is_err() {
                            d.dropped += 1;
                        }
                    });
                }
            }
        }
    }
    if !records.is_null() {
        // SAFETY: The callback transferred ownership of this record list.
        unsafe { DnsFree(records.cast(), DnsFreeRecordList) };
    }
}

unsafe extern "system" fn resolve_callback(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    let id = context.addr();
    let callback = CALLBACKS.lock().unwrap().remove(&id);
    let result = if status == ERROR_SUCCESS
        && let Some(callback) = &callback
    {
        // SAFETY: Any non-null instance and its fields are valid until freed.
        unsafe {
            instance
                .as_ref()
                .map(|service| read_service(service, callback.interface))
                .filter(|adv| adv.ipv4.is_some() || adv.ipv6.is_some())
        }
    } else {
        None
    };
    if !instance.is_null() {
        // SAFETY: The callback transferred ownership of this service instance.
        unsafe { DnsServiceFreeInstance(instance) };
    }
    if let Some(callback) = callback
        && let CallbackTarget::Resolve(sender, log) = callback.target
    {
        log.record(|d| {
            if status != ERROR_SUCCESS {
                d.failed += 1;
                d.resolve_error = Some(status as i32);
            } else if result.is_none() {
                d.no_address += 1;
            } else {
                d.resolved += 1;
            }
        });
        let _ = sender.send((id, result));
    }
}

fn is_service_instance(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.len() > SERVICE.len() + 1
        && name.as_bytes()[name.len() - SERVICE.len() - 1] == b'.'
        && name.as_bytes()[name.len() - SERVICE.len()..].eq_ignore_ascii_case(SERVICE.as_bytes())
}

unsafe fn read_service(service: &DNS_SERVICE_INSTANCE, interface: Interface) -> Advertisement {
    let (mut ipv4, mut ipv6) = (None, None);
    let port = service.wPort;
    if port != 0 {
        // SAFETY: Non-null address fields point to initialized address values
        // owned by the native instance. Both are in network byte order.
        unsafe {
            ipv4 = service
                .ip4Address
                .as_ref()
                .map(|ip| Ipv4Addr::from(ip.to_ne_bytes()))
                .filter(|ip| usable_ipv4(*ip) && !ip.is_multicast() && !ip.is_broadcast())
                .map(|ip| SocketAddrV4::new(ip, port));
            ipv6 = service
                .ip6Address
                .as_ref()
                .and_then(|ip| socket_v6(Ipv6Addr::from(ip.IP6Byte), port, interface.ipv6_index));
        }
    }
    let mut advertisement = Advertisement {
        ipv4,
        ipv6,
        identifier: None,
        auth_tag: None,
    };
    if !service.keys.is_null() && !service.values.is_null() {
        for index in 0..service.dwPropertyCount as usize {
            // SAFETY: Both Windows-owned arrays have dwPropertyCount entries.
            // A non-null key or value is a NUL-terminated UTF-16 string.
            unsafe {
                let Some(key) = read_wide(*service.keys.add(index)) else {
                    continue;
                };
                if key.eq_ignore_ascii_case("identifier") && advertisement.identifier.is_none() {
                    advertisement.identifier =
                        Some(read_wide(*service.values.add(index)).unwrap_or_default());
                } else if key.eq_ignore_ascii_case("authTag") && advertisement.auth_tag.is_none() {
                    advertisement.auth_tag =
                        Some(read_wide(*service.values.add(index)).unwrap_or_default());
                }
            }
        }
    }
    advertisement
}

unsafe fn read_wide(pointer: PCWSTR) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    let mut len = 0;
    // SAFETY: Caller supplies a NUL-terminated UTF-16 string or a null pointer.
    unsafe {
        while *pointer.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(pointer, len)).ok()
    }
}

fn socket_v6(ip: Ipv6Addr, port: u16, interface_index: u32) -> Option<SocketAddrV6> {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.to_ipv4_mapped().is_some()
    {
        return None;
    }
    let scope = if ip.is_unicast_link_local() {
        if interface_index == 0 {
            return None;
        }
        interface_index
    } else {
        0
    };
    Some(SocketAddrV6::new(ip, port, 0, scope))
}

fn usable_ipv4(ip: Ipv4Addr) -> bool {
    ip.octets()[0] != 0 && !ip.is_loopback() && !ip.is_link_local()
}

fn ipv4_interfaces() -> io::Result<Vec<Interface>> {
    let mut bytes = 15 * 1024;
    for _ in 0..3 {
        // The Windows adapter list contains 64-bit alignment unions.
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
        let head = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: head is aligned and points to at least bytes writable bytes.
        let status = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                GAA_FLAG_SKIP_ANYCAST
                    | GAA_FLAG_SKIP_DNS_SERVER
                    | GAA_FLAG_SKIP_FRIENDLY_NAME
                    | GAA_FLAG_SKIP_MULTICAST,
                null(),
                head,
                &mut bytes,
            )
        };
        match status {
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_NO_DATA => return Ok(Vec::new()),
            ERROR_SUCCESS => {
                // SAFETY: Successful enumeration populated the linked list
                // and its address data in the live, aligned buffer.
                return Ok(unsafe { read_interfaces(head) });
            }
            error => return Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
    Err(io::Error::from_raw_os_error(ERROR_BUFFER_OVERFLOW as i32))
}

unsafe fn read_interfaces(mut next: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Interface> {
    let mut interfaces = Vec::new();
    // SAFETY: All linked list pointers originate in the enumeration buffer.
    unsafe {
        while let Some(adapter) = next.as_ref() {
            next = adapter.Next;
            let index = adapter.Anonymous1.Anonymous.IfIndex;
            if adapter.OperStatus != IfOperStatusUp || index == 0 {
                continue;
            }
            let mut unicast = adapter.FirstUnicastAddress;
            while let Some(address) = unicast.as_ref() {
                unicast = address.Next;
                let sockaddr = address.Address;
                if sockaddr.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32
                    && let Some(sa) = sockaddr.lpSockaddr.as_ref()
                    && sa.sa_family == AF_INET
                {
                    let sa = &*sockaddr.lpSockaddr.cast::<SOCKADDR_IN>();
                    if usable_ipv4(Ipv4Addr::from(sa.sin_addr.S_un.S_addr.to_ne_bytes())) {
                        interfaces.push(Interface {
                            ipv4_index: index,
                            ipv6_index: adapter.Ipv6IfIndex,
                        });
                        break;
                    }
                }
            }
        }
    }
    interfaces
}
