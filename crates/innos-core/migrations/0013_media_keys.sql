ALTER TABLE sessions ADD COLUMN media_hash BLOB;
CREATE UNIQUE INDEX sessions_media_hash ON sessions (media_hash);
