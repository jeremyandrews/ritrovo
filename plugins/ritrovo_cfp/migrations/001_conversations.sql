-- Which conference an assistant conversation is about, and which one a proposal
-- is for.
--
-- The kernel does not tell a tool which conversation called it
-- (FRICTION.md, G-TOOL-CALL-HIDES-ITS-CONVERSATION) and closed its own record of
-- it to plugins (Trovato e1ee4726). So when a conversation opens, the plugin
-- gives it a random reference, puts that in the snapshot the model reads, and
-- writes it here with whose conversation it is and about what. The model hands
-- it back with a proposal.
CREATE TABLE IF NOT EXISTS ritrovo_cfp_conversation (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    conference UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    reference TEXT NOT NULL,
    PRIMARY KEY (user_id, conference),
    UNIQUE (user_id, reference)
);

-- A proposal's row goes when it is applied, or with its conference, or once it is
-- too old for the kernel to still offer it.
CREATE TABLE IF NOT EXISTS ritrovo_cfp_proposal (
    proposal_id UUID PRIMARY KEY,
    conference UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    created BIGINT NOT NULL DEFAULT extract(epoch FROM now())::bigint
);

CREATE INDEX IF NOT EXISTS idx_ritrovo_cfp_proposal_created
    ON ritrovo_cfp_proposal (created);
