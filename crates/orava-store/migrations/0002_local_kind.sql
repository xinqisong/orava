-- 仅在重新捕获旧记录时写入本机分类。同步头部 kind 不变，不遍历历史内容。
ALTER TABLE clips ADD COLUMN local_kind TEXT;

CREATE VIEW classified_clips AS
SELECT id, content_hash, origin_device, created_hlc, COALESCE(local_kind, kind) AS kind,
       preview_text, source_app, total_size, sort_hlc
FROM clips;
