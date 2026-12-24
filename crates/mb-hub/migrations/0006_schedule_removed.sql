-- MagpieBox hub schema, version 6 (Phase 4 acceptance fix).
--
-- A removed schedule that already produced jobs is kept so their history
-- keeps its link, but it is now marked removed (hidden from lists) and
-- renamed so its name can be used again (names are UNIQUE).
ALTER TABLE schedules ADD COLUMN removed_at TEXT;

-- Schedules removed before this version were only disabled: recognise them
-- by their audit entry, unless they were updated after it.
UPDATE schedules
   SET removed_at = (SELECT max(a.at) FROM audit_log a
                      WHERE a.action = 'schedule.deleted'
                        AND json_extract(a.details, '$.id') = schedules.id),
       name = name || ' (removed ' || id || ')'
 WHERE enabled = 0
   AND EXISTS (SELECT 1 FROM audit_log a
                WHERE a.action = 'schedule.deleted'
                  AND json_extract(a.details, '$.id') = schedules.id
                  AND NOT EXISTS (SELECT 1 FROM audit_log u
                                   WHERE u.action = 'schedule.updated'
                                     AND u.target = schedules.name
                                     AND u.at > a.at));
