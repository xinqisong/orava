-- Restored records are device-local only.
ALTER TABLE clips ADD COLUMN backup_local INTEGER NOT NULL DEFAULT 0 CHECK (backup_local IN (0, 1));
