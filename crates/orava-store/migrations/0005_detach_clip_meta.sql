-- v1 was shipped with an optional clip_meta -> clips foreign key.
-- Metadata and tombstones must survive a missing clip.
CREATE TABLE clip_meta_v5 (
    clip_id BLOB NOT NULL,
    field TEXT NOT NULL,
    value BLOB NOT NULL,
    hlc INTEGER NOT NULL,
    device BLOB NOT NULL,
    PRIMARY KEY (clip_id, field)
);
INSERT INTO clip_meta_v5 (clip_id, field, value, hlc, device)
    SELECT clip_id, field, value, hlc, device FROM clip_meta;
DROP TABLE clip_meta;
ALTER TABLE clip_meta_v5 RENAME TO clip_meta;
CREATE INDEX clip_meta_field ON clip_meta(field, clip_id);
