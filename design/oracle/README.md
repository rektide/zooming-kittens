---
type: DesignOverview
title: A shared Oracle for Zoomer, Longcat and desktop readers
description: Reading guide and deployment choices, including how a remote Longcat command could use a control-enabled resident.
resource: /design/oracle/README.md
status: proposed
author: model:openai/gpt-6.2-astra
date: 2026-11-26
updated: { at: 2026-12-27, by: "model:openai/gpt-6.3-astra" }
sources:
  - resource: "opencode://ses_d4e5b3e3dffe7FALlBhinV72Kz"
    title: Make ZK a proving client of the Winstate-owned Oracle with reusable Ringweave queries
  - resource: file:///home/rektide/src/winstate/design/architecture/oracle-resident0.gpt63a.md
    title: Current placement protocol and proposed combined resident
  - resource: file:///home/rektide/src/tracing-lance/design/architecture/query-activity0.gpt63a.md
    title: Reusable queries, episodes, subscriptions and ticket map
  - resource: "opencode://ses_d60e56530ffeQj6QarrPXGH7ch"
    title: Connect the M3 migration review to the resident service decision and measured IPC alternatives
  - resource: "opencode://ses_de8d5392fffeAq1N9nBVfnWGtH"
    title: Reviewed the design and mapped the requested remote Longcat deployment onto hosted execution
  - resource: sketch0.gpt62a.md
    title: Initial sketch of the shared library and two deployments
  - resource: architecture0.ast62h.md
    title: Astra's source-grounded design for observations and hosted controller execution
---

# Shared Oracle

**Current direction · `zk-oracle` is a consumer proof.** [Winstate owns
the desktop resident](file:///home/rektide/src/winstate/design/architecture/oracle-resident0.gpt63a.md).
ZK supplies placement questions, dry-run comparisons and controller policy.
Use [Ringweave's
query and activity work](file:///home/rektide/src/tracing-lance/design/architecture/query-activity0.gpt63a.md)
for intervals, dwell, replay and subscriptions, with Cap’n Web later. This
is a fresh service design. The [split-visit experiment](file:///home/rektide/src/winstate/experiments/winstate-activity/README.md)
shows what a late reader can learn. The [placement guide](../../doc/placement.md)
describes today's narrower, private RPC.

`zk-oracle-source` checks the supplied source. `zk-oracle-varlink` and
`zk-oracle-activity` exercise the two read paths; `zk-oracle-resident`
tests them together. The earlier hosting options below are background.

For the current Winstate remake, start with [what ZK should ask of Winstate](winstate-road0.gpt63a.md). The [Phase 1 review and Phase 2 failure cases](phase1-review0.gpt63a.md) show what worked on isolated Umbriel instances and where a controller can still act on obsolete information. In particular, the final check must see the source's installed state even when a local projection is behind.

For the long-term home of the service, [what would a Winstate resident earn beyond fan-out?](resident0.gpt63a.md) compares a raw relay, a binary translator and serving narrower questions. It proposes a Winstate-owned read service that ZK can embed, and includes a [runnable Unix socket probe](resident-probe0.gpt63a.rs).

For validating stock Umbriel parity live before retiring the comparison switch, see [live passive shadow differential mode](shadow-diff0.g4n.md) (building on the landed offline `zk longcat diff` comparator).

## Deployment proposal

Start with the [initial sketch](sketch0.gpt62a.md). It asks whether both controllers can share a WinState feed and what each would need from it. [Astra's deeper design](architecture0.ast62h.md) answers: **give embedded and Varlink clients the same observations; run an executing Longcat beside the native feed.** An edit can already be installed at the resident while a remote reader still sees the previous layout. Keeping Longcat's final check, command receipt and refresh in the owning process closes that particular race. It cannot lock the compositor against a later edit.

| Desired setup | Proposed arrangement |
|---|---|
| A standalone controller | Zoomer or Longcat embeds the shared library and owns its live source. |
| Clients of a resident | Zoomer follows ordered focus and drives local Kitty. A read-only program such as Umbriations can instead watch just the latest focus. A control-enabled resident can also run Longcat. |
| One service for both | One host starts Zoomer and Longcat with independent queues and shutdown budgets, using one native subscription. It may publish those same observations to other programs. |

## What would `zk longcat --oracle remote` do?

The [hosted design](architecture0.ast62h.md#running-the-controllers) supports a resident **configured at startup** to run Longcat. That lets us deliver shared execution without first designing remote lifecycle control. To also support launching Longcat *from* a client, the next interface could be a small, opt-in Varlink service for named controller profiles:

- `Status(profile)` returns the resident instance, profile generation, run ID if any, and state. `Start(profile, expectedInstance, expectedGeneration)` starts the resident's configured driver only if the profile is still stopped at that generation. Identical concurrent requests cannot create two writers. A lost reply is resolved with `Status`.
- A run belongs to the resident. Closing the requesting CLI leaves it running. An explicit `Stop(instance, runId)` stops only that run and reports whether cleanup completed; an old client cannot stop its replacement. On a resident restart, look up the new state rather than resubmitting an old start or pending resize.
- A combined remote launcher would check both capabilities before enabling either controller. It would report local Zoomer and resident Longcat status separately; starting across two processes is not atomic. A read-only resident cannot satisfy an executing Longcat request. Clients never send a sequence of native resize commands through this interface.

The first useful test is smaller than any of these deployment changes: give one embedded reader and one zlink reader the same `A → B → A` trace from a single stock observation subscription. Stall one and check that it reports a gap while the other continues. The [acceptance sequence](architecture0.ast62h.md#what-would-justify-switching-the-defaults) then covers real controllers, backend-specific effects and the combined host. The [placement guide](../../doc/placement.md) describes the narrower oracle that runs today.
