-- 持久化对端最近可达地址与用户手填的固定直连地址（仅本地使用，不写入 oplog，不跨设备同步）
ALTER TABLE devices ADD COLUMN last_direct_addrs TEXT NOT NULL DEFAULT '[]';
ALTER TABLE devices ADD COLUMN last_relay_url TEXT;
ALTER TABLE devices ADD COLUMN manual_direct_addrs TEXT NOT NULL DEFAULT '[]';
