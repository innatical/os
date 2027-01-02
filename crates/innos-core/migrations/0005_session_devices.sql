ALTER TABLE sessions ADD COLUMN device TEXT;
ALTER TABLE sessions ADD COLUMN created_at INTEGER;
ALTER TABLE sessions ADD COLUMN seen_at INTEGER;
ALTER TABLE sessions ADD COLUMN password_hash TEXT;
UPDATE sessions SET password_hash = (SELECT NULLIF(u.password_hash, '') FROM users u WHERE u.id = sessions.user_id);
CREATE INDEX sessions_user_id ON sessions (user_id);
