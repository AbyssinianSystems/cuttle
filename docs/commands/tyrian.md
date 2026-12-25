# Command set `tyrian`

Versions of Tyrian's commands, newest first. A bump is a planned change: hadal ADR-007, "Bumping a version", says what counts as one, and its pull request adds a line here with the class (additive, behaviour-change or breaking) and what the upgrade step does. `hadal commands` lists the commands with their parameters.

| Version | Class | Change |
| --- | --- | --- |
| 2 | additive | Layer groups: `tyrian.add_group`, a `group` parameter on `tyrian.add_layer`, `tyrian.add_fill_layer` and `tyrian.move_layer`, and the blend mode `pass-through`. `tyrian.select_layer`. Nothing to upgrade: files pinned at 1 run as before. |
| 1 | | The first version. |

What holds for all of them:

- `tyrian.new` starts a transparent sRGB canvas with one empty layer, 8 or 16 bits per channel.
- `file.export` writes a PNG with the depth and the colour data the document opened with. A 32-bit float document is refused, because PNG cannot hold it. So is a document with a grey-only colour profile whose layers have colours.
- A layer is named by its id. The opened image or the empty layer of a new canvas is 1, and each new layer gets the next number. Undoing an addition gives its number back, so a recipe names the right layers.
- `above` says which layer another goes on top of: an id, 0 for the bottom or -1 for the top.
- A group is a layer with others in it, and has an id like any other. It hides, fades, blends, moves and is deleted with everything in it. A layer goes into a group by `above` a layer that is in it, or by `group` with `above` 0 (its bottom) or -1 (its top). A new group has the blend mode `pass-through`: its layers mix with what is below the group. With any other mode they mix on their own first.
- `tyrian.select_layer` picks the layer a person works on. It is not an edit: it is not in the history or in recipes, and no edit reads it. A new layer is selected, and undo brings back the selection from before the edit.
- Colours are sRGB. In a linear-light document they are converted. In one with another colour profile the numbers are used as they are, which is a little off.
- An edit the engine could not take, such as clipping the lowest layer, is refused and changes nothing.

Tyrian's documents also take the shell's command set `brush` (hadal `docs/commands/brush.md`). What `brush.stroke` does here:

- It paints on the pixels of the layer it names, hidden or not. Groups and fill layers have no pixels and are refused. Painting on masks is not there yet, so `mask` has to be -1.
- With the mouse a stroke goes on the selected layer, and one that does not show, itself or through its group, is refused.
- The strokes are part of the layer. Undo and redo put back the pixels that were there, from up to 512 MiB of them for each document. Past that a layer is painted again from its strokes, which looks the same and takes longer.
- `color` and `second_color` follow the rule for colours above.
- The pictures a brush names, for its tip or its grain, are files of up to 1024 x 1024 pixels. Light parts of the picture paint, dark and transparent ones do not. The stroke holds the path as it was written, so a recipe with such a brush needs the same files on another computer.
