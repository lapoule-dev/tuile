# Flight bench: the edge worker

Serves the comparison page and exposes the bench's object store read-only. It
sits behind an access policy and checks the policy's token itself on every
request, so a misrouted request without a valid token gets nothing.

| Request | Answer |
|---|---|
| `GET\|HEAD /store/_list?prefix=<dir>` | `{ prefix, prefixes, objects: [{ key, size }] }`, one level, `/` as the delimiter. The prefix is a directory under `runs/` or `scenarios/`; anything else is 400 |
| `GET\|HEAD /store/<key>` | the object, with `Range` (206, `Content-Range`; 416 past the end). Only a run's `manifest.json`, `summary.json`, `timeline.json`, `frames.mp4` and a scenario's `scenario.toml` are served: no tape, no aux planes, no corridor archives |
| anything else | the page's static files (also behind the token) |
| any write method | 405 |

- No token: 401. A token that is not valid (signature, issuer, audience,
  expiry, algorithm, unknown key): 403. The worker refuses everything (500) if
  the two access variables below are not set.
- The signing keys come from `https://<team>/cdn-cgi/access/certs`, cached ten
  minutes; the token is verified with the platform's WebCrypto (RS256).
- The bucket is a binding: no access key is in the worker or its configuration.
- `workers_dev = false` and `preview_urls = false`: the worker answers on its
  custom domain only; there is no public development route.

## Tests

`npm test` (from `integrations/bench/web`) runs the worker under miniflare,
the local emulation of the platform: its object-store binding, its assets
binding, and the signing-key fetch answered locally (the test fails on any other
outbound request). They cover the token cases, the listing, whole objects and
byte ranges, HEAD, read-only, the key allowlist. They do not run on a real
platform.

## Deploying (done by the owner, not by this repository)

Nothing of the account, the bucket or the domain is in the repository.
`wrangler.toml` is a template; `npm run deploy` stages the page into `dist/`,
renders `wrangler.generated.toml` (ignored by git) from these values, and runs
`wrangler deploy` on it:

| Value | What |
|---|---|
| `BENCH_BUCKET` | name of the bucket holding the bench's store |
| `BENCH_DOMAIN` | the custom domain the page is served on |
| `ACCESS_TEAM` | the access policy's team domain, `<name>.cloudflareaccess.com` |
| `ACCESS_AUD` | the access application's audience tag |
| `CLOUDFLARE_ACCOUNT_ID` | the account that owns the domain's zone (or a logged-in `wrangler`) |

```sh
cd integrations/bench/web
npm ci
BENCH_BUCKET=... BENCH_DOMAIN=... ACCESS_TEAM=... ACCESS_AUD=... npm run deploy
```

The access application must cover `BENCH_DOMAIN`; docs/23-flight-bench.md
section 8 lists what only the owner can do (the account login, the bucket, the
policy). The deploy script checks the shape of each value and refuses to run
with one missing.
