# Icons and icon packs

The interface's icons are our own. They're kept as shapes instead of finished SVG files, so the same icon can be drawn with thin or thick lines.

| File | What's in it |
| --- | --- |
| `crates/innos-ui/icons.txt` | The line icons, one on each line, as a name and its shapes |
| `crates/innos-ui/solid.txt` | The solid ones. Each has up to three parts with `\|` between them, for what's filled, what's cut out of that, and what's drawn on top |

To draw one:

- Keep shapes between 5 and 19 on a 24 by 24 grid.
- Make corners smooth, with a curve that eases in from further along the edge. Don't use `rx` or an arc.
- Leave out colors and line widths, because those are added when the icon is drawn.
- If a shape needs a different width, give it a `stroke-width` written for the regular thickness. It scales with the rest.
- Use `fill="currentColor"` for a filled part, and `fill="none"` for a line in the filled part of a solid icon.

In code:

| Call | What it draws |
| --- | --- |
| `icon("house")` | The line icon |
| `icon("solid-house")` | The solid icon. One without a solid version, like an arrow, gets thicker lines |
| `icon_at("house", 2.25)` | Either one with another thickness, from about 1 to 2.5. The regular one is 1.75 |

The UI Gallery in debug builds shows every icon.

## The built-in app icons

Each app of ours has one drawing in `crates/innos-ui/src/app_icons`, on a 64 by 64 grid. It uses tones instead of colors, and `app_icon.rs` works those out from the icon style, light or dark, and the accent color.

| Tone | What it's for |
| --- | --- |
| `{main}`, `{mid}`, `{far}` | The layers, from the one that stands out most to the one furthest back |
| `{back}` | The same as `{mid}`, but a deep color with Vivid in light mode, where `{mid}` is hard to tell from `{main}` |
| `{pale}` | A brighter `{main}`, for small parts and not the main shape |
| `{sheet}` | A bit of paper that shows from behind `{main}` |
| `{ink}` | Details on those layers |
| `{spark}` | The one part that should catch the eye, for icons that have one |
| `{sun}` | A sun, which has the `{spark}` color with Vivid and is quieter with Default |
| `{face}`, `{mark}` | A dial and what's on it |

- Draw one object in a few large shapes that fill about two thirds of the tile. Leave out scenery and decoration.
- Check that you can tell what it is at 32 pixels.
- Make corners smooth, like in the line icons.
- Add `filter="{lift}"` to a layer that should cast a small shadow on the one behind it.

**An icon can be live.** The clock has `{hour}` and `{minute}` for its hands, and the calendar has `{day}`. To make another one live, add what it shows to `Showing`. While it's on screen, it's checked every minute and drawn again only when that changes.

Apps that ship with innaticalOS but aren't part of the interface, like Notes, are in `Shipped`. They get their drawing by their ID, and only if they're built in.

### Other apps' icons

With the Default style, every other app's icon is redrawn in the same tones:

1. `picture.rs` takes off the icon's own background if it's plain.
2. `regions.rs` finds the parts with different colors and gives each a level from `{main}` to `{mid}`. Parts that touch look different, and most of the icon stays close to `{main}`.
3. `glyphs.rs` keeps the result for dark and for light mode, and the accent color goes on top.

Some details matter when you change this:

- Parts that don't touch but have different colors are kept apart too, only less strongly.
- Parts inside the icon can let the tile show through, but the ones that make up its outline can't.
- Gradients are kept. An icon with too much texture to find parts in is only shaded by how light it is.
- The desktop also keeps the results in `~/.cache/innos/icons`. A change to `picture.rs` or `regions.rs` makes it convert them again.

## Files and folders

Files and folders on the home screen and in the dock have no tile, so they don't look like apps. They're drawn in `loose.rs`, and nothing in them is taller than an app's tile.

The front of a folder is the bottom of a tile, and what's inside sticks out above it. Its name decides how it looks:

- `NAMED` has the words to look for, each with a symbol for the front and something that sticks out, like a record for Music. Those two shouldn't show the same thing.
- Any other folder has plain paper and no symbol.
- The small folders in the Files app have the same symbols, cut out of the middle.

They only use the accent color with the Default style. With Vivid, a file's symbol has the color of its type.

## Making an icon pack

An icon pack is a JSON file that changes the interface's icons and app icons. People choose one in **Settings > Appearance**. [`icon-pack.json`](../examples/icon-pack.json) is a small one to start from.

| Field | What it is |
| --- | --- |
| `name` | The pack's name, which is the only field it has to have |
| `author`, `license` | Who made it, and the terms it's shared under |
| `viewBox` | The square the shapes are drawn in, like `0 0 24 24` |
| `thickness` | How thick lines are, in the same units as `viewBox` |
| `line`, `solid` | Shapes by icon name, written like the ones above |
| `apps` | App icons, by the app's ID |

The names are the ones in `icons.txt` and `solid.txt`. Anything a pack leaves out keeps its built-in icon.

If your icons are filled shapes and not lines, put them in a group: `<g fill="currentColor" stroke="none">…</g>`.

For an app icon:

- `image` is an SVG, or a picture as a `data:` URL. `background` is two colors, top and bottom.
- The built-in apps are `files`, `store`, `system`, `deploy`, `secrets`, `terminal`, `settings` and `manual`. Others use their ID, like `org.mozilla.firefox`.
- A pack's own colors only show with Vivid. With Default, app icons still use the person's accent color.

A pack can be up to 4 MB. It can't have links to other files or websites, style sheets or scripts.

To see a pack without installing it, run `just desktop shot --icon-pack pack.json files out.png`.
