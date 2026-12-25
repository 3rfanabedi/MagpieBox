# F-007 Session cookie not renewed at the two-factor step

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** The code step now deletes the pending session and issues a new session id (`service::login_totp`); a test checks that the cookie changes and the old value no longer works. Found in the 1.2.0 re-test. Corrects the 0.9.0 result for SES-03, which recorded a new value.

- **Test:** SES-03 (also seen in AUTH-04)
- **Component:** C1 hub web sign-in (`users::complete_totp`)
- **Position:** P1 (signed-in user)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:N/UI:R/S:U/C:L/I:L/A:N = 4.2 (the attacker must already hold the pending cookie; no way to plant one was found).

## What
Signing in with two-factor has two steps. The password step issues a new
session cookie in the "pending" state. The code step then upgrades that same
row to a full session and keeps the cookie value. A session id should be
replaced every time the privilege level changes.

## Evidence
- The cookie value from the password step was byte-for-byte the cookie after the code step (`evidence/v1.2.0/AUTH-04/flow.txt`, `SES-03/`).
- The password step does issue a fresh value (no fixation of a pre-login cookie).

## Impact
Anyone who learned the pending cookie (for example, from a shared screen or a
proxy log between the two steps) holds a full session once the real user enters
the code. The cookie is HttpOnly, Secure and SameSite=Strict, and the hub sets
no cookie before the password step, so there is no easy way to plant one.

## Fix (suggested)
At the code step, delete the pending row and issue a new session id. Add a
test that asserts the value changes.
