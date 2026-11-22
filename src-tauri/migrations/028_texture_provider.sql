-- AI texture provider provenance
-- Version: 28
--
-- A texture job can now be produced by a real provider (Meshy Retexture)
-- instead of sampling an image from the asset library. These columns record what
-- that provider actually did: which model painted the mesh, the provider task
-- id, the texture resolution the provider produced versus the one NEXORA
-- delivered, the credits the request consumed, the maps the provider returned,
-- and the structural geometry comparison against the source asset.
--
-- 026 already created provider_id and provider_selection_json, so only the
-- fields that describe a finished provider task are added here. Every column is
-- nullable: existing image-library jobs keep NULL and read as "no provider".

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

ALTER TABLE material_texture_jobs ADD COLUMN provider_model TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN provider_task_id TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN provider_resolution INTEGER;
ALTER TABLE material_texture_jobs ADD COLUMN delivered_resolution INTEGER;
ALTER TABLE material_texture_jobs ADD COLUMN consumed_credits INTEGER;
ALTER TABLE material_texture_jobs ADD COLUMN generated_maps_json TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN geometry_check_json TEXT;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (28, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
