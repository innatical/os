# Search

Search from the dock finds apps and what's in them, files, pages of Settings and the manual.

## Where results come from

| Results | From |
| --- | --- |
| Apps and what they offer, Settings, the manual | The interface, which already has them. They show in the same frame |
| Files by name, and what apps added, like notes | The person's index, through `GET /search` |

`crates/innos-ui/src/finder.rs` puts the two together and ranks them. `crates/innos-core/src/search` keeps the index.

## The index

Each person has their own SQLite database in `search/` in the data folder, which only root can open. It holds the names of their files, what apps added, and what they've picked from search before. It never reads what's in a file, but an app can add text of its own, and Notes adds the text of each note.

Nothing watches the disk. Opening search looks at when each folder in the home folder last changed, and only reads the ones that did. The first time, results fill in while it reads everything.

It leaves out hidden files, `node_modules`, Python environments, folders marked with `CACHEDIR.TAG`, and other disks.

## What apps add

An app made with the SDK sets `permissions.search` and adds items through the `search` interface. Opening search calls each of these apps once, in the background, so it can add what changed since the last time. Apps never get what's typed. [The SDK's design](../../crates/innos-sdk/DESIGN.md#search) describes the app's side.

An app can have 10,000 items, each found by its title and the first 32 KB of its text. An item about a file takes the place of that file in the results.

## What keeps it safe

- The home folder is read as the person it belongs to, so a link to somewhere else can't show what they can't open.
- Every file is looked at again before it's shown, so a deleted one doesn't come up.
- An app can only see and change its own items, in the index of the person using it.
- Turning an app off in Settings or uninstalling it deletes what it added. Removing someone deletes their index.

## Checking how fast it is

`cargo test --release -p innos-core how_fast_it_is -- --ignored --nocapture` makes 500,000 files and times searches.
