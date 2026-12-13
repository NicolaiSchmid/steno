# Steno web UI

The pixels of the Mac windows: one React app, bundled by Vite and served by
the app from its own URL scheme. Swift keeps the state and the audio; the page
draws snapshots and sends commands over the bridge (`src/bridge/`).

## Commands

| Command | What it does |
|---|---|
| `pnpm install` | pnpm 11, Node 24. Own lockfile. |
| `pnpm dev` | Vite dev server on 5173 with the fixture bridge. `#/main` (the default), `#/settings?section=general\|recording\|transcription\|summaries\|export\|iphone`, `#/onboarding`, `#/stories`. Flags: `dark`, `platform=macos\|windows\|linux` (the words, keys and title bar inset of that OS; the Mac without it), `tab=summary\|transcript\|tasks\|notes`, `menu`, `picker`, `scenario=…` (below), for example `#/main?dark&tab=transcript&picker`, `#/settings?section=iphone&scenario=pairing` or `#/onboarding?scenario=onboarding-codex`. |
| `pnpm check` | `lint`, `lint:ui`, `typecheck`, `test`. Must pass before a PR. |
| `pnpm build` | Writes `dist/`, the bundle the app ships, with relative asset URLs and without the mock bridge or the fixtures; then `scripts/check-offline.mjs` greps it for fetchable URLs and `scripts/check-bundle.mjs` for any trace of the mock or a fixture. |
| `pnpm build:screens` | Writes `dist-screens/`: the same pages over the fixture bridge (`vite build --mode screens`), for the screens and `vite preview --mode screens`. |
| `pnpm screens` | Builds the screens bundle, then Playwright renders the main window in every state at 960 by 600 and 1200 by 760 (with the speakers pill and panel in each naming state, at 200 % zoom and with a long name, and its column dividers hovered, dragged and after a reload), the Settings window's sections and states at its default 960 by 640, the onboarding window's two pages and their states at its fixed 560 by 620, and the stories, light and dark, to `screens/` and asserts the page made no network request. Run `pnpm exec playwright install chromium` once. |

## Layout

| Path | What lives there |
|---|---|
| `src/bridge/` | The contract (`contract.ts`), the typed client, the WebKit, Tauri and mock transports, and `hooks.ts` (`useSnapshot`, `useBridge`, `send`). `createBridge()` picks WebKit inside the Swift app, Tauri inside the Tauri shell (`apps/desktop`) and otherwise the `#bridge-fallback` module, which `vite.config.ts` resolves to `fallback-mock.ts` (dev server, Vitest, the screens bundle) or `fallback-none.ts` (the production bundle; it throws). |
| `src/windows/main/` | The main window over the bridge: sidebar, meeting list (on the canvas, two-line rows), detail with its underline tabs (the summary template and Copy transcript live in its actions menu), `format.ts` for every date and duration, `column-widths.ts` for the two resizable columns (their limits, and the widths kept in `localStorage`, which the Tauri shell's web view keeps across launches and the Swift app's, without persistent storage, only while the window is open) and the narrow window: under 840 CSS px (a 1200 px window at 200 % zoom) the reading column takes the window and `narrow-layout.tsx`'s Meetings button opens the sidebar and list as a drawer with its own Close; the recorder's status, Stop and urgent notices stay out of it, in `recorder-notices.tsx`'s bar under the header row. |
| `src/windows/settings/` | The Settings window: a sidebar of the six sections as single-line rows, one `*-section.tsx` per section in a 720 px column, built from `FormCard` (flat: a headed group with a hairline under the heading, rows without a card) and `FormRow`, `settings-format.ts` for sizes and relative times. Text fields keep a draft (`src/lib/use-draft.ts`) and send one `update` plus a `save` when focus leaves. |
| `src/windows/onboarding/` | The onboarding window over the `onboarding` snapshot: `import-page.tsx` (the Tauri shell's import step before page 1 on the Mac's first launch after the update from the Swift app: the keychain prompts to expect, Continue, Try again after a denied export, Not now), `permissions-page.tsx` (one `PermissionRow` per permission, Later or Continue, and below them, when the Tauri shell sends them, the speech models row, whose Download sends `settings.transcription.download` once per model, and the Mac's Obsidian vault row, with Open System Settings and Check again after a refused write, and Check again for a vault that is not there) and `setup-page.tsx` (the Summaries row with the service form or the ChatGPT consent card, the Obsidian vault row with the native chooser, Back and Finish) in the frame `onboarding-page.tsx` draws. The host says which page is current and closes the window itself once `finished` is in the snapshot; the page does not send `window.close`. |
| `src/components/` | Pieces two windows share, built from `ui/`: `permission-row.tsx` (Settings and onboarding), `summaries-endpoint-form.tsx` (the service and its server, model and key fields, laid out as rows or a stack), `codex-consent-card.tsx` (the ChatGPT consent words, once), `model-download.tsx` (a model download's percentage and its failure notice, for Settings' Transcription section and onboarding's speech models row), `draft-field.tsx`. |
| `src/components/ui/` | The component set; the only place a look is defined. |
| `src/lib/platform.tsx` | The platform the page runs on (the Tauri shell's `window.__STENO_PLATFORM__`, else the `platform` flag, else the Swift app's Mac) and every word, key and inset that follows from it: "this Mac" or "this computer", Finder or File Explorer, ⌘F or Ctrl+F, the traffic lights' inset (the Mac only; Windows and Linux draw a native title bar above the page). `usePlatform()` gives the words, the shortcut labels and the inset, `useShortcut()` binds a key; call sites never branch on the OS. |
| `src/stories/` | Every component in every variant, rendered by the screens. |
| `fixtures/bridge/` | Snapshots and replies recorded by the Swift side; the mock transport serves them outside the app. They never enter `dist/`. |

Outside the app, the mock transport answers a `?scenario=` in the page's query by bending the
fixtures (`applyScenario` in `src/bridge/mock-transport.ts`): `empty` clears
the list, `recording` makes `recording.live` the recording, `failed` selects
the failed meeting, `processing` adds and selects a meeting in the progress
entry, and the `speakers-*` scenarios bend the selected meeting's speakers
for naming: `speakers-none` (Me and two speakers, nobody named or
suggested), `speakers-me` (Me named, one speaker left), `speakers-me-unnamed`
(Me unnamed beside a named person and an unnamed voice), `speakers-partly`
(the fixture's speakers, each leading a paragraph), `speakers-check` (only a
voice match left), `speakers-done` (everyone confirmed), `speakers-long` (a
long confirmed name), `speakers-split` (a speaker suggested as a person
already named there), `speakers-not-people` (no voice a person),
`speakers-context` (no voice's words exactly what its clip plays, so each
row shows its nearby words) and `speakers-finding` (the processing meeting
in the Diarize stage). Four bend the host's answers instead, from `speakers-none`:
`speakers-saving` (a pick never acknowledged), `speakers-select-failed`,
`speakers-options-slow` and `speakers-options-failed` (the options for typed
text never arrive, or fail). Outside the app the speaker field's options
follow what is typed (`answerSpeakerOptions`), and a pick names the voice
and republishes the meeting, refusing to combine without being asked as the
hosts do (`answerSpeakerSelect`). `?tab=` picks the detail tab. For Settings: `settings-error` (an error
with its details, a login item awaiting approval, an update available),
`download-failed`, `summaries-connected`, `summaries-failed`, `codex-consent`,
`codex` (from `settings.summaries.codex`), `export-on`, `pairing` (from
`settings.iphone.pairing`), `phone-unavailable` and `phone-waiting` (from
`settings.iphone.waiting`: Try again and Pair again). June mode, which only
the Rust host offers, appears only with `june-signed-out` (the sign-in card
in Export, from `settings.june`), `june-awaiting-sync` (signed in, asking
whether to sync, from `settings.june.awaitingSync`) or `june-signed-in`
(syncing: an account, meetings left, a sync error and the consent per
voice, from `settings.june.signedIn`); without them the mock is a host
without June. For onboarding:
`onboarding-unknown` (a fresh install), `onboarding-waits-for-recording`
(the system audio test refused while Steno records), `onboarding-denied`,
`onboarding-granted` (Continue instead of Later), `onboarding-setup` (page 2 from
`onboarding.setup`: Summaries saved, a vault chosen but refused),
`onboarding-setup-open`, `onboarding-codex` (the consent card),
`onboarding-vault-saved`, `onboarding-import` (the import step, not run
yet), `onboarding-import-waiting` (the step after a denied export, from
`onboarding.import`, a fixture with no Swift sample), `onboarding-handoff`
(page 1 after the update from the Swift app, from `onboarding.handoff`,
another: the speaker models to download and a refused vault) and
`onboarding-handoff-downloading` (the models downloading, the vault
allowed). Interactive elements carry the
`data-testid` the SwiftUI views exposed as accessibility identifiers
(`sidebar-record`, `nav-all`, `meeting-<uuid>`, `tab-summary`,
`speaker-picker-<uuid>`, `processing-card`, `empty-detail-title`, …) so the
screens and `WebShellTests` find them by the same names.

## The rules

**Offline.** The bundle runs from the app with `connect-src 'none'`. No CDN,
no fetch. The type is Geist and Geist Mono (400, 500, 600 and the mono 400,
500), woff2 files from the `geist` npm package (1.9.2) kept in `src/fonts`
with their licence (`Geist-OFL.txt`) and bundled beside the app, with the
system stack as the fallback; `check-bundle.mjs` holds them to a 256 KiB
budget. Icons come from `lucide-react`. `grep -rE "https?://" dist` finds
nothing but the SVG namespace.

**No restyling.** `src/components/ui` owns every look. Callers pick a
`variant` or `size` and may add layout classes only (`w-full`, `ml-auto`,
`min-h-0`); colour, type, radius, shadow and padding never appear at a call
site. `pnpm lint:ui` (`scripts/check-ui-restyle.mjs`) fails the build when
they do. Tokens live in `src/theme.css`; motion in `src/lib/motion.ts`.

**One type scale.** Eight sizes in `src/theme.css` (`text-display` 22/30,
`text-headline` 18/26, `text-reading` 15/24, `text-title` 14/20,
`text-body` 14/22, `text-label` 13/20, `text-meta` 12/16, `text-caption`
11/14), each with its weight and tracking; `pnpm lint:ui` rejects
Tailwind's own sizes and arbitrary ones. Hierarchy comes from size, weight
and the muted colour, never opacity. `cn()` knows the names, so a size and
a colour do not merge away.

**Results are announced.** A result shows where it happened as a
`ResultLine` (a tinted row, the tone's icon, its own `status` or `alert`
role), and an explicit commit (onboarding's Save, an export, a pairing, a
connection test, Process again, a copy) confirms in a toast through
`notify()`, whose region each window mounts once (`ToastRegion`). Controls
that save on change confirm nothing. A destructive action the host does
not ask about asks through `ConfirmDialog`, naming the consequence on a red
button. `pnpm lint:ui` rejects `role="status"`, `role="alert"` and
`aria-live` outside the kit.

**Measured contrast.** `src/theme/contrast.test.ts` reads `src/theme.css`
and measures, in light and dark, every text token at 4.5:1 and every
outline, icon and focus ring at 3:1 on each surface it can sit on (the
sidebar, canvas, card and popover, their row fills, each status and person
tint composited over them), and the steps between surfaces at 1.07. The
maths is `src/theme/contrast.ts`. Each surface utility (`surface-sidebar`,
`surface-canvas`, `surface-card`, `surface-popover`) points `--surface`,
`--accent`, `--row-hover` and `--row-selected` at its own for its subtree,
so a focus ring's offset (`ring-offset-surface`) is what is around the
control. The test can only see named colours: `pnpm lint:ui` rejects a
`/NN` opacity on any colour token, in the kit too (name the veil in
`theme.css`), and `opacity-*` on anything but a disabled state,
`aria-hidden` decoration and a transition's 0 or 100. The colours come
from `src/theme/palette.ts` (dark is a ladder of steps from #121212 toward
white), and the test fails when `theme.css` drifts from it.
