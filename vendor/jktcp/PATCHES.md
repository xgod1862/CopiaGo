# jktcp 0.1.8 patches

Unmodified crates.io `jktcp` 0.1.8 (MIT, Jackson Coxson) except:

- `AdapterHandle::listen_once` reserves one passive TCP stream inside the tunnel.
  It admits the configured peer only, limits inbound data to 16 KiB and exposes
  cumulative per-stream payload ACKs. Abandoned accept results release their
  underlying connection. No OS listening socket is created.
- `IncomingStream::ack_threshold` and `AdapterHandle::listen_with_ack_check`
  compare the paired download's cumulative ACK with the required response
  length when the first receipt byte is delivered to the adapter. The decision
  survives a delayed application poll. The first full ACK timestamps the
  receipt deadline independently of the application event loop. Only an
  incomplete receipt handshake can yield to a fresh SYN from the same peer. A one-shot listener can be re-armed
  on the same unused ephemeral port after rejecting a stale request.
  Download and receipt listeners use disjoint ephemeral port ranges
  to prevent a delayed receipt from consuming a later download.
  `relisten_once` never replaces a live connection or a reserved port.

- `Adapter::set_advertised_mss` makes `send_syn` advertise an MSS in addition to window
  scaling. Upstream sends no MSS option, so the iPhone falls back to the IPv6 default of
  1220 bytes whatever the tunnel MTU. The default (`None`) keeps upstream's SYN.
- Outgoing TCP data respects each peer's receive MSS from its SYN-ACK as well as the
  local tunnel limit. With no usable peer MSS, the send limit defaults to 1220 bytes
  for IPv6 or 536 for IPv4 (RFC 9293 §3.7.1). Large uploads previously used the
  tunnel limit even when the phone advertised a smaller receive size.
- Inbound ICMPv6 Packet Too Big (RFC 4443 §3.2) and silent MTU black-hole recovery:
  a validated PTB shrinks the connection's MSS. The checksum uses the actual outer sender,
  including routers, and reports below 1280 bytes are discarded. A valid reduction re-segments
  oversized in-flight data back into `write_buffer` and immediately retransmits the head probe.
  Delayed reports can still refer to previously sent, unacknowledged data queued for retransmission.
  If an oversized segment times out twice without ICMPv6 feedback, the
  connection falls back to the RFC baseline MSS (1220 for IPv6 / 536 for IPv4) and
  holds further bursts while the head segment is in timeout retransmission.
- Partial ACKs trim the acknowledged prefix of the head segment and reset its RTO
  instead of stalling, and any ACK that advances unacked data restarts the RTO timer
  on the new head segment (RFC 6298 §5.3) so large bursts do not spuriously retransmit.
  Cumulative ACKs are bounded by the highest sequence actually sent, even when the next
  retransmission starts earlier. Data queued for its first transmission cannot be acknowledged.
- RST handling precedes data acknowledgment and window updates. During an active open, a
  reset must acknowledge our SYN. On established connections, an exact receive sequence
  resets the stream, a different in-window sequence gets a challenge ACK, and an out-of-window
  reset is ignored. The terminal snapshot retains the last live window and counters.
- `Adapter::set_diagnostic_hook` and `AdapterHandle::{last_handshake, last_snapshot, snapshot}`
  expose privacy-safe numeric TCP counters and recovery/timeout events for host diagnostics.
  `AdapterHandle::connect_tracked` additionally returns a one-shot receipt bound to that stream
  through close/reset/timeout. CopiaGo uses the current image mounter's receipt for upload
  failures. The upload log distinguishes local queue progress from waiting for a protocol reply.
- `Adapter::write_buffer_flush` drains the selected chunk from `write_buffer` before
  calling `psh()`, instead of after. `psh()` advances `seq`, records `unacked`, and
  pushes into `outbox` before awaiting `flush_outbox()`, so cancelling a flush mid-write
  previously left those bytes in `write_buffer` and sent them a second time under a
  newer sequence number.
- `AdapterHandle` drives `ConnectToPort` non-blockingly via `Adapter::start_connect` /
  `check_pending_connects` / `deliver_connects`, so a slow or stalled handshake no
  longer freezes all other open streams on the tunnel for up to 10 s, and timed-out or
  cancelled `AdapterHandle::connect` calls clean up or close the stream instead of
  leaking it. `allocate_host_port` also skips ephemeral port `0`.

CopiaGo advertises a local MSS for the USB tunnel only (MTU minus 60 bytes). On 2026-11-28, 100 MiB
over USB took 2.94–3.10 s with it and 3.29–3.44 s with 1.3.1. Over the Wi-Fi tunnel
(TCP inside TLS over TCP) unchanged 1.3.1 itself ranged from 4.8 to 9.7 s, so no
difference could be measured, and Wi-Fi keeps upstream's SYN.

For a passive listener, a validated reset before the handshake completes now
retires only that handshake. The same reservation and first-byte ACK check
survive for a fresh connection within the original application deadline.
Connected streams keep their reset behavior. A new handshake from the same
tunnel peer can supersede an abandoned half-open download or receipt.
Batch downloads can re-arm an unanswered port after rejecting a stale request
without sending any bytes. The replacement uses the original ACK threshold
so receipt validation remains tied to the same transfer.

Drop this copy and the `[patch.crates-io]` entry once upstream includes the fixes listed above.
