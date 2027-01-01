ALTER TYPE task_status ADD VALUE 'staged' BEFORE 'success';
ALTER TYPE task_status ADD VALUE 'rejected' AFTER 'failure';

ALTER TABLE scopes ADD COLUMN publish_approval jsonb;
ALTER TABLE packages ADD COLUMN publish_approval jsonb;

ALTER TABLE publishing_tasks ADD COLUMN approval_policy jsonb;
ALTER TABLE publishing_tasks ADD COLUMN staged jsonb;
ALTER TABLE publishing_tasks ADD COLUMN staged_at timestamptz;

CREATE TABLE publish_approvals (
  task_id uuid NOT NULL REFERENCES publishing_tasks (id) ON DELETE CASCADE,
  user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  decision text NOT NULL CHECK (decision IN ('approve', 'reject')),
  tarball_hash text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (task_id, user_id)
);
SELECT manage_updated_at('publish_approvals');
