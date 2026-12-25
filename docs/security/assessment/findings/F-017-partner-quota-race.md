# F-017 Parallel uploads pass a partner's storage quota

**Status: fixed in 1.2.2, verified live.** Found in the 1.2.1 re-test.

- **Test:** PEER-02 (also DOS-04)
- **Component:** C4 links between hubs (`peers/serve.rs`, shared storage relay)
- **Position:** P2 (a linked partner hub, or anyone holding its link secret)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:L/PR:L/UI:N/S:U/C:N/I:N/A:H = 6.5

## What
An upload from a partner was checked against the quota (`used + length`), but
counted only after it was stored. Uploads sent at the same moment all passed the
same check. Live, a normal restic backup ended at 54.6 MB of a 50 MB quota; in a
test, 18 of 20 parallel uploads of 80 % of the quota were stored (about 14 times
the quota).

## Impact
A partner hub, or anyone with its link secret, can fill the storage another site
shares with it far beyond the agreed quota, which stops that site's own backups
to the same storage.

## Fix
The check and the count are now one database write before the upload is passed
on; a failed or dropped upload is taken off again. Test:
`a_partner_cannot_stream_past_its_quota` (20 parallel uploads: exactly 1 stored).
