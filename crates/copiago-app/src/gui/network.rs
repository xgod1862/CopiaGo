//! Network hints for a paired phone that does not reappear on Wi-Fi.

use std::ptr::null;

use windows_sys::Win32::{
    Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS},
    NetworkManagement::{
        IpHelper::{
            GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
            GetAdaptersAddresses, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
            IP_ADAPTER_ADDRESSES_LH,
        },
        Ndis::IfOperStatusUp,
    },
};

/// Built-in Windows tunnels that never intercept LAN traffic.
const SYSTEM_TUNNELS: [&str; 4] = ["teredo", "isatap", "6to4", "ip-https"];
/// Names used by VPN clients and proxy "TUN mode" adapters. Such adapters can capture
/// routes or multicast so the phone's advertisement or the tunnel never reaches it.
const VPN_HINTS: [&str; 13] = [
    "wintun",
    "wireguard",
    "tap-windows",
    "openvpn",
    "clash",
    "mihomo",
    "sing-box",
    "v2ray",
    "tailscale",
    "zerotier",
    "vpn",
    "tun",
    "tap",
];

/// Friendly name of the first active adapter that looks like a VPN or proxy tunnel.
pub(super) fn vpn_adapter() -> Option<String> {
    with_adapters(|head| {
        // SAFETY: The list lives through this callback.
        unsafe { first_vpn(head) }
    })
    .flatten()
}

fn with_adapters<T>(read: impl FnOnce(*const IP_ADAPTER_ADDRESSES_LH) -> T) -> Option<T> {
    let mut bytes = 16 * 1024u32;
    for _ in 0..3 {
        // The adapter list contains 64-bit alignment unions.
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
        let head = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: head is aligned and points to at least `bytes` writable bytes.
        let status = unsafe {
            GetAdaptersAddresses(
                0,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_MULTICAST,
                null(),
                head,
                &mut bytes,
            )
        };
        match status {
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_SUCCESS => return Some(read(head)),
            _ => return None,
        }
    }
    None
}

/// # Safety
/// `adapter` must be null or the head of a list filled by `GetAdaptersAddresses` whose
/// buffer outlives this call.
unsafe fn first_vpn(mut adapter: *const IP_ADAPTER_ADDRESSES_LH) -> Option<String> {
    while !adapter.is_null() {
        // SAFETY: Guaranteed by the caller for every node of the list.
        let current = unsafe { &*adapter };
        if current.OperStatus == IfOperStatusUp {
            // SAFETY: Both strings belong to the same live list node.
            let (name, description) =
                unsafe { (wide(current.FriendlyName), wide(current.Description)) };
            if looks_like_vpn(&format!("{name} {description}")) {
                return Some(name);
            }
        }
        adapter = current.Next;
    }
    None
}

/// # Safety
/// `text` must be null or a NUL-terminated UTF-16 string.
unsafe fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: The string is NUL-terminated per the caller's guarantee.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: `length` units before the terminator are readable.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

fn looks_like_vpn(names: &str) -> bool {
    let names = names.to_lowercase();
    !SYSTEM_TUNNELS.iter().any(|system| names.contains(system))
        && VPN_HINTS.iter().any(|hint| names.contains(hint))
}

/// A local QR share is explicitly bound to one private IPv4 address. Never
/// pick a tunnel, a wildcard address or the external route as a fallback.
pub(super) fn share_networks() -> Vec<(String, crate::lan::Network)> {
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    with_adapters(|mut adapter| {
        let mut result = vec![];
        while !adapter.is_null() {
            // SAFETY: All lists and strings are owned by the live adapter buffer.
            let current = unsafe { &*adapter };
            adapter = current.Next;
            if current.OperStatus != IfOperStatusUp {
                continue;
            }
            // SAFETY: GetAdaptersAddresses supplies the 64-bit interface LUID.
            let luid = unsafe { current.Luid.Value };
            // SAFETY: Strings belong to this adapter and are NUL terminated.
            let (name, description) =
                unsafe { (wide(current.FriendlyName), wide(current.Description)) };
            let eligible = matches!(current.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
                && !looks_like_vpn(&format!("{name} {description}"));
            let mut item = current.FirstUnicastAddress;
            while !item.is_null() {
                // SAFETY: The unicast list lives in the same adapter buffer.
                let entry = unsafe { &*item };
                item = entry.Next;
                let socket = entry.Address.lpSockaddr;
                let prefix = entry.OnLinkPrefixLength;
                if socket.is_null()
                    || entry.Address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32
                {
                    continue;
                }
                // SAFETY: The buffer is large enough for the family field.
                if unsafe { (*socket).sa_family } != AF_INET {
                    continue;
                }
                // SAFETY: AF_INET and the checked length identify a SOCKADDR_IN.
                let bytes = unsafe {
                    (*socket.cast::<SOCKADDR_IN>())
                        .sin_addr
                        .S_un
                        .S_addr
                        .to_ne_bytes()
                };
                let address = std::net::Ipv4Addr::from(bytes);
                if address.is_private() {
                    result.push((
                        eligible.then(|| format!("{name}  ·  {address}/{prefix}")),
                        crate::lan::Network {
                            luid,
                            address,
                            prefix,
                        },
                    ));
                }
            }
        }
        crate::lan::Network::unambiguous(result)
    })
    .unwrap_or_default()
}
