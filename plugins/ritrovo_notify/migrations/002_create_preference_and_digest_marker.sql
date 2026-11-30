-- How each member hears about comments on the conferences they follow, and the
-- marker that keeps the daily digest to one mail a day.
-- Forward-only migration; no rollback.

-- One row per member who has chosen. No row means "each comment", the default,
-- so a member who never opens the preference form is mailed at once.
CREATE TABLE IF NOT EXISTS ritrovo_notify_preference (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    mode VARCHAR(16) NOT NULL DEFAULT 'each' CHECK (mode IN ('each', 'daily')),
    changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint
);

-- One row per member per UTC day a digest was claimed for. The primary key is
-- the claim: two cron runs that overlap both try the insert and exactly one of
-- them gets a row, so a member is never sent the same day's digest twice even
-- when the kernel's own cron lock is not held across both runs.
CREATE TABLE IF NOT EXISTS ritrovo_notify_digest_sent (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    day DATE NOT NULL,
    sent_at BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint,
    PRIMARY KEY (user_id, day)
);
