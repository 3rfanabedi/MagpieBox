# F-009 Two-factor can be turned off with the password alone; password checks unlimited

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Turning two-factor off needs the password and a current code, and both that check and the password change go through the sign-in limiter. Found in the 1.2.0 re-test.

- **Test:** AUTH-05
- **Component:** C1 hub account API (`/account/totp/disable`, `/account/password`)
- **Position:** P1 (stolen session or API token)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:L/UI:N/S:U/C:L/I:L/A:N = 4.2

## What
- Turning two-factor off asks for the account password but not a current code.
- The password checks on these two endpoints are not rate-limited: 14 and 3 wrong guesses in a row all returned a plain 400.

## Impact
Someone who has stolen a session or an API token can guess the account password
without limit, then remove two-factor and use the password elsewhere.

## Fix (suggested)
Ask for a current code (or a recovery code) to turn two-factor off. Send every
password check through the same per-account limiter that sign-in uses.
