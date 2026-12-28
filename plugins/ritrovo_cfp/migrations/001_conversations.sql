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
    PRIMARY KEY (user_id, conference)
);

CREATE TABLE IF NOT EXISTS ritrovo_cfp_proposal (
    proposal_id UUID PRIMARY KEY,
    conference UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE
);
