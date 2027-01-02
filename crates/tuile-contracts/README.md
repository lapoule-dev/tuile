# tuile-contracts

What a tile source is, without the engine that draws it: how bytes are
fetched and stored (`TileFetcher`, `HttpGet`, `ContentStore`), what an
imagery source and a terrain source answer (`ImageryProvider`,
`TerrainSource`, `LayerJson`), the grids their tiles are addressed on, and
how a host is asked for them by number (`Sources`).

It depends on no other crate of tuile. A source depends on it; so does the
engine, which re-exports it under its own paths (`tuile_core::fetch`,
`tuile_core::raster`, `tuile_terrain::TerrainSource`,
`tuile_planetary::Sources`).

What is deliberately not here: decoding a picture, reading or writing a
quantized mesh, meshing heights, draping, caching decorators. Those are the
engine's.
