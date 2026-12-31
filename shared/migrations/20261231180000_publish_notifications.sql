ALTER TABLE users ADD COLUMN publish_notifications boolean NOT NULL DEFAULT true;
ALTER TABLE scope_members ADD COLUMN publish_notifications boolean NOT NULL DEFAULT true;
