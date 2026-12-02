//! Privacy-safe diagnostic formatting for userspace TCP (`jktcp`) tunnels.
//!
//! Only fixed labels and numeric counters are emitted (never IP addresses, ports, or payloads).

pub(crate) mod upload;

use std::fmt;

use copiago_core::diagnostic;
use idevice::tcp::adapter::{
    Adapter, HandshakeDiagnostic, TcpDiagnosticEvent, TcpDiagnosticSnapshot,
};

struct Opt<T>(Option<T>);

impl<T: fmt::Display> fmt::Display for Opt<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => f.write_str("none"),
        }
    }
}

/// Attaches a diagnostic hook so recovery events (ICMPv6 PTB, MTU black-hole fallback)
/// and terminal TCP failures (retransmission timeout, RST) are recorded in `diagnostic.log`.
pub(crate) fn attach(adapter: &mut Adapter, transport: &'static str) {
    adapter.set_diagnostic_hook(move |event| {
        diagnostic::event(format_args!("{}", format_event(transport, event)));
    });
}

/// Formats SYN-ACK negotiation fields for `usb_tunnel_opened` / `wifi_tunnel_opened`.
pub(crate) fn format_handshake(handshake: Option<HandshakeDiagnostic>) -> String {
    match handshake {
        Some(h) => format!(
            "peer_mss={} eff_mss={} wscale={} peer_win={}",
            Opt(h.advertised_peer_mss),
            h.effective_mss,
            Opt(h.peer_wscale),
            h.peer_window,
        ),
        None => "peer_mss=none eff_mss=none wscale=none peer_win=none".to_owned(),
    }
}

/// Records only the failed image upload's own counters; a lost stream has no substitute.
pub(crate) fn log_setup_snapshot(
    transport: &str,
    phase: &str,
    snapshot: Option<TcpDiagnosticSnapshot>,
) {
    let fields = snapshot
        .map(snapshot_fields)
        .unwrap_or_else(|| "snapshot=unknown".into());
    diagnostic::event(format_args!(
        "event=setup_tcp_snapshot transport={transport} phase={phase} {fields}"
    ));
}

pub(crate) fn format_event(transport: &str, event: TcpDiagnosticEvent) -> String {
    match event {
        TcpDiagnosticEvent::PacketTooBig {
            reported_mtu,
            old_mss,
            new_mss,
            bytes_in_flight,
        } => format!(
            "event=tcp_ptb transport={transport} reported_mtu={reported_mtu} old_mss={old_mss} new_mss={new_mss} in_flight={bytes_in_flight}"
        ),
        TcpDiagnosticEvent::MssBlackholeFallback {
            old_mss,
            new_mss,
            head_segment_len,
            bytes_in_flight,
            write_buffered,
        } => format!(
            "event=tcp_mss_fallback transport={transport} old_mss={old_mss} new_mss={new_mss} head_len={head_segment_len} in_flight={bytes_in_flight} buffered={write_buffered}"
        ),
        TcpDiagnosticEvent::RetransmitTimeout(s) => format!(
            "event=tcp_timeout transport={transport} {}",
            snapshot_fields(s)
        ),
        TcpDiagnosticEvent::Reset(s) => {
            format!("event=tcp_rst transport={transport} {}", snapshot_fields(s))
        }
    }
}

fn snapshot_fields(s: TcpDiagnosticSnapshot) -> String {
    format!(
        "tunnel_mss={} advertised_mss={} peer_mss={} eff_mss={} peer_win={} wscale={} sent={} acked={} in_flight={} buffered={} head_len={} retries={} retransmits={} partial_acks={} ptb={} ptb_mtu={} fallback={} other_proto={}",
        s.tunnel_mss,
        Opt(s.advertised_peer_mss),
        s.peer_mss,
        s.effective_mss,
        s.peer_window,
        Opt(s.peer_wscale),
        s.bytes_sent,
        s.bytes_acked,
        s.bytes_in_flight,
        s.write_buffered,
        s.head_segment_len,
        s.head_retries,
        s.retransmits,
        s.partial_acks,
        s.ptb_count,
        Opt(s.last_ptb_mtu),
        s.blackhole_fallback,
        s.other_proto_packets,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_handshake_events_and_snapshots_with_expected_fields() {
        assert_eq!(
            format_handshake(None),
            "peer_mss=none eff_mss=none wscale=none peer_win=none"
        );
        assert_eq!(
            format_handshake(Some(HandshakeDiagnostic {
                advertised_peer_mss: Some(1440),
                peer_mss: 1440,
                effective_mss: 1440,
                peer_wscale: Some(6),
                peer_window: 131_072,
            })),
            "peer_mss=1440 eff_mss=1440 wscale=6 peer_win=131072"
        );

        let ptb = format_event(
            "usb",
            TcpDiagnosticEvent::PacketTooBig {
                reported_mtu: 1500,
                old_mss: 15_940,
                new_mss: 1440,
                bytes_in_flight: 1440,
            },
        );
        assert!(ptb.contains("event=tcp_ptb transport=usb reported_mtu=1500"));
        assert!(ptb.contains("old_mss=15940 new_mss=1440 in_flight=1440"));

        let fallback = format_event(
            "usb",
            TcpDiagnosticEvent::MssBlackholeFallback {
                old_mss: 15_940,
                new_mss: 1220,
                head_segment_len: 15_940,
                bytes_in_flight: 1220,
                write_buffered: 14_720,
            },
        );
        assert!(fallback.contains("event=tcp_mss_fallback transport=usb"));
        assert!(fallback.contains("head_len=15940 in_flight=1220 buffered=14720"));

        let snap = TcpDiagnosticSnapshot {
            tunnel_mss: 15_940,
            advertised_peer_mss: None,
            peer_mss: 1220,
            effective_mss: 1220,
            peer_window: 65_536,
            peer_wscale: Some(6),
            bytes_sent: 15_940,
            bytes_acked: 0,
            bytes_in_flight: 1220,
            write_buffered: 14_720,
            head_segment_len: 1220,
            head_retries: 5,
            retransmits: 5,
            partial_acks: 1,
            ptb_count: 1,
            last_ptb_mtu: Some(1500),
            blackhole_fallback: true,
            other_proto_packets: 2,
        };
        let timeout_line = format_event("usb", TcpDiagnosticEvent::RetransmitTimeout(snap));
        for token in [
            "event=tcp_timeout transport=usb",
            "tunnel_mss=15940",
            "advertised_mss=none",
            "peer_mss=1220",
            "eff_mss=1220",
            "peer_win=65536",
            "wscale=6",
            "sent=15940",
            "acked=0",
            "in_flight=1220",
            "buffered=14720",
            "head_len=1220",
            "retries=5",
            "retransmits=5",
            "partial_acks=1",
            "ptb=1",
            "ptb_mtu=1500",
            "fallback=true",
            "other_proto=2",
        ] {
            assert!(
                timeout_line.contains(token),
                "missing {token} in {timeout_line}"
            );
        }
    }
}
