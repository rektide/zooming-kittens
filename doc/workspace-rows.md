---
type: Reference
title: Whole-workspace row reordering
description: One-shot Umbriel workspace moves, their limits, and the inline picker follow-up.
resource: /doc/workspace-rows.md
status: maintained
author: model:openai/gpt-6.2-sol
date: 2026-11-25
sources:
  - resource: "opencode://ses_deb35da12ffeo4lWcavGbO4DbN"
    title: Implement row reordering with signed distances, human ordinals, native ID selectors, and bottom clamping
  - resource: /app/zk/src/rows.rs
    title: Planner, workspace-only read and checked execution
  - resource: /app/zk/tests/headless/umbriel_rows.sh
    title: Isolated two-output native acceptance
  - resource: "agy://0289f6c5-d2d2-4000-87f2-2da0d5fbb8fe"
    title: "Document exact-ID-first u: selection across outputs and unambiguous id: spelling (R1)"
---

# Whole-workspace row reordering

`zk rows` is a one-shot tool for Umbriel. A row is a **workspace**, not a
window inside a column. Native workspace swaps keep the workspace ID and
its windows together; they do not move individual windows. A configured
layout rule keyed by position can still apply at the new position.

```sh
zk rows list
zk rows -n -2                         # focused workspace, two slots up
zk rows 4 5 -n 2 --dry-run             # fourth and fifth rows, two slots down
zk rows 3 -n 12 --dry-run             # move down up to 12 slots, stopping at the bottom
zk rows u:16 -n -2 --dry-run          # exact native ID, or :16 suffix on the preferred monitor
zk rows u:ws-1 -n 12 --dry-run        # exact colonless native ID, regardless of preferred monitor
zk rows id:DP-3:16 -n -2 --dry-run    # unambiguous exact native ID (no suffix fallback)
```

`move` is optional when you give row selectors, `-n`, or `--dry-run`.
Bare `zk rows` shows help; `--socket` alone does not select an action.
Use `zk rows list` to inspect the stacks, or `zk rows move` with no further
arguments to move the focused workspace down one slot.

Select a workspace using either field shown by `zk rows list`:

| Selector | Meaning |
| --- | --- |
| `4` | Fourth row (`index: 4`) on the preferred monitor, counting from 1. |
| `u:ws-1` / `u:DP-3:16` | Exact native `id` across all outputs (regardless of punctuation or preferred monitor). |
| `u:16` | Exact native `id` if present; otherwise native ID ending in `:16` on the preferred monitor. Conflicting exact-ID and suffix matches are rejected. |
| `id:<exact-id>` | Unambiguous exact native `id` across all outputs, independent of punctuation and never falling back to a suffix. |

Bare numbers now mean row positions, **not native ID suffixes**. The preferred
monitor is normally the one under the pointer and is chosen once at invocation.
If a suffix is ambiguous or there is no preferred monitor, use `u:<full-id>`.
With no selectors, `move` targets the active workspace on the preferred monitor.
`--socket PATH` overrides Umbriel socket discovery. The command needs the
`umbriel` Cargo feature; it doesn't start or contact `zk oracle`.

`-n` (`--count`) is a signed distance: negative moves up, positive moves down,
and omitting it moves down one slot. Zero is invalid. Moves stay within **each
workspace's own output** and preserve the relative order of selected and
unselected rows. Order of selectors on the command line does not matter.

- **Down:** Move each selected workspace up to the requested distance. If
  the count overshoots, selected rows pack against the bottom in their current
  order. For example, moving `A` and `C` down 12 in `[A B C D]` yields
  `[B D A C]`. An unnamed, unoccupied final row stays at the end: Umbriel
  reserves that row in dynamic stacks, and the workspace reply does not
  distinguish it from an empty numbered row in a fixed stack. Reordering does
  not create a workspace or transfer its windows.
- **Up:** If any selected workspace would cross its output's top, none move.

The command reports JSON:

- `list`: array of rows, ordered by output and one-based display index.
- `preview` or `moved`: one entry per workspace that changes position, with its full `id`,
  `output`, starting `from`, and final `to` indices.
- `boundary`: zero writes because the move is blocked at the top or no selected
  row can move down, with an `id` and `output` at the boundary.

Dry-run sends no action and doesn't change focus. It previews order, not the
compositor's ability to apply the swap: for example, Umbriel can decline a move
up across a reserved leading empty workspace.

## Focus and verification

Stock `workspace-move-up/down` acts on the focused workspace. For each inactive
target, the client switches to its current index on its output, then rechecks
the complete order and focused ID before requesting the first swap. Each row
advances via adjacent swaps; the leading row moves its full distance before
the next row moves. On success the last moved row normally stays focused;
focus is not restored. Switching to a different output can move the pointer there.

Each acknowledgment is followed by a fresh workspace-only read. The client
requires the exact adjacent swap in the complete output order before continuing.
The read and write are separate requests, so another desktop action can race
them; a multi-selection isn't atomic. A lost reply, refused swap, changed order,
or interrupted focus stops the remaining swaps. Errors report how many swaps
were verified; there is no retry or rollback. Run `zk rows list` again before
deciding what to do next.

## Inline picker follow-up

The planned TUI stays inline (no alternate screen): Space toggles the row under
the cursor, Enter locks in the selection, and each Up/Down in move mode requests
one step for that selection. The current CLI separates planning from action
execution. The picker should retain IDs, not indices, and
only advance from observed state. A focus switch can hide the terminal hosting
the picker, so don't make stock switch-and-move the silent interactive default.
See the [WinState consumer account](file:///home/rektide/src/winstate/doc/consumer/zooming-kittens.md#workspace-row-reordering)
for the needed observation and native action capabilities.

## Verification

[Scripted peer tests](../app/zk/tests/rows_cli.rs) exercise ordering, preview and
boundary non-mutation, and stopping the sequence on changes or lost replies.
The [headless test](../app/zk/tests/headless/umbriel_rows.sh) passed on isolated
stock Umbriel with two outputs, checking IDs, exact workspace order and focus,
and unchanged tiled and floating membership. No moves were tested against the
running desktop.
