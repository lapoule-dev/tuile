<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
<!-- Copyright (c) lapoule.dev -->

# tuile-tile-api

The tile store, served over HTTP.

`tuile-tile-server` is the store: PMTiles archives per zone and per layer on
an object store, with its own compaction, its own expiry and its own caches,
and deliberately no router. This is the router — a process that opens one
such store, turns a tile address into a call to
`tuile_tile_server::TileService`, and answers with bytes, a strong validator
and the cache headers a cache in front of it needs.

It is **read-only and identity-free**. No layer of this binary knows what a
user is: who may reach it is decided in front of its hostname, by whatever
stands there. Giving it a token to check would put the decision in the one
place that cannot cache the answer.

## Three caches, in order

A tile asked for a thousand times should cost one read of the bucket.

1. **In front** — a cache, a CDN, the edge. Every tile answer carries
   `etag`, `cache-control` with a `max-age` and a `stale-while-revalidate`
   window, and nothing that varies per client: two readers asking for the
   same tile get the same bytes, so one stored copy serves both. This is
   where the load is meant to land.
2. **In the process** — the hot tiles `TileService` keeps in memory with
   their validators already computed, and, behind them, the open archives
   the store keeps with their headers and directories. A store's archives
   are immutable, so nothing here is ever invalidated.
3. **The store** — the archives in the bucket, read by byte range: the
   directories say where a tile lies, and only those bytes are fetched.

A replica keeps nothing it cannot lose. There is no disk cache: where this
runs, the writable layer is memory, and a replica that vanishes loses only
warmth.

## Routes

| Route | Answers |
|---|---|
| `GET /healthz` | `ok`, without reading the store |
| `GET /layers` | the store's layers: name, grid, deepest level, content type |
| `GET /tiles/{layer}/{z}/{x}/{y}` | one tile |

A tile answer is `200` with the layer's content type, its validator and its
cache headers; `206` with a `content-range` for a `Range` of it; `304` for an
`If-None-Match` that names it; `416` for a range past its end; `404` when
neither the store nor the layer has it. A `404` for a tile the store simply
does not hold is cacheable in its own right — a reader draws the coarser tile
instead, and should not ask again on the next frame.

## Usage

```bash
cargo run --release -p tuile-tile-api -- --addr 127.0.0.1:8091
```

| Flag | Default | Meaning |
|---|---|---|
| `--addr <ip:port>` | `127.0.0.1:8091` | Where to listen. |

Everything else is the environment; a `.env` in the working directory is read
first.

| Variable | Default | Meaning |
|---|---|---|
| `TUILE_STORE_ENDPOINT` | — | The store's S3-compatible endpoint. |
| `TUILE_STORE_BUCKET` | — | The bucket the store lies in. |
| `TUILE_STORE_ACCESS_KEY_ID` | — | A read-only key's id. |
| `TUILE_STORE_SECRET_ACCESS_KEY` | — | Its secret. |
| `TUILE_STORE_REGION` | `auto` | The bucket's region. |
| `TUILE_STORE_PREFIX` | — | A prefix of the bucket the store is kept under. |
| `TUILE_TILE_HOT_MIB` | `256` | Hot tiles kept in memory, at most. |
| `TUILE_TILE_HOT_TTL_S` | `600` | How long a hot tile is served without asking the store again. |
| `TUILE_TILE_MAX_AGE_S` | `3600` | The `max-age` a tile answer carries. |
| `TUILE_TILE_STALE_S` | `86400` | Its `stale-while-revalidate` window. |
| `TUILE_TILE_ABSENT_MAX_AGE_S` | `300` | The `max-age` a "no such tile" carries. |

The concurrency limits of the store itself are its own
(`crates/tuile-tile-server/README.md`).

`RUST_LOG` sets the log filter (default `info`).

## What it does not do

- **It fetches nothing.** No layer of this server has an upstream: it serves
  what the store holds, and nothing else. Filling the store is a bake's job.
- **It writes nothing**, so the key it is given needs no authority to.

## Where it sits

A binary. Depends on `tuile-tile-server` and `object_store`.
