# Command set `tyrian`

Versions of Tyrian's commands, newest first. A bump is a planned change: hadal ADR-007, "Bumping a version", says what counts as one, and its pull request adds a line here with the class (additive, behaviour-change or breaking) and what the upgrade step does. `hadal commands` lists the commands with their parameters.

| Version | Class | Change |
| --- | --- | --- |
| 1 | | The first version. It can still change until hadal links Tyrian. |

What holds for all of them:

- `tyrian.new` starts a transparent sRGB canvas with one empty layer, 8 or 16 bits per channel.
- `file.export` writes a PNG with the depth and the colour data the document opened with. A 32-bit float document is refused, because PNG cannot hold it. So is a document with a grey-only colour profile whose layers have colours.
- A layer is named by its id. The opened image or the empty layer of a new canvas is 1, and each new layer gets the next number. Undoing an addition gives its number back, so a recipe names the right layers.
- `above` says which layer another goes on top of: an id, 0 for the bottom or -1 for the top.
- Colours are sRGB. In a linear-light document they are converted. In one with another colour profile the numbers are used as they are, which is a little off.
- An edit the engine could not take, such as clipping the lowest layer, is refused and changes nothing.
