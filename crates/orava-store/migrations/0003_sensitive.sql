-- Local display metadata only. The wire header and oplog remain unchanged.
ALTER TABLE clips ADD COLUMN sensitive INTEGER NOT NULL DEFAULT 0 CHECK (sensitive IN (0, 1));
DROP VIEW classified_clips;
CREATE VIEW classified_clips AS
SELECT id, content_hash, origin_device, created_hlc, COALESCE(local_kind, kind) AS kind,
       preview_text, source_app, total_size, sort_hlc, sensitive
FROM clips;
