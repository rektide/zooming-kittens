---
type: DesignSketch
title: One Oracle, independent Zoomer and Longcat controllers
description: A WinState-backed observation library with embedded and resident deployments and a host for both controllers.
resource: /design/oracle/sketch0.gpt62a.md
status: proposed
author: model:openai/gpt-6.2-astra
date: 2026-11-26
sources:
  - resource: "opencode://ses_de8d5392fffeAq1N9nBVfnWGtH"
    title: Commission for a shared Oracle and this initial sketch
  - resource: /app/zk/src/placement/mod.rs
    title: The existing one-watch daemon and one-shot lookup
  - resource: /app/zk/src/commands/zoomer/focus.rs
    title: Ordered immediate focus projection with explicit loss handling
  - resource: /app/zk/src/runner/README.md
    title: Evidence and timing needed for Longcat control
  - resource: file:///home/rektide/src/winstate/README.md
    title: Rich desktop feeds, ordered follow, borrowed inventories and dwell
  - resource: file:///home/rektide/src/umbriations/README.md
    title: The external viewer and its accepted-history contract
---

# One Oracle, independent Zoomer and Longcat controllers

**Design return:** [Astra's deeper design](architecture0.ast62h.md) selects source-hosted Longcat execution; the [deployment overview](README.md) explains how this refines the remote mode sketched below.

Today `zk oracle` can tell `zk place` where two windows are. The useful idea to keep is that **one owner observes the desktop; many callers can ask questions of the same observation**. Promote that owner and its views to a Rust library. Run exactly the same controllers against an embedded handle or a resident Oracle client. A combined `zk` service constructs two controllers and gives each a subscription. Neither controller should need to know which process owns the compositor connection.

```text
native source → WinState owner/feed → Oracle views ── embedded handle ─┐
                                         └──── Varlink service/client ┤
                                                        one chosen port
                                                            ├─ Zoomer  → Kitty
                                                            ├─ Longcat → guarded layout control
                                                            └─ read-only consumer / placement lookup
```

## What travels through the port?

Start with the questions consumers actually ask. An Oracle **cut** is the current locally installed observation, with source, interval, sequence and per-family freshness. A change stream begins at an exact initial cut and follows its successors in order or reports a break. Build on WinState's `DesktopWatch`/`DesktopFeed`, `current` and `follow`; don't maintain a second window registry. The embedded projection can borrow native rows. Across Varlink, send bounded owned answers keyed to the same cut. Do not serialize a Rust watch, an activation handle, every native row, or a policy object as the public API.

| Consumer | Give it | It owns |
|---|---|---|
| Zoomer | Ordered seat focus with observed window lifetime, app ID and PID where reported. A current windows census suffices. | App matching, blur-before-focus, Kitty discovery, font policy and acknowledged undo. |
| Longcat | Ordered changes to eligible groups, full membership/lifecycle context, axis and geometry evidence, family status. A backend-specific path for probes, refresh and checked effects. | Feedback or Episode, Taffy decisions, quiet/deadline timers and restoration authority. |
| Placement | A narrow lookup over the current joined desktop. | Anchor selection semantics, planning, native operand checks and post-move verification. Preserve true one-shot reads. |
| External reader | A current view for drawing, or ordered observations for transitions; privilege neither Kitty nor a layout policy in the API. | Its own interpretation. [`umbriations`](file:///home/rektide/src/umbriations/README.md) could display live focus this way; its dwell-qualified journal spans, gaps and historical identity remain a separate data product. |

## How it runs

Proposed CLI vocabulary (not commands available today): `zk zoomer --oracle embedded`, `zk longcat --oracle remote`, and `zk run --zoomer --longcat --oracle embedded|remote`. `zk oracle` is the independently useful resident source. Use separate native and Oracle socket selectors; fail a requested remote attachment on mismatch or unavailability rather than silently creating a second owner. Embedded here means a **live**, process-owned feed, not `place --oneshot`. A combined embedded service can optionally publish the same Oracle; that should be explicit.

The combined host establishes one observation owner per chosen desktop/authority and gives each controller its own bounded queue, timers and effect lifetime. A Kitty call must not stall a resize receipt or native intake. Losing ordered delivery stops the affected controller from acting on the missing interval; it never means “the active window blurred.” An intentional stop lets each controller finish only the restoration it can justify, under a deadline, before closing the shared source. Keep the current default niri and distinct stock/conditional Umbriel semantics visible during the remake.

## The question for the deeper design

**Who is close enough to the source to admit a resize?** An empty client queue over a Unix socket does not prove the owner hasn't already installed a conflicting edit. Stock Umbriel also installs a requested refresh at its real place in the native receive stream. Consider an optional source-side, narrowly typed execution port (or hosting the relevant controller there) rather than promising a read-only daemon makes arbitrary client-side writes safe. A receipt is evidence about sending/handling, not the observed result or an atomic compositor precondition. Keep placement and Kitty's existing client-side responsibilities where their contracts allow it.

First useful slice: an embedded and a Varlink read-only focus follower produce the same `A → B → A` trace from the same source, including an explicit discontinuity for a lagging reader. Then drive Zoomer from that trace. Before switching Longcat, require equivalent admission, refresh, receipt and shutdown evidence for **each** of niri, stock Umbriel and explicit conditional Umbriel. Use the [existing runner contract](../../app/zk/src/runner/README.md) and the [placement protocol and fixture](../../doc/placement.md) as behavioral references. The deeper design should settle the execution boundary and sketch the Rust and wire contracts precise enough to test that promise.
