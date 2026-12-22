# Engine spike

Throwaway code for issue #2. Results and verdict: [`docs/engine-spike.md`](../../docs/engine-spike.md).

```
spikes/engine/build-engines ~/engines          # GEGL, babl, libmypaint from source, about 2 minutes
spikes/engine/run-cases ~/engines              # every case, as Markdown
spikes/engine/run-cases ~/engines blend brush  # only these
```

`build-engines` lists the packages it needs at the top. The CI job `engine-spike` installs them on Linux, macOS and Windows.

| Case | Question |
| --- | --- |
| `start` | How long do the engines take to start, and how many operations are there? |
| `blend` | Do the blend modes match the W3C formulas? Do operations written in Rust work? |
| `curves` | Is there a usable curves adjustment? |
| `profile` | Can babl read an ICC profile? |
| `seams` | Do tiles rendered one by one join without seams? |
| `own-graphs` | Can threads render at once, with a graph each? |
| `shared-graph` | And on one graph? (It crashes, so `run-cases` leaves it out.) |
| `bad-input` | What does GEGL do with unknown names and bad values? |
| `render` | How long does a full redraw take, by pixel format and threading? |
| `native` | How long does the same take in plain Rust? |
| `scale` | How long does a zoomed-out preview take? |
| `brush` | How long does a frame of painting take? Is a stroke repeatable? |
