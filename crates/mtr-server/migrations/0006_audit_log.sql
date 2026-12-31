-- older servers: safe (they work, but record nothing)
CREATE TABLE audit_log (
  id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  actor_id   UUID,            -- NULL when nobody was signed in
  actor      TEXT NOT NULL,   -- the name at that time
  ip         TEXT,
  action     TEXT NOT NULL,
  subject_id UUID,
  subject    TEXT,            -- the name at that time; kept after a deletion
  details    JSONB NOT NULL
);
CREATE INDEX audit_log_at ON audit_log (at);

-- Entries cannot be changed, and only be deleted after a year. This guards
-- against mistakes and injected SQL, not against the owner of the database.
CREATE FUNCTION audit_log_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' AND OLD.at < now() - interval '1 year' THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'audit_log entries cannot be changed or deleted';
END $$;
CREATE TRIGGER audit_log_rows BEFORE UPDATE OR DELETE ON audit_log
  FOR EACH ROW EXECUTE FUNCTION audit_log_guard();
CREATE TRIGGER audit_log_truncate BEFORE TRUNCATE ON audit_log
  FOR EACH STATEMENT EXECUTE FUNCTION audit_log_guard();
