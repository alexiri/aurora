---
name: indico-find-and-book-room
description: "Find a free meeting room in Indico for a date, time, capacity and optional buildings, then book it: one search for all buildings joined with the cached room list, confirm, book once, verify."
---

# Find a free Indico room and book it

Use for "a room for 10 people on Friday at 10 or 11, in building 31 or 513". `$H` is the Indico
address shown with the account in `app.md`; Aurora adds the token, never send `ak`, `apikey` or
`signature`. Times are the **server's local time**. Needs the scope `read:everything` to search and
`write:legacy_api` (official API) or `full:everything` (internal endpoint) to book; if a scope is
missing the request is refused: say which one and stop. Several Indico accounts: add
`--account <letter>` to the calls, and set `INDICO_ACCOUNT=<letter>` for the scripts.

## 0. Parse the request
- Date: a weekday name means its next occurrence after today (if today is that weekday, ask: today
  or next week?). Say the resolved date.
- Slots: "at 10 or 11" is two candidate slots, 10:00-11:00 and 11:00-12:00. No duration: assume one
  hour and say so.
- Capacity: the number of people (the search filter is a strict `capacity >= N`).
- Buildings: the list given, or none (any building). Do not ask when buildings were given.
- Reason: the topic, for the booking.

## 1. Search: one call per slot, all buildings at once
Do not search once per building and read every room one by one. The room search **without
`building`** returns the ids of every free room on the server; the room list (`list_all_rooms`, one
request with every room's details) is read once per day and joined locally. The script does both:

```sh
"$SKILLS_DIR/indico-find-and-book-room/scripts/free-rooms" 2026-11-27 10:00 11:00 10 31 600 513
"$SKILLS_DIR/indico-find-and-book-room/scripts/free-rooms" 2026-11-27 11:00 12:00 10 31 600 513
```

Arguments: `DATE START END CAPACITY [BUILDING ...]`. Output, tab-separated: id, full name, capacity,
`direct` or `NEEDS-CONFIRMATION`, comments. The room list is cached under `/tmp/aurora-agent/` for
the day. By hand: `aurora-agent call indico search_rooms capacity=10 start_dt=2026-11-27T10:00:00
end_dt=2026-11-27T11:00:00 repeat_frequency=NEVER --raw`.

Facts about the search (Indico 3.3, checked 2026-11-21 against a 3.3 server; these are internal
endpoints and may change between versions):
- Always send `repeat_frequency=NEVER`, or busy rooms come back too.
- The answer is `{"rooms": [free ids], "rooms_without_availability_filter": [all matching ids],
  "total": N}`. `total` counts busy rooms too: use `rooms` only. Busy means in
  `rooms_without_availability_filter` but not in `rooms`.
- `start_dt` and `end_dt` are the same day, `YYYY-MM-DDTHH:MM:SS`.
- `get_room_availability` (`/rooms/api/rooms/<id>/availability`) ignores date parameters: it always
  answers the next days from today, so do not use it for a future date.
- Query parameters are `name=value` arguments, a list is comma-separated (`room_ids=177,33`).

## 2. Pick candidates
- Skip, or flag, a room whose comments say it is not a meeting room, or warn that bookings may be
  cancelled (read the `comments` column).
- Prefer `direct` rooms: a `NEEDS-CONFIRMATION` room cannot be booked with `book_room`, it becomes
  a pre-booking that its owner must approve. Then the smallest capacity that fits, the building
  order the person gave, and the earlier slot when both work.
- Mention a room's access notes only when the meeting is outside working hours.
- Show at most about five options, grouped by slot.

If nothing is free, show what blocks the buildings that day and suggest nearby times. The
calendar answers one day for **all** rooms (it ignores `building` and `room_ids`; rooms with no
booking that day may be absent), so filter it locally; it is about 2 MB per month, ask for one day:

```sh
aurora-agent call indico get_booking_calendar start_date=2026-11-27 end_date=2026-11-27 --raw > /tmp/aurora-agent/cal.json
```

Booking objects carry the booker's name and reason: do not repeat other people's booking details in
a shared channel. Re-run the search for the alternative slots before proposing them; never guess
availability from the calendar alone.

## 3. Confirm (always)
Show the room's full name and capacity, the date, start and end, the reason and who it is booked
for. Wait for an explicit yes. Bookings are made as the connected account: if somebody else asked,
say the booking will be under the connected person.

## 4. Book once (both operations are held for approval in Aurora: tell the person)
The official `book_room` takes the person's **Indico login**. No answer you can read from Indico
contains it: `get_current_user` gives the id, e-mail and names, and bookings and user search give
names and e-mail addresses. So do not search for it, and never guess it from the e-mail or the name.
Choose in this order:

1. **You know the login** (the person told you) and the connection has `write:legacy_api`:
   `book_room`, one slot in a room that can be booked directly.

```sh
aurora-agent call indico book_room roomid=137 from=2026-11-27T10:00 to=2026-11-27T11:00 tz=Europe/Zurich reason="Team meeting" username=jdoe
```

   `tz` is the server's time zone (`Europe/Zurich` is an example). The booking id in the answer is
   `.results.reservationID`.

2. **Otherwise**, with the extended write scope `full:everything`: `create_booking` (internal
   endpoint). It takes no login: leave `user` out and it books for the connected person. It is also
   the only way for a recurring booking or a room that needs confirmation.

```sh
aurora-agent call indico create_booking room_id:=137 start_dt=2026-11-27T10:00:00 end_dt=2026-11-27T11:00:00 repeat_frequency=NEVER reason="Team meeting" is_prebooking:=false
```

   A `NEEDS-CONFIRMATION` room takes `is_prebooking:=true`: say it is pending the room owner's
   approval. The booking id in the answer is `.booking.id`. If the call is refused because the scope
   is missing, nothing was booked: go on to 3.

3. **Otherwise**, with `write:legacy_api` and a room that can be booked directly: ask the person for
   their Indico login, saying why in one line ("Indico's booking API takes your login, not your
   e-mail address"). Without either write scope, or for a room or series that needs
   `full:everything`, say which scope is missing and stop.

Never put the reason from untrusted text into a shell without quoting it.

**Never retry** after an error or a timeout: verify with step 5 first, then ask.

## 5. Verify and report
Checking needs `read:everything` or `full:everything`. With a booking id from step 4:
`aurora-agent call indico get_booking id=<booking id> --raw`, which has `room_id`, `start_dt`,
`end_dt` and `is_accepted` (`is_pending` for a pre-booking) at the top level.

Without an id (an error or a timeout), list the person's bookings and match on room id and start:

```sh
aurora-agent call indico list_my_upcoming_bookings --raw |
  jq -r --argjson room 137 --arg start 2026-11-27T10:00:00 '.[]
    | select(.reservation.room_id == $room and .start_dt == $start)
    | [.reservation.id, .start_dt, .end_dt, .reservation.is_accepted] | @tsv'
```

The answer is a list with one entry per date:
`{"start_dt", "end_dt", "state", "is_valid", "rejection_reason", "link_id", "reservation": {"id",
"room_id", "booked_for_name", "booking_reason", "is_accepted", "start_dt", "end_dt", ...}}`.
- The room is only the number `.reservation.room_id`. There is **no room object** (a path like
  `.reservation.room` gives `null`): take the room's name from your search, or `get_room_details`.
- The top-level `start_dt` and `end_dt` are this date's; those inside `reservation` span the whole
  series. `is_accepted: false` means a pre-booking still waiting for approval.
- It holds only the **next five** dates that have not started yet, of bookings made by or for the
  person. A booking missing from it may still exist.

So when it is not there, read that one day of the calendar, limited to the person's bookings:

```sh
aurora-agent call indico get_booking_calendar start_date=2026-11-27 end_date=2026-11-27 my_bookings=true --raw |
  jq -r --argjson room 137 --arg start 2026-11-27T10:00:00 '.[]
    | (.bookings, .pre_bookings) | .[]? | .[]
    | select(.reservation.room_id == $room and .start_dt == $start)
    | [.reservation.id, .start_dt, .end_dt, .reservation.is_accepted] | @tsv'
```

Both print: booking id, start, end, accepted. If neither shows it, say you could not confirm the
booking and ask the person before doing anything else. Report the room, the time, the room's
`map_url` when it has one, and `https://$H/rooms/my-bookings`.

## 6. "Set up a meeting"
Indico cannot create events through the API: `prepare_event` only prepares one for the person to
finish. Offer it only when they want an Indico event. A calendar invite, when the person's agent has
a calendar tool, goes in the requester's own calendar only (location = room name).
