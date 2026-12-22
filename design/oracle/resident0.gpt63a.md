---
type: ArchitectureAssessment
title: "What would a Winstate resident earn beyond fan-out?"
description: "A proposed home for the Oracle's connection and read service, with a Unix socket probe comparing native fan-out, translation and answering narrower questions."
resource: /design/oracle/resident0.gpt63a.md
status: proposed
author: model:openai/gpt-6.3-astra
date: 2026-12-22
sources:
  - resource: "opencode://ses_d60e56530ffeQj6QarrPXGH7ch"
    title: Examined Umbriel's actual subscription work and measured six delivery paths for the Oracle decision
  - resource: resident-probe0.gpt63a.rs
    title: Reproducible serial Unix socket and Rust decode, install and projection experiment
  - resource: winstate-road0.gpt63a.md
    title: Proposed boundary between shared observations, policy and effects
  - resource: phase1-review0.gpt63a.md
    title: Native placement traffic, late attachment, terminal loss and stale admission evidence
  - resource: architecture0.ast62h.md
    title: Earlier ZK-owned Varlink and hosted execution proposal
  - resource: file:///home/rektide/src/umbriel-working/src/server/ipc.cpp
    title: Umbriel initial snapshots, pacing, shared serialization, duplicate suppression and per-subscriber backlog
  - resource: file:///home/rektide/src/winstate/design/view/shared-watch0.gpt62a.md
    title: In-process owner versus session-wide broker
  - resource: file:///home/rektide/src/winstate/design/architecture/bevy-m3-probe1.g4n.rs
    title: Synthetic 200-window workload and M3 installation path adapted for this experiment
  - resource: file:///home/rektide/src/winstate/doc/events/source.md
    title: Common event meaning and separation from archival delivery
---

# What would a Winstate resident earn beyond fan-out?

**Upstream the ability to host the connection and serve observations. Let an existing process host it first.** A standalone `winstate serve` would be useful when the observer should outlive every application. I'd make that a deployment choice, not a prerequisite for using the library.

The best argument for a resident is a question asked **after** the interesting thing happened. Open a picker, let it take keyboard focus, then ask which window was active immediately before the overlay. A new native subscription may faithfully report no active window. No decoder can reconstruct the answer. A resident that tracked immediate focus before the overlay can return the previous observed window, say whether that same lifetime still exists, and tell you when it lost the ability to know. It still cannot prove why focus changed. If the launcher can capture focus before opening the overlay, that remains a cheaper solution for that one tool.

That distinction also matters for “how long has this been stable?”, “did the selected window disappear and come back?” and “has anything invalidated my preview since I rendered it?” These are useful even with **one client at a time**. They require a small amount of deliberately retained state. Today's `Follow` starts at registration and does not supply past events by itself.

## How much does connection sharing buy?

[Umbriel `7b172e06`, `ipc.cpp`](file:///home/rektide/src/umbriel-working/src/server/ipc.cpp) already does much of the obvious work:

- `subscribe` (693–769) builds fresh initial snapshots for the requested families. A resident avoids repeating this work for short-lived clients. But a new direct read can be **newer** than a resident's last paced observation.
- `snapshotPacer` and `broadcastEvent` (826–885) skip unobserved families, pace the expensive snapshots at a nominal 16 ms interval, serialize an update once, suppress equal bytes and distribute it to interested connections. A subscriber exceeding the 256 KiB undrained backlog cap is evicted.

So a raw relay can take per-client writes and slow-reader handling off the compositor thread, which may matter to frame time. It adds a hop, retains all downstream parsing and creates a shared failure point. It cannot recover `A → B → A` coalesced *by the compositor*. The case for this service varies by producer.

The current [placement oracle](../../app/zk/src/placement/mod.rs) already does something better: one warm, joined read returns the operands and ordered strip for a specific question. The [native check](phase1-review0.gpt63a.md) saw one observation subscription across many requests. A resident dry-run made no additional native requests; one-shot asked for Workspaces and Windows. Executing `place` still needs its native checks. A service can save repeated acquisition without becoming a command proxy.

## Does translating to Rust-friendly IPC pay by itself?

**Yes, plausibly, for several readers of wide repeated frames.** I ran [this release-mode probe](resident-probe0.gpt63a.rs) with Winstate `bf8adb6c`, `umbriel-rs` `f8691eaa`, and Rust `1.102.0-nightly` (`0d885462f`). Each reader wants the active ID, app ID and PID. Focus alternates every frame; even the narrow service must deliver something every time.

Median **serial work per input frame across all readers**, µs, 200 windows:

| Route | Bytes per reader¹ | 1 reader | 4 readers | 8 readers |
|---|---:|---:|---:|---:|
| Native JSON, each reader parses only needed fields | 58,050 | 158 | 620 | 1,235 |
| Same JSON via relay | 58,050 | 161 | 619 | 1,237 |
| Decode once, Postcard census, all fixture fields | 8,808 | 200 | 267 | 361 |
| Decode only focus fields once, send JSON focus | 45 | 156 | 156 | 160 |
| Full M3 install + ordered receipt, send JSON focus | 45 | 334 | 357 | 383 |
| Full M3 install + ordered receipt, send Postcard focus | 10 | 328 | 343 | 353 |

¹ Payload at the last measured sequence. The intermediary also receives one native frame. Focus payloads contain just sequence, ID, app and PID. Real source identity, health, framing and flow control cost extra.

At 20 windows and four readers, direct / relay / binary census / lean JSON focus / M3 JSON focus / M3 binary focus took **66 / 66 / 30 / 20 / 38 / 36 µs**. For the larger four-reader case, p95 was **795 / 785 / 360 / 210 / 480 / 474 µs**. Treat small differences as noise.

```sh
cargo -Zscript run --offline --release --manifest-path design/oracle/resident-probe0.gpt63a.rs
```

The probe rotates the six paths over the same pre-encoded synthetic Windows arrays, warms 40 frames, then samples 240. It uses real `UnixStream::pair` transfers, borrowed decoding where possible and verifies each answer. One thread serializes all work; frame lengths are known. No process scheduling, event loop, client stalls, compositor construction, startup or command traffic. The minimal decoders handle this valid fixture; they don't implement M3's lifetime, lookup, history or rejection semantics. This is a work comparison, **not** a daemon latency test or evidence that four real clients are running.

Three implications:

1. **Translation alone is a credible option.** For four readers the binary census more than halved the work while preserving every field in the fixture. For one reader it cost more. Postcard still decodes in every client; an `Arc<DesktopCut>` is only directly shareable inside one process.
2. **For narrow questions, choose the answer before the codec.** A JSON focus message is cheap enough that a binary encoding of that message only changed the full M3 result modestly. In real title/geometry churn, an identity-only stream could also avoid most deliveries. A raw or binary census still wakes everyone.
3. **The cost depends on who is already resident.** If all you need is a focus feed, the lean projection is a serious competitor. If Longcat or an activity recorder already pays to install Winstate, the relevant cost is adding readers to that installation. Charging every proposed feature for a new M3 source would misprice it. Conversely, a daemon keeping all families hot all day for occasional `rows` calls could be a net loss.

## Serve facts at two scales; let rules vary

I'd give a Winstate host two products from one installed observation:

| Product | First useful examples | Who decides? |
|---|---|---|
| Named questions and subscriptions | Current focus, immediate focus changes, previous observed focus, ordered workspace stack, a column by member, lifetime resolution | Winstate defines the observation and its limits. Clients select the view and required metadata. |
| A typed baseline followed by scoped changes | Window additions/removals, labels, workspace membership, presentation, positions and sizes, invalidation and recovery | A client with an unusual rule maintains just its selected facts and runs its own Rust reducer. No server release for a new rule. |

For example, during `A → B → A` with a title edit on B:

- A status display may see only the final A. Zoomer needs both focus transitions in order and the original target metadata for blur. A title-only update needn't trigger either font action.
- A five-second activity rule may accept only A. A 200 ms rule may accept B too. Run distinct policies locally by default. If several clients want the **same** historical answer, offer an explicitly named, versioned dwell profile with known coverage. A policy first requested now has no entitlement to pre-request history.
- A rule that watches for an editor leaving workspace X wants the **before and after** membership, even if the new row no longer matches X. [Winstate's placement example](file:///home/rektide/src/winstate/design/view/placement0.gpt62a.md) makes a good test of filtered delivery.

This is why I would avoid a general server-side rule language initially. Share acquisition and common derivations. Give unusual rules enough evidence to stay outside. Promote a recurring derivation when multiple clients need the same meaning, or when the answer depends on observations made while the client was absent.

An ordered projection needs a precise follow contract. Register the baseline and cursor together. Carry the source run, interval and observation sequence; if unchanged answers are suppressed, use a per-stream sequence plus the source position covered, so skipping irrelevant activity is distinguishable from loss. Deliver invalidation and recovery even if the value returns unchanged. For a time-based rule, include a way to establish progress through the relevant source time, or run its timer beside the source. Silence on a socket does not establish a completed dwell. Bound each reader independently. Keep archival replay with the [event and journal pipeline](file:///home/rektide/src/winstate/doc/events/source.md).

## What becomes of `zk oracle`?

I would revise the [earlier ZK-owned Oracle proposal](architecture0.ast62h.md) in one important way. **The service can belong to Winstate even if ZK owns the process.**

```text
Umbriel → Winstate source session ──┬─ local pinned views / ordered readers
                                    ├─ optional Winstate read socket
                                    └─ host-specific readers: ZK placement, Longcat, recorder
```

- **Winstate** supplies the active session, read server and matching client library. A standalone host can do nothing but observe. An embedding host can mount the same read service without a second native subscription. Start with explicitly selected families; advertise coverage. Acquiring an extra family later cannot backdate its history.
- **ZK** can continue to expose its specialized placement operation on that session. Keep the compact RPC if a generic view would require many round trips or a full mirror. If one Winstate question can deliver the complete evidence economically, retire the ZK lookup daemon and leave planning in the client.
- **Executing Longcat** needs source-side admission. Prefer a host embedding both Winstate and Longcat, optionally publishing the read socket. A fast binary feed cannot tell a remote writer that the server hasn't already installed the next update. The [stalled-projection experiment](phase1-review0.gpt63a.md#s1--the-stock-adapter-can-admit-a-stale-edge) demonstrates this even in one process. A second direct connection with independent ownership can be better than forcing every client through one broker.

Start with one host, a late-joining focus inspector and an independent ordered consumer. Include a previous-focus question across an overlay, with loss and ID reuse; make a client stall during title churn. Compare direct versus resident **processes** for compositor time, total CPU, wakeups, bytes, attach-to-useful-answer latency, and event-to-reader p95. Verify the two readers can disagree about rules yet refer to the same observed window lifetime. Add a binary bulk path if a real reader needs broad data. I'd start narrow RPC with inspectable messages and a typed Rust client; shared-memory snapshots can wait for evidence that bulk delivery dominates.

That gives the resident a reason to exist even if the codec experiment goes the other way: **it was there when you weren't, and it can tell you exactly what it saw.**
