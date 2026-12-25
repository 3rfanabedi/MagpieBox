# F-011 Outgoing calls: internal addresses, endpoint-chosen paths, redirects

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Outgoing clients follow no redirects; loopback, link-local and metadata addresses are refused in the URL and in DNS answers unless `[security] allow_internal_targets` is set in hub.toml; the OTLP endpoint may not carry a query, fragment or credentials; the collector's answer body is no longer stored. Found in the 1.2.0 re-test. OTLP export is new in 1.2.0.

- **Tests:** API-04, OUT-01, MON-01
- **Component:** C1 hub outgoing clients (OTLP export, webhooks, push, heartbeat)
- **Position:** P1 (admin sets targets; operator can trigger a send)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:L/PR:H/UI:N/S:C/C:L/I:L/A:N = 5.5 (only an admin sets targets, but the calls reach other systems; redirects let a hostile receiver steer them).

## What
- The OTLP endpoint accepts any internal address (`127.0.0.1`, `169.254.169.254`).
- The endpoint is joined as `format!("{endpoint}/v1/{signal}")`, so an endpoint ending in `?x=` lets it pick the whole path (`POST /secret/page?x=/v1/logs` reached the recorder).
- Up to 200 characters of a non-2xx answer are stored in the export status, which viewers can read.
- The webhook, push, OTLP and heartbeat clients keep reqwest's default redirect policy and follow up to 10 redirects. Shown live: a 302 turned a webhook POST into a loop of 70 GETs at the redirect target.

## Impact
These calls become a limited server-side request tool: an admin session can reach
services on the hub's own network and read a little of their answers through a
viewer account. Redirects let an outside receiver steer the hub at internal
addresses.

## Fix (suggested)
Set `redirect::Policy::none()` on every outgoing client. Refuse loopback,
link-local and metadata addresses unless an admin turns on "allow internal
targets". Build the OTLP URL with a URL parser, refusing a query or fragment in
the endpoint. Do not store answer bodies; store the status code.
