-- Orava 初始数据库结构（v1），按 docs/sync-design.md §2.2 一次建好，兼容 M2 同步无需迁移核心表。

-- 设备与信任表（M2 同步使用）
CREATE TABLE IF NOT EXISTS devices (
    device_id   BLOB PRIMARY KEY,
    name        TEXT,
    platform    TEXT,
    trusted     INTEGER NOT NULL DEFAULT 0,
    sync_mode   TEXT NOT NULL DEFAULT 'both',
    added_by    BLOB,
    added_hlc   INTEGER,
    last_seen   INTEGER
);

-- 剪贴记录（不可变头部 + 本地派生排序列 sort_hlc）
CREATE TABLE IF NOT EXISTS clips (
    id            BLOB PRIMARY KEY,
    content_hash  BLOB NOT NULL,
    origin_device BLOB NOT NULL,
    created_hlc   INTEGER NOT NULL,
    kind          TEXT NOT NULL,
    preview_text  TEXT NOT NULL DEFAULT '',
    source_app    TEXT,
    total_size    INTEGER NOT NULL DEFAULT 0,
    sort_hlc      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS clips_hash ON clips(content_hash);
CREATE INDEX IF NOT EXISTS clips_sort ON clips(sort_hlc DESC, id DESC);
CREATE INDEX IF NOT EXISTS clips_kind_sort ON clips(kind, sort_hlc DESC, id DESC);

-- 一条记录的多种格式载体（小于 64KB 内联，否则引用 blobs 表）
CREATE TABLE IF NOT EXISTS clip_formats (
    clip_id   BLOB NOT NULL,
    mime      TEXT NOT NULL,
    inline    BLOB,
    blob_hash BLOB,
    size      INTEGER NOT NULL,
    PRIMARY KEY (clip_id, mime),
    FOREIGN KEY (clip_id) REFERENCES clips(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS clip_formats_blob ON clip_formats(blob_hash) WHERE blob_hash IS NOT NULL;

-- 内容寻址大对象表（对应 <data_dir>/blobs/ab/cd/<hash>）
CREATE TABLE IF NOT EXISTS blobs (
    hash     BLOB PRIMARY KEY,
    size     INTEGER NOT NULL,
    present  INTEGER NOT NULL DEFAULT 1,
    refcount INTEGER NOT NULL DEFAULT 0
);

-- 可变元数据：LWW 寄存器（pinned | deleted | touched | tags | title | board）
-- 不加 clips(id) 外键：多设备同步时来自设备 A 的 MetaSet 可能早于设备 B 的 ClipAdded 到达，
-- 必须先落地 LWW 寄存器，待 ClipAdded 到达后自然收敛一致。
CREATE TABLE IF NOT EXISTS clip_meta (
    clip_id BLOB NOT NULL,
    field   TEXT NOT NULL,
    value   BLOB NOT NULL,
    hlc     INTEGER NOT NULL,
    device  BLOB NOT NULL,
    PRIMARY KEY (clip_id, field)
);

CREATE INDEX IF NOT EXISTS clip_meta_field ON clip_meta(field, clip_id);

-- 操作日志（M2 同步使用，M0 暂不写入）
CREATE TABLE IF NOT EXISTS oplog (
    origin_device BLOB NOT NULL,
    seq           INTEGER NOT NULL,
    hlc           INTEGER NOT NULL,
    op            BLOB NOT NULL,
    PRIMARY KEY (origin_device, seq)
);

-- 本地应用设置（KV，JSON 编码值）
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
