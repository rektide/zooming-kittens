---
type: Reference
title: Terminal remote control and focus zoom policy
description: Target-bound kitty authentication, niri and Umbriel focus zoom, acknowledged-effect reversal and bounded shutdown.
resource: terminal/README.md
status: implemented
generated: { at: 2026-10-15, by: 'model:zai-coding-plan/glm-5.3#high' }
updated: { at: 2026-12-29, by: 'model:google/gemini-neon#xhigh' }
sources:
  - resource: agy://4cea8993-4c88-491b-b95e-1d290521f605
    title: Add sticky-columns, shared composable trigger filters (ignore_floating and ignore_workspace_switch, both defaulting to true), and independent selected/unselected font zoom controls for Zoomer across niri and Umbriel
  - resource: opencode://ses_e310ffa7fffeeG5JUHl4w0WCiE
    title: Implement Umbriel focus zoom, correct failed-focus blur, replace external-helper auth with target-bound key discovery and verify feature isolation
  - resource: file:///home/rektide/archive/kovidgoyal/kitty/kitty/child.py
    title: Native Child.get_final_env sets the owning KITTY_PID and instance KITTY_PUBLIC_KEY together
  - resource: file:///home/rektide/archive/kovidgoyal/kitty/docs/rc_protocol.rst
    title: Native password encryption and versioned Base85 public-key protocol
  - resource: file:///home/rektide/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/kitty-rc-0.5.0/src/client.rs
    title: Explicit public_key bypasses the external helper before Encryptor creation
  - resource: file:///home/rektide/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/kitty-rc-0.5.0/src/bin/kitty-pubkey-db.rs
    title: Helper TSV stores PID and timestamp but lacks native process-instance association
  - resource: file:///home/rektide/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/base85-2.0.0/src/lib.rs
    title: RFC-1924 alphabet and unchecked decoder arithmetic motivating checked key-word validation
  - resource: opencode://ses_ec3316eefffejmDBXbZ28spBd7
    title: Complete native focus-feed integration and replace the retired legacy bridge reference
  - resource: opencode://ses_ec310f020ffe5d6kIV42ehdO2z
    title: Bounded application and terminal extraction, neutral focus bridge and scoped verification
  - resource: opencode://ses_ec3144533ffeIEijLxykcDnn0V
    title: Corrected zoom stepping, failure honesty and amount validation in the terminal crates
  - resource: ../design/remake/architecture0.gpt6a.md#domain-grouped-workspace
    title: Approved domain grouping and dependency direction
---

# Terminal domains

- [`kitty`](kitty/src/lib.rs), package `zk-kitty`, owns remote control,
  process/socket/password discovery helpers, connection configuration and
  kitty.conf font parsing. `RegistryConfig` is a plain value type; the
  application converts its loaded configuration into it. The single baseline
  font-size `OnceLock` remains in `kitty::conf_parser`.
- [`zoomer`](zoomer/src/lib.rs), package `zk-zoomer`, owns `ZoomConfig`,
  `ZoomFocusSizing`, `ZoomType` and the resizer policy over any `FontPort`
  transport. Its input is a stream of `FocusEvent::Focus` or `FocusEvent::Blur`,
  each carrying a `FocusTarget { id: String, pid: Option<i32> }`. IDs are opaque
  diagnostic labels, not niri IDs. Blur carries the original terminal target.
  Neither crate depends on niri.

The [application bridge](../app/zk/src/commands/zoomer/focus.rs) derives focus
transitions from native niri or Umbriel desktop captures. It preserves the original
blur target, handles explicit no-focus and deletion, filters without losing blur,
and reports bounded-delivery/source loss. Default mode still uses niri;
`zoomer --backend umbriel` explicitly selects Umbriel. Both use the same
registry, bridge and font policy, independently of
[Longcat's layout runner](../app/zk/src/runner/README.md).
File/environment/CLI loading stays in
the [app config module](../app/zk/src/config.rs), and manual font command
presentation remains in the app.

## Run alongside Longcat on Umbriel

```sh
cargo build -p zooming-kittens --no-default-features --features umbriel,kitty
target/debug/zk zoomer --backend umbriel --zoom-additive 3 --zoom-step-size 3
```

This explicit initial setting adds 3 points on focus and subtracts 3 on blur,
in one command each. It changes no config file or service and does not install
anything. The CLI defaults remain backend `niri`, app ID `kitty`, step size 1;
without a configured zoom mode, no font commands are sent. See the
[project usage guide](../README.md#zoomer) for the three existing modes.

The source uses Umbriel's stock subscription and native endpoint discovery;
no layout control extension or compositor mutation is needed. Opaque text
window IDs remain diagnostic labels. The reported PID is resolved to a kitty
master, checking the supplied process itself before at most 19 ancestors.
Whitespace/parentheses in Linux process names do not corrupt the parent lookup,
and each command rechecks ancestry rather than trusting a PID cache.
Only that master's `kitty-<pid>.sock` is selected in `XDG_RUNTIME_DIR` (otherwise
the current UID's runtime directory, with `/tmp` only when runtime discovery
is unavailable). No other kitty instance is substituted if the socket is absent.
Kitty remote control and its existing authorization must already be configured;
the password is read from `$XDG_CONFIG_HOME/kitty/rc.password` (normally
`~/.config/kitty/rc.password`). Password contents and raw remote error replies
are not logged.

### Target-bound password authentication

[`kitty::public_key`](kitty/src/public_key.rs) discovers the public key without
installing or executing `kitty-pubkey-db`. Native kitty launches each terminal
child with **both** `KITTY_PID` and `KITTY_PUBLIC_KEY`; the master's own inherited
environment may instead describe another kitty. Discovery therefore ignores
the caller's and master's environment, follows only the selected master's
bounded direct-child census, and accepts keys only from stable, same-UID direct
children whose `KITTY_PID` equals that master. It never scans all processes,
descends into grandchildren, reads command lines or queries a live terminal.

All matching candidate keys must agree. Missing, malformed, conflicting,
unreadable or raced credentials stop that command rather than falling back to
another terminal. Validation requires protocol `1`, exactly 32 Base85-decoded
bytes and checked Base85 word arithmetic. Discovery limits are 64 target
threads, 128 unique direct children, 256 KiB per child environment and 1 MiB
total environment bytes. It streams only the two named fields into retained
values; unrelated environment entries are discarded without logging.

The resulting `TargetPublicKey` retains an open process-directory guard plus
UID/start-time/directory identity. The registry verifies that binding before
and after connection setup and before every send, and supplies an explicit
`.public_key(...)` to kitty-rc. Guards survive connection reaping; a reused PID
cannot silently obtain new credentials and inherit this run's font-restoration
debt. Such a target is refused until a new registry/run is deliberately started.
The helper's PID-only TSV and `~/.config/kitty/key.pub` are not fallback stores.

Diagnostics identify the failure class (missing target key, malformed/ambiguous
key, process change, permission denied, timeout, encryption, protocol or remote
authorization refusal), never the key, password, encrypted payload or arbitrary
remote error text. A readable direct-child environment is required; restrictive
procfs permissions or a master without suitable children fail closed. No shell
startup hook, key database, helper installation or configuration change is needed.

The parent's first live trial established that the target Unix socket was
connectable, but library setup failed because the helper executable was absent;
no font send succeeded. The replacement is verified with synthetic proc fixtures
and a fake Unix socket, including an empty `PATH` and invalid inherited key.
Live retesting of this correction remains the parent's responsibility.

### Focus acquisition, sticky-columns, and trigger guards

Zoomer's focus bridge ([`focus.rs`](../app/zk/src/commands/zoomer/focus.rs))
runs on the shared 3-stage trigger/filter pipeline
([`trigger.rs`](../app/zk/src/trigger.rs)): freshness & scope gate, independent
guards (`ignore_floating` and `ignore_workspace_switch`), and scope transition
(`follow-focus` or `sticky-columns`). All three `[zoom]` settings are configured
independently of `[longcat]` via TOML, `ZK_ZOOM__*` environment variables, or
CLI flags (`--zoom-focus-sizing` / `--focus-sizing`, `--zoom-ignore-floating` /
`--ignore-floating`, `--zoom-ignore-workspace-switch` /
`--ignore-workspace-switch`, plus `--*-no-ignore-*` negations). Defaults are `focus_sizing = "follow-focus"`, `ignore_floating = true`, and
`ignore_workspace_switch = true` (both guards can be opted out independently via
`--no-ignore-*`, `=false`, env, or TOML).

- **`ignore_floating`:** while a floating, scratchpad, or unknown-placement
  window has focus (including same-ID tile-to-float transitions or dangling
  active keys), the reducer holds and emits zero blur/focus events. Returning to
  the already-zoomed window emits zero events; moving to a different tiled
  window blurs the prior zoomed terminal and zooms the new one.
- **`ignore_workspace_switch`:** requires both `windows` and `workspaces`
  families to be current in the same epoch. Switching workspaces (regardless of
  windows-vs-workspaces arrival order) and empty-workspace round-trips hold and
  emit zero events, retaining each workspace's zoomed terminal independently.
  Moving focus within the destination workspace triggers scoped to that
  workspace alone; combining `sticky-columns` with `ignore_workspace_switch`
  arms the landing column during the hold so the first row move triggers
  immediately.
- **`sticky-columns`:** supported on both niri and Umbriel, requiring both
  `windows` and `workspaces` families to be current in the same epoch and
  tracking the focused window's reported tiled column (workspace, column
  position, and ordered members, excluding floating, tabbed, fullscreen,
  maximized, and minimized states):
  - Startup, lateral column moves, workspace switches (regardless of windows vs
    workspaces arrival order), floating or unfocused windows, and column
    topology changes only arm or disarm the cursor and emit zero font events.
  - Navigating between distinct rows within the same unchanged multi-window
    column blurs any other zoomed terminal in that column (including across
    mixed-app rows or after re-entering on another row) and focuses the new row
    when it matches `app_id`, while leaving zoomed terminals in other columns
    and workspaces untouched.
  - When a non-neutral unselected target is configured (`additive_unselected`,
    `multiplicative_unselected`, or `absolute_unselected`), every unselected
    matching sibling in that active column — including rows never previously
    focused — is blurred on qualifying row navigation while other columns and
    single-window columns remain untouched. If sibling windows later close and
    leave a previously shrunk terminal alone in a single-window column,
    `sticky-columns` holds rather than re-zooming that single-window column
    automatically until another window joins it or SIGINT restores acknowledged
    offsets.
- **Unselected sibling sweeps across trigger domains:** when
  `ZoomConfig::has_non_neutral_unselected()` is `false` (unselected omitted,
  additive `0.0`, or multiplicative within `0.001` of `1.0`), `FocusProjection`
  preserves legacy focused-only event emission with zero extra sweeps. When
  `true`, sweeps follow the active `TriggerDomain`:
  - `Column`: blurs every unselected in-scope member of the active column on
    each qualifying row move (so failed or partial blurs retry while already
    settled siblings are O(1) no-ops in `ZoomResizer`).
  - `Workspace` (`follow-focus` + `ignore_workspace_switch`): blurs outgoing
    zoomed windows and sweeps unnotified in-scope windows on the active
    workspace only, leaving other workspaces untouched.
  - `Global` (`follow-focus`): sweeps unnotified in-scope windows once on
    startup or appearance, and on subsequent focus transitions blurs only
    outgoing and newly arrived windows without re-sweeping already-notified
    background windows.
  - In all domains, `ignore_floating` restricts sweeps to `Placement::Tiled`
    windows (never shrinking background floating or scratchpad terminals),
    blurs are emitted before focus in the same indivisible transition slot, and
    shared-PID siblings never blur the currently selected PID or emit duplicate
    blurs for the same PID within one transition.
- Orderly SIGINT shutdown still restores every acknowledged font offset across
  all columns and workspaces (both boosted selected terminals and shrunk
  unselected terminals) so restarting Zoomer cannot compound previous
  adjustments.

Acquisition binds the first current windows census (and current workspaces
census whenever `sticky-columns` or `ignore_workspace_switch` is enabled — i.e.,
by default), not Umbriel's unseen epoch-0 placeholder. Exactly the pristine initial Umbriel
`EpochChanged` marker is permitted; later discontinuities, stale captures, epoch
changes, lag and source closure stop control. Startup checks queued continuity
evidence before using the latest capture, so a healthy reconnect cannot hide
prior loss and synthesize focus. Native observation remains bounded (64 semantic
updates by default), with a separate 32-slot transition queue; one slot holds
one indivisible transition (blurs then optional focus).
Overflow stops the zoomer rather than coalescing or blocking behind kitty I/O.

### Orderly shutdown is not desktop blur

Send **SIGINT** (Ctrl-C), not SIGTERM/SIGKILL, to request restoration. The zoomer
stops admitting focus work, lets the one started command settle, discards its
unsent animation tail and queued focuses, then reverses the net adjustments this
run actually received acknowledgments for (`OwnedEffect::inverse`). Already-balanced
effects within `1e-9` need no extra command (preventing phantom restores from
stepped floating-point round-trips). Restoration uses relative inverses, not a
saved absolute size: boosted linear offsets reverse with `-`, shrunk linear
offsets reverse with `+`, multiplicative factors `> 1.0` reverse with `/factor`,
and subunit multiplicative factors `0.0 < factor < 1.0` reverse with
`*(1.0 / factor)`. Additive zoom therefore does not reset manual font-size
changes. Restoration has a 15-second deadline, followed by bounded source
shutdown (3 seconds).

Source loss is still **not** evidence of blur and does not trigger speculative
restoration. A lost reply, refused restore, deadline expiry or abrupt termination
can leave a font adjustment behind; errors do not claim rollback. Inspect and
correct that state before restarting. Existing registry retry/transport ambiguity
is not redesigned here.

## Zoom transition semantics

Kitty's `set-font-size` remote command accepts an increment operator (`+`,
`-`, `*`, `/`) and a positive float size and applies `old <op> size`
atomically, so every adjustment — fractional, additive or multiplicative — is
one remote command. [`zoomer::plan`](zoomer/src/plan.rs) is the pure planner
that decides those commands; the resizer executes them and commits state.

- **Steps split changes, they do not define totals.** `step_size` is the
  maximum magnitude of an intermediate command, used to smooth visible
  transitions. The final command carries the exact remainder, so the applied
  sum (additive/absolute) or product (multiplicative) always equals the
  intended change. The inherited `ceil`-based code overshot targets, and its
  `u32` cast silently dropped fractional steps — `step_size 0.5` sent zero
  commands while recording the full adjustment.
- **Non-progressing steps collapse to one exact command.** A multiplicative
  step `<= 1` — including the historical default `1.0` — cannot move the
  factor toward its target; the inherited loop multiplied by `*1.0` forever.
  Plans that would need more than `MAX_PLAN_STEPS` (128) commands also
  collapse. Every plan is finite by construction.
- **Failed commands do not advance state falsely.** Commands are applied in
  order; the first result that is not `Success` stops the plan. The tracked
  size, factor, and owned linear offset advance only by the acknowledged
  portion. Both selected (`Focus`) and unselected (`Blur`) transitions plan
  from the acknowledged state: additive deltas are `desired_offset -
  linear_offset`, so a failed or partial focus never subtracts from the user's
  font on blur, and a failed or partial blur (when shrinking unselected
  terminals) never adds to the user's font on a subsequent focus. Lost replies
  remain uncertain, not proof that a command was never applied.
- **Amounts are validated before commands.** `ZoomConfig::validate` enforces a
  single active zoom mode across both selected and unselected fields and
  rejects nonfinite values, non-positive `step_size`, non-positive `absolute` /
  `absolute_unselected` targets, and non-positive `multiplicative` /
  `multiplicative_unselected` factors (negative, zero, and positive finite
  additive values and positive multiplicative factors `< 1.0`, `== 1.0`, or
  `> 1.0` are all valid). The planner enforces full config validation before
  emitting commands, returning `Invalid` for unusable state, and `zk-kitty`
  rejects nonfinite or non-positive amounts and unknown increment operators
  before building a command. A nonfinite tracked size is treated as untracked
  and replanned from the baseline rather than poisoning later transitions.
- **Independent selected and unselected targets.** `Focus` moves a window to
  its selected target (`absolute`, `additive`, or `multiplicative`, defaulting
  to `kitty.conf` baseline, `0.0`, or `1.0` when omitted); `Blur` moves a
  window to its unselected target (`absolute_unselected`,
  `additive_unselected`, or `multiplicative_unselected`, likewise defaulting to
  baseline, `0.0`, or `1.0` when omitted). An untracked size starts from the
  configured baseline with the historical `12.0` fallback. Note that kitty
  internally clamps font sizes at its own minimum if extreme negative additive
  offsets are configured.

Verification on 2026-11-12: `cargo nextest run -p zooming-kittens -p zk-kitty
-p zk-zoomer --all-features` passed 136 tests (58 terminal, 78 application).
Fixtures cover helper-free explicit-key connection, target-vs-inherited keys,
missing/malformed/ambiguous credentials, process races/PID reuse, bounded
discovery and failed/partial-focus blur safety, as well as opaque Umbriel
IDs/PIDs, initial acquisition before/after feed startup, queued loss/reconnect,
bounded delivery, process/socket targeting, partial/refused commands, shutdown
inverse effects and SIGINT-style stopping during/between commands without
draining queued focus. No live kitty mutation was performed in this session.

Application nextest feature matrix (`--no-default-features`): none **11**,
kitty **17**, niri+kitty **47**, umbriel+kitty **61**, all **78** tests passed.
Scoped `cargo clippy -p zooming-kittens -p zk-kitty -p zk-zoomer --all-targets
--no-default-features [FEATURES] -- -D warnings` passed all five combinations.
`cargo tree` also verified Umbriel+kitty has neither `zk-niri` nor `niri-ipc`,
niri+kitty has no `zk-umbriel`, and kitty-only/empty builds omit desktop adapters.

## Remaining limitations

Policy state is tracked by PID, with registry instance guards refusing PID reuse,
not kitty OS-window identity: multiple OS windows in one
kitty master are not independently addressed by this bridge. The resizer holds
a per-window state map while awaiting commands; multiple PIDs are handled
sequentially. Absolute zoom retains its existing kitty.conf-baseline semantics,
not a query of each terminal's arbitrary current size. The `Failed`
`ZoomingResult` variant is still never produced by the registry. These are
deliberately out of scope for this backend composition.

## Extraction notes

Verification used scoped `cargo check --all-targets --all-features` and
`cargo nextest run` for the app and the three extracted domain crates. No live
kitty mutation was performed.
