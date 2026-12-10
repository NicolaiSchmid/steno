# June destination: spike results

**Status:** spike, 2026-12-10. Draft pull request, never merged. Opening a new
network path needs a plan first (`AGENTS.md`, Rust section; invariant 3 of
`.plans/2026-10-02-rust-core-and-tauri-shell.md`); this file is the evidence
such a plan would start from.

Steno delivers a finished meeting (text only, never audio) to June, a hosted
assistant, with `PUT {base}/ingest/v1/steno/meetings/{meetingID}` and a bearer
token, and withdraws it with `DELETE` on the same path. The spike answers the
open questions with code, tests and line references.

## What was built

| Piece | Where |
|---|---|
| `JuneDestination` (`Destination` impl): wire body, skip on same content, PUT with bearer token, retries, error mapping, DELETE | `crates/steno-adapters/src/june/` |
| Wire body: `MeetingExport` minus `audio`, `speakers[].sampleClipURL`, `meeting.calendarEventID`; compact `StenoJSON` (sorted keys) | `crates/steno-adapters/src/june/wire.rs` |
| `DeliveryReceipt.remote: Option<RemoteItem { itemId, revision, contentSha256 }>`, absent from the JSON when `None` | `crates/steno-core/src/model/delivery.rs` |
| `Destination::withdraw` with a no-op default (nothing calls it yet) | `crates/steno-core/src/protocols/destination.rs` |
| `Settings.june: Option<JuneSettings { baseURL }>`; token in the secret store under `june-ingest-token` | `crates/steno-core/src/model/settings.rs` |
| `DeliveryCoordinator::with_secrets`: June joins the destinations only when `settings.june` is set. Deliberately not wired into the app's pipeline graph (`crates/steno-services/src/app.rs:284` keeps `DeliveryCoordinator::new`) until a plan approves the network path; a one-line switch there turns it on | `crates/steno-adapters/src/runtime/coordinator.rs` |
| Tests against an in-process hyper stand-in for June's ingest endpoint | `crates/steno-adapters/tests/june.rs` |
| Wire goldens, the bytes June replays | `Tests/Fixtures/snapshots/june/put-created.json`, `put-revised.json` |

Out of scope, not built: the Settings UI (base URL, sign-in, on/off), the
sign-in itself, calling `withdraw` on meeting delete or when the destination
is turned off, the host's export line and reveal for a remote destination,
the Swift app.

## Unknowns, answers, evidence

### 1. What in `MeetingExport` must not leave the computer

Decision per field (`crates/steno-core/src/model/stage_io.rs:77`, `MeetingExport`):

| Field | Decision | Why |
|---|---|---|
| `audio` (`AudioAsset`) | **strip** | Local `file://` URLs of master, mixdown and 16 kHz sidecars, plus retention. Audio never leaves the device. |
| `speakers[].sampleClipURL` | **strip** | Local `file://` URL of a voice clip (`crates/steno-core/src/model/people.rs:387`). Not in the original contract. |
| `meeting.calendarEventID` | **strip** | `EventKit`'s `eventIdentifier` (`crates/steno-macos/src/calendar.rs:128`), an id of the Mac's calendar store that means nothing to June. Not in the original contract. |
| `persons[].embedding`, `speakers[].embedding` | never in JSON | `#[serde(skip)]` (`people.rs:51`, `people.rs:381`); the test fills them with a marker value and checks the body. |
| `meeting.scratchpad` | include | The user's own notes, the one editable text (`meeting.rs:250`); the Obsidian folder note already carries it (`crates/steno-adapters/src/rendering/folder_note.rs:46`). Product decision: confirm. |
| `meeting.llmUsage` | include | Token counts, no personal data. Could go; nothing in June needs it. |
| `meeting.state` | include | `failed(reason)` can carry an error message with a local path, and Re-export does not check the state (`crates/steno-pipeline/src/pipeline.rs:2446`). Recommend: June destination refuses a meeting that is not `ready`. Not built. |
| `persons` | include | Only persons a speaker, participant or task points at (`crates/steno-core/src/store/export.rs:39-48`); a person nobody in the meeting points at is never exported (`crates/steno-adapters/tests/export_parity.rs:17`). **But** a speaker's *suggested* person counts (`people.rs:260`): a voice-match guess (similarity ≥ 0.65, `people.rs:225`) names someone who may not have been in the meeting, and `similarity` is derived from voice biometrics. Obsidian already prints the suggested name. Flagged for the privacy review. |
| `participants[].email`, `persons[].email` | include | From the calendar invite; June needs them to map people. Personal data of every attendee, so June becomes a processor of it. |
| `persons[].sampleCount` | include | Number of voice samples; harmless, unused by June. |
| `segments[].rawText` | include | Raw ASR before cleanup; about 30 % of the body (see 2). Strip later if June never uses it. |

### 2. Size, and whether to compress

Measured with `steno-scratch/size.py` (Python, compact JSON like Steno's
printer) on the segment shape of `Tests/Fixtures/meetings/produktstrategie.json`
(14 segments over 72 s, 269 bytes per segment with ids, 67 of them text):

| Meeting | Body | gzip -6 | Without `rawText` |
|---|---|---|---|
| Fixture golden (3 segments) | 3,316 B | 1,074 B | |
| 1 min, synthetic (15 chars/s, 8 s segments) | 8 KiB | 2 KiB | 6 KiB |
| 60 min | 206 KiB | 46 KiB | 146 KiB |
| 120 min | **408 KiB** | **90 KiB** (4.5×) | 288 KiB |

About 3.4 KiB per minute. Compression is not worth it in v1: a 2-hour body is
under half a MiB, reqwest is built without `gzip` (`Cargo.toml:170`), and June
would have to inflate in a Convex HTTP action. What matters on June's side is
storage: a single Convex document caps at 1 MiB, so a 5-hour meeting
(≈ 1 MiB) does not fit one document; June should store segments in parts.
The 413 path exists and is tested.

### 3. When June receives a revision

`DeliveryDispatcher::deliver_all` runs every configured destination, and the
June destination sends only when the export's hash differs from the receipt's
(`june/destination.rs`, `deliver_export`). It is called:

- at the end of processing (`pipeline.rs:3217` marks pending, then delivers);
- after "Re-run summary" and "Regenerate title" (`pipeline.rs:2377`, `pipeline.rs:2417`);
- on Re-export (`crates/steno-host/src/main_window/detail.rs:336`), which redelivers every destination, not one;
- when the speaker picker closes after a speaker was named or reassigned, or the detail view goes away with such a change pending (`detail.rs:443-466`);
- at launch, for a `pending` row, or a `failed` row whose last attempt is more than 24 h old (`pipeline.rs:1549-1580`, `REDELIVER_AFTER` at `pipeline.rs:1065`, query at `crates/steno-core/src/store/deliveries.rs:71-95`, called from `crates/steno-services/src/app.rs:1269`).

Not on: editing notes (`crates/steno-host/src/host.rs:2151-2160` saves the
scratchpad and redelivers nothing, so June sees the edit only with the next
trigger above), a title rename (`Store::rename`, `crates/steno-core/src/store/meetings.rs:427`, has no caller in the app).

So June receives a revision exactly when one of the triggers above runs and
the wire export's bytes changed. A summary re-run always changes `updatedAt`
and `llmUsage`, so it is a revision even with identical text; "Process again"
re-transcribes with new segment ids, so everything changes.

### 4. Is `schemaVersion: 1` versioned in practice

No. `MeetingExport::CURRENT_SCHEMA_VERSION = 1` (`stage_io.rs:91`) since the
Swift model (`2aea6cb7`, 2026-09-25); `git log -S schemaVersion` and
`-S CURRENT_SCHEMA_VERSION` show only its introduction and moves, never a
bump. The shape changed under it all the same: `endReason` and `titleOrigin`
(Swift `56916e06`, 2026-09-28), `speakers[].dismissed` (`6053aa6e`,
2026-11-15). Every change so far was additive and optional.

What that means for June: parse tolerantly (ignore unknown keys, treat every
field added after v1 as optional), reject only an unknown `schemaVersion`
with 400. If Steno bumps it, every delivery fails with June's 400 text in the
row (`JuneError::Rejected`, "Update Steno or June") and is retried once a day
at launch until June learns the version. `wireVersion` is ours alone and
moves only when the envelope changes.

### 5. Windows and Linux

The destination uses the workspace `reqwest` (0.13, `rustls-no-provider`,
`Cargo.toml:170`) and installs rustls's `ring` provider once in
`shared_client`, as `steno-llm` does (`crates/steno-llm/src/transport.rs:117`);
certificates are checked by `rustls-platform-verifier`, the platform's trust
store. No OpenSSL, no new crate in `Cargo.lock` (only new edges to
`steno-adapters`). The tests run on loopback HTTP, so CI on all three
platforms (`rust-ci.yml`) proves the code and the error paths, not a TLS
handshake; the LLM client ships the same TLS stack on all three today.

### 6. Pairing and sign-in patterns to reuse

What exists:

- **LLM endpoint:** base URL in settings, API key typed in Settings and kept in the platform keyring (Keychain, Windows credential store, Secret Service; 0600 file otherwise), service `uno.schmid.steno.mac` (`crates/steno-services/src/secrets.rs:27-33`, `crates/steno-core/src/protocols/secret_store.rs`). The June token follows it: `SecretKey("june-ingest-token")`, never in settings JSON.
- **Codex:** reuses the Codex CLI's `auth.json` after an explicit confirmation stored as `codexConfirmedAt` (`crates/steno-llm/src/codex/credentials.rs`).
- **Phone pairing:** the computer shows a QR code with a `steno://pair/…` link and a one-time secret; the phone scans it (`crates/steno-host/src/settings/phones.rs`).
- **URL scheme:** the Tauri shell registers `steno://` (`apps/desktop/src-tauri/src/deep_links.rs`, `tauri.conf.json` `deep-link`) and already redacts a link's query in logs. The Swift macOS app registers no scheme.

Fit for a June sign-in: an OAuth 2.0 authorization code flow with PKCE and a
loopback redirect (RFC 8252: bind `127.0.0.1:0`, open the browser, take the
code on `/callback`) works in both shells and the CLI, needs no scheme, and
`steno-handover` already shows hyper serving on loopback. A device
authorization grant (RFC 8628: Steno shows a code, the user confirms it in
June) is simpler still and needs no listener. A `steno://june/callback` deep
link works only in the Tauri shell. Either way June issues a per-device
ingest token that Steno stores and June can revoke.

### 7. Sentences an opt-in June destination would change

Not edited in the spike:

- `README.md:14-16`: "…writes the result into your Obsidian vault." and "No cloud account." (June is one, opt-in).
- `README.md:44`: "Notes live in | Plain files in your Obsidian vault".
- `README.md:229-230`: "The only network traffic Steno generates is transcript text to the LLM endpoint you chose."
- `README.md:290`: "Transcript text | Sent to the LLM endpoint **you** configure, and only there."
- `README.md:292`: "Summary, tasks, notes | Written to your vault. The app never runs git or syncs anything itself."
- `README.md:295`: "There is no Steno server." stays true (June is not Steno's server) but needs a June row in the table above it.
- `apps/site/src/lib/site.ts:6`: "No cloud account."
- `apps/site/src/components/privacy.tsx:13-15`: "Transcript text — The model endpoint you configured, and only there."; `:20`: "Steno never syncs."
- `apps/site/src/components/byo-model.tsx:50`: "No account."; `:52`: "Only transcript text ever leaves the machine, and only to the endpoint you chose."
- `apps/site/src/lib/recording-law.ts:223`: "A cloud summary model you pick does receive the transcript text." (June receives it too).
- `AGENTS.md:168` and the Swift section's list: "today's one destination, the Obsidian folder, … opens no connection"; `.plans/2026-10-02-rust-core-and-tauri-shell.md:65-72`, invariant 3, the same.
- `.plans/2026-09-24-initial-scope.md:36`: non-goal "Team, admin, hosted or paid features"; `:137`: "v1 adapter: Obsidian vault folder".

"Audio never leaves the machine" stays true and is tested.

## Error mapping and retries

| June answers | Steno does | Row shows |
|---|---|---|
| 200/201 | receipt with `remote` | Exported |
| 401, 403 | fail, no retry | "June did not accept Steno's sign-in. Sign in again in Settings." |
| 400 (and other 4xx) | fail, no retry; `{"error"}` text quoted | "June did not accept this version of Steno's export (…). Update Steno or June." |
| 413 | fail, no retry | "The meeting is too large for June (N bytes)." |
| 429, 5xx | up to 3 attempts, waits 1 s then 4 s (cap 30 s), `Retry-After` seconds honoured within the cap | "June answered N. Steno tries again later." |
| network error | same retries | "June could not be reached: … Steno tries again later." |
| no token | fail before any request | "Steno is not signed in to June. …" |

Between deliveries the coordinator does **not** retry: a failed row waits for
the next launch at least 24 h after the attempt, a pending row for the next
launch (`deliveries.rs:79-83`). Verified, not assumed:
`offline_june_leaves_a_failed_row_the_launch_retries_a_day_later` delivers to
a closed port through `DeliveryCoordinator`, gets a `failed` row with no
receipt, finds it absent from `meetings_with_unfinished_deliveries` one hour
later and present 25 hours later, sees `mark_pending` make it due at once, and
then delivers once June is back. An offline Mac therefore ends with a
**failed** row, not a pending one, and June catches up a day later at the
earliest, or on Re-export.

## Tests

`cargo test -p steno-adapters --test june` (10 tests): wire goldens; no audio,
paths, embeddings or calendar id in the body; create, unchanged without a
request, a Steno update alone sends nothing, June's own `unchanged` when the
receipt is lost, revision after a speaker is named; another base URL's
receipt does not count; withdraw sends nothing for a meeting June never got,
DELETE twice is fine; 401/400/413 fail at once, 500 and 429 retry, three 503
fail; no token, plain http off loopback, closed port; the coordinator case
above; folder receipts keep their JSON byte for byte; the settings turn June
on.

## Contract changes (against the spike's `CONTRACT.md`)

1. **Strip more than `audio`:** also `speakers[].sampleClipURL` and `meeting.calendarEventID` (1 above). June must treat both as optional.
2. **Content hash, defined:** SHA-256 of the compact, key-sorted `StenoJSON` of `export` alone, without `producer` and `wireVersion`, sent as `X-Steno-Content-Sha256` (lowercase hex). Proven necessary: with `producer` in the hash, every Steno update would revise every re-exported meeting; the test `create_unchanged_and_revision` shows a producer bump sends nothing. June cannot reproduce Steno's printer in JavaScript (Foundation's number format, `crates/steno-core/src/json/printer.rs`), so June should take "unchanged" from that header, or hash the raw body bytes and accept a revision after a Steno update; never re-serialise and hash.
3. **Path id:** the uppercase UUID as in `export.meeting.id` (`json::uuid_string`). June compares case-insensitively and answers 400 when the path and `export.meeting.id` differ.
4. **Answers:** 400 carries `{"error": "<words for the user>"}`; 403 is treated as 401; 429 and 5xx are retried, `Retry-After` in seconds; 404 on DELETE counts as deleted; 201 is accepted like 200.
5. **Missing endpoint:** nothing checks a token without writing. Settings' "Test connection" needs `GET {base}/ingest/v1/steno/whoami` (200 with the account's name, 401 otherwise).
6. **User-Agent** is `steno@<version>`, the same as `producer`.

## Remaining unknowns

- Which Mac app users run when this ships: the Swift app keeps shipping until the Mac cutover (`AGENTS.md`), and the June destination exists only in Rust.
- Whether reading a new keyring entry from a background delivery prompts on macOS, and how the services' key gate (`GraphSecrets.key_gate`, `crates/steno-services/src/app.rs:228-240`) treats a second secret. Mac check.
- The rolled-back Swift app: decodes a receipt with `remote` (Codable ignores unknown keys; `Sources/StenoCore/Model/Delivery.swift:100-114`), drops the `june` settings row on its next save (it rewrites every row). Mac check.
- June's Convex HTTP action body limit and document layout (2 above).
- The sign-in flow and token lifetime (6 above).

## Unknown unknowns found on the way

1. **No in-session retry.** A Mac app that runs for weeks leaves June stale until a relaunch at least 24 h after the failure, or a manual Re-export (`pipeline.rs:1549-1580`). A network destination needs a periodic redelivery or a reachability trigger.
2. **Retention waits for June.** An asset is stamped for deletion only once every delivery succeeded (`pipeline.rs:3246-3250`; the detail reads "kept until the export succeeds"). A June outage or an expired token keeps audio on disk past "delete after processing". Decide whether a network destination gates retention at all.
3. **Delete reaches no destination.** `Store::delete_meeting` deletes the meeting row and the `delivery` rows cascade with their receipts (`crates/steno-core/src/store/meetings.rs:668-701`; `ON DELETE CASCADE` in `crates/steno-core/tests/fixtures/schema.swift.sql:40`); the host deletes files only (`crates/steno-host/src/main_window/list.rs:250`). `withdraw` would have to run before the delete, and a failed DELETE needs a tombstone to retry. Turning the destination off drops only non-delivered rows (`coordinator.rs`, `deliver_all`), so delivered meetings stay in June. Both are gaps.
4. **The host assumes Obsidian.** No vault configured reads "not exported" even with June on (`crates/steno-host/src/setup.rs:150-165`, `ExportStatus::of`); Reveal joins `root`/`folder` as a path (`host.rs:2183-2193`), which for June is the base URL and the item id; the label falls back to the raw id `june` (`crates/steno-host/src/labels.rs:151`).
5. **A changed base URL orphans items.** A receipt from another base URL is ignored and the meeting goes to the new June as new; the old June keeps its copy.
6. **`DeliveryReceipt` is files-shaped.** The minimal change is the optional `remote` field; for a June receipt `root` is the base URL, `folder` the item id, `files` empty, `rendererVersion` the wire version. Folder receipts serialise unchanged (test `receipts_keep_their_json`).
7. **The export carries guesses.** Suggested persons and their similarity leave with it (1 above), and data stored before the 0.65 floor could carry weaker guesses than the app itself shows (`detail.rs:263-270` hides them; the export does not).
8. **`failed(reason)` can leave** on a Re-export of a failed meeting (1 above).
