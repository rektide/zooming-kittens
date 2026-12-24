---
type: DesignProposal
title: "Live Passive Shadow Differential Mode for Stock Umbriel Longcat"
description: "Proposal for a single-socket, single-writer live passive shadow comparator and wire trace recorder layered over the #1 pure differential engine, for external review prior to implementation."
resource: /design/oracle/shadow-diff0.g4n.md
status: proposed
author: model:google/g4n
date: 2026-12-23
sources:
  - resource: "agy://0289f6c5-d2d2-4000-87f2-2da0d5fbb8fe"
    title: Completed isolated compositor parity checks, P1/C1/C2/C3/W1/S2/S1 and zk-remediation0 fixes, landed #1 recorded-frame differential comparator, and authored this #2 live passive shadow proposal
  - resource: "agy://562dde73-e243-4455-85ab-718caf70b664"
    title: Implemented lean #2 live passive observe shadow (both directions), bounded --record-trace with inconclusive-aware diff, full headless cutover verification, and authored the 2026-12-23 addendum
  - resource: file:///home/rektide/src/winstate/design/architecture/shadow-review0.gpt63a.md
    title: External review shaping the leaner observe-only shadow, intake/reverse taps, connection-serial continuity intervals, and explicit bounded trace recording
  - resource: file:///home/rektide/src/winstate/design/architecture/shadow-probe0.gpt63a.py
    title: Private peer probe verifying live vs replay scheduling and required-field refusal parity
  - resource: file:///home/rektide/src/winstate/design/architecture/zk-remediation0.gpt63a.md
    title: Post-remediation review recommending same-frame differential comparison before retiring the comparison backend switch
  - resource: ./winstate-road0.gpt63a.md
    title: Architectural roadmap including single-writer shadow comparison and shared-source stall isolation
  - resource: ./phase1-review0.gpt63a.md
    title: Phase 1/2 review findings motivating strict capture, admission, and lifecycle parity
  - resource: ./README.md
    title: Shared Oracle design index
  - resource: /desktop/umbriel/src/diff.rs
    title: Pure #1 DualReader, TraceStep JSONL schema, and compare_captures engine
  - resource: /desktop/umbriel/src/winstate_stock.rs
    title: Live Winstate stock adapter and synchronous WinstateStockReducer
  - resource: /desktop/umbriel/src/source.rs
    title: Legacy native subscription loop and WindowsRefresh boundary
  - resource: /app/zk/src/runner/diff.rs
    title: Decision-level DiffRunner, normalizers, and zk longcat diff CLI
  - resource: /app/zk/src/runner/stock.rs
    title: Live stock Feedback runner loop and fatal stdout diagnostic queue
---

# Live Passive Shadow Differential Mode for Stock Umbriel Longcat

## 1. Situation & Goal

The offline differential comparator (**#1**, landed in `d1628b54`–`cf2690af`) already proves deterministic parity between the legacy stock reader ([`Reducer`](/desktop/umbriel/src/reducer.rs)) and the Winstate M3 stock reader ([`WinstateStockReducer`](/desktop/umbriel/src/winstate_stock.rs)) across synthetic adverse fixtures and a real captured headless Umbriel wire trace ([`real_umbriel_trace.jsonl`](/app/zk/tests/fixtures/real_umbriel_trace.jsonl)), exposed via `zk longcat diff <trace.jsonl>`. On its first run, #1 caught and fixed a real parity bug (`make_stale_capture` leaving `relative_edge_by_id = true` and `edge_eligibility = Eligible` on stale captures, `75b34ab6`).

What offline replay alone does not give us is **continuous live-session confidence** before we flip `--backend umbriel` to Winstate M3 and retire `--backend winstate-umbriel`:

1. Multi-hour real desktop traffic exercises messy sequences that small fixtures rarely anticipate (popup/scratchpad churn, config reloads, rapid two-axis drags, multi-output workspace transfers, delayed client commits, and `WindowsRefresh` timing).
2. Running a passive shadow reader alongside a real executing Longcat also serves as the **smallest real test of shared-source stall isolation** (step 3 of [zk-remediation0.gpt63a.md](file:///home/rektide/src/winstate/design/architecture/zk-remediation0.gpt63a.md#what-to-do-after-the-fixes)): verifying that a slow, failing, or detached read-only comparator never delays or disturbs the active writer.

This document proposes **#2: Live Passive Shadow Differential Mode** — an opt-in, single-socket, single-writer shadow comparator (plus optional wire trace recorder) layered cleanly over #1's pure [`zk_umbriel::diff`](/desktop/umbriel/src/diff.rs) and [`runner::diff`](/app/zk/src/runner/diff.rs) primitives.

---

## 2. Core Non-Negotiable Invariants

1. **Single compositor subscription.** Never open a second Unix socket subscription to Umbriel for the shadow arm. Two subscriptions observe different compositor pacing windows, reorder relative to local timers, and create false timing mismatches.
2. **Single writer.** The shadow arm owns **no** `EdgeActuator`, runs **no** capability probes, issues **no** `WindowsRefresh` requests, and never writes bytes to the compositor socket.
3. **Strict fault and backpressure isolation.** Communication from the primary runner to the shadow task uses a **bounded, non-blocking** channel (`try_send`). If the shadow task stalls, panics, or overflows its queue, the primary writer drops shadow events and continues unaffected. Shadow diagnostics **must never** share primary's fatal stdout queue ([`output.rows.try_send`](/app/zk/src/runner/mod.rs#L42-L48)), where a full queue terminates `zk longcat`.
4. **Zero cost when disabled.** With shadow flags off, no shadow task is spawned, no channel is allocated, and live `--backend umbriel` / `--backend winstate-umbriel` hot paths stay untouched.
5. **Reproducible failure artifacts.** Any live mismatch can be captured into #1's [`TraceStep`](/desktop/umbriel/src/diff.rs#L29-L65) JSONL format and replayed offline with `zk longcat diff` without a compositor.

---

## 3. Proposed Architecture & Tap Seams

```mermaid
flowchart LR
  compositor["Umbriel Socket (single subscription)"] --> primary_reader["Primary Reader (umbriel OR winstate-umbriel)"]
  primary_reader --> primary_runner["Primary Stock Runner + Single EdgeActuator"]
  primary_reader -. "non-blocking try_send (Arc<Observation>, at_ms)" .-> shadow_chan["Bounded Shadow Channel (cap 256, drop-on-full)"]
  primary_runner -. "non-blocking try_send (Tick, Intent, Receipt)" .-> shadow_chan
  shadow_chan --> shadow_task["Passive Shadow Task (reuses #1 Reducer/Control/comparators)"]
  shadow_task --> shadow_log["Dedicated Shadow Sink (--shadow-log file or stderr, drop-on-full)"]
  shadow_chan -. "optional --record-trace" .-> trace_file["TraceStep JSONL (replayable via zk longcat diff)"]
```

### Tap seam choice: directionality and what each direction proves

There are two directions a user can run live shadow comparison, and they test slightly different layers:

| Primary (`--backend`) | Shadow Arm | Tap Location | What It Proves Live |
| --- | --- | --- | --- |
| `umbriel` (legacy writer, **safest initial dogfooding**) | [`WinstateStockReducer`](/desktop/umbriel/src/winstate_stock.rs) + shadow `Control` | [`desktop/umbriel/src/source.rs`](/desktop/umbriel/src/source.rs) already receives every `umbriel_client::Observation` directly; cloning `Observation` is O(1) (`Frame.bytes` is `Arc<[u8]>`). **Zero changes to `winstate` or `umbriel-client`.** | Proves `UmbrielDecoder` + `ReactiveCollector` + `project_cut` + `Feedback`/`FrozenGeometry` parity on real desktop traffic while keeping the battle-tested legacy writer in charge. |
| `winstate-umbriel` (Winstate M3 writer, **pre-cutover gate**) | Legacy [`Reducer`](/desktop/umbriel/src/reducer.rs) + shadow `Control` | Requires a small, opt-in non-blocking observation tap hook on `UmbrielReactiveDriver` in `winstate-umbriel` (`Option<mpsc::Sender<(Duration, Observation)>>` using `try_send` inside `step()`). | Proves the **real live** `UmbrielReactiveDriver` + `FollowReader` + `AdmissionHandle` + `UmbrielRefreshHandle` + `attach_stock` loop against legacy `Reducer` on identical received frames. |

**Recommendation:** Support **both** directions behind one CLI surface, landing Direction 1 (`--backend umbriel --shadow-diff`) first with zero `winstate` changes, and adding the ~15-line opt-in `observation_tap` on `UmbrielReactiveDriver` for Direction 2 (`--backend winstate-umbriel --shadow-diff`) before cutting over the default backend.

> [!NOTE]
> Why tapping raw `Observation` at the subscription boundary also solves `WindowsRefresh`: when the primary arm runs `WindowsRefresh`, the compositor replies on the same native stream with an ordinary `windows` payload at a real receive position. Tapping at intake delivers that exact refreshed frame to the shadow arm at the exact same position without the shadow ever issuing a second refresh.

---

## 4. Synchronizing Shadow `Feedback` During Live Execution

This is the main subtlety of #2. In `--dry-run` mode, neither arm mutates the compositor, so feeding identical observations and timestamps guarantees synchronized state machines.

In **live executing mode** (where the primary writer actually resizes windows), a shadow `Control` that sees only observations will observe compositor height changes caused by the primary's own commands and misclassify them as **external user resize guidance** — incrementing shadow's `guidance` counter, mutating shadow's learned `active_share`, and causing permanent cascading divergence.

### Three explicit modes under `--shadow-diff`

| Mode | CLI Flag | What Is Compared | Handling Primary Writes |
| --- | --- | --- | --- |
| **Observe-only** | `--shadow-diff observe` | Full `compare_captures` on every frame (ready captures + non-ready safety invariants), plus full `Control` decision/intent/preference parity when `--dry-run` is also set. | When not `--dry-run`, skips shadow `Feedback` preference tracking (comparing only captures, groups, eligibility, and refusals) so live writes never poison shadow preferences. |
| **Mirrored execution** *(recommended default for `--shadow-diff`)* | `--shadow-diff mirror` | Full parity across captures, `FeedbackDecision`, compiled `IntentOutcome`, `Preference` updates, and `FeedbackAttempt` completions during live executing runs. | Primary mirrors its logical clock ticks and command lifecycle (`PrimaryIntent`, `PrimaryReceipt`) over the same ordered bounded channel so both `Control` instances stay on the exact same logical clock and receipt history. |
| **Trace-only capture** | `--record-trace <PATH>` | No shadow CPU on the live desktop; writes [`TraceStep`](/desktop/umbriel/src/diff.rs#L29-L65) JSONL (`epoch`, `frame`, `gap`, `tick`, `command_receipt`) for offline `zk longcat diff <PATH>` replay. | Can be combined with `--shadow-diff mirror` (or used standalone as a ring-buffer dump on mismatch). |

### Exact shadow event stream for `mirror` mode

All events travel on one FIFO bounded channel (`mpsc::Sender<ShadowEvent>`, capacity 256, `try_send` only), preserving causal order between observations, timers, and receipts:

```rust
pub enum ShadowEvent {
    /// Emitted in exact intake order when the primary processes an Observation.
    Observation { at_ms: u64, observation: umbriel_client::Observation },
    /// Emitted when primary evaluates a timer/quiet/convergence deadline at `at_ms`.
    Tick { at_ms: u64 },
    /// Emitted when primary's Control prepares an edge intent on `primary_capture`.
    PrimaryIntent {
        at_ms: u64,
        primary_capture: Arc<DesktopCapture>,
        primary_decision: FeedbackDecision,
        primary_intent: IntentOutcome,
    },
    /// Emitted when primary's EdgeActuator completes (Handled / Superseded / Unsent / Rejected / PossiblySent).
    PrimaryReceipt {
        at_ms: u64,
        key: CommandKey,
        outcome: CommandOutcome,
    },
    /// Emitted when primary shuts down cleanly so shadow flushes its summary.
    Shutdown { at_ms: u64 },
}
```

### Handling mid-run divergence without cascade noise

If the shadow arm disagrees with `PrimaryIntent` (e.g. primary compiled an edge while shadow returned `Wait` or compiled a different boundary/delta):

1. Record the exact `DiffMismatch::Intent` (and, if `--record-trace` or mismatch ring buffer is enabled, preserve the preceding window of `TraceStep`s).
2. Mark the shadow `Control` as **`DesyncedForAttempt`** until the active attempt completes (or the next quiet `Stable` baseline), continuing capture-level `compare_captures` checks in the meantime rather than applying a mismatched `PrimaryReceipt` into a shadow `Control` that has no matching pending command.
3. On the next clean `Epoch` / reacquisition (or after the primary attempt settles and shadow catches up on capture), report whether shadow preferences reconverged or diverged, then resume full mirrored comparison.

Passing primary's exact `at_ms` (derived from primary's monotonic `Instant::now()`) into every `ShadowEvent` ensures shadow timers use the **exact same logical clock** as primary — eliminating false mismatches from OS thread scheduling jitter around the 500 ms debounce boundary.

---

## 5. Known Benign Differences (Explicit Normalization Rules)

#1 already surfaced four concrete behavioral differences between legacy `Reducer` and Winstate M3 that must be handled explicitly rather than masked or misreported:

1. **Opaque `PublicationOrigin` and adapter-local `ObservationVersion`:**
   - Legacy `Reducer` increments `ObservationVersion` on `Observation::Epoch`; Winstate tracks epochs via `Gap` / `ReplaceSource` and ignores `Observation::Epoch`.
   - Reuse #1's `compare_captures` and [`normalize_decision` / `normalize_attempt`](/app/zk/src/runner/diff.rs) so `origin`, `basis_version`, and `observed_version` are normalized before equality checks.
2. **Transient `!is_ready()` lifecycle windows:**
   - On `Gap`: Winstate bumps `Epoch` immediately and clears stale rows; legacy retains stale rows until the next `Observation::Epoch`.
   - On `Gap` + `ReplaceSource` in live `attach_stock`: `zk_desktop::Epoch` can advance twice (`1 → 2` on `Gap`, `2 → 3` on `ReplaceSource`), whereas legacy sees `1 → 2`. (In Direction 2, shadow normalization must compare epoch continuity transitions rather than raw epoch integer after `ReplaceSource`, or align `attach_stock`'s `Gap` + `ReplaceSource` epoch step — see Open Question #1 below.)
   - On `missing floating` (`InvalidSnapshot`): legacy rejects pre-install (keeping old `stamp` and `Placement::Tiled`); Winstate installs `Placement::Unknown` and flips `windows_status.health = Stale(InvalidSnapshot)`. Both agree on `is_ready() == false`, `Stale(InvalidSnapshot)`, and `FamilyUnavailable`.
   - **Rule (matching #1's `DualReader`):** enforce full strict `compare_captures` whenever `primary.is_ready() || shadow.is_ready()`, and enforce safety/health/current-family invariants while both arms are `!is_ready()`.
3. **Numeric parsing strictness (`i32` vs `f64`):**
   - `umbriel-protocol::model::Window` deserializes `x/y/w/h` strictly as `i32`; Winstate's `RawWindowRow` accepts `f64`. Real Umbriel wire JSON always emits integer `x/y/w/h`; if a non-integer coordinate ever appeared on a live wire, `observe`/`mirror` will surface it honestly as a `CaptureMismatch`.
4. **In-flight `WindowsRefresh` overlap:**
   - Because primary suppresses `WindowsRefresh` while a command receipt is pending (landed in `a1fe9eec`), refreshed frames arrive cleanly between commands and enter the shadow stream in exact receive order.

---

## 6. Telemetry, Backpressure, & CLI Surface

### CLI flags (additive only, zero breaking changes)

On `zk longcat` ([`LongcatCommand`](/app/zk/src/commands/longcat.rs)):
- `--shadow-diff <observe|mirror>` — opt-in live passive shadow comparator (incompatible with `--umbriel-control conditional`, rejected explicitly at CLI parse/startup; niri also rejected explicitly with `InvalidInput`).
- `--shadow-log <PATH>` — destination for shadow JSONL records (`longcat-shadow-mismatch`, `longcat-shadow-status`, `longcat-shadow-summary`). Defaults to `stderr` if omitted so shadow telemetry **never** contends with or aborts primary's stdout diagnostic queue.
- `--record-trace <PATH>` — optional bounded non-blocking writer emitting #1-compatible `TraceStep` JSONL (can be used with or without `--shadow-diff`).

### Backpressure & failure rules

- Bounded channel capacity: `256` events (`try_send`).
- On `TrySendError::Full`: increment atomic `dropped_events`, do **not** block primary. Shadow task detects the discontinuity (`dropped_events > seen`), emits one `{"type":"longcat-shadow-status","state":"lagged","dropped":N}`, marks shadow `Control` resync-pending, and resets cleanly at the next baseline (or transitions to `state: "stopped_on_lag"` if `--shadow-fail-on-lag` is set in tests).
- On `shadow-log` write error or shadow task panic: log once to stderr if possible and exit the shadow task cleanly; **never** propagate shadow errors to primary's `Result` or cancel primary's shutdown restoration!
- On clean primary shutdown (`SIGINT` / `--limit`): send `ShadowEvent::Shutdown`, await the shadow task with a short bounded grace timeout (e.g. `500 ms` inside `shutdown_timeout_ms`), emit `longcat-shadow-summary` (`steps`, `ready_steps`, `mismatches_by_category`, `dropped_events`), and abort the shadow task if it exceeds the grace window.

---

## 7. Alternatives Considered

| Alternative | Why Not Selected |
| --- | --- |
| **Two independent compositor subscriptions** | Compositor frame pacing and socket read timing diverge under load, generating spurious timing mismatches unrelated to reader parity. |
| **Share primary's stdout `output.rows` queue** | [`runner/mod.rs`](/app/zk/src/runner/mod.rs#L42-L48) treats a full stdout queue as fatal for `zk longcat`. Shadow diagnostics must never kill an executing window manager controller. |
| **External comparator process over IPC** | Useful later for the [Shared Oracle](./winstate-road0.gpt63a.md) multi-process question, but adds transport framing and process lifecycle overhead before we even finish retiring `--backend winstate-umbriel`. |
| **Offline `#1` + `--record-trace` only (no live shadow)** | Cheapest runtime footprint, and worth keeping as a standalone flag (`--record-trace`), but doesn't give immediate live mismatch alerting or test in-process shadow stall isolation. |

---

## 8. Verification Plan & Cutover Gate

Before promoting `--backend winstate-umbriel` to `--backend umbriel`:

1. **Unit & adversarial schedule tests:**
   - **Stalled shadow isolation:** block the shadow task intentionally while primary processes 500 frames and executes commands -> verify primary completes with zero added latency, zero errors, and shadow reports `state: "lagged"` without disturbing primary's `EdgeActuator` or shutdown.
   - **Mirrored execution parity:** scripted peer with `Handled` and `Superseded` receipts + user resize guidance -> verify shadow `Control` tracks identical preferences (`neutral_weight`, `active_share`, `preference_generation`) with 0 mismatches.
   - **Non-vacuity:** inject a synthetic divergence into the shadow arm -> verify `longcat-shadow-mismatch` fires with exact field/category detail and primary execution stays completely unaffected.
   - **Trace round-trip:** record a live run via `--record-trace`, then replay the resulting file offline with `zk longcat diff <file>` -> verify identical step count and 0 mismatches.
2. **Live isolated headless compositor check:**
   - Run full [`umbriel_stock_feedback.sh`](/app/zk/tests/headless/umbriel_stock_feedback.sh) (all 5 cases: `sticky`, `basic`, `churn`, `matrix`, `reconnect`) in **both directions**:
     - `--backend umbriel --shadow-diff mirror --shadow-log <file>` → **0 mismatches, 0 dropped events**.
     - `--backend winstate-umbriel --shadow-diff mirror --shadow-log <file>` → **0 mismatches, 0 dropped events**.
3. **Real desktop soak & cutover:**
   - Dogfood `--backend umbriel --shadow-diff mirror --shadow-log ...` (then `--backend winstate-umbriel --shadow-diff mirror`) on a live desktop session; once zero capture/decision/intent/preference mismatches hold across real usage, switch `--backend umbriel` to Winstate M3 and retire `--backend winstate-umbriel` + legacy `Reducer`.

---

## 9. Open Questions for External Review

1. **Epoch numbering on `Gap` + `ReplaceSource` in Direction 2:** Live `attach_stock` currently increments `zk_desktop::Epoch` on `Gap` *and* again on `ReplaceSource` (`1 → 2 → 3`), whereas legacy `Reducer` increments once on `Observation::Epoch` (`1 → 2`). Should Direction 2 normalize `Epoch` equality to monotonic-change parity across reconnects, or should we align `attach_stock` first so a single reconnect advances `Epoch` once (`1 → 2`) in both readers?
2. **Direction 2 tap seam in `winstate-umbriel`:** Is an opt-in non-blocking `observation_tap: Option<mpsc::Sender<(Duration, Observation)>>` on `UmbrielReactiveOptions` the right low-footprint hook for shadowing legacy behind live `UmbrielReactiveDriver`, or should Direction 2 wait until `UmbrielSourceSession` exposes a generic read-only raw-wire tap?
3. **Mismatch dump behavior:** Should `--shadow-diff mirror` automatically keep a small in-memory ring buffer (e.g. last 64 `TraceStep`s) and write a self-contained replayable `.jsonl` snippet on the first mismatch when `--shadow-log` is configured, or keep `--record-trace <PATH>` strictly separate and explicit?
4. **Scope of `observe` vs `mirror`:** Is `observe` needed as a separate mode if `mirror` already handles `--dry-run` cleanly (by simply receiving zero `PrimaryIntent` / `PrimaryReceipt` events), or is having a lightweight capture-only `observe` mode useful when debugging without running two `Feedback` state machines?

---

## Addendum (2026-12-23): Adopted Leaner Design & Cutover-Gate Receipts

Following external review in [shadow-review0.gpt63a.md](file:///home/rektide/src/winstate/design/architecture/shadow-review0.gpt63a.md) (backed by [shadow-probe0.gpt63a.py](file:///home/rektide/src/winstate/design/architecture/shadow-probe0.gpt63a.py)), we adopted the leaner architecture instead of building a second live mirrored `Feedback` controller as a prerequisite for cutover.

### Adopted design refinements

1. **`observe`-only live shadow (`--shadow-diff observe`), deferred `mirror`:**
   - `--shadow-diff observe` is the sole implemented live shadow mode; `mirror` is deferred unless live dogfooding warrants full runner-operation mirroring.
   - Explicitly rejected with `InvalidInput` on `--backend niri` and `--umbriel-control conditional` (both in `zk longcat` and `zk generate-systemd`).
   - `--shadow-log <PATH>` routes `longcat-shadow-mismatch`, `longcat-shadow-status`, and `longcat-shadow-summary` JSONL to a dedicated file (defaulting to `stderr` when omitted), completely isolated from primary's fatal `output.rows` stdout queue.
2. **Primary-outcome intake tap (Direction 1) & private `#[doc(hidden)]` reverse tap (Direction 2):**
   - **Direction 1 (`--backend umbriel --shadow-diff observe`):** [`subscribe_with_tap`](/desktop/umbriel/src/source.rs) emits one non-blocking `IntakeTapEvent` per raw `Observation` carrying `run_id`, `connection` serial, `at_ms`, `Arc`-cloned `Observation`, and actual `PrimaryIntakeOutcome` (`Ignored`, `Rejected`, `Updated`, `Lost`), compared against [`WinstateStockReducer`](/desktop/umbriel/src/winstate_stock.rs).
   - **Direction 2 (`--backend winstate-umbriel --shadow-diff observe`):** [`UmbrielReactiveDriver::set_raw_tap`](file:///home/rektide/src/winstate/backend/umbriel/src/reactive.rs) (`#[doc(hidden)]`, no public raw-stream commitment) emits `RawTapRecord` keyed by `CommitSeq` alongside [`attach_stock_with_tap`](/desktop/umbriel/src/winstate_stock.rs)'s `AttachTapEvent`; the passive shadow correlates both by `CommitSeq` and compares `attach_stock`'s actual emitted `DesktopCapture`/outcome against legacy [`Reducer`](/desktop/umbriel/src/reducer.rs).
3. **Connection-serial continuity intervals & single epoch retirement:**
   - Raw `(epoch, position)` values are preserved for diagnosis while `connection` serials map each new subscription onto a monotonic logical continuity interval before legacy replay, and `Gap` + `ReplaceSource` performs a single epoch retirement (`a87ebd12`).
4. **Writer evaluation telemetry + bounded items & bytes isolation:**
   - Primary [`runner/stock.rs`](/app/zk/src/runner/stock.rs) updates lock-free atomic counters on every evaluation (`evaluations`, `holds`, `rejected_preparations`, `actual_sends`, `superseded`, `completions`) reported in `longcat-shadow-summary`.
   - Both shadow and trace queues enforce bounded items (`256`) **and** bounded retained bytes (`4 MiB`) via RAII byte reservations (`QueuedItem::drop`) on dedicated OS threads (`zk-shadow`, `zk-trace`). Any overflow drops non-blockingly, increments `dropped_events`/`dropped_bytes`, marks `inconclusive: true`, emits `longcat-shadow-status` (`state: "lagged"`), and suspends parity claims until a clean post-gap epoch reset. Sink errors, unwritable paths, or panics exit isolated without affecting primary; shutdown waits up to a bounded `500 ms` grace window.
5. **Explicit bounded `--record-trace <PATH>` & inconclusive-aware `zk longcat diff`:**
   - [`TraceStep`](/desktop/umbriel/src/diff.rs) adds `header` (`version: 1`, `run_id`, `backend`, `started_at_ms`, effective `config`), `missing_range` (`at_ms`, `dropped_events`, `dropped_bytes`), and `end` (`at_ms`, `complete`, `dropped_events`, `dropped_bytes`) while remaining backwards compatible with existing headerless traces such as [`real_umbriel_trace.jsonl`](/app/zk/tests/fixtures/real_umbriel_trace.jsonl).
   - [`runner/diff.rs`](/app/zk/src/runner/diff.rs) reports `inconclusive`, `missing_ranges`, `has_header`, and `has_end` in `DiffReport`, stops claiming parity across/after a `missing_range`, and exits non-zero on inconclusive traces.

### Verification receipts (pre-cutover gate — both backends intact)

- **Commits:** Winstate `b246a094` (`#[doc(hidden)] RawObservationTap`), ZK `c884f7ae` (live passive `observe` shadow, bounded `--record-trace`, inconclusive-aware `diff`, tests). Default `--backend umbriel` and legacy `Reducer` remain intact pending human cutover approval.
- **Automated suites & probes:**
  - Winstate M3 offline nextest: **99 passed** (6 M3 crates) + **39 passed** (`winstate-umbriel --features reactive`) + **25 passed** (`winstate-umbriel --no-default-features --features model`); strict `clippy --all-targets -- -D warnings` passed.
  - ZK offline nextest (`--workspace --all-features`): **371 passed, 2 skipped** (including stalled-sink byte-bound/shutdown isolation, Direction 1 & 2 reconnect + non-vacuity, trace round-trip, and truncated/`missing_range` inconclusive tests); strict `clippy --all-targets -- -D warnings` and `--no-default-features --features niri|umbriel` checks passed.
  - Astra probes: `shadow-probe0.gpt63a.py` (0 mismatches; `active`/`scratchpad`/`floating` refused identically on both backends) and `zk-remediation-probe0.gpt63a.rs` passed with zero regressions.
- **Isolated headless compositor (`~/src/umbriel-working/build-debug/umbriel`) cutover scorecard:**
  - `umbriel_stock_feedback` (all 5 cases / 11 `zk longcat` runs: `sticky`, `basic`, `churn`, 7 `matrix` cases, `reconnect`):
    - **Baseline (`--backend winstate-umbriel`, no shadow):** PASS in `75.32s` (evidence `native.WWyifSS6`).
    - **Direction 1 (`--backend umbriel --shadow-diff observe`):** PASS in `74.45s` — **1,181** compared frames, **957** eligible frames, **305** actual sends, **0** superseded, **167** completions, **0** dropped events, **0** mismatches, `inconclusive: false` across all 11 runs (evidence `native.RXsrz6r6`).
    - **Direction 2 (`--backend winstate-umbriel --shadow-diff observe`):** PASS in `74.11s` — **1,179** compared frames, **955** eligible frames, **305** actual sends, **0** superseded, **168** completions, **0** dropped events, **0** mismatches, `inconclusive: false` across all 11 runs (evidence `native.DSAGHHZN`).
  - Sanity checks: `umbriel_longcat` (`winstate-umbriel`, `3.66s`), `umbriel_place` (`2.57s`), and `umbriel_rows` (`0.93s`) all PASS.
