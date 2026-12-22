---
type: Review
title: "Zooming Kittens on Winstate: Phase 1 review and Phase 2 failure cases"
description: "Review of the rows, placement, resident lookup and conditional sizing migration, including headless Umbriel results and controlled counterexamples for the shared stock source."
resource: /design/oracle/phase1-review0.gpt63a.md
status: assessment
author: model:openai/gpt-6.3-astra
date: 2026-12-22
sources:
  - resource: "opencode://ses_d60e56530ffeQj6QarrPXGH7ch"
    title: Reviewed pinned source, ran isolated native checks and reproduced placement, conditional history, stock admission and terminal-state failures
  - resource: /doc/placement.md
    title: Required destination evidence and observed step verification
  - resource: /doc/workspace-rows.md
    title: Workspace selectors, output-local order and verification
  - resource: /app/zk/src/runner/README.md
    title: History, admission and exact conditional restoration contract
  - resource: /design/oracle/architecture0.ast62h.md
    title: Prior design for source-side admission and independent readers
  - resource: file:///home/rektide/src/winstate/design/architecture/handoff0.g4n.md
    title: Unified M3 integration goals and native verification questions
  - resource: file:///home/rektide/src/winstate/interface/query/src/zk.rs
    title: Placement evidence, step planning and workspace order on a pinned view
  - resource: file:///home/rektide/src/winstate/backend/umbriel/src/reactive.rs
    title: Driver, family rejection, source lifecycle and refresh
  - resource: file:///home/rektide/src/umbriel-working/docs/user/layout-control.md
    title: Native weight acceptance and restoration contract compared with the executable
---

# Zooming Kittens on Winstate: Phase 1 review

**Keep the migration. Fix placement verification and conditional history before treating it as the reference for other ports. Hold the new stock writer behind its experimental selection.** The strongest positive result is a real conditional Longcat run: the migrated reader drove emphasis, a focus switch and exact restoration of native weights. The strongest counterexample is a real stock action sent to a scripted peer *after Winstate had already installed the removal of its required neighbor*.

The [architectural assessment and road forward](winstate-road0.gpt63a.md) explains how I would change the division of work. Phase 2 landed during review. I repeated the targeted probes against its committed code.

## What I reviewed and ran

| Boundary | Revision or executable | Evidence |
|---|---|---|
| Phase 1 | ZK `c3c71719` → `856d1d37004581b3e796c5d5e66c865d04e3f4f7`; Winstate `ead0fcc6130efabf52799216a35ee55c67386864` | Archived both trees independently of ongoing edits. Built and ran the all-feature ZK workspace and its `zk` binary. |
| Phase 2 | ZK `53666e151794e1ea7c7de195f3b5a6fc91530ce4`; Winstate `bf8adb6c75ba66c65f19d0514b3f0bc832aaf86a` | Separate archives. Rechecked the stock attachment, actuator and lifecycle probes from working snapshot `132e8ca3` against the committed sources. Also ran the direct conditional edit test and its adversarial variant. Targeted review only. |
| Sibling path dependencies | `umbriel-rs` `f8691eaa`, `leptos-reactive-mt` `fc7ed0d4`, `kubeless` `75e4dee2`, `handle-off` `1b3cdd4b` | Local sibling checkouts, Git HEAD coordinates. `Cargo.lock` does not pin their source. |
| Compositor | `~/src/umbriel-working/build-debug/umbriel`, SHA-256 `2dd6e96304b93eb85ef89f17a8f3cdc9c584dec7358feb0581ad9ba468c8b356` | Fresh headless instances with private sockets. Source inspected at `7b172e06`; binary behavior takes precedence where documentation differs. I did not establish exact binary-to-source provenance. |

**Baseline checks:** `cargo nextest run --locked --offline --workspace --all-features` ran **305 passed, 2 skipped**; `cargo clippy --locked --offline --workspace --all-features --all-targets -- -D warnings` passed. `cargo fmt --check -p zooming-kittens -p zk-umbriel` reported differences in changed and unrelated files. The custom probes below are additional experiments, outside that count. Native checks used the archived binary, the sibling `tests/harness/check.sh`, and disk-backed temporary directories. These results concern isolated instances, not the installed desktop.

| Path | What actually passed | Limit |
|---|---|---|
| [Place and oracle](../../app/zk/tests/headless/umbriel_place.sh) | Unmodified fixture. Both modes moved above/below, across columns and workspaces, and retiled a float. The oracle sent exactly one `subscribe` for Windows + Workspaces. One-shot dry-run read Workspaces then Windows. | Ordinary, complete native rows. See P1 below for a counterexample. |
| [Conditional Longcat](../../app/zk/tests/headless/umbriel_longcat.sh) | Title bars, nonzero top/bottom gaps, committed emphasis, focus switch, three group commands including raw-weight restore; a separate same-pixel edit led to `Lost` and no restore. | The original fixture failed in setup: `unknown command: msg`. I changed only scratch setup to call `umbriel msg` with separate arguments. See C1 for a different ordering of the same kind of edit. |
| [Rows](../../app/zk/tests/headless/umbriel_rows.sh) | Listing, both directions, multi-selection, order, tiled/floating membership and clamping before the dynamic empty row. | Required current fixture syntax and, for the final move, first focusing the destination output. **The unfocused-output case failed**, R1 below. |

Phase 1 added [a valuable regression](../../desktop/umbriel/tests/layout.rs) for bit-exact `1/11` weights and a cramped column beside an eligible one. It did not add equivalently discriminating CLI tests for the new read semantics. Passing a known good strip and refusing to certify a bad strip are separate checks.

## Phase 1 findings

### P1 · Placement can report success from incomplete evidence

**High impact, reproduced. Migration regression.** [The placement contract](../../doc/placement.md#what-moves) excludes incomplete destination strips and requires every other destination ID to remain ordered. The previous [inventory implementation](file:///home/rektide/src/winstate/interface/core/src/inventory/model.rs) (`scrolling`, lines 390–395) refused an unlocated tiled member. The new [strip](file:///home/rektide/src/winstate/layout/scrolling/src/types.rs) preserves `unlocated_tiled`, `tab_hidden` and `floats` separately. Its `is_dense()` already checks the first of these. [The placement query](file:///home/rektide/src/winstate/interface/query/src/zk.rs) (908–988, 1045–1171) checks only the columns it enumerates.

I ran the Phase 1 CLI with a private socket modeled on [the CLI peers](../../app/zk/tests/placement_cli.rs). Start with `[A] [S]`, S active. Pass the native prechecks, acknowledge `window-consume-left`, then reply to the one-shot follow-up:

| Windows after the acknowledgement | Actual result |
|---|---|
| `[A,S]` | `placed`, 1 action — correct |
| `[A,S]` **plus U**, a nonfloating window in that workspace with `column = row = -1` | **`placed`, 1 action** — U vanished from the comparison |

[Native confirmation](../../app/zk/src/placement/native.rs) would block that incomplete census *before* a write. [After the write](../../app/zk/src/placement/mod.rs) the loop accepts the reduced witness and exits. There is no further native check on that success path. The same query powers the daemon.

Two related probes explain why this is a boundary problem:

- With `layout` omitted on the workspace, the same-workspace CLI **sent** `window-consume-left` and reported `placed`. [The decoder](file:///home/rektide/src/winstate/backend/umbriel/src/model/decode.rs) (Phase 1 lines 794, 1247) builds a strip with `mode_name: None` from slots alone. A display may find that useful. It does not establish the command's required mode.
- With S both floating and reporting a positive slot, preview offered `tile`. The decoder (651–674) buckets floats before considering their slots. The query's `ContradictedFloatingWithSlot` check cannot recover the discarded evidence. The native operand check is stricter. A tab-hidden extra member also escaped the preview's column loop.

**Repair:** preserve the stock slot pair or a typed contradiction at decode. Require positive scrolling evidence for this operation, `is_dense()`, no hidden tab members, and the existing signed physical-order and presentation checks on the destination. Keep legitimate unrelated floats. Use the same checked witness for preview, admission and verification. Add the post-ack case in both acquisition modes: acknowledge once, report “not verified”, send no tail. Do not reject the whole desktop for one unsuitable workspace.

**A separate policy choice:** [the bridge](../../app/zk/src/placement/lookup.rs) (120–165) drops workspace lives, join strength and attestation times. The library defaults `require_proven` to false. This is useful for independent one-shot reads. In the resident, distinguish a first, weakly joined baseline from a workspace that retired and reappeared while a move was pending. Require continuity of the destination life across steps. Simply turning on strict joins everywhere can strand a quiet Windows-first startup until another Windows frame arrives.

### C1 · A queued external edit can be forgotten before restoration

**High impact, reproduced in the Phase 1 runner; inherited behavior.** The [runner contract](../../app/zk/src/runner/README.md#explicit-conditional-umbriel-native-authority) says a same-pixel weight edit revokes authority. [The unit test](../../app/zk/src/runner/umbriel_tests.rs) calls `Control::evaluate` on that edit. [The real runner](../../app/zk/src/runner/mod.rs) (Phase 1 lines 173–211, 251–278, 298–319) drains continuous updates into `processed` and checks discontinuities, then evaluates the last capture. [Basis comparison](../../app/zk/src/runner/control.rs) (175–210) happens in `evaluate`.

I drove `runner::drive` with the existing `capture()` and `changed()` fixtures, a mock group executor and a real `Publisher`. After the first `Settled` diagnostic, synchronously publish the following continuous updates, then signal stop. Only the basis bytes change; the pictures are identical.

| Queue after accepted A settled | Executor calls |
|---|---|
| External B | `emphasize` |
| External B, then A again | **`emphasize`, `restore`** |

The mock rejected the second request intentionally; the finding is that it was attempted. This is stronger evidence than the familiar native ABA limitation: **both transitions were delivered locally**. A server comparing only its present state cannot repair a client that discarded them.

**The Phase 2 direct path has the same defect.** In [its existing same-pixel test](../../app/zk/src/runner/winstate_conditional.rs) (1460–1564), leave the one-bit external weight change in place. Publish the old settled state immediately afterwards, under the same decoder lock, before yielding:

```rust
publish_state(&collector_bg, &mut dec, source, &external_same_pixel);
publish_state(&collector_bg, &mut dec, source, &settled); // add this
```

I also made the mock reject and log any second transmission, to avoid spawning further mock observations. The control passed; the extra line failed the existing assertion, **2 calls instead of 1**. Call two had `expected_active=None` and requested the original `[1/11, 10/11]` weights. Replacing `DesktopCapture` with `FollowReader` did not change what the controller remembered.

**Repair:** fold authority-relevant evidence on every ordered update; coalesce the solve. After settlement, latch a conflicting basis or member loss until explicit reacquisition. While awaiting a receipt, retain enough evidence to distinguish the prior basis, the proposed/accepted one and a third-party excursion, in either reply order. A late success can settle a transmission record without reviving authority. Run the pair above through both runner paths and across the eight-item drain boundary. A duplicate A alone must not revoke anything.

### R1 · The current compositor's exact workspace IDs cannot select another output

**Medium impact, reproduced compatibility failure.** The [selector parser](../../app/zk/src/rows.rs) (66–89) assumes a full ID contains `:`. [Winstate's suffix search](file:///home/rektide/src/winstate/interface/query/src/zk.rs) (1397–1413) is output-local. [Umbriel now generates](file:///home/rektide/src/umbriel-working/src/server/server_outputs.cpp) `ws-1`, `ws-2`, … session-wide. With HEADLESS-1 preferred, `list` showed `ws-1` on HEADLESS-2; `zk rows u:ws-1 -n 12 --dry-run` exited 1, “unknown Umbriel workspace ID suffix … on HEADLESS-1”. Focusing HEADLESS-2 first made that same selector and move work.

This assumption predates Phase 1 and is now shared across repositories. Give exact IDs an unambiguous spelling independent of punctuation. For `u:` prefer a unique exact ID across the catalog, keep the old suffix shortcut when no exact ID exists, and refuse a conflicting interpretation rather than silently selecting a different row. Retain the actual output and index for dispatch. Fix the fixture's setup (`workspace-switch --index N --output O`, or a global name alone) and remove its `rsplit(':',1)[1]` assumption. Assert selection from the *other* output.

### C2 · The wire's restoration domain is narrower than documented

**Conditional impact, reproduced producer discrepancy.** [Umbriel's contract](file:///home/rektide/src/umbriel-working/docs/user/layout-control.md) allows positive raw weights below `0.05` for restoration. On the headless binary, substituting one weight in an otherwise current request, without a pixel predicate, rejected `0.049` as `invalid weights` and accepted `0.05`. [The setter](file:///home/rektide/src/umbriel-working/src/layout/scrolling.cpp) (1572–1597) enforces that floor. I did **not** establish a naturally occurring subfloor baseline on this build.

Resolve the producer guarantee, then test a real round trip. Until then distinguish “observed exactly” from “can give it back”; withhold a restore-dependent emphasis if the saved weights cannot be submitted. Clamping would change the state that Longcat promised to restore.

### C3 · The conditional adapter hides capability and refusal information

**Medium impact, source review.** [Phase 1 `subscribe_layout`](../../desktop/umbriel/src/source.rs) (197–219) accepts `Options` but forwards only the semantic observer capacity, dropping `options.native`. [Winstate's subscription](file:///home/rektide/src/winstate/backend/umbriel/src/reactive.rs) fixes its own limits and `Reconnect::Never`. Ending an Episode at loss is right. Silently ignoring caller-supplied transport budgets makes the API misleading. Expose supported options or reject incompatible ones.

[`project_from_cut`](../../desktop/umbriel/src/layout.rs) skips every `allocation_from_winstate` error as though it meant “cramped”. This drops the members too. A focused but ineligible member can be diagnosed as absent. Preserve column-local refusal reasons, keep observation separate from eligibility, and propagate unexpected conversion failures. [The roadmap](winstate-road0.gpt63a.md) shows how to remove the synthetic desktop currently built to validate a single receipt.

## Phase 2 and Winstate: three tests to keep

These are reproducible failure cases on **`53666e1` + `bf8adb6c`**, separate from the Phase 1 diff. I extended scratch copies of [the edge tests](../../desktop/umbriel/tests/edge.rs), using their real `initial`, `probes`, `request` and Unix peer helpers.

### S1 · The stock adapter can admit a stale edge

**Block executing cutover; high confidence.** Run the driver and the attached projection on separately driven current-thread Tokio runtimes. Feed `upper, lower` in one eligible column; install all three families, let the projection catch up, save `request(&capture, -0.1)` and complete both real qualification probes. Stop scheduling just the projector. Install Windows containing only `upper` via `driver.step()`. Now call the verified actuator with the saved request.

```text
Winstate head #5: 1 window; projection: 2 windows
peer received {"cmd":"action","action":"window-modify-height-down","delta":-0.1,"window":"upper"}
scripted reply: ok:null → Handled
```

[Attachment](../../desktop/umbriel/src/winstate_stock.rs) (400–445 at the pin) ignores `_collector`; [the actuator](../../desktop/umbriel/src/edge.rs) (188–216) checks the projector's watch twice. Both checks can pass on old state. The peer proves transmission, not what a real compositor would resize. No compositor race was required. Bind the request to a source-issued admission token; reject it in the existing `request_if` callback if the owner has advanced or died. The failing schedule must produce **zero action bytes**, including if the invalidation occurs during connect.

### S2 · A controller joining a running source can wait indefinitely

**High impact for shared hosting, reproduced.** Attach a second reader at the ready three-family cut. [The bridge](../../desktop/umbriel/src/winstate_stock.rs) discards `FollowItem::Initial` and starts with empty native positions. It yielded no update while quiet. After the next Windows frame its stamps were `4 / None / None`; it was still not ready. [`DesktopCapture::is_ready`](../../desktop/model/src/lib.rs) correctly requires all three stamps. Starting both tasks before the first native frame conceals this.

Include the per-family native watermarks **with the pinned initial publication**, process it once, then consume successors. Sampling the latest refresh handle separately can pair future positions with an older cut. Exercise quiet late attach, one-family change, reattach after replacement, and no synthetic sticky-column action at baseline.

### W1 · Termination can leave two answers to “is this current?”

**High impact for library hosts, reproduced at Winstate `bf8adb6c`.** Retain a collector clone and follower after the initial three families. Dropping the [driver](file:///home/rektide/src/winstate/backend/umbriel/src/reactive.rs) invalidated its refresh state but left `cut()` current and the follower waiting. Then call `collector.terminate_with_loss(Disconnected)` and register a fresh follower:

```text
cut():             seq 4, Windows current = false
late Initial:      seq 4, Windows current = true
next ordered item: SourceLost { at: 4, ... }
```

[Termination](file:///home/rektide/src/winstate/reactive/src/collector.rs) (538–583) replaces latest and signal state; the [history hub](file:///home/rektide/src/winstate/reactive/src/follow.rs) (171–177, 305–322, 405–421, 517–528) retains its last good head and returns it before the end marker. Existing cursors should drain legitimate prior receipts. A **new** registration after loss should receive terminal state immediately or a marked stale baseline. Ensure cancellation/drop also revokes live authority even with retained readers. Compare owner liveness as well as sequence: the two cuts above have the same number. Ordinary `step()` processing a socket `Gap` and explicit `driver.close()` are distinct paths.

## What I would merge first

Fix **P1** at the query boundary and **C1** in one shared history reducer. Refresh both native fixtures and fix **R1** alongside them. Treat **S1**, **S2** and **W1** as acceptance tests for the resident interface before enabling the new stock path by default. Keep the native success cases: refusing everything would pass several negative tests and make a terrible window manager.
