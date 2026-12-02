# P6-CARD-2: Indico cards name the room and the booking, then the sweep (phase 6; owner D-546, D-547)

Starts after P6-CARD-1 is merged. Read `P6-CARDLOOKUP.md` and `P6-CARD-1.md`.

## Why
Owner: Indico room-booking confirmations show internal room ids instead of the room's name.

## Change
1. **Indico** (`plugins/builtin/indico/plugin.yaml`, tests `plugins/builtin/indico/tests/{write,read,scopes,boundaries,instance}.yaml`):
   - `book_room` (form `roomid`), `create_booking` (JSON `room_id`): lookup the room (`GET /rooms/api/rooms/{id}`, the package's
     `get_room_details`) and show its **name** (and building/location if it reads), next to the dates the card already shows.
   - `cancel_booking`, `cancel_booking_occurrence` (path booking id): lookup the booking (`GET /rooms/api/bookings/{id}`,
     `get_booking`) and show the **room name, the dates and whose booking it is**, instead of the bare booking number.
   - Check on the real Indico API (the package says verified against 3.3.14; use a local Indico if the repo has a way, else say
     "not run") what these reads need: the scopes (`read:everything` / `full:everything`) a connection that may book may still
     lack. A lookup that the connection's token cannot make must give "not verified: Aurora can't read the room (needs ...)" and
     never block booking. Say which access levels see names and which see "not verified", in the package's setup text.
   - Decide per tool whether `lookup_required` is wise (probably no for Indico: booking a room is not destructive; cancelling may be).
2. **The sweep**: list every built-in package's write tool whose card shows only ids (a project id, a room id, a numeric
   object, an opaque uuid); for each, say whether the API has a cheap read for it. Fix the easy ones in this brief (same pattern);
   list the rest in the report with the read each would need. No package gets a lookup that needs more scope than its tool
   already requires, unless the report says so and the owner decides.
3. Package versions bumped like earlier package changes; new lookups are a manifest widening: say what an admin sees and has to
   approve at update, and what happens to existing grants (nothing changes for tools; cards only).

## Tests
Package fixtures with mocked lookup answers: verified, a 404, a scope refusal, a hostile room name (markup, a line that fakes a card
field, very long), an id outside the pattern (no lookup is made). `scripts/plugins/check-builtin.sh` for each package touched.
A card test for the booking date shown beside the name. Web tests: only if a screen lists these tools by name (search).

## Not in this brief
GitLab apply (P6-CARD-3). Changing what a tool may do.
