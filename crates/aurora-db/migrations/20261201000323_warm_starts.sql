-- Starting a computer while its person is still typing (C-1289).
-- `warm_wake_at`: the last keystroke that asked for the computer. `warm_boot`: the current boot
-- was started by typing alone.
ALTER TABLE sandboxes ADD COLUMN warm_wake_at timestamptz;
ALTER TABLE sandboxes ADD COLUMN warm_boot boolean NOT NULL DEFAULT false;
-- `warm`: this start was a warm-up. `warm_unused`: it was stopped without having been used.
ALTER TABLE sandbox_starts ADD COLUMN warm boolean NOT NULL DEFAULT false;
ALTER TABLE sandbox_starts ADD COLUMN warm_unused boolean NOT NULL DEFAULT false;
-- An agent's warm starts of the last hour are counted at each claim.
CREATE INDEX sandbox_starts_warm_agent_idx ON sandbox_starts (agent_id, claimed_at) WHERE warm;
