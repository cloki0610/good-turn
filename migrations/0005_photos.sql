-- Photos that sellers upload, already re-saved. The sample photos are files, see PHOTOS_DIR.
CREATE TABLE photos (
    -- Random, so a draft's photo can't be found by guessing.
    name    text PRIMARY KEY CHECK (name ~ '^[a-f0-9]{32}\.jpg$'),
    item_id bigint NOT NULL UNIQUE REFERENCES items (id),
    image   bytea NOT NULL CHECK (octet_length(image) BETWEEN 1 AND 4000000)
);
-- JPEG is compressed already.
ALTER TABLE photos ALTER COLUMN image SET STORAGE EXTERNAL;
