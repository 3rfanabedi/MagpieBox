# F-005 Low-privilege parties could grow the hub's storage without bound

**Status: fixed (2026-11-14), found by the DOS-04 re-test.**

- **Test:** DOS-04 (disk filling), API4 (unrestricted resource consumption)
- **Components:** C4 links between hubs, C2 agent port, C1 sign-in
- **Severity:** Medium. CVSS 3.1 AV:N/AC:L/PR:H/UI:N/S:U/C:N/I:N/A:H ≈ 4.9 for
  the linked-partner and agent paths. The sign-in path needs no account
  (PR:N), but is slowed by Argon2 and the per-address limit.

## What

Three paths let a party with little or no privilege write data to the hub's
disks without a bound:

1. **Partner quota bypass.** A linked partner's upload was checked against
   its quota by the `Content-Length` header, and a missing header counted as
   0 bytes. A chunked upload passed any quota and was recorded as using
   nothing. Reproduced: with a 1 MB quota, a 3 MB chunked upload was
   accepted (HTTP 200).
2. **Agent log flood.** Every log line an agent sent during a job was
   written to the append-only job log, with no limit on line count or
   length (up to 2 MB a line). The agent decides when its job ends.
3. **Sign-in audit growth.** Each failed sign-in stored the submitted user
   name (up to ~2 MB) in the audit log. The per-address limit counted every
   IPv6 address separately, so one machine with a /64 had unlimited fresh
   tries.

## Fix

1. A counted upload must have a known length (its declared one, or none
   because the body is empty); otherwise **411 Length Required**, before any
   byte is read. Restic declares the length of everything it stores. Its one
   unsized request, creating a repository, stores no data: it is not
   counted and its body is capped at 4 KiB. The requesting hub's forwarder
   now passes a known length on as a header.
2. At most 5,000 log lines per job are kept from an agent (the job page
   shows 5,000), each cut to 4 KiB, with one note when lines are dropped.
3. Failed sign-ins store and count at most 64 characters of the user name
   (usernames are 3-64 characters). IPv6 is counted per /64. The hub-backup
   upload from a linked hub is now held to half the free space whether or
   not its length is declared.

## Verification

- `crates/mb-hub/tests/peers.rs` `a_partner_cannot_stream_past_its_quota`:
  two real hubs; the declared over-quota upload gets 507, the chunked one is
  refused (411 or connection closed) and nothing past the quota lands on
  disk. The test fails on the code before the fix.
- The full hub-to-hub suite (real restic backups to a partner, restores,
  quota refusal) passes with the fix.
- Unit tests: `agent_log_lines_are_bounded`, `failed_sign_ins_are_bounded`.
