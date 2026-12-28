-- The submissions this plugin has still to move to the Incoming stage. A row is
-- written before its conference is saved and names it as soon as there is one; it
-- goes when the move is made, or with the conference.
CREATE TABLE IF NOT EXISTS ritrovo_forms_arrival (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL,
    title TEXT NOT NULL,
    item_id UUID UNIQUE REFERENCES item(id) ON DELETE CASCADE,
    created BIGINT NOT NULL DEFAULT extract(epoch FROM now())::bigint
);
