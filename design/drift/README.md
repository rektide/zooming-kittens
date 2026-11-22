---
type: Design
title: Rehearsing reversible column drift
description: Editable rule experiment, live Umbriel observations and the execution contract for unattended column moves.
resource: design/drift/README.md
status: exploratory
generated: {at: 2026-11-22, by: 'model:openai/gpt-6.2-astra'}
sources:
  - resource: opencode://ses_dfb66203effeGsuZgNTQvH1lIw
    title: Checked live IPC and activity records; operator selected warned focus-relative moves, recoverable layout and an exploratory epic.
  - resource: ../activity/journald-survey0.gpt6a.md
    title: Replay limits and ownership of activity history
---

# Rehearsing reversible column drift

**Try a batch and its undo before giving it the keyboard.** The prototype models a whole column as its ordered window IDs. It can read one real output, display a cancellable countdown, and produce before/after maps and a move list. All moves and undo operations in this experiment happen on copies of those maps.

```sh
cd design/drift
umask 077                         # live maps can contain private titles
work=$(mktemp -d -p "${XDG_RUNTIME_DIR:?}")
/usr/bin/python3 rehearse.py --countdown > "$work/batch.json"
jq '.moves, .after.workspaces' "$work/batch.json"
jq '.after' "$work/batch.json" > "$work/current.json"
# Try inserting a column or removing a neighbor in current.json before undo.
python3 rehearse.py --undo "$work/batch.json" --desktop "$work/current.json" | jq .workspaces
```

Python 3.11+; the optional overlay needs GTK3, PyGObject and GtkLayerShell on Wayland. It requests no keyboard focus. Omit `--countdown` for plain JSON. The fixture sends `paper` down to `later`; `notes`+`shell` stay together at the right beside `news`. The focused editor, the Meeting column, and the manually parked workspace are not selected. A second pass on `current.json` has no moves.

For a live preview, substitute `python3 capture.py DP-3 > "$work/map.json"` (pick your output from `umbriel workspaces`) and `python3 rehearse.py --desktop "$work/map.json"`. The adapter uses `layout-state --json`, `windows --json`, `workspaces --json` and `umbriel-activity dump`; queries are separate, not atomic. The logger was active with a fresh accepted-focus record after its rebuild. No history is reconstructed for its earlier outage.

## Rules and the meaning of eight hours

Edit [rules.toml](rules.toml), or pass `--rules FILE`. In declaration order, the first eligible rule owns a column. **Every member** must be idle long enough, match an include regex (empty includes all) and match no exclude regex. Patterns search app ID and title separately. The focused column and unknown ages are ineligible. A right rule partitions the workspace into ordinary columns and a right suffix, preserving order within each; left is the mirror. Settled columns are not rotated to the end again.

Up/down rules land at a 1-based workspace tier, on the same output, only from the specified direction. Several thresholds can express 8h → right, 2d → workspace 2, 1w → workspace 3 (oldest threshold first). Stops clamp before the reserved bottom workspaces or the earliest explicitly protected workspace ID. Nothing at or beyond the barrier is a source either. Use the ID for an explicit parking workspace on desktops that append empty workspaces dynamically. Revisit tier selection on workspace reorder before enabling a real runner.

Activity here means **stable accepted focus**, not typing, visibility, or every fleeting visit. Starting an eight-hour focus session is not eight hours of inactivity. The live adapter starts counting a window only when the next accepted identity supersedes it. It measures to the latest retained event in that continuous run/epoch, so a quiet journal may undercount. Unseen windows, a producer restart, a gap or sequence discontinuity lose eligibility. The live experiment assumes the activity service and shell observe the same Umbriel session. A production resident can watch focus departures and creation continuously; a cron pass needs retained continuity or a trusted checkpoint, not “not found ⇒ old”.

## From rehearsal to a live runner

`zk-inactive-window-drift` is the P3 epic. Its policy, undo, and runner children separate three contracts:

1. **Observe and plan.** Normalize ordered output/workspace/column/row IDs, focused output/workspace/window and known ages. The planner consumes maps, independent of IPC. A future niri adapter must report which facts and whole-column operations it supports. Both a resident timer and `run-once` under cron or a systemd user timer use this same planner. A scheduled job needs the graphical user's session environment and journal access; serialize passes per compositor instance. An empty plan needs no countdown.
2. **Remember before acting.** Write a private, versioned batch journal with compositor instance, original focus and workspace per output, whole desktop native map (including floats and unsupported workspaces), plan, and each stack's left and right neighbors plus ordinal. Flush before the first focus command. Record intent and observed result per step and the final map. On interruption compare the last before/expected/actual maps; don't blindly replay. The fixture receipt demonstrates anchors and simulated results; it is not a crash-safe live journal.
3. **Warn, act, restore.** Show the countdown (default three seconds); cancel or loss of overlay means no batch. At expiry re-read focus, topology, workspace order and eligibility. If they changed, discard the plan. On installed Umbriel, `window-focus ID` then `column-move-*` targets the *current* column. Recheck exact focus and stack before each command, read back the result, stop on mismatch or user input, and restore original workspace/focus unless the user took over. Verification narrows but cannot eliminate the race between requests. Don't count the runner's temporary focus as user activity. A later explicit-target move can replace this adapter without changing the rules.

**Undo is a new plan, not restoring a screenshot.** Process completed moves backwards; place the intact stack on its original workspace after its surviving left neighbor, otherwise before the right, otherwise at its clamped ordinal. Preserve unrelated windows and manual focus. The rehearsal refuses a missing or split target and returns no partial map. A live solver should additionally flag contradictory anchors, deliberate later moves, and workspace/instance loss; show exact, approximate and skipped restorations. Suppress immediate re-drift after undo until renewed activity or explicit release. Keep an optional LLM as a *proposal* source for ambiguous maps: use redacted IDs, then check its proposed moves against the same bounds and preview/undo contract. No model needed for the usual case.

Run `python3 -B -m unittest discover` here to check stable end zones, undo across interleavings, workspace protection and history gaps. See the [layout home](../../layout/README.md) for Longcat's separate height policy.
