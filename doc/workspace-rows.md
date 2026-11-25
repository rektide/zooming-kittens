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
    title: Implement one-shot row reordering and verify whole-workspace swaps in isolated Umbriel
  - resource: /app/zk/src/rows.rs
    title: Planner, workspace-only read and checked execution
  - resource: /app/zk/tests/headless/umbriel_rows.sh
    title: Isolated two-output native acceptance
---

# Whole-workspace row reordering

`zk rows` is a one-shot tool for Umbriel. A row is a **workspace**, not a
window inside a column. Native workspace swaps keep the workspace ID and
its windows together; they do not move individual windows. A configured
layout rule keyed by position can still apply at the new position.

```sh
zk rows list
zk rows up
zk rows down DP-3:4 DP-3:5 --dry-run
zk rows down DP-3:4 DP-3:5
```

Use exact IDs from `list` (the example IDs are illustrative), not names or
display indices. With no IDs, `up` and `down` target Umbriel's focused workspace
(the active workspace on the cursor-preferred output). `--socket PATH` overrides
Umbriel socket discovery. The command needs the `umbriel` Cargo feature; it
doesn't start or contact `zk oracle`.

Each selected workspace moves one position on **its own output**, preserving
the relative order of selected rows and of their unselected neighbors. For
example, moving `B` and `C` up in `[A B C D]` yields `[B C A D]`. Order of IDs
on the command line does not matter. If any selected row is already at its
output's edge in that direction, **none** move. The command reports JSON:

- `list`: array of rows, ordered by output and one-based display index.
- `preview` or `moved`: ordered `moves` with `id`, `output`, `from`, and `to`.
- `boundary`: zero writes, with the blocking `id` and `output`.

Dry-run sends no action and doesn't change focus. It previews order, not the
compositor's ability to apply the swap: Umbriel can decline a move across a
reserved dynamic empty workspace even when it appears as an adjacent row.

## Focus and verification

Stock `workspace-move-up/down` acts on the focused workspace. For each inactive
target, the client switches to its current index on its output, then rechecks
the complete order and focused ID before requesting the swap. On success the
last moved row normally stays focused; focus is not restored. Switching to a
different output can move the pointer there.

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
one step for that selection. The current CLI already separates the one-step
planner from action execution. The picker should retain IDs, not indices, and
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
