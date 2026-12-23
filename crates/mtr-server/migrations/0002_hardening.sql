-- mtr-server hardening migration.

-- A change id is chosen by the agent, so it is only unique per agent: two
-- agents (or a hostile one) must not be able to shadow each other's rows.
ALTER TABLE route_changes DROP CONSTRAINT route_changes_pkey,
                          ADD PRIMARY KEY (agent_id, id);

-- Foreign keys to targets(id) without a target-leading index make every target
-- delete (and its cascades) scan the whole child table.
CREATE INDEX IF NOT EXISTS route_changes_target_idx ON route_changes (target_id);
CREATE INDEX IF NOT EXISTS paths_target_idx ON paths (target_id);
CREATE INDEX IF NOT EXISTS run_summaries_target_idx ON run_summaries (target_id);
