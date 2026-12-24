-- What each storage location is used for (owner 2026-11-08, 2026-11-09).
-- Storage is added under Disks & storage to store backups; it is also
-- backed up from once it is picked under Sources. Until now every
-- connection could be read by backup jobs: those that are keep that use.
-- Rest-servers, linked hubs' storage and USB disks only store backups.
ALTER TABLE destinations ADD COLUMN use_from INTEGER NOT NULL DEFAULT 0;
ALTER TABLE destinations ADD COLUMN use_store INTEGER NOT NULL DEFAULT 1;
UPDATE destinations SET use_from = 1
 WHERE class = 'online' AND kind NOT IN ('rest', 'peer')
   AND EXISTS (SELECT 1 FROM sources s WHERE s.storage_id = destinations.id);
