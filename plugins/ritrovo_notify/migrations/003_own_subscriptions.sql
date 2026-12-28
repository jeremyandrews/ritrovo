-- Who follows which conference, in a table of this plugin's own.
--
-- It was the kernel's `user_subscriptions`, which the kernel closed to plugins
-- with its other tables (Trovato e1ee4726) and which no host interface reads.
-- The rows are copied once; the kernel's table is left as it is, and nothing
-- here reads or writes it again.
CREATE TABLE IF NOT EXISTS ritrovo_notify_subscription (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    PRIMARY KEY (user_id, item_id)
);

CREATE INDEX IF NOT EXISTS idx_ritrovo_notify_subscription_item
    ON ritrovo_notify_subscription (item_id);

INSERT INTO ritrovo_notify_subscription (user_id, item_id, created)
SELECT user_id, item_id, created FROM user_subscriptions
ON CONFLICT (user_id, item_id) DO NOTHING;
