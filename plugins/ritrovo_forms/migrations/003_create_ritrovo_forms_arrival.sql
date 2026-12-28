-- The submissions this plugin has still to move to the Incoming stage. The row
-- goes when the move is made, or with the submission.
CREATE TABLE IF NOT EXISTS ritrovo_forms_arrival (
    item_id UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE
);
