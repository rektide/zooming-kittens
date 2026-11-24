---
type: Guide
title: Place the active window relative to an anchor
description: Using the Umbriel placement client, WinState layout oracle and local JSON request protocol.
resource: doc/placement.md
status: implemented
author: model:openai/gpt-6.2-astra
date: 2026-11-24
sources:
  - resource: opencode://ses_df43b4a02ffeEpV2bC82q2fYyF
    title: Implement and exercise this application as a WinState consumer
  - resource: opencode://ses_df436c8efffeiS7mZlBdXg0xwy
    title: Implement and test the one-use descriptor reply channel
  - resource: opencode://ses_df436c87dffeGcViDhFiEmjJJX
    title: Prepare the isolated native placement fixture with per-process traffic attribution
---

# Place the active window relative to an anchor

From the window you want to move, invoke `zk place --oneshot --title 'Build log'`.
Use a compositor keybinding if typing it in a terminal would focus the wrong
window. The anchor is the destination, never the window to move. Titles and
optional `--app-id` match whole strings, case-sensitively. To avoid a tie, pass
a native ID as the positional argument instead:

```sh
umbriel windows --json | jq '.[] | {id, app_id, title, active}'
zk place --oneshot --dry-run "$anchor_id"
zk place --oneshot --direction above "$anchor_id"
```

`--dry-run` outputs one JSON object: the resolved IDs and slots, chosen direction,
the next step (`null` if already there), and zero actions. Applying prints
`placed` with the number of verified actions, or `already_placed`. If the anchor
was selected by title, subsequent steps follow that original ID through renames.
The source must remain active. A missing anchor, tie, self-match, or no active
window is an error, not a request to move the last-focused window.

## Run a resident lookup

```sh
zk oracle                         # foreground process; stop with Ctrl-C or SIGTERM
zk place --dry-run "$anchor_id"   # another process, no one-shot inventory reads
zk place "$anchor_id"             # below, unless configured otherwise
```

`--socket` on either command selects the **native Umbriel** endpoint; by default
both use normal Umbriel discovery. `--oracle-socket` selects the distinct
**lookup** endpoint, default `$XDG_RUNTIME_DIR/zk-oracle.sock`. Its directory
must already be private to the user (e.g. `0700`). Use different lookup paths
for concurrent compositor sessions. A mismatch in native socket identity is
an error. An existing socket is never overwritten on startup; after an unclean
exit confirm its owner has stopped before removing a stale path. The client
doesn't auto-start or silently switch sources. `--oneshot` bypasses rendezvous.

## What moves

For columns `[A,B] [C] [S]`, placing `S` below `A` ends with `[A,S,B] [C]`.
The destination must expose ordinary scrolling tiles with dense column/row
order and positions consistent with left-to-right columns and top-to-bottom
rows. Tabbed, fullscreen, maximized and incomplete destination strips are not
supported. Floating windows outside the strip don't become extra columns. An
ordinary, unpinned, unattached float can be the source; a float cannot be the
anchor. There is no generic Wayland or niri actuator in this implementation.

If needed, the client transfers the source to the anchor's output-qualified
workspace, tiles a floating source by ID, consumes it into successive adjacent
columns, then moves it up/down within the final column. It follows the anchor
when the source's old column disappears. Intervening columns can temporarily
gain a row; Umbriel controls resizing. The guarantee being checked is **order**,
not restoration of pixel sizes or weights.

Stock moves mostly act on focus. Before each write the client checks current
native window IDs, slots and presentation, the compositor's `focused-window`,
and the workspace selector for a transfer. Each `ok:null` must be followed by
an observed compatible transition: same window pair, all other destination IDs
still ordered, and the source in the expected column or row. An unchanged view
may be read again for up to two seconds; an action is never replayed. There is a
128-step limit. These checks cannot lock the desktop between requests. A failed
sequence can leave a partial move: inspect the current layout before deciding
whether to invoke the command again. There is no automatic rollback.

## How the oracle answers

The [lookup](../app/zk/src/placement/lookup.rs) borrows the same WinState desktop
in either mode. In the daemon that desktop is already materialized by a single
`DesktopWatch`. Queries use only a current joined cut. Startup without both
baselines, rejected families, and source loss are errors, never cached success.
A later valid family can restore readiness; restart the daemon after terminal
source loss. A one-shot read samples workspaces then windows on a blocking worker.
Neither acquisition promises an atomic compositor revision.

[handle-off](file:///home/rektide/src/handle-off/README.md#raw-descriptor-transfer)
supplies descriptor transfer, not a ready-made JSON RPC. The
[adapter](../app/zk/src/placement/rpc.rs) sends a JSON datagram and one end of
a fresh connected Unix datagram pair via `SCM_RIGHTS`. The question names the
compositor socket's device/inode and the anchor. For example:

```json
{"version":1,"request":{"compositor":{"dev":1,"ino":1234},"anchor":{"title":{"title":"Build log","app_id":"editor"}}}}
```

The other end receives one JSON `{"version":1,"result":{"Ok":...}}` or `Err`
reply. It contains placement facts, not commands to execute. Each return socket
correlates exactly one question; client stdio stays local. Requests are bounded
to 8 KiB, responses to 128 KiB and client waits to three seconds. This is a
trusted same-user protocol. JSON needs only handle-off's `unix-rights` crate;
the archived `clid` stdio execution prototype and rkyv bundle transport are
not dependencies. Future queries can reuse the read-only endpoint.

The [upstream consumer account](file:///home/rektide/src/winstate/doc/consumer/zooming-kittens.md)
records what this tool actually takes from WinState and which changes would
make future consumers simpler.

## Verification

The [native fixture](../app/zk/tests/headless/umbriel_place.sh) drives ten real
test windows on two workspaces in an isolated Umbriel. Both lookup modes moved
the middle member of one stack below a middle anchor in another, reordered it
above a title/app-ID match, transferred it across workspaces, and retiled a
float above another anchor. It compares every window's native column and row.
Traffic attributed by process ID showed one windows/workspaces subscription
from the oracle and all native writes from `place`. Dry-run and already-placed
invocations issued no writes. The [scripted tests](../app/zk/tests/placement_cli.rs)
exercise missing baselines, source loss, malformed updates, changed focus,
and an action whose acknowledgement is lost.

The live desktop was used only for read-only previews: resident and one-shot
returned the same pair, direction and next step. The ZK build used sibling
checkouts in scratch with `umbriel-state`'s `kubeless-view-memory` pin aligned
to ZK's `0.42.0`; the current `../umbriel-rs` checkout pins `0.23.0`, which
blocks in-place Cargo resolution independently of placement. With compatible
siblings, run `cargo nextest run --workspace --all-features`; the native check
has its separate harness invocation at the top of the fixture.
