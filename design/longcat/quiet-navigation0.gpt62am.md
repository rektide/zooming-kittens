---
type: ArchitectureProposal
title: Let focus travel without moving the tiled layout
description: Independent proposal for a floating-window hold and within-column focus sizing; scope and defaults await product selection.
resource: design/longcat/quiet-navigation0.gpt62am.md
status: draft
generated: { at: 2026-11-25, by: 'model:openai/gpt-6.2-astra#medium' }
sources:
  - resource: opencode://ses_deb9054afffem3vVnYEVL5p2IF
    title: Inspect actual control routes and propose transition semantics and acceptance boundaries
  - resource: ../../app/zk/src/runner/README.md
    title: Stock attempt, manual guidance, Episode and shutdown contracts
  - resource: ../../layout/longcat/src/feedback/mod.rs
    title: Current group selection, learning and attempt retirement
  - resource: ../../desktop/umbriel/src/layout.rs
    title: Evidence limit of conditional layout-state projection
---

# Quiet navigation

**Leave the column at its achieved sizes.** Crossing from A2 to B1 should need no restore of A and no emphasis of B. A subsequent B1 → B2 may emphasize B2 using the existing solver. There is no need to serialize pixels, reapply remembered sizes on entry, change widths, or intercept key bindings. Actual seat focus and permission to change layout become separate facts.

## Two decisions for the user

- Floating guard: opt-out suggests enabled by default. Does “there is a floating window” mean **any on the active workspace**, only the focused window, or any anywhere? Recommend the active workspace as a literal but bounded interpretation; a float remaining on another workspace need not freeze this one. A focused-only interpretation has materially different behavior when a dialog stays open in the background. Hidden scratchpads, overlays and unreported surfaces do not prove a floating window. Workspace membership is not proof of actual visibility/occlusion.
- Column mode: “off by default” and “also on by default” cannot both choose its default. Expose explicit `follow-focus` and `within-column`; recommend keeping `follow-focus` for installations without a choice **if** “also on” describes the floating guard. Neither default attribution is a decision here. For the matrix below, “up/down” means focus changing between distinct rows in a reported vertical stack, by any means (including clicks and nonadjacent jumps). Confirm whether rotated horizontal stacks should follow their secondary axis too; propose hold there until selected.

## Observable contract (proposal)

| Input, after earlier events have been processed | Follow-focus | Within-column |
|---|---|---|
| First reliable tile after start, new epoch, workspace change or interrupted focus | Existing emphasis if eligible | Arm current row; zero sends |
| A1 → A2 in same unchanged vertical column | Emphasize A2 | Emphasize A2 in A only |
| A2 → B1 or back to A1 | Existing prior neutral restore / new emphasis as applicable | Arm destination; zero sends to either, even on first visit |
| Unchanged focus, timer or duplicate | Existing reconciliation | Only progress an already-authorized finite attempt; no fresh goal from an idle column |
| Known no focus or focus outside supported tiles | Existing outside/neutral semantics | Disarm; leave all columns as seen |
| Guard enabled and matching float present | Hold all automatic sizing, including neutral restore | Same; float wins over row transition |
| Last matching float leaves | Reevaluate latest true focus and live geometry once quiet | Arm current tile; no catch-up for navigation during hold |
| Guard opted out | Existing floating-focus/outside behavior | Ordinary within-column rules; a float interrupts row continuity |
| SIGINT/limit | Existing bounded conditional restoration when permitted; while held, drain only | Recommend leave achieved sizes and drain; confirm whether explicit exit should restore instead |

“Zero sends” counts new native resize submissions, not an already submitted command's later visible effect. An auth change discards an unsent tail, not its receipt. A second float leaving cannot release a hold if the first remains. With guard off and mode `follow-focus`, all existing accepted behavior is the regression oracle.

## Ownership and integration

1. **Adapter supplies facts.** Use the current full `DesktopCapture.windows` and seat/workspace state before filtering eligible groups. [Niri's reducer](../../desktop/niri/src/reducer.rs) projects `is_floating`; [stock Umbriel](../../desktop/umbriel/src/reducer.rs) projects scratchpad first, then the reported floating bit. Don't infer floating from a missing group, unknown placement, negative row, or unsupported active ID. Evaluate `present / absent / unknown` in selected scope on *each history item*, including window open, close, retile, float, move and workspace switch without focus change. Proving absence needs a current complete census for that predicate. Unknown prevents new writes; preserve loss/reconnect handling. Explicit no-focus is distinct from unknown. The [conditional Umbriel projector](../../desktop/umbriel/src/layout.rs) only publishes supported columns as tiled and may carry an active ID outside that projection: it cannot prove absence. Require authoritative same-basis float evidence for full support; meanwhile clearly reject unsupported enabled configuration on that route (or report unavailable and inhibit), never silently run unguarded or join two unrelated latest snapshots as one conditional basis.
2. **Pure navigation reducer in `layout/longcat`.** Inputs are policy, placement evidence and the current qualified focused group/member (or outside/unknown). Emit an explicit disposition: existing policy, hold(reason), or authorize one row-transition goal for group/member and transition generation. Raw focus remains available for plan validation. Retain the last reliable row cursor and the single current permission through quiet acquisition, timers and receipt drain. Revoke on interruption, context/topology replacement or a superseding focus transition. Repeated captures don't issue new generations. Backend-specific attempt managers still own convergence, limits and evidence. Neither fabricating blur/focus nor skipping observation during hold is sufficient.
3. **Column identity is scoped and volatile.** Use source including epoch, workspace, physical secondary axis, reported group position and exact ordered native member IDs. [GroupKey](../../layout/longcat/src/lib.rs) explicitly warns against ordinal identity. Start conservatively: renumber, reorder, split/merge, close/reopen, move workspace, change presentation/context or lose continuity ⇒ invalidate that cursor/permission; rearm from fresh evidence. No heuristic transfer, disk state or new unbounded cache. The compositor holds achieved geometry. Existing stock per-window preferences remain separate; no column geometry vector is authoritative. If semantics later require restoring a column across renumber/restart, that is a different identity/persistence contract.
4. **Stock Feedback:** [reconsider and goal_inputs](../../layout/longcat/src/feedback/mod.rs) currently scan all groups, prioritizing neutralization of previous emphasis. Filter *which goals may start or continue* before that loop and at admission, not just which member is `active`. Hold is distinct from `active=None` (which solves neutral). Preserve census, history, current-provenance command classification and manual-edit quietness; external quiet edits can still update preferences against the actual emphasized reference, but cannot trigger an idle write. Do not teach from a late own commit, reinterpret a partial held vector as user guidance, or try to finish that vector on return. Where attribution is lost, reacquire a quiet reference without inventing a preference. Separate last achieved emphasis/reference from the newly armed cursor. In [stock runner](../../app/zk/src/runner/stock.rs), check policy generation and existing fresh history/version immediately before each send. Park held work with no drive/retry timers; retain required receipt/quiet/loss/deadline work. Diagnostics should include mode, effective guard scope/status, hold or transition reason, and target group; dry-run reports exactly that decision.
5. **Episode routes:** [Control::evaluate and request](../../app/zk/src/runner/control.rs) acquire the focused slot and decide for retained slots, including blur restores. Supply disposition beside raw observations; advance evidence, deadlines, context/basis checks during holds, separate maintenance from fresh plan creation, gate every sequential tail/group request. Do not simulate holds by rewriting plan focus or by marking commands unsent after submission. Niri retains pixel-baseline conflicts and conditional Umbriel exact-basis ownership. Neither learns manual resizes. Stage stock first if needed; report per-feature backend capability explicitly before making any setting default across routes.
6. **One configuration owner.** `LongcatConfig` in [config.rs](../../app/zk/src/config.rs) owns resolved defaults. Two independent fields (`floating_guard` with an explicit off value and the selected scope; `focus_sizing` enum). Only implement the requested scope after clarification. [LongcatCommand::compose](../../app/zk/src/commands/longcat.rs) overlays optional values: explicit CLI > `ZK_LONGCAT__…` > `[longcat]` > defaults. [Generated service arguments](../../app/zk/src/commands/systemd.rs) round-trip **explicit** overrides including off; omissions continue to inherit. Document in `config.example.toml` and the runner contract. Keep thresholds, solver and Kitty independent.

## Acceptance seams

- Table-drive transition traces in `layout/longcat/tests/{feedback,episodes}.rs`: A1→A2→B1→A1 (one authorized A2 transition), then A2 again (second eligible transition); click/jump equivalents; no first-focus sizing. Count native work, not just final sizes: a restore followed by identical re-emphasis fails. Compare held geometry after quiet and after timer expiry. Exercise both explicit modes × both guard values.
- Reducer/adapter fixtures: two unfocused floats on this and another workspace, close in either order, focus staying tiled, tile↔float, unknown/incomplete family, scratchpad, unsupported conditional active ID; ordinal reuse and fresh-epoch reused IDs. Confirm behavior for the chosen scope and axis.
- Scripted peers in `app/zk/src/runner/{stock_tests,tests,umbriel_tests}.rs`: insert a float then remove it **between** admission turns, introduce a hold after first send with delayed receipt/commit, assert zero tail and no replay from stale authorization. Include manual drag during hold, quiet resume, reconnect, silent timer, dry-run, and held shutdown; compare default-free legacy behavior and learned preferences after returning. CLI and generated-unit tests cover explicit off and omitted values.
- Extend isolated ordinary Umbriel headless coverage: two columns with distinguishable achieved row sizes and a real float; assert no resize submissions or achieved tiled changes on cross-column travel, and an actual committed size change only in the destination on the next qualifying row transition. Exercise real input-independent focus changes and compare opt-out. The supported route/axis and granted defaults must be explicit in the delivery receipt.
