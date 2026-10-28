-- New submissions already serialize on their thread resource lock. This sequence
-- preserves that admission order independently of random IDs and retry times.
-- Legacy rows have no original admission cursor: their migration order is only
-- a deterministic fallback, not evidence of historical submission order.
ALTER TABLE team_deliveries ADD COLUMN sequence bigserial;
WITH ordered AS (
    SELECT id, row_number() OVER (ORDER BY next_attempt_at,id) AS ordinal
    FROM team_deliveries
)
UPDATE team_deliveries d SET sequence=o.ordinal FROM ordered o WHERE d.id=o.id;
SELECT setval(pg_get_serial_sequence('team_deliveries','sequence'),
              COALESCE((SELECT max(sequence) FROM team_deliveries),1),
              EXISTS(SELECT 1 FROM team_deliveries));
ALTER TABLE team_deliveries ADD UNIQUE(sequence);
ALTER TABLE team_deliveries ADD COLUMN retry_after_attempt integer NOT NULL DEFAULT 0;
ALTER TABLE team_deliveries ADD COLUMN failure_code text;
CREATE INDEX team_delivery_order ON team_deliveries(thread_id,sequence)
    WHERE state <> 'delivered';
CREATE TABLE team_delivery_retries (
    thread_id uuid NOT NULL REFERENCES team_work(thread_id),
    actor_id uuid NOT NULL REFERENCES users(id),
    operation_id text NOT NULL,
    delivery_id uuid NOT NULL REFERENCES team_deliveries(id),
    grant_id uuid NOT NULL REFERENCES agent_connections(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(thread_id,actor_id,operation_id)
);

-- There was no durable submission cursor before this migration. Do not infer
-- order for outstanding legacy work from random IDs or a rescheduled retry time.
UPDATE team_deliveries SET state='blocked',failure_code='legacy_order_unverified'
WHERE state <> 'delivered';
UPDATE team_work SET state='blocked',progress='Legacy delivery order requires explicit reconciliation.',updated_at=now()
WHERE EXISTS(SELECT 1 FROM team_deliveries d WHERE d.thread_id=team_work.thread_id AND d.failure_code='legacy_order_unverified');
