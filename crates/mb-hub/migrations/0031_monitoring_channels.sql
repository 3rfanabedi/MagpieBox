-- mb:foreign-keys-off
-- MagpieBox hub schema, version 31. Notification channels gain chat apps
-- (Slack, Discord, Microsoft Teams, Google Chat), PagerDuty and SNMP traps
-- (owner, 2026-12-24). The CHECK constraint grows, so the table is rebuilt
-- (foreign keys are off for this migration and checked after it).
CREATE TABLE notification_channels_new (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    kind        TEXT NOT NULL CHECK (kind IN ('email', 'webhook', 'ntfy', 'telegram', 'gotify', 'whatsapp',
                                              'slack', 'discord', 'teams', 'google_chat', 'pagerduty', 'snmp_trap')),
    config      TEXT NOT NULL,
    secret_name TEXT,
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT NOT NULL
);
INSERT INTO notification_channels_new SELECT id, name, kind, config, secret_name, enabled, created_at
  FROM notification_channels;
DROP TABLE notification_channels;
ALTER TABLE notification_channels_new RENAME TO notification_channels;
