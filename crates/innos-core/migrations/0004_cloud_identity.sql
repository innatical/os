ALTER TABLE users ADD COLUMN cloud_id TEXT;
CREATE UNIQUE INDEX users_cloud_id ON users (cloud_id);
