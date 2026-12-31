-- A renewed certificate stays pending until the agent connects with it. Until
-- then the current one keeps working, so a lost RenewResponse cannot lock the
-- agent out.
ALTER TABLE agents ADD COLUMN pending_cert_serial    TEXT,
                   ADD COLUMN pending_cert_not_after TIMESTAMPTZ;
