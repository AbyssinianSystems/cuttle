# Tyrian

Tyrian is the raster editor of [Hadal](https://github.com/AbyssinianSystems/hadal), a suite of native creative apps. It is meant to replace Photoshop and Fresco.

## Status

Pre-alpha. The library crate `abyss-hadal-tyrian` opens PNG, JPEG, TIFF and WebP files as layers and edits the layers by command. hadal does not link it yet, so there is nothing to run but the tests.

- Commands: [`docs/commands/tyrian.md`](docs/commands/tyrian.md)
- Engine spike: [`docs/engine-spike.md`](docs/engine-spike.md)

## Working on it

`cargo test` runs everything, with the engines in process. To try a change in hadal along with one here, point Cargo at your checkout with a `[patch."https://github.com/AbyssinianSystems/hadal"]` table in a file outside the repository: `cargo --config FILE test`.

## Licence

Code is GPL-3.0-or-later ([`COPYING`](COPYING)). Docs are CC-BY-SA-4.0. Files carry SPDX information per [REUSE](https://reuse.software/).
