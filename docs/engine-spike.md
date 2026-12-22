# Engine spike: GEGL, babl, libmypaint

Issue #2. Run on 2026-12-22 with GEGL 0.4.72, babl 0.1.128 and libmypaint 1.6.1, built from source. Code and commands: [`spikes/engine`](../spikes/engine/README.md).

## Verdict

GEGL, babl and libmypaint can carry Cuttle 0.1 on Linux and Windows, on the conditions below. All three can be called from Rust. macOS is untested.

They were not picked. On 2026-12-22 Rihoj chose our own Rust engine for layers, filters and brushes (hadal ADR-047), with no code from these three. This report stays as the evidence, and the builds make reference images for tests. The comparison behind the choice:

| | GEGL and libmypaint | Rust compositor and libmypaint |
| --- | --- | --- |
| Five-layer redraw (see "Speed") | 121 ms | 73 ms |
| Curves and eight blend modes | Ours to write, as GEGL operations | Ours to write, with the other blend modes |
| Filters | GEGL's (241 operations) | None until GEGL or our own come later |
| To build and ship on three systems | GEGL, babl, GLib and libmypaint | libmypaint |

The spike recommended the Rust compositor for 0.1, because 0.1's feature list needs hardly any filters, with GEGL added behind the port when filters come. The decision goes further and writes the filters and brushes too. The case against: the Rust timing comes from a small test loop with three blend modes, not an engine. Masks, groups and tile storage would still have to be built.

## Conditions for a GEGL adapter

1. **One pixel format inside the graph.** Every layer, operation and output uses `RaGaBaA float`. To blend in sRGB, store sRGB numbers under that name. When babl has no fast path between two formats it uses a slow one behind a single global lock: the same redraw took 1,491 ms instead of 188 ms. `BABL_DEBUG_MISSING=1` names each missing path, so a test can fail on one.
2. **One graph per worker thread.** Workers may share the pixel buffers. Four threads on one graph crashed in 5 of 5 runs; four threads with a graph each gave correct pixels in 800 of 800 tiles, and are faster than GEGL's own threads.
3. **Our own curves and some blend modes.** See "Blend modes and curves". Both kinds were written in Rust as GEGL operations and work.
4. **The adapter keeps smaller copies of the layers for zoomed-out views.** GEGL's scaling renders at full size first.
5. **Set `GEGL_PATH`.** Without it GEGL also loads any plug-in it finds in the user's data folder.
6. **Set `application-license` to `GPL3` before `gegl_init`.** Otherwise 51 operations, the GPL-3.0-or-later ones that hadal ADR-042 keeps, are missing without a message.
7. **Check every name and value first.** GEGL turns an unknown operation into one that does nothing, and ignores an out-of-range value. Both only log a warning.
8. **Prepare each new brush.** libmypaint reads settings it has not computed yet, so the first stroke of a brush is random. A stroke that goes nowhere, then a reset, fixes it (`brush.rs`).
9. **Give the adapter its own cache folder** (`XDG_CACHE_HOME`). babl and GEGL create folders in the user's at start.

libmypaint also prints warnings to stdout, so an adapter cannot use stdout for its own messages.

## Speed

Cloud machine, 4 virtual cores of a 2.1 GHz Xeon, no GPU, in process. It is slower than a desktop, and none of this has been measured on one. Times are p50 / worst unless a column says otherwise.

Full redraw at 3840 x 2160 after an opacity change, 256 px tiles, a graph per core:

| Layers | GEGL | Plain Rust |
| --- | --- | --- |
| 5 | 121 / 129 ms | 73 / 78 ms |
| 20 | 384 / 423 ms | 235 / 272 ms |

Slider preview of a 33 MP, five-layer document. The budget is 50 ms (hadal `docs/design-engine-ports.md`, 3.6):

| View | GEGL's scaling | Layers scaled beforehand |
| --- | --- | --- |
| 3840 x 2160 | 1750 / 1798 ms | 137 / 161 ms, over budget |
| 1920 x 1080 | 1764 / 1855 ms | 34 / 42 ms |
| 960 x 540 | 1798 / 2000 ms | 10 / 18 ms |

A 4K view misses the budget here, and plain Rust would miss it too. Rendering visible tiles first helps both.

Painting on the top of five layers, two pointer events per frame, dabs plus redraw:

| Brush radius | p50 / p99 per frame |
| --- | --- |
| 10 px | 3.6 / 5.2 ms |
| 50 px | 3.8 / 5.6 ms |
| 100 px | 4.2 / 6.0 ms |
| 250 px | 0.4 / 14.7 ms |
| 50 px, spectral mixing | 5.9 / 9.2 ms |
| 250 px, spectral mixing | 0.4 / 62.4 ms |

A 60 Hz frame is 16.7 ms. Only the largest brush with spectral mixing misses it. The large brushes have a low p50 because most frames place no dab.

Starting the engines takes 50 to 85 ms, against a 200 ms budget for the whole adapter.

## Blend modes and curves

Checked against the W3C Compositing formulas on 65,536 random pixels:

- Right: normal, screen, darken, lighten, color dodge, color burn, hard light, difference.
- Wrong: `svg:overlay` has its two branches swapped (`2 * cB > aB` should be `<`). `gegl:soft-light` follows the 2004 SVG draft, which differs from W3C by up to half of full scale.
- Multiply is missing: `gegl:multiply` multiplies the numbers and ignores transparency.
- Missing: linear burn, hue, saturation, color, luminosity.
- `gegl:contrast-curve` turns the image grey, so it cannot be the curves adjustment.

Written in Rust and matching their formula: multiply, linear burn, hue, saturation, color, luminosity, and curves per channel. Overlay and soft light still need a Rust version.

## Also checked

- Tiles rendered one by one equal one render of the whole image, also through a 12 px blur.
- The same stroke twice gives identical pixels, with and without threads. Strokes could be stored as commands and replayed on the same build. Other systems are not compared.
- babl reads an ICC profile and refuses a broken one with an error.

## Licences

Every optional dependency is named on or off in `build-engines`, with Poppler off (hadal ADR-042). The Linux build loads, besides the three engines: GLib, GObject and GIO, JSON-GLib, json-c, Little CMS, libpng, libjpeg-turbo, zlib, and what GLib brings in (PCRE2, libffi, libmount, libblkid, libselinux). GEGL compiles in libnsgif (MIT) and poly2tri-c (BSD). No GPL-3.0-only part was found. The PNG, JPEG and GIF loaders cannot be switched off; a shipped build should leave those modules out, because the image codec port owns files.

## Systems

| System | Build | Cases |
| --- | --- | --- |
| Linux | passes, about 1 min 45 s on 4 cores | pass |
| Windows (MSYS2, UCRT64) | passes, under 5 min on a GitHub runner | pass |
| macOS | not run | |

Linux and Windows ran in CI on 2026-12-22. The macOS job had not started when this was written.

## Not covered

- A real adapter process: shared memory, the sandbox, memory use and limits.
- Selections, beyond knowing that `gegl:opacity` takes a mask.
- A graphics tablet. The strokes are made up.
- Whether the overlay fault and the brush fault are already reported or fixed upstream.
