-- older servers: refuse (they would ignore roles and let disabled users in)
ALTER TABLE users
  ADD COLUMN role        TEXT NOT NULL DEFAULT 'viewer' CHECK (role IN ('viewer', 'operator', 'admin')),
  ADD COLUMN disabled_at TIMESTAMPTZ;

-- Until now every user could do everything.
UPDATE users SET role = 'admin';

UPDATE schema_compat SET min_server_migration = 5;
