-- MagpieBox hub schema, version 9 (Phase 5: agent certificate renewal).

-- While a renewal is in flight the agent may still present its previous
-- certificate (it has not stored the new one yet, or lost the answer), so
-- both are accepted until the new one is first used.
ALTER TABLE agents ADD COLUMN prev_cert_fingerprint TEXT;
ALTER TABLE agents ADD COLUMN cert_renewed_at TEXT;
-- agent.cert_expiring was emitted for the current certificate.
ALTER TABLE agents ADD COLUMN cert_warned INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX agents_prev_cert ON agents(prev_cert_fingerprint);
