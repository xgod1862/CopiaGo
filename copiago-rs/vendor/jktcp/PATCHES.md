# jktcp 0.1.8 patches

Unmodified crates.io `jktcp` 0.1.8 (MIT, Jackson Coxson) except:

- `Adapter::set_advertised_mss` makes `send_syn` advertise an MSS in addition to window
  scaling. Upstream sends no MSS option, so the iPhone falls back to the IPv6 default of
  1220 bytes whatever the tunnel MTU. The default (`None`) keeps upstream's SYN.
- `packets::mss_option` builds that option.
- `Adapter::write_buffer_flush` drains the selected chunk from `write_buffer` before
  calling `psh()`, instead of after. `psh()` advances `seq`, records `unacked`, and
  pushes into `outbox` before awaiting `flush_outbox()`, so cancelling a flush mid-write
  previously left those bytes in `write_buffer` and sent them a second time under a
  newer sequence number.

CopiaGo opts in for the USB tunnel only (MTU minus 60 bytes). On 2026-11-28, 100 MiB
over USB took 2.94–3.10 s with it and 3.29–3.44 s with 1.3.1. Over the Wi-Fi tunnel
(TCP inside TLS over TCP) unchanged 1.3.1 itself ranged from 4.8 to 9.7 s, so no
difference could be measured, and Wi-Fi keeps upstream's SYN.

Drop this copy and the `[patch.crates-io]` entry once upstream can advertise an MSS.
