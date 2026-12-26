-- The layout that the first builds of Hoardling made, with a few clips in it.
-- Databases like this exist, so neither this file nor the first entry of
-- MIGRATIONS may change.
CREATE TABLE clips (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq INTEGER NOT NULL,
    hash BLOB NOT NULL,
    kind INTEGER NOT NULL,
    preview TEXT NOT NULL,
    source_app TEXT,
    created_at INTEGER NOT NULL,
    used_at INTEGER NOT NULL,
    size INTEGER NOT NULL,
    keep INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX clips_hash ON clips(hash);
CREATE UNIQUE INDEX clips_seq ON clips(seq);
CREATE TABLE formats (
    id INTEGER PRIMARY KEY,
    clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    data BLOB NOT NULL
);
CREATE UNIQUE INDEX formats_clip ON formats(clip_id, name);
CREATE INDEX formats_long ON formats(clip_id)
    WHERE length(data) > 262144 AND name IN ('text/plain', 'text/uri-list');
CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
CREATE VIRTUAL TABLE clip_text USING fts5(
    text, content='', contentless_delete=1, tokenize='trigram'
);
INSERT INTO clips VALUES
    (1, 1, x'8b9a3d02e1c55f66a5a6d4bb1c9f7b1d3f6a2a59a83c2d0e4a6d1f7f00112233', 0, 'first words', 'notes', 100, 100, 11, 0),
    (2, 5, x'112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00', 0, 'ısı ölçer', 'code', 200, 400, 12, 1),
    (4, 4, x'ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100', 2, 'budget.xlsx', NULL, 300, 300, 40, 0);
INSERT INTO formats VALUES
    (1, 1, 'text/plain', CAST('first words' AS BLOB)),
    (2, 1, 'text/html', CAST('<b>first words</b>' AS BLOB)),
    (3, 2, 'text/plain', CAST('ısı ölçer' AS BLOB)),
    (7, 4, 'text/uri-list', CAST('file:///home/me/budget.xlsx' AS BLOB)),
    (8, 4, 'text/plain', CAST('the yearly numbers' AS BLOB));
INSERT INTO clip_text (rowid, text) VALUES
    (1, 'first words'),
    (2, 'ısı ölçer'),
    (4, 'the yearly numbers' || char(10) || 'file:///home/me/budget.xlsx');
PRAGMA user_version = 1;
