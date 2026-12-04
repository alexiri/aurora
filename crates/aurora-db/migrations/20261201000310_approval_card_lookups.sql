-- P6-CARD-4 (D-551, C-1252, SEC-192): a parked approval remembers which card lookups its
-- stored card was built under.
--
-- The card itself (with the looked-up values) is already stored in `approvals.summary`; once a
-- parked request is approved and repeated nothing is read again. What is kept here is only a
-- digest of the entry's lookup declaration at the time of the park (`NULL`: no lookups, or a
-- held approval). Where the tool now says `lookup_required`, a grant is consumed only when this
-- digest equals the current declaration's: an approval given on a card that showed less than a
-- now-required lookup (parked before a package update) lets nothing through, and the request is
-- asked again with the new card.

ALTER TABLE approvals ADD COLUMN card_lookups bytea;
