# F-016 One two-factor code can be used several times at once

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** A time step is used with one `UPDATE … WHERE totp_last_step < step` and the code counts only if that changed a row (sign-in, tokens, Recovery Kit, turning two-factor off); a test sends one code to two sign-ins at once and only one succeeds. Found in the 1.2.0 re-test.

- **Test:** API-09
- **Component:** C1 hub two-factor check (`service::verify_user_totp`, `users::set_totp_last_step`)
- **Position:** P1
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:N/UI:R/S:U/C:L/I:L/A:N = 4.2

## What
Codes are meant to be single-use: the hub stores the last used time step and
refuses it again. The check and the update are separate statements, with no
compare-and-set, so parallel requests all pass the check before any of them
writes the step.

- One code submitted to 4 pending sign-ins at once completed 3 of them.
- One code exported the Recovery Kit 6 times at once.

Sequential reuse is refused, as before.

## Impact
An attacker who knows the password and sees a live code (shoulder-surfing, a shared
screen, a phishing proxy) can open their own session at the same moment the user
signs in.

## Fix (suggested)
Make the use atomic:
`UPDATE users SET totp_last_step = ?step WHERE id = ? AND (totp_last_step IS NULL OR totp_last_step < ?step)`,
and accept the code only if one row changed.
