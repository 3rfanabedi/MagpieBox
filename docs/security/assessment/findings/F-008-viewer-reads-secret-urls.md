# F-008 Viewers can read secrets carried inside URLs

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** Callers without the notification-management permission see webhook and other addresses as scheme, host and port only, ntfy topics hidden, and the OTLP endpoint cut the same way; delivery errors no longer carry the URL and older ones are cut down when listed. Found in the 1.2.0 re-test.

- **Tests:** AUTHZ-04, OUT-01, MON-01
- **Component:** C1 hub API (channel, monitoring and delivery views)
- **Position:** P1 (viewer account)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:L/PR:L/UI:N/S:U/C:L/I:L/A:N = 5.4

## What
Fields that are secrets by name (passwords, signing secrets, keys, tokens, the
SNMP community and passphrases, OTLP headers) are never returned. The problem is
fields that are not marked secret but often carry one inside them. A viewer
reads these in full:

- the generic webhook URL (services put the secret in the path or query);
- the ntfy topic (on public ntfy servers the topic name is the read key);
- the OTLP endpoint (a query or path token is accepted, see F-011);
- delivery error texts, which repeat the full URL with its query (a marker `?k=<REDACTED>` was read with a viewer token).

## Impact
A viewer, the role meant for read-only staff and dashboards, can take a webhook
URL and post forged alerts, subscribe to a public ntfy topic, or push data to
the OTLP collector.

## Fix (suggested)
Treat the whole webhook URL, the ntfy topic and the OTLP endpoint as secrets:
show viewers the host only (as Slack/Discord URLs already are). Strip the query
and userinfo from every error text before storing it.
