---
type: ArchitectureAssessment
title: "What Zooming Kittens should ask of Winstate"
description: "A proposed boundary for the Winstate remake, a smaller controller architecture for ZK, alternatives, and a landing sequence grounded in the Phase 1 integration."
resource: /design/oracle/winstate-road0.gpt63a.md
status: proposed
author: model:openai/gpt-6.3-astra
date: 2026-12-22
sources:
  - resource: "opencode://ses_d60e56530ffeQj6QarrPXGH7ch"
    title: Assessed the two projects from real consumer behavior, pinned review probes and prior architectural alternatives
  - resource: phase1-review0.gpt63a.md
    title: Revision bindings, isolated native results, and the counterexamples motivating the proposed boundaries
  - resource: architecture0.ast62h.md
    title: Proposed shared observation service and source-hosted write admission
  - resource: /ARCHITECTURE.md
    title: Existing ZK domains, control evidence and ownership
  - resource: /design/drift/README.md
    title: A prospective controller combining history, placement, user choice and undo
  - resource: file:///home/rektide/src/winstate/doc/consumer/zooming-kittens.md
    title: Questions behind the earlier placement and workspace ports
  - resource: file:///home/rektide/src/winstate/design/architecture/bevy-m3-review0.gpt63a.md
    title: Reader composition versus a programmable resident host
  - resource: file:///home/rektide/src/winstate/experiments/bevy-ecs/FINDINGS.md
    title: Resident extension lifecycle experiment
  - resource: file:///home/rektide/src/winstate/design/architecture/handoff0.g4n.md
    title: Post-optimization substrate comparison and prior integration plan
  - resource: file:///home/rektide/src/winstate/design/architecture/firmaments-lens0.g4n.md
    title: Demand-owned questions and explainable policy overlays
---

# What Zooming Kittens should ask of Winstate

**I would keep Winstate, narrow what it decides, and give it more responsibility for the lifetime of a live observation.** Phase 1 proves that one read model can serve a short-lived command and a resident, and that it can carry enough native detail to give a window column back exactly. The [review and experiments](phase1-review0.gpt63a.md) also found two ways to act on obsolete information despite that model. Those are the most useful design inputs we have.

My recommendation for ZK is to **make each desktop operation a small, testable piece of policy that can run against the same evidence in a CLI, a resident or a replay**. A combined service becomes one way to run those operations. The first thing I'd want to use is a resident that can answer, “Why did Longcat move this edge, and what would `place` do to the same column?” It should be possible to ask that while both programs are running, without giving the inspector a way to resize anything.

## What the integration actually teaches

Imagine a column with `upper` and `lower`. Longcat plans to shrink `upper` at their shared edge.

1. **The shape of one observation.** If `lower` lacks a slot, the census is still useful to a picker. It is insufficient for a placement proof. Phase 1's query iterated the located tiles and accidentally certified the partial picture.
2. **What happened on the way here.** A user changes weights and changes them back before the next solve. The current column can be identical in every bit. In the runner probe both observations arrived; the first was forgotten and the runner tried to restore. The obligation to yield to the user's edit belongs to Longcat.
3. **Whether the answer is still usable.** Winstate has removed `lower`, but an independently scheduled projection hasn't. The stock adapter checked its own latest capture twice and sent the old command. This is knowable at the source, even if the projector is stalled.
4. **What the compositor did.** After a locally valid send, the compositor can still change before handling it. Only a native predicate can close that race. Acceptance of a request and convergence of visible pixels are different again.

Each problem survives a faster decoder, a more reactive graph, or putting both tasks in the same process. They need different remedies: **checked views, ordered interpretation, source-side admission, and native receipts**. One generic `ready` bit or increasing revision cannot mean all four.

Phase 1 mostly uses Winstate as a **query and evidence library**. Rows samples one family. Placement pins a cut per request. Conditional Longcat steps the driver and projects each resulting cut. None of those paths depends on a graph of live derived queries for correctness. That's useful evidence for keeping the plain Rust API excellent. It is too early to credit the reactive layer with making these ports work, or to conclude it has no use: the interesting workload for it is many independent, changing questions on a resident desktop.

## Where I would draw the line

| Owner | Own once | Example |
|---|---|---|
| `umbriel-rs` and compositor | Wire grammar, request transmission boundary, supported native actions and preconditions | A refresh reply has a receive position. A whole-column allocation compares an exact basis. |
| Winstate | Acquire selected facts, install them in order, qualify identity and evidence, offer checked views, signal loss and make source progress observable | This window life occupied this slot. The strip is incomplete. This is the exact native column and its basis. |
| ZK operation | Decide what evidence suffices, choose policy and retain private state across observations | A missing slot blocks `place`. A workspace switch does not trigger sticky sizing. A conflicting weight edit ends this Episode. |
| ZK executor and host | Own outstanding effects, deadlines, shutdown and coordination between writers | One qualified stock edge, a conditional group request, a relative workspace swap, or an acknowledged Kitty adjustment. |

Two moves in opposite directions would improve the current split.

### Move application decisions back to ZK

[Winstate's `query::zk`](file:///home/rektide/src/winstate/interface/query/src/zk.rs) is an excellent executable consumer specification. It is also a 1,470-line module in the general query crate that knows how to interpret an Umbriel ID suffix, which way a selected block should move, and how to walk a window toward an anchor. ZK still has to know much of that.

- [Placement lookup](../../app/zk/src/placement/lookup.rs) asks for `Below` even for `--direction above`. This **works** because it throws away the planned step. The client computes the real direction and checks the transition using a second copy of `next_step_for` and `accepts`. There are two implementations to keep right and one actually used for dispatch.
- [Rows](../../app/zk/src/rows.rs) converts selectors to library selectors, reconstructs a failed selector by searching again after `UnknownSelector`, then searches for the original slots to apply the plan. The new `ws-1` failure is a good test of who should have to change when the CLI gets a new spelling.

Put **one** pure placement planner/verifier and **one** workspace mover in ZK, importable from the CLI, RPC service and tests. Keep the good typed refusals and give them the failing operand or selector. Let Winstate return an ordered workspace catalog, checked identities/locations, dense or partial strips, measured positions, presentation facts and their witnesses. Make the native adapter preserve `(-1,-1)` versus omitted, half-reported or contradictory positions. The same data should support ZK deciding to refuse, a picker deciding to display, and a diagnostic explaining both. Keep the current placement RPC as a compact witness; planning belongs with its client.

One simple test of the boundary: **can I add a “move this block to the first unprotected row” policy without touching Winstate?** Conversely, fixing how a recycled workspace is detected should benefit every reader without editing their planners.

### Move native evidence and source lifetime down into Winstate

To check one `LayoutAllocationResult.accepted`, [ZK's `allocation`](../../desktop/umbriel/src/layout.rs) invents a one-column `LayoutState`, serializes it, constructs a `CoreState`, deselects five families, registers source 1, decodes a second commit, applies a layout domain and retrieves column zero by vector position. That is a very precise request for a missing library function.

Factor a typed `LayoutColumn → validated native column` conversion out of [the wire decoder](file:///home/rektide/src/winstate/backend/umbriel/src/model/decode.rs). Use it both for receipts and inside the full-state decoder. Keep instance consistency, uniqueness across columns and the active identity check at snapshot scope. Keep `check_allocatable()` separate: observing a cramped column is valid. Let the executor compare the accepted context, previous and requested weights and target vector. **A receipt has no observation sequence until it is observed.** There should be no need to make one up.

For live work, give the host a **source session** and issue read-only attachments from it. [Today's attachment](../../desktop/umbriel/src/winstate_stock.rs) can be handed a collector, cursor, refresh handle, endpoint and source ID independently. Nothing makes them refer to the same desktop. This is the wrong level of freedom. Bind those parts once. The read side shouldn't need the collector's public `publish` or `close` methods.

## A concrete live interface worth trying

Illustrative contracts, not proposed trait names to freeze:

```text
session.current()           -> pinned observation
session.follow()            -> Initial(observation), then ordered receipts or explicit end
observation.view()          -> borrowed desktop and native layout questions
reader.poll_head()          -> Next(receipt) | CaughtUp(observation) | End(reason)
source.admission(basis)     -> still current locally?    [nonblocking, no cursor advance]
source.refresh_windows(...) -> installed receive position or failure
```

An observation binds the owner run, source, epoch, local sequence, family health and native receive positions **to the same cut**. Keep entity lifetimes on its operands. A one-shot sample has no inter-read continuity. An ordered follower starts with a useful baseline, including on an idle desktop; it cannot claim anything that happened before it joined. Loss, replacement or driver death revokes the old run's permission to act, even if readers keep old cuts for display.

Much of this exists: [one-shot acquisition](file:///home/rektide/src/winstate/backend/umbriel/src/model/oneshot.rs), [borrowed `DesktopView`](file:///home/rektide/src/winstate/interface/query/src/view.rs), [bounded `FollowReader` and `poll_head`](file:///home/rektide/src/winstate/reactive/src/follow.rs), and [same-stream refresh](file:///home/rektide/src/winstate/backend/umbriel/src/reactive.rs). I would **not** build a second event bus. Close the holes between these APIs:

1. **Pin the baseline and its watermarks together.** A refresh at position 19 can complete after position 20 has installed. It wakes the controller to reconsider the current state. Never reinstall reply 19 or pair an old cut with the handle's newest positions.
2. **Make currentness independently checkable.** Start conservatively: invalidate the admission token before a new install, publish a fresh one with the completed cut, and revoke it on terminal loss/drop. A token from a different session cannot pass even at the same sequence. Check the token and ZK's local policy/attempt generation at the existing [pre- and post-connect checks](file:///home/rektide/src/umbriel-rs/crates/umbriel-client/src/requests.rs). `poll_head()` is excellent for catching up; it consumes history and is not a predicate to call inside `request_if`. No lock across I/O. A later native race remains possible.
3. **Narrow invalidation only when measured.** Title churn could starve strict whole-cut admission. Count refused/replanned sends and time to a useful result on real workloads. If needed, qualify the token by control-relevant changes, including excursions, rejections and loss. A hash of the current operands misses an intervening change and return.

On restart, a fresh reader may show the same IDs and pixels. It begins without an old writer's baselines, probes, pending plans or proof of a Kitty effect. Drain any outstanding receipt under its old identity. Reacquire required families and rerun the stock capability probe before authorizing a fresh attempt. A quiet first picture is a baseline, not a focus move.

## A smaller ZK, even if it does more

The interesting split is **what can be recomputed from a picture, what must remember a sequence, and what can cause effects**.

| Consumer | Read requirement | State or authority that stays private |
|---|---|---|
| `rows`, future picker | Workspaces only; redraws can coalesce. Retain selection by workspace life. | Ordinal/suffix policy, protected edges, expected order after each swap. |
| `place` | Windows + Workspaces, a complete directional destination witness, fresh native operand checks. | Chosen anchor, verified steps and partial completion. One-shot remains valuable. |
| Zoomer | Immediate ordered seat focus and target metadata, even `A → B → A`. Unknown is distinct from no focus. | Which Kitty instance acknowledged which increments. [Current retries](../../terminal/kitty/src/registry.rs) after `execute` errors and [PID-keyed inverses](../../terminal/zoomer/src/resizer.rs) deserve a separate delivery review before combining writers. |
| Stock Longcat | Ordered Windows, Workspaces and Outputs, including movement, unchanged refreshes and output-only changes. | Sticky navigation, learned preferences, frozen geometry, quiet/deadline timers and one qualified edge. |
| Conditional Longcat | `layout-state` alone for authority; exact basis and committed geometry. | Immutable baseline, accepted basis, pending evidence, restore decision. No stock substitution. |
| Niri, export and [drift](../drift/README.md) | Niri is a useful second source for ordered focus; raw export preserves native events. Drift needs retained accepted-activity history plus current topology. | Niri's by-ID command tail, export schema, drift's warning, plan journal and undo. A live cursor cannot prove eight hours of inactivity. |

Keep [Feedback](../../layout/longcat/src/feedback/mod.rs), [Episode](../../layout/longcat/src/lib.rs) and Taffy. Their differences are valuable. A sticky column should stay put when the user changes workspaces. A conditional restore needs the last accepted weights. Making both look like reconciliation toward a single desired desktop would obscure the user's intent.

**Replace the input to a controller before replacing its control loop.** The stock bridge rebuilds a second desktop, derives groups from raw slots, publishes a second history and checks that history's head. This is useful as a differential oracle. The [direct conditional experiment](../../app/zk/src/runner/winstate_conditional.rs) shows a way out of that copy, but also duplicates receipt validation, scheduling, authority and shutdown. Keep its direct column access. Extract one conditional authority reducer and executor used by both paths. Port stock by feeding a narrow, borrowed group/census view into the existing Feedback logic. Keep full live identities for ineligible windows. Retire each redundant projection when parity is demonstrated; retaining `zk-desktop` for niri in the meantime is reasonable.

`--backend winstate-umbriel` is a useful comparison switch. I would retire it after the trial. The enduring choices are compositor (`umbriel` or `niri`), observation deployment (one-shot, embedded or resident where meaningful), and control capability (stock or conditional). Winstate is an implementation choice. Even Phase 1's `--backend umbriel` conditional route already uses it.

For each controller: **fold every relevant receipt cheaply, solve when caught up, check at send, then own the result until resolved or uncertain.** This also gives replay a clear purpose. Record just enough input, policy revision, timer and outcome information to reproduce one decision. A hypothetical plan computed with today's settings is a different question from “why did yesterday's controller do that?”

## Which bigger bet?

| Direction | When it pays | My judgment |
|---|---|---|
| Thin native clients, independent programs | Each utility needs one family and has little history. Excellent fallback if there's no shared resident. | Keep the cheap one-shot path. Separate implementations of lifetime, layout joins, rejection and ordered recovery have already cost us too much. |
| **One observation library, ordinary Rust queries and ordered controllers** | Tools share evidence, differ on policy and need independent failure and shutdown. | **Default.** Keep the current M3 writer and native Leptos `reactive_graph` for demanded views. Make the pinned read and ordered interfaces usable without knowing Leptos internals. |
| Programmable resident with Bevy ECS | Independently authored extensions contribute facts and relationships that other extensions consume and must clean up. | Serious option **above** the observation library. Test one shared derived fact with two real owners, independent detach and window reuse. Do not maintain a second observed desktop. |
| Stronger Umbriel primitives | The hard problem is a focus race or multi-step atomicity. | Pursue in parallel when compositor work is available. An expected-neighbor edge operation, ID-addressed workspace reorder, or relative placement by pair of IDs would remove more risk than a new scheduler. Preserve stock operation. |

The [updated performance comparison](file:///home/rektide/src/winstate/design/architecture/handoff0.g4n.md) weakens the speed argument for switching writers. The [Bevy experiment](file:///home/rektide/src/winstate/experiments/bevy-ecs/FINDINGS.md) demonstrates useful cleanup of per-controller attachments; [M3's trial](file:///home/rektide/src/winstate/backend/umbriel/tests/two_controller_trial.rs) demonstrates pinned grouping and local policy revisions. Neither proves that the application needs another runtime. I'd use Leptos for demand-driven inspectors and derived previews, ordered receipts for history, and the existing scheduling tools for deadlines. No new reactivity engine.

**The alternative I'd most seriously consider inside Winstate** is a smaller common model with typed native views. Share health, lifetimes, timing, coverage and delivery; expose `UmbrielStock`, `UmbrielLayout` and `NiriDesktop` views on their actual evidence. Implement small overlapping queries such as immediate seat focus and ordered column membership across them. Let a native view retain fields that don't travel well. `layout-state` already illustrates why: it can be authoritative about weights before a Windows census even exists. If adding a second compositor means extending the central window record with many optional backend-only fields, try this split before adding more families. If the two backends genuinely share semantics, promote that query and its common facts. The cost is that portable callers can ask fewer questions unconditionally; that matches the capabilities of the desktops.

Winstate also needs **one obvious way in**. Its [public facade](file:///home/rektide/src/winstate/interface/api/src/lib.rs) still foregrounds older inventory, evidence and watch APIs. ZK reaches directly into the new crates. Publish a short map and a running example: same question against a sample, current cut and retained receipt. Name the migration target, list remaining consumers of each older path, and retire by consumer parity. Don't make the next caller choose a generation by reading Cargo manifests.

## Order of work

1. **Secure today's commands.** Turn the [review traces](phase1-review0.gpt63a.md) into regressions, especially incomplete post-ack placement and the queued external edit. Repair native fixtures and exact row selection. Share the receipt validator before growing another executor.
2. **Prove one live source under adverse scheduling.** Fix warm attachment, owner death, terminal registration and stale-edge admission. Reuse the same trace for a fast reader, a stalled controller and a late reader. Count action bytes and subscriptions, not just final snapshots.
3. **Get a visible win from sharing.** Serve placement, an ordered focus observer and stock Longcat in shadow mode from one embedded source. Ask which edge would move and why it was held. Compare against the existing path on identical frames, including both axes, workspace return, a two-axis drag, a missing slot and delayed refresh. Then enable **one** layout writer in the isolated harness. Keep a single controller implementation per policy.
4. **Let the second consumer decide the platform.** Port a narrow focus question to [niri's existing feed](file:///home/rektide/src/winstate/backend/niri/src/live.rs) before generalizing the schema. If another process genuinely needs ordered focus, add the [remote read port](architecture0.ast62h.md#the-read-contract). If an inspector genuinely needs Longcat's learned constraints and independent teardown, compare the Bevy host with a small typed attachment. If neither is needed, the embedded library is already a useful result.

The most consequential choice is **whether to build a programmable desktop host or a family of excellent desktop tools**. I'd build the tools on one trustworthy source now. The point at which the host earns its keep is when a new tool can participate in another tool's knowledge and disappear cleanly, without editing the observation engine or acquiring somebody else's authority.
