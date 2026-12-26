# Icons and icon packs

The interface's icons are our own. They're kept as shapes instead of finished SVG files, so the same icon can be drawn with thin or thick lines.

- `crates/innos-ui/icons.txt` has the line icons, one on each line: a name, then its shapes.
- `crates/innos-ui/solid.txt` has the solid ones. Each has up to three parts with `|` between them: what's filled, what's cut out of that, and what's drawn on top.

Shapes go between 5 and 19 on a 24 by 24 grid. Corners are smooth, so draw them as a curve that eases in from further along the edge, and not with `rx` or an arc. Leave out colors and line widths, as those are added when the icon is drawn. A shape that needs a different width can have its own `stroke-width`, which is written for the regular thickness and scales with the rest. Use `fill="currentColor"` for a filled part, and `fill="none"` for a line in the filled part of a solid icon.

In code, `icon("house")` draws the line icon and `icon("solid-house")` the solid one. `icon_at("house", 2.25)` draws either with lines of another thickness, from about 1 to 2.5. The regular one is 1.75. An icon with no solid version, like an arrow, is drawn with thicker lines instead.

The UI Gallery in debug builds shows every icon.

## The built-in app icons

Each app of ours has one drawing in `crates/innos-ui/src/app_icons`, on a 64 by 64 grid. It has no colors of its own. It uses tones, and `app_icon.rs` works out what they are for the icon style, light or dark, and the accent color.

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

Draw one object in a few large shapes that fill about two thirds of the tile, and check that you can tell what it is at 32 pixels. Leave out scenery and decoration. Corners are smooth like the tile's, so draw them as a curve that eases in from further along the edge, and not with `rx` or an arc. Add `filter="{lift}"` to a layer that should cast a small shadow on the one behind it.

An icon can also be live. The clock has `{hour}` and `{minute}` for its hands, and the calendar has `{day}`. To make another one live, like the weather, add what it shows to `Showing`. It's drawn again only when that changes, which is checked every minute while the icon is on screen.

Apps that ship with innaticalOS but aren't part of the interface, like Notes, are in `Shipped`. They get their drawing by their ID, and only if they're built in.

Every other app's icon is redrawn in the same tones with the Default style. `picture.rs` takes off the icon's own background if it's plain, and `regions.rs` finds the parts of the icon that have different colors. It gives each part a level from `{main}` to `{mid}`, so that parts which touch look different and most of the icon stays close to `{main}`. Parts that don't touch but have different colors are kept apart too, only less strongly. Parts inside the icon can also let the tile show through, but the ones that make up its outline can't. Gradients are kept, and an icon with too much texture to find parts in is only shaded by how light it is.

That conversion doesn't depend on the accent color, so `glyphs.rs` does it once for each icon in dark and in light mode, and the colors go on top. The desktop also keeps the results in `~/.cache/innos/icons` so they're ready the next time it starts. A change to `picture.rs` or `regions.rs` makes it convert them again.

## Files and folders

Files and folders on the home screen and in the dock have no tile, so they don't look like apps. They're drawn in `loose.rs`, and nothing in them is taller than an app's tile. The front of a folder is the bottom of a tile, and what's inside sticks out above it. A folder's name decides how it looks. `NAMED` has the words to look for, each with a symbol for the front and what sticks out, like a record for Music or a paperclip for Receipts. Those two shouldn't show the same thing. Any other folder has plain paper and no symbol. The small folders in the Files app have the same symbols, cut out of the middle.

They only use the accent color with the Default style. With Vivid, a file's symbol has the color of its type.

## Making an icon pack

An icon pack is a JSON file. People choose one in **Settings > Appearance**, and it applies to the interface and to app icons. [`icon-pack.json`](../examples/icon-pack.json) is a small one to start from.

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

An app's `image` is an SVG, or a picture as a `data:` URL. Its `background` is two colors, top and bottom. The built-in apps are `files`, `store`, `system`, `deploy`, `secrets`, `terminal`, `settings` and `manual`. Other apps use their ID, like `org.mozilla.firefox`. With the Default style, app icons are still drawn in the person's accent color, so a pack's own colors show with Vivid.

A pack can be up to 4 MB. It can't have links to other files or websites, style sheets or scripts.

To see a pack without installing it, run `just desktop shot --icon-pack pack.json files out.png`.
