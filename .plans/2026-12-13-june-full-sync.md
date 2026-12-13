# June: signed in, then syncing every meeting

**Status:** In progress (2026-12-13)

Amends decision 3 of `.plans/2026-12-11-june-sync.md` ("Signing in does not
upload the existing library"), which left the backfill as an open product
decision. Nicolai decided it on 2026-12-13: June mode is a proper sync. After
signing in, Steno asks once whether to sync with June now; once the user
agrees, every ready meeting on the computer goes to June and stays in step
there, past meetings included.

## Decisions

1. **Signing in and syncing are two states.** Signed in, Steno knows the
   account and sends nothing: no loop, no `june` destination, no call to
   June. The June card asks "Sync your meetings with June?" with one action,
   "Sync with June now". Syncing is today's June mode: the loop runs, the
   coordinator delivers to June, voice profiles can be consented to.
2. **Syncing means every ready meeting.** Each pass sends the ready meetings
   with no June row, beside the rows already owed (pending, or failed and
   due), oldest first, one call at a time. No separate backfill job, no
   pending rows written up front: a pending row would also make the launch
   recovery re-export the meeting to every destination, the Obsidian folder
   included, for hundreds of past meetings. A meeting finished while syncing
   was off goes on the next pass the same way.
3. **The choice lives in `june-sync.json`** (`syncing`), beside the rest of
   the sync's bookkeeping, so it goes with a sign-out and with a sign-in as
   another account: each new sign-in asks again. Signing in again as the
   same account after June refused the sign-in keeps it. A computer signed
   in before this change has no `syncing` and asks once.
4. **Stop syncing** returns to signed in: the loop stops and the June
   delivery rows go, as at sign-out, so syncing again compares every meeting
   with June afresh (unchanged meetings come back `unchanged`). The meetings
   already in June stay there.
5. **Deletions while signed in but not syncing** are remembered and sent
   once syncing starts; June answers `unknown` for a meeting it never had.
   June's deletions arrive through `changes` when syncing starts.
6. **Progress.** The settings show how many meetings the current pass still
   has to send (`meetingsToSync`), so a first sync of a large library reads
   as progress, not as a stall.
7. **Voice profiles** are shown and can be consented to only while syncing,
   as consents are sent by the loop.

## Bridge

- `settings.june` gains `syncing` and `meetingsToSync`.
- Two methods, `settings.june.startSync` and `settings.june.stopSync`
  (`ConfirmReply`, asks first).
- Fixture `settings.june.awaitingSync` (signed in, not syncing) and the mock
  scenario `june-awaiting-sync`.
