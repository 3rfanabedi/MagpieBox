-- MagpieBox hub schema, version 10 (Phase 5: link test).

-- The last link test (JSON: rtt_ms, up/down bytes per second, measured_at).
ALTER TABLE agents ADD COLUMN link TEXT;
