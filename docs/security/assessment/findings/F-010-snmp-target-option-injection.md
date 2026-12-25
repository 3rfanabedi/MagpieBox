# F-010 SNMP trap target can inject snmptrap options

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** A trap receiver starting with `-` is refused when saved and again before snmptrap runs; only the first line of snmptrap's error is kept. Found in the 1.2.0 re-test. SNMP is new in 1.2.0.

- **Tests:** API-02, MON-03
- **Component:** C1 hub monitoring (`snmp.rs`, call to `snmptrap`)
- **Position:** P1 (admin)
- **Severity:** Low. CVSS 3.1 AV:N/AC:L/PR:H/UI:N/S:U/C:L/I:N/A:N = 2.7

## What
The trap target is checked against the characters `[A-Za-z0-9-_.:[]]`, but a
target that *starts* with `-` is accepted and passed to `snmptrap` as an option.
`-Dall` and `-Ddefault_store` put snmptrap in debug mode. Its trace was saved as
the delivery's last error, which viewers can read (clipped to 300 characters).
No shell is involved. The community string did not appear in two tries.

## Impact
An admin, or anyone with an admin session, can change how snmptrap runs and
leak parts of its debug output to viewers. No privilege is gained beyond admin.

## Fix (suggested)
Refuse targets that start with `-`, and put `--` before positional arguments.
Do not store raw tool output where viewers can read it.
