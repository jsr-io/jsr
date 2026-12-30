ALTER TABLE email_deliveries
    ADD COLUMN auto_submitted text,
    ADD COLUMN claimed_until TIMESTAMPTZ;
