---
type: Index
title: Bringing Longcat back
description: Window-sizing work, upstream research and separately tracked activity and entity integrations.
resource: design/longcat/README.md
status: active
updated: { at: 2026-12-29, by: 'model:google/gemini-neon#xhigh' }
generated: { at: 2026-10-22, by: 'model:openai/gpt-6-astra#medium' }
sources:
  - resource: agy://4cea8993-4c88-491b-b95e-1d290521f605
    title: Deliver zk-longcat-quiet-nav-float-guard and shared composable trigger filters on ordinary stock Umbriel and Zoomer
  - resource: opencode://ses_dc637a79fffenejM95D47UYx8a
    title: Implement default sticky columns in the current stock runner while keeping the workspace-switch contract for the redesign
  - resource: opencode://ses_deb909430ffe3W55mmiKsHkUOJ
    title: Confirm quiet-navigation defaults, focused-float scope, and workspace-switch behavior for the redesign
  - resource: quiet-navigation0.gpt62am.md
    title: Astra medium proposal for separating focus from resize permission
  - resource: opencode://ses_e310e7816ffeno1fBCUgYLykPq
    title: Link the live manual-resize snapback correction and its two-axis quietness and native corner-grab evidence
  - resource: opencode://ses_e32a69b8cffeuqz3k5ZZz9V1oM
    title: Complete ordinary-executable native acceptance and preserve the two discovered corrections, contracts and parent-review boundary
  - resource: opencode://ses_e32c4da49ffekNe2490gCdHuLp
    title: Implement stock production composition and scripted acceptance, retain explicit conditional routing and hand off integrated native acceptance
  - resource: opencode://ses_e32e12889ffeQe51yGGtHKv78g
    title: Deliver slice C geometry and native corrective evidence with the D call-sequence handoff
  - resource: opencode://ses_e32f7f45bffeBxw1TzZXDmkXk2
    title: Deliver pure feedback slice B and link its implemented public contracts and C/D continuation
  - resource: opencode://ses_e331fea99ffeEcIAeJ9F8pM2aK
    title: Deliver stock observation and qualified internal-edge slice A and link its B–D continuation
  - resource: opencode://ses_e33541051ffeer2RcnuC2Rn4rj
    title: Add independent implementation-ready Taffy feedback-loop design and distinguish current working-line direction
  - resource: opencode://ses_e9a70a796ffelZmIZrb9Zxlb4f
    title: Commission Longcat return, independent backend features, journald research and optional upstream Kopacetic integration
  - resource: ../../layout/README.md
    title: Existing Taffy allocation and pure Longcat episodes
  - resource: ../../app/zk/src/runner/README.md
    title: Existing execution, observation and restoration contract
  - resource: ../remake/README.md
    title: Previous implementation and upstream control requirements
---

# Bringing Longcat back

Work anchor: **zk-longcat-return**. The immediate outcome is usable focus-driven
window sizing on the Umbriel desktop. The existing Taffy solver and Longcat
episodes are the starting implementation.

## Deployment decision

The [working-line IPC handoff](handoff0.glm53m.md) supersedes the deployment
assumption in the historical candidate account below: stock IPC plus qualified
sizing is integrated in `working-20261110`, while the bespoke family is preserved
separately. The [feedback-loop design](feedback0.gpt6a.md) selects a concrete
implementation path on that surface, including user-guided preferences and
dispatchable assignments. Its implementation is commissioned: the
[stock boundary slice A](implementation-a0.gpt61s.md) and
[pure feedback slice B](implementation-b0.gpt61s.md), and
[corrective geometry slice C](implementation-c0.gpt61s.md) and
[production composition slice D](implementation-d0.gpt61s.md) are checkpointed.
Ordinary stock routing and scripted runner acceptance are implemented.
[Native completion E](implementation-e0.gpt61s.md) now verifies the full executable
loop and fixes its discovered timer/constraint gaps. Parent acceptance and any
desktop/service transition remain separate.

The [composed deployment candidate](deployment-candidate0.gpt6a.md) is prepared
and verified, **not installed**. Candidate `96b118cf8b11` in
`~/src/umbriel-longcat-deploy` preserves composed base `1845885e` and narrowly ports
native allocation plus committed-size stream publication. Debug/release builds,
native checks and four-instance integrated headless stress passed. The record
includes side-by-side installation, config compatibility and rollback commands.

The composed base itself is 223 commits newer than the running compositor, so
the transition activates that pre-existing upgrade as well as Longcat. Installing
the candidate for the next login and choosing the graphical-session transition
remain user decisions. The activity service is already running independently.

## Current ground

- [Layout](../../layout/README.md) already implements constrained Taffy allocation,
  baseline-relative sibling weights and conserving integer rounding.
- [Runner](../../app/zk/src/runner/README.md) joins native streams, Feedback,
  quiet/progress timers, qualified stock edges and current-preference restoration.
  Niri and explicit conditional Umbriel preserve their separate Episode routes.
- [Remake map](../remake/README.md) preserves the earlier research and links to
  Umbriel's native layout-control requirements. That work supplies the baseline
  for checking current upstream capabilities.

## Commissioned directions

1. **Independent backends:** Cargo features for `umbriel`, `niri` and `kitty`,
   allowing a window-sizing installation without the terminal-font backend.
2. **Umbriel library and service composition:** reuse library-owned stream state
   and investigate reusable example code; establish the running service's role
   and the native topology/control contract needed by Longcat.
3. **Journald activity:** search the last four months of workspace work for useful
   implementations and interests. Preserve meaningful link-outs even when reuse
   is not worthwhile. Journal activity and desktop focus need distinct semantics.
4. **Optional upstream Kopacetic integration:** investigate materialized entities
   versus one live active-object cursor in Umbriel. Keep this opt-in and outside
   primary runtime paths; use the findings to inform later ZK entity modeling.

Independent research precedes integration choices. Track upstream changes with
their native owners and connect those tickets to this effort.

## Quiet navigation

**zk-longcat-quiet-nav** tracks the next sizing behavior, not deployment. The
user selected **both settings on by default**, with independent opt-outs:

- **Focused-float guard** (`zk-longcat-quiet-nav-float-guard`): while a floating
  window has focus, send no automatic resize or restore commands. An unfocused
  floater does not block tiled navigation. Continue observing and account for
  commands already submitted.
- **Sticky columns** (`zk-longcat-quiet-nav-sticky-columns`): moving from A2 to
  B1 leaves A and B as they are. Switching workspaces, including returning to a
  previously visited workspace, also sends no resize or restore commands. Moving
  from B1 to B2 within the same workspace and column can resize B alone, whether
  focus moved by keyboard or mouse. Returning from a floater only arms the
  current tile; it doesn't replay earlier resizing. Opt out to follow-focus
  sizing; disabling both settings restores the legacy policy.

[Astra medium's architecture proposal](quiet-navigation0.gpt62am.md) separates
desktop focus from permission to resize. Use live column membership rather
than a saved pixel cache. Stock Feedback already observes multiple columns while
running one resize attempt at a time. Scope the focus cursor to the workspace so
the same column ordinal on another workspace cannot inherit resize permission.
Keep **zero new resize submissions** on column and workspace switches as a
requirement for the redesign. The current stock implementation uses a small
write-permission gate in existing Feedback, without a cache or Episode refactor.
It applies to both supported axes and leaves achieved sizes in place at shutdown
in sticky mode; see the [runner contract](../../app/zk/src/runner/README.md#stock-feedback-composition).

Both quiet-navigation defaults now ship on ordinary stock Umbriel through the
shared composable trigger/filter pipeline ([`trigger.rs`](../../app/zk/src/trigger.rs)),
which also backs Zoomer (`zk-trigger-filters`) with independent `[zoom]` and
`[longcat]` policies and optional `ignore_workspace_switch`:

- **`zk-longcat-quiet-nav-sticky-columns`** and
  **`zk-longcat-quiet-nav-float-guard`** are delivered on ordinary stock Umbriel
  (`focus_sizing = "sticky-columns"`, `ignore_floating = true`,
  `ignore_workspace_switch = false` by default), with explicit CLI/env/TOML
  opt-outs, `hold_reason` diagnostics, held shutdown without restores, and
  scripted/diff verification.
- **`zk-longcat-quiet-nav-episode-support`** remains open for niri and the
  evidence limit on conditional Umbriel Episode routes, which cannot infer
  floating placement from an active ID missing from a supported-column snapshot.
  Episode behavior remains unchanged.

## Research returns

- [Taffy-driven feedback loop](feedback0.gpt6a.md) (2026-11-11): independently
  inspected stock observation and native resize math; selects internal-boundary
  correction, persistent user-guided focus shares and neutral sibling proportions,
  topology reconciliation, bounded constraint handling and four implementation
  assignments. Refines the handoff's target-versus-committed geometry claims and
  deliberately revises the existing permanent-conflict episode policy while
  retaining the Taffy solver and native/application ownership boundaries.
- [Umbriel IPC landscape handoff](handoff0.glm53m.md) (2026-11-10): the
  "port the bespoke family?" question resolved differently — upstream stock IPC
  now carries most of a loose Longcat's needs, and sizing-without-focus landed
  as the small `--window`-qualified `idtarget` extension on the umbriel working
  line. Maps all control surfaces (stock, idtarget, preserved bespoke family),
  the closable stock loop, the adapter evidence question, and client tooling
  for reimplementations.
- [Umbriel control and reusable tracking](umbriel-control-stream0.gpt6a.md): live
  deployment differs from both local composed and fetched upstream sources.
  Recommends a coherent layout snapshot and conditional whole-column weight
  assignment, retaining native baseline weights for restoration. Implementation
  proceeds in an isolated worktree from fetched upstream `5d657581`; carrying it
  into the composed desktop build and transitioning the session remain distinct
  delivery steps. The same research identifies reusable example-loop extraction
  and the missing structured activity service.
- [Recent journald work](../activity/journald-survey0.gpt6a.md): dated workspace
  survey identifies Cyclrs's exact-cursor bounded replay and Phyllited's
  binary-preserving parser/oracle. Neither is a complete live activity follower.
  Umbriel's existing **umbrs-activity-history** owns follow/replay work; the survey
  links that undertaking and distinguishes journal cursors from ZK export counters.

## Separate follow-up

**zk-font-revisit** records the user's wish to recover an earlier font-change
topic. Its precise intent remains to be recovered; current window-sizing work
does not select a font-policy change.

## Delivered related integration

- [Two-axis manual-guidance correction](manual-guidance-fix0.gpt61s.md)
  (2026-11-12): fixes live snapback when width/x and height change together.
  Primary motion revokes frozen execution, not the settled preference reference;
  both axes must become quiet before reacquisition and guidance. Width-only edits
  teach no share; pending receipts and real output/presentation resets stay gated.
  Scripted regressions and the extended isolated native corner-drag/basic slice
  pass. Parent live confirmation remains separate.
- [Ordinary-executable native completion](implementation-e0.gpt61s.md) (2026-11-12):
  exact committed Taffy emphasis, accepted user resizing/current-neutral restore,
  focus return, held native pointer drag, topology and >64 focus/acquisition churn,
  both axes/strut signs, slow/min/max/fixed clients, stale targets and actual source
  reconnect/reprobes. Fixes a quiet timer lost on focus retirement and narrowly
  classifies native residual-tail compensation as limited without learning failed
  targets. Affected Rust checks and all ten feature configurations pass. Isolated
  native implementation completion is not parent acceptance or deployment.
- [Stock production composition](implementation-d0.gpt61s.md) (2026-11-12): ordinary
  Umbriel now composes A–C rather than selecting the old policy by extension
  presence. Includes independent intake, history-gated admission, owned receipts,
  quiet/progress/refresh timers, fresh-epoch recovery, bounded diagnostics/shutdown,
  explicit coupled-response holds and distinct width/height minima. Scripted
  acceptance and the feature matrix are checkpointed; E supplies the subsequent
  integrated native acceptance and corrections before parent product review.
- [Frozen geometry and corrective edges](implementation-c0.gpt61s.md)
  (2026-11-12): measured strips/frozen content budget, two-axis qualified edges,
  validated mixed-time native authority, pure donor-ready correction, empirical
  scale, contextual blockage and a timed same-stream refresh through Tracker.
  The 178-test ZK scope and eight real headless geometry scenarios pass, including
  exact committed vectors, mixed bars, struts, delayed clients and bounded native
  constraints. Typed runner mapping is available; ordinary stock composition,
  user-guidance acceptance and final application/service acceptance remain D.
- [Pure feedback preferences and attempt lifecycle](implementation-b0.gpt61s.md)
  (2026-11-12): a new pure `Feedback` beside preserved `Episode`, selected guidance
  formulas and contextual floors, full-census topology reconciliation, quiet/yield
  timers, current-preference neutral restore, finite attempt/receipt evidence and
  explicit limited outcomes. Thirty-four new pure fixtures and the 164-test scoped
  suite pass. The receipt documents public DTOs and C/D composition obligations;
  C now supplies geometry compilation/corrective evidence; runner composition remains D.
- [Stock observation and qualified command boundary](implementation-a0.gpt61s.md)
  (2026-11-11): upstream typed layout/output fields and independent freshness,
  reported ordered groups, inferred two-axis geometry, presentation admission,
  and an epoch-bound qualified internal-edge actuator. No focus dance or bare
  fallback. Native parser, existing headless by-ID checks and scoped Rust suites
  pass. The receipt names the exact DTOs, commits and remaining B–D work; the
  running desktop, service and default application control policy are unchanged.
- [Reusable Umbriel tracking](file:///home/rektide/src/umbriel-rs/crates/tracking/README.md)
  exposes typed observation installation and Inventory-owned freshness; both
  examples reuse it. Immediate captures remain distinct from delayed activity
  acceptance. The [activity application](file:///home/rektide/src/umbriel-rs/crates/activity/README.md)
  is installed and running as `umbriel-activity.service`, emitting field-first
  journal records. [Deployment evidence](file:///home/rektide/src/umbriel-rs/design/activity/runtime0.gpt6a.md)
  records 78 scoped tests, native journal readback, bounded-output cancellation and
  clean service stop/start without restarting the compositor. History/replay and
  notify readiness retain their existing upstream tickets.
- [Native conditional column allocation](https://github.com/rektide/umbriel/blob/96b118cf/docs/user/layout-control.md)
  is implemented on the isolated upstream-based compositor worktree, with typed
  Rust bindings in `umbriel-rs`. Query/event `layout-state` exposes a coherent
  allocation basis; `layout-allocate` validates and assigns a complete weight
  vector without focus/reveal changes. Native build, pure/headless/stress checks
  and 160 Rust tests plus five doctests passed. ZK consumer commits `fa3ca327` and
  `3e5c9b57` add Taffy/native translation, raw-weight restoration and whole-group
  receipts. 107 scoped tests and real headless integration passed, including four
  concurrent instances. **zk-longcat-return-native-control** is closed;
  **zk-longcat-return-native-deploy** tracks composed-build preparation and the
  separate desktop transition.
- Explicit Longcat service generation is committed in `83f7ade6`; see
  [service usage](../../README.md#running-as-a-systemd-service).
  **zk-longcat-return-service** is closed. Generated font/niri/Umbriel units passed
  systemd verification; focused tests and Clippy passed with isolated dependency
  alignment. No ZK service was installed or started.
- Independent application backend features are committed in `e6df3fb7`; see
  [build examples](../../README.md#select-backends). Eight backend combinations,
  `export-facet` alone and all-features initially passed in an isolated setup.
  Dependency alignment and all ten real-checkout configurations now pass;
  **zk-backend-features** is closed.

- [Optional Kopacetic active cursor](file:///home/rektide/src/umbriel-rs/integration/kopacetic-active/README.md)
  materializes one source-qualified live entity, with immediate activation and
  same-window metadata updates. Loss and shutdown clear active state. Its isolated
  workspace and explicit feature keep it outside normal Umbriel and ZK paths.
  Four tests passed, including scripted reconnect/cancellation; live deployment
  was not performed. Native work items **umbrs-kopacetic-cursor** and
  **kop-umbriel-cursor** are closed.
- [Cursor design and verification](file:///home/rektide/src/umbriel-rs/design/kopacetic/active-cursor0.gpt6a.md)
  records the choice of a stable cursor identity over per-window entities and the
  existing root-workspace Kubeless version mismatch found during verification.
