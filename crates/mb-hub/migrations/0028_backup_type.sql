-- How much each backup of a job reads again (JSON BackupType; NULL:
-- incremental, as before): {"kind":"full"}, {"kind":"full_every","days":7}.
ALTER TABLE sources ADD COLUMN backup_type TEXT;
