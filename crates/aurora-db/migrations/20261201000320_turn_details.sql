-- P6-DETAILS (C-1286, D-605, SEC-213): the full parts of a turn, beside the transcript and never
-- in it. A row goes with its turn and its conversation.
CREATE TABLE turn_details (
    id              uuid PRIMARY KEY,
    conversation_id uuid NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    turn_id         uuid NOT NULL REFERENCES turns (id) ON DELETE CASCADE,
    n               bigint NOT NULL,
    part            text NOT NULL
                    CHECK (part IN ('tool_input', 'tool_output', 'text', 'prompt', 'thinking')),
    call_id         text,
    parent_call_id  text,
    name            text,
    ok              boolean,
    body            text NOT NULL,
    cut             bigint,
    at              timestamptz NOT NULL DEFAULT now(),
    UNIQUE (turn_id, n)
);
CREATE INDEX turn_details_conversation_idx ON turn_details (conversation_id, turn_id, n);

-- What `conversation_read` and `conversation_search` returned something of: a redaction or a
-- deletion there takes the details of those turns.
CREATE TABLE turn_reads (
    turn_id         uuid NOT NULL REFERENCES turns (id) ON DELETE CASCADE,
    conversation_id uuid NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    PRIMARY KEY (turn_id, conversation_id)
);
CREATE INDEX turn_reads_conversation_idx ON turn_reads (conversation_id);

ALTER TABLE turns
    ADD COLUMN details_withheld_at timestamptz,
    ADD COLUMN details_removed_at timestamptz,
    ADD COLUMN details_capped_at timestamptz;

-- Every report asks whether an earlier turn of its conversation is marked.
CREATE INDEX turns_details_withheld_idx ON turns (conversation_id)
    WHERE details_withheld_at IS NOT NULL;
