# F-014 Slow or many connections make the hub unusable

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Connections are capped at 2,048 in all and 256 per address on both ports; the TLS handshake and first request must arrive within 15 s and later headers within 30 s; accept errors back off; the hub raises its open-file limit and the unit sets `LimitNOFILE=65536`. Found in the 1.2.0 re-test. Corrects the 0.9.0 PASS for DOS-01 (that test held 150 connections; the open-file limit is 1024).

- **Test:** DOS-01
- **Component:** C1 hub listeners (`http/mod.rs` accept loop, both ports), `mb-hub.service`
- **Position:** P0 (network, unauthenticated)
- **Severity:** High. CVSS 3.1 AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H = 7.5

## What
From one address, `slowhttptest` opened 2,000 slow-header connections to the web
port and 1,000 slow-body connections to the agent port and held about 1,000 of them.

- The hub process reached its open-file soft limit (1024). The unit sets no `LimitNOFILE`, so the default soft limit applies.
- `accept()` then failed with EMFILE in a tight loop: 57 % CPU and 243,794 "accept failed" warnings in about 4 minutes.
- A signed-in admin API call took 35.7 s, and `slowhttptest` reported "service available: NO". Agents were affected too.
- The hub recovered by itself when the attack stopped.

The accept loop spawns a task per connection with no connection cap, no
per-address limit, no TLS-handshake timeout and no header-read timeout.

## Impact
Anyone who can reach the hub's ports can stop admins and agents from using it for
as long as the attack lasts. Backups due in that time are missed. The journal
fills quickly (journald's own size cap protects the disk).

## Fix (suggested)
- Raise `LimitNOFILE` in the unit (for example, 65536).
- Cap connections overall and per address.
- Add a TLS-handshake timeout and an HTTP header-read timeout (for example, 10 s).
- Back off after EMFILE instead of retrying at once, and rate-limit that warning.
