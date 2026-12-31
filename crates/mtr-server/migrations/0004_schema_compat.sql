-- older servers: refuse (servers without this migration never start on a newer database)
--
-- The oldest server that may run on this database, as the number of the newest
-- migration that server must contain. A migration that older servers cannot
-- safely run with raises it to its own number.
CREATE TABLE schema_compat (
  singleton            BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
  min_server_migration BIGINT NOT NULL
);
INSERT INTO schema_compat (min_server_migration) VALUES (4);
