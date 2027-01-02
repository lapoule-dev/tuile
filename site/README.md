<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# The Tuile site

Two sites from one build: Astro, built statically, with the workspace's rustdoc
served alongside it.

- <https://tuile.io> is the front page (`src/pages/front.astro`): one screen
  that runs the engine.
- <https://docs.tuile.io> is the documentation, the API reference under `/docs`.

It is a single-page application in the sense that matters — `ClientRouter`
(Astro's view transitions) intercepts in-site navigation, so moving between
pages swaps the document without a full reload. Links into `/docs/api/` are
real navigations, because rustdoc is a separate document tree with its own
scripts.

## Commands

All of these run from this directory, with Node 22.23 or newer (Astro 7's
floor; `engines` in `package.json` says so).

| Command | What it does |
|---|---|
| `npm ci` | Install the locked dependencies. |
| `npm run check` | The contrast check below, then `astro check`: types and templates. |
| `npm run check:contrast` | Every text pair of the design tokens reaches WCAG AA, and no colour is written outside them. |
| `npm run dev` | Development server on <http://localhost:4321>. |
| `npm run docs:api` | `cargo doc --no-deps` for the published crates, then stage the result under `public/docs/api/`. |
| `npm run build` | Static build into `dist/`. |
| `npm run preview` | Serve `dist/` locally on <http://localhost:4321>. |
| `npm run engine` | Fetch the web viewer at the revision `package.json` pins (`tuileViewer`), build it to WebAssembly and stage it under `public/engine/`, with the globe's ground and coarse imagery. |
| `npm run build:all` | `engine`, `docs:api` then `build`, in that order. |
| `npm run check:links` | Every internal link and anchor of the built pages, and every documented crate, resolves in `dist/`. Needs `build:all` first. |
| `npm run deploy` | Publish `dist/` (see *Publishing* below). |

The usual first run:

```bash
npm ci
npm run docs:api          # a couple of minutes cold, seconds afterwards
npm run build
npm run preview           # http://localhost:4321
```

`npm run preview -- --port 8080` moves it; `--host` exposes it.

## How the Rust API documentation is wired

Not every crate of the workspace is documented here: `scripts/rustdoc.mjs`
reads the list from `scripts/documented.json`, which `src/pages/docs/index.astro`
and `scripts/check-links.mjs` read too. The crates
that record and replay camera paths, the ones that drive a render farm, their
tools and most examples are held back for a later publication. Adding a crate
means adding it to that file.

The script clears `target/doc` (under `$CARGO_TARGET_DIR` when that is set), because rustdoc's search index and crate
switcher remember every crate ever documented there, runs `cargo doc --no-deps`
for the selection, checks that what came out is exactly the selection, and then
copies the tree into
`public/docs/api/`, which Astro copies verbatim into `dist/` at build time;
`dist/` is served as plain files, so the docs land at
`/docs/api/<crate>/index.html`.

There is deliberately no route handler in the middle. Rustdoc's relative links,
its shared assets under `static.files/` and its search index all work
unmodified precisely because nothing rewrites them.

The entry point is `/docs`, the site's own crate-index page
(`src/pages/docs/index.astro`), which links into the generated tree one level
down. Everything below `/docs/api/` is rustdoc's; the one thing not copied is a
root `index.html`, and `/docs/api` itself redirects to `/docs`.

**Ordering matters**: `docs:api` must run *before* `build`, because the staging
directory is read by Astro's build when it copies `public/`. Re-staging after a
build without rebuilding will not reach `dist/`. `npm run build:all` gets the
order right.

The generated tree is gitignored (`public/docs/api/`), along
with `dist/`, `node_modules/` and `.astro/`. A fresh checkout therefore starts
with the API links returning 404, and the API page says so on the page itself
rather than pretending otherwise.

## Publishing

The build is a folder of files, so publishing is uploading `dist/`.
`wrangler.toml` describes it as one Cloudflare Worker: the files, and a short
script (`worker/router.js`). The custom domains are attached at deploy time:

```bash
npm run build:all
CLOUDFLARE_ACCOUNT_ID=<the account that owns the zone> \
  npm run deploy
```

Two settings in that file carry behaviour. `html_handling =
"auto-trailing-slash"` serves an `.html` file at its extensionless address:
`/docs` answers with `docs.html` (the build writes one file per page, see
`build.format` in `astro.config.mjs`), and a link to `tuile_core/index.html` is
redirected to `tuile_core/` — the same directory, so rustdoc's relative links
still resolve. `not_found_handling = "404-page"` answers
an unknown path with `dist/404.html` and a 404 status.

The platform caps a deployment's file count and each file's size (25 MiB). The
rustdoc tree is nearly all of the count; `wrangler deploy` prints it, and
refuses outright past the cap rather than publishing part of a tree.

Nothing publishes the site automatically: `.github/workflows/site.yml` builds it
completely and checks its links, and does not deploy. A merge to `main` changes
nothing online. Publishing is the `npm run deploy` above, run by hand by someone logged in to the account that owns the zone.

### One Worker, two names

`worker/router.js` reads the name asked for. On `tuile.io`, `/` answers with
the front page and every other address but the page's own files is redirected
to `docs.tuile.io`, where the documentation was also served before. One build
and one deployment, so the two cannot drift apart, and no old link breaks. To
try it on a machine: `npx wrangler dev --host tuile.io`.

## The front page

It asks nothing of anyone but its own origin, and holds no credential.

- The ground is the bare ellipsoid, written at build time
  (`scripts/globe-terrain.mjs`). It has no relief.
- The imagery is NASA's Blue Marble with shaded relief and bathymetry, public
  domain. Levels 0 to 3 are kept in `imagery/` and ship with the site; the
  finer ones are passed on by the Worker, which answers 404 for what it cannot
  get, so the engine keeps drawing the level above.
- The first picture is a disc baked from those tiles and carried inside the
  HTML (`scripts/poster.mjs`). It stays until the engine has drawn the whole
  globe, and for good where the engine cannot draw.

## The engine in a page

`components/Globe.astro` is the stage (the still picture, the place the viewer
goes, what is said while it is not there) and `lib/globe-run.ts` starts the
engine in it: the coarse globe fetched first, the fallbacks, the reveal once
the first view is whole. The front page gives it a view; a scene example
(`components/SceneExample.astro`, opened by `components/ScenePlayer.astro`)
gives it the scene's text. A scene of `/examples` is a file of
`crates/tuile-scene/tests/site/`, which a test opens as a page does.

## Layout

```
site/
├── astro.config.mjs        # output: 'static', one .html file per page
├── wrangler.toml           # the deployment: one Worker, two names
├── worker/router.js        # which site a name asks for; the imagery
├── scripts/rustdoc.mjs     # cargo doc → public/docs/api/
├── src/
│   ├── layouts/Base.astro  # shell, nav, ClientRouter, footer
│   ├── pages/
│   │   ├── front.astro             tuile.io         the globe, running
│   │   ├── index.astro             /                what Tuile is and why
│   │   ├── scenes.astro            /scenes          the scene document
│   │   ├── examples.astro          /examples        short scenes, each run in the page
│   │   ├── scene-support.astro     /scene-support   players × constructs
│   │   ├── architecture.astro      /architecture    crates, seams, rules
│   │   ├── 3d-tiles.astro          /3d-tiles        the standard, condensed
│   │   ├── roadmap.astro           /roadmap         milestones and criteria
│   │   ├── releases.astro          /releases        published releases, linked
│   │   ├── getting-started.astro   /getting-started the real cargo commands
│   │   ├── docs/index.astro        /docs            rustdoc entry point
│   │   ├── design.astro            /design          the design system, rendered
│   │   └── 404.astro
│   ├── lib/                # version, crates and support matrix, read from the repository
│   └── styles/
│       ├── tokens.css      # every colour, size and timing, light and dark
│       └── global.css      # the documentation's components
└── public/docs/api/        # generated, gitignored
```

## Design tokens

`src/styles/tokens.css` is the one source of colour, type, spacing, shape and
motion, for this site and for any page written beside it: import it, then style
with its variables. It styles nothing by itself. `/design` renders it with the
measured contrast of every pair, and `scripts/rustdoc.mjs` themes the API
reference from it.

## Writing for this site

Two constraints inherited from the repository's rules, and they are not
negotiable:

1. **No third-party brand** in the copy. The project defines itself by the OGC
   3D Tiles Community Standard, never relative to another product. Describe the
   gap in the ecosystem; do not name who occupies it. The single exception in
   the codebase — connector crates named after the service they connect to —
   stays out of the prose: the API page lists those two crates by their crate
   name, as it does every other, and says nothing more about them.
2. **SPDX headers** on every source file: `MIT OR Apache-2.0`, copyright
   lapoule.dev.

The version, the crate list and the support matrix are read from the repository
at build time, and the releases from GitHub (`src/lib/`): do not type them in a
page. A build needs to reach the GitHub API and fails if it cannot
(`GITHUB_TOKEN` raises its rate limit); drafts are left out. A release cut
after the last publication appears at the next one.

The content is written from `docs/00-vision.md`, `docs/01-architecture.md`,
`docs/02-3d-tiles-primer.md`, `docs/03-roadmap.md` and the per-crate specs. When
those change, the pages should follow — and where the site would have to claim
something the workspace does not yet contain, it says so plainly instead.
