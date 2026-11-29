# Steno landing page

The marketing site for [steno.nicolaischmid.com](https://steno.nicolaischmid.com):
the home page and `/recording-law`, built with Next.js 16 (App Router, static export), React 19,
Tailwind CSS 4 and Biome. It is the first member of the root pnpm workspace,
laid out like pingdotgg/t3code's `apps/marketing`.

## Commands

From the repository root:

```sh
pnpm install          # once per checkout; root lockfile
pnpm dev:site         # http://localhost:3000
pnpm check:site       # biome lint + typecheck (what CI runs)
pnpm build:site       # static site in apps/site/out/
```

Inside `apps/site/` the same scripts are `pnpm dev`, `pnpm check` and
`pnpm build`.

`pnpm build` writes a fully static site to `out/`, including the Open Graph
image, `robots.txt` and `sitemap.xml`. No server is needed to host it.

Opening the dev server from another host (a tailnet or LAN name) needs that
host in `NEXT_DEV_ALLOWED_ORIGINS`, comma-separated, or nothing hydrates.

## Hosting

Production is a Cloudflare Worker with static assets only, `steno`,
deployed by Workers Builds (Cloudflare's GitHub integration) from
`wrangler.jsonc` in this directory. There is no Worker script: Cloudflare
serves `out/` directly.

- `html_handling: "drop-trailing-slash"` gives the URLs Vercel's
  `cleanUrls` + `trailingSlash: false` gave: `/recording-law` serves
  `recording-law.html`; `/recording-law.html` and `/recording-law/` redirect
  to `/recording-law`.
- `not_found_handling: "404-page"` answers unknown paths with the exported
  `404.html` and status 404.
- Response headers live in `public/_headers`, which the build copies to
  `out/_headers`: `Content-Type: image/png` for the extensionless
  `/opengraph-image`, and a one-year immutable cache for the content-hashed
  `/_next/static/*`.
- `routes` binds `steno.nicolaischmid.com/*` in the `nicolaischmid.com` zone.
  It takes effect once the `steno` record in NicolaiSchmid/dns is a proxied
  `AAAA 100::`; before that the Worker answers on its `workers.dev` URL, and
  every non-production branch build gets a preview URL.

Workers Builds settings (dashboard, Worker `steno` → Settings → Build):

| Setting | Value |
|---------|-------|
| Root directory | `apps/site` |
| Build command | `pnpm --dir ../.. install --frozen-lockfile --filter @steno/site... && pnpm build` |
| Deploy command | `npx wrangler deploy` |
| Non-production branch deploy command | `npx wrangler preview` (needs the `previews` block in `wrangler.jsonc`) |
| Build watch paths, include | `apps/site/*`, `package.json`, `pnpm-lock.yaml`, `pnpm-workspace.yaml` |
| Build watch paths, exclude | none |
| Build variables | `SKIP_DEPENDENCY_INSTALL=1`, `NODE_VERSION=24`, `NEXT_TELEMETRY_DISABLED=1` |

The install runs by hand from the repository root because the lockfile is
there, not in `apps/site`. The watch paths take the place of Vercel's ignore
command: the Rust and release branches have no `apps/site` and never touch
these paths, so they never start a build. `pnpm` is the `packageManager`
version (pnpm 11.9.0) through Corepack.

Local check against the same configuration, after `pnpm build:site`:

```sh
cd apps/site
npx wrangler dev                 # serves out/ like production
npx wrangler deploy --dry-run    # validates wrangler.jsonc, uploads nothing
```

Until the cutover the Vercel project (team wasc, `steno`) keeps building
from the root `vercel.json`: repository root as Root Directory (Vercel
rejects a commit whose root directory does not exist before any ignore step,
and the Rust branches have no `apps/site`), install filtered to
`@steno/site...`, `pnpm build:site`, output `apps/site/out`, and an ignore
command that skips commits without changes to the site. Its `headers` mirror
`public/_headers`; keep the two in step until Vercel is retired.

URLs, install commands and the platforms (name, whether a build is released,
the note under it) live in `src/lib/site.ts`. Change them there, nowhere else.

The facts on `/recording-law` (the country rows, cases, sources and the
`reviewed` date) live in `src/lib/recording-law.ts`. Change them there, and
update `reviewed` whenever you re-check a row. When the app closes one of the
gaps that page lists, delete its row.

## Design

The page follows t3.codes: dark only on `#09090b`, Geist and Geist Mono
(self-hosted from `public/fonts`, OFL; the share card reads the TTFs in
`src/app/og-fonts`), a five-step neutral text ladder, hairline
borders at 8 and 14 % white, white primary buttons, a `[data-rise]` entrance.
Tokens and the few shared classes (`.btn`, `.tile`, `.eyebrow`, `.display`)
are in `src/app/globals.css`. Red, the app's live colour, is the only hue.

The product mock in the hero (`src/components/product-frame.tsx`) uses the
example meeting from the repository README. Nothing in it comes from a real
recording.
