-- A USB disk the user keeps for their own files, of which MagpieBox uses
-- one folder (owner 2026-12-29): the folder below the partition's root,
-- e.g. "Backups/MagpieBox". NULL: MagpieBox formatted the whole disk.
ALTER TABLE destinations ADD COLUMN folder TEXT;
