-- What the second layout changed, and what builds with it did to the clips of
-- layout-1.sql, which has to run first. Databases like this exist, so neither
-- this file nor the second entry of MIGRATIONS may change.
CREATE TABLE clip_groups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    parent INTEGER REFERENCES clip_groups(id),
    name TEXT NOT NULL,
    hotkey TEXT,
    deleted_at INTEGER
);
CREATE INDEX clip_groups_parent ON clip_groups(parent, name);
ALTER TABLE clips ADD COLUMN deleted_at INTEGER;
ALTER TABLE clips ADD COLUMN group_id INTEGER REFERENCES clip_groups(id) ON DELETE SET NULL;
ALTER TABLE clips ADD COLUMN pin INTEGER;
ALTER TABLE clips ADD COLUMN pin_order INTEGER;
ALTER TABLE clips ADD COLUMN expires_at INTEGER;
ALTER TABLE clips ADD COLUMN wipe_after_paste INTEGER NOT NULL DEFAULT 0;
ALTER TABLE clips ADD COLUMN template INTEGER NOT NULL DEFAULT 0;
ALTER TABLE clips ADD COLUMN hotkey TEXT;
ALTER TABLE clips ADD COLUMN title TEXT;
ALTER TABLE clips ADD COLUMN window_title TEXT;
ALTER TABLE clips ADD COLUMN page_address TEXT;
ALTER TABLE clips ADD COLUMN received_from TEXT;
DROP INDEX clips_seq;
CREATE UNIQUE INDEX clips_seq ON clips(seq) WHERE deleted_at IS NULL;
CREATE INDEX clips_kept ON clips(seq)
    WHERE deleted_at IS NULL AND (keep = 1 OR pin IS NOT NULL);
CREATE INDEX clips_deleted ON clips(deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX clips_deleted_seq ON clips(seq) WHERE deleted_at IS NOT NULL;
CREATE INDEX clips_group ON clips(group_id, deleted_at) WHERE group_id IS NOT NULL;
CREATE INDEX clips_expires ON clips(expires_at) WHERE expires_at IS NOT NULL;
CREATE UNIQUE INDEX clips_hotkey ON clips(hotkey) WHERE hotkey IS NOT NULL;
CREATE INDEX clips_pin ON clips(pin, pin_order) WHERE pin IS NOT NULL;
ALTER TABLE formats ADD COLUMN original INTEGER NOT NULL DEFAULT 0;
DROP INDEX formats_clip;
CREATE UNIQUE INDEX formats_clip ON formats(clip_id, original, name);
DROP INDEX IF EXISTS formats_long;
CREATE INDEX formats_long ON formats(clip_id)
    WHERE length(data) > 262144 AND original = 0 AND name IN ('text/plain', 'text/uri-list');
CREATE TABLE buffers (
    id INTEGER PRIMARY KEY,
    slot INTEGER NOT NULL,
    name TEXT NOT NULL,
    data BLOB NOT NULL
);
CREATE UNIQUE INDEX buffers_slot ON buffers(slot, name);
INSERT INTO clip_text (clip_text, rank) VALUES ('automerge', 0);
-- The clip that was used last. The index knows it by its id, not by its place.
UPDATE clips SET seq = 6, used_at = 500, title = 'shopping list' WHERE id = 1;
DELETE FROM clip_text WHERE rowid = 1;
INSERT INTO clip_text (rowid, text) VALUES (1, 'shopping list' || char(10) || 'first words');
-- Deleted, but an undo can still bring it back.
INSERT INTO clips (id, seq, hash, kind, preview, created_at, used_at, size, deleted_at)
    VALUES (5, 3, x'00', 0, 'taken back', 200, 200, 10, 600);
INSERT INTO formats (id, clip_id, name, data) VALUES (9, 5, 'text/plain', CAST('taken back' AS BLOB));
INSERT INTO clip_text (rowid, text) VALUES (5, 'taken back');
PRAGMA user_version = 2;
