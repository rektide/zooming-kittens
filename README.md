---
type: Project
title: zooming-kittens
description: Compositor-driven window sizing and terminal font automation.
resource: README.md
status: maintained
sources:
  - resource: agy://4cea8993-4c88-491b-b95e-1d290521f605
    title: Add sticky-columns, shared composable trigger filters (ignore_floating and ignore_workspace_switch, both defaulting to true), and independent selected/unselected font zoom controls for Zoomer and stock Longcat
  - resource: opencode://ses_dc637a79fffenejM95D47UYx8a
    title: Implement default sticky-column sizing on stock Umbriel without restructuring Longcat
  - resource: "opencode://ses_de8d5392fffeAq1N9nBVfnWGtH"
    title: Distinguish the proposed combined Oracle service from today's generated units
  - resource: opencode://ses_df43b4a02ffeEpV2bC82q2fYyF
    title: Use WinState for anchor-relative placement and serve the layout over handle-off
  - resource: opencode://ses_e310ffa7fffeeG5JUHl4w0WCiE
    title: Document explicit Umbriel kitty zoom and independent backend feature selection
  - resource: opencode://ses_e32c4da49ffekNe2490gCdHuLp
    title: Deliver ordinary stock Feedback application composition, explicit conditional routing, configuration and scripted acceptance
  - resource: opencode://ses_e9a70a796ffelZmIZrb9Zxlb4f
    title: Independent backend feature implementation and renewed Umbriel Longcat work
  - resource: opencode://ses_ec3316eefffejmDBXbZ28spBd7
    title: Longcat remake design, implementation integration and workspace usage updates
  - resource: opencode://ses_df5dda62affePm2p4FGEpM2rZ4
    title: Kubeless 0.42.0 adoption and corrected verification section
  - resource: opencode://ses_deb35da12ffeo4lWcavGbO4DbN
    title: Add whole-workspace reordering with signed distances, row ordinals, and explicit Umbriel IDs
---

# zooming-kittens

> Compositor-driven window sizing and terminal focus automation

Zooming-kittens uses native desktop streams for focus-driven window sizing and
[kitty](https://sw.kovidgoyal.net/kitty/) font control. Longcat supports
[niri](https://github.com/YaLTeR/niri) by-ID height changes and stock Umbriel
feedback through the sibling `umbriel-rs` libraries. Bespoke conditional Umbriel
allocation remains an explicit alternative.

## Features

### Place a window beside an anchor (Umbriel)

`zk place` takes the **currently active window** and puts it immediately below
an existing tiled window, even if it starts in another column or workspace.
Use `--direction above` to insert before the anchor instead.

```sh
zk oracle                                # keep this running in the graphical session
zk place --dry-run --title 'Build log'   # preview from another terminal or keybinding
zk place --title 'Build log'             # execute in this client
zk place --direction above "$anchor_id"  # IDs come from `umbriel windows --json`
zk place --oneshot --title 'Build log'   # same operation without the daemon
```

An exact title must identify one window; add `--app-id` to narrow it down.
An ordinary floating source is tiled first on the destination workspace. Set
`direction = "above"` in the `[place]` table or `ZK_PLACE__DIRECTION=above`
for a different default. See [placement](doc/placement.md) for supported layouts,
socket selection, how verification works and what happens if focus changes.

### Move whole workspace rows (Umbriel)

`zk rows` reorders entire workspaces on their current outputs, without moving
windows between workspaces or needing a daemon.

```sh
zk rows list                                # sorted workspace IDs and names as JSON
zk rows -n -2                               # move the focused row up two slots
zk rows 4 5 -n 2 --dry-run                   # preview moving the fourth and fifth rows down
zk rows 3 -n 12 --dry-run                   # preview moving row 3 down, stopping at the bottom
zk rows u:16 -n -2 --dry-run                # select native ID suffix 16 on the preferred monitor
zk rows u:DP-3:16 -n -2 --dry-run           # select an exact native ID from your own list
```

`move` is optional when you give row selectors, `-n`, or `--dry-run`. Bare
`zk rows` shows help without moving anything. On stock Umbriel, moving an
inactive row first switches to it. See [workspace rows](doc/workspace-rows.md)
for boundary behavior, verification, and the planned inline picker.

### Zoomer

Automatically adjusts terminal font size for selected and/or unselected windows. Three zoom strategies (only one mode may be active across both selected and unselected targets; omitting either side leaves that side at baseline):

| Mode | Selected flag | Unselected flag | Behavior |
|------|---------------|-----------------|----------|
| **Additive** | `--zoom-additive 6` | `--zoom-additive-unselected -2` | Apply point offset for selected (default `0`) and unselected (default `0`) |
| **Multiplicative** | `--zoom-multiplicative 1.5` | `--zoom-multiplicative-unselected 0.85` | Apply positive factor for selected (default `1.0`) and unselected (default `1.0`) |
| **Absolute** | `--zoom-absolute 18` | `--zoom-absolute-unselected 10` | Set font size for selected and/or unselected (default `kitty.conf` baseline) |

Use `--zoom-step-size` to break large adjustments into smaller increments for smoother transitions (or set it equal to the full delta to apply in one command without intermediate redraws). Negative values (such as `--zoom-additive-unselected -2`) can be passed directly without `=`. Setting a non-neutral unselected target sweeps unselected terminals in the active trigger domain (the active column in `sticky-columns`, the active workspace with `ignore_workspace_switch`, or all in-scope terminals in global `follow-focus`), while neutral unselected values (`0`, `1.0`, or omitted) preserve the legacy focused-only behavior with zero unselected sweeps.

By default, Zoomer follows every focus change (`follow-focus`). Pass
`--zoom-focus-sizing sticky-columns` (or `--focus-sizing sticky-columns` on
`zk zoomer`), set `ZK_ZOOM__FOCUS_SIZING=sticky-columns`, or configure
`[zoom] focus_sizing = "sticky-columns"` to trigger font changes only when
moving between rows within the same tiled column. Startup, lateral column moves,
workspace switches, and floating/tabbed/maximized windows leave each column's
achieved font sizes untouched.

Two independent trigger guards compose with either Zoomer policy (both default
`true`, independent of `[longcat]`; opt out with `--no-ignore-*`, `=false`, env,
or TOML):

- **Ignore floating** (`--zoom-ignore-floating` / `--zoom-no-ignore-floating`,
  aliases `--ignore-floating` / `--no-ignore-floating` on `zk zoomer`,
  `ZK_ZOOM__IGNORE_FLOATING`, `[zoom] ignore_floating`): holds current font
  sizes while a floating, scratchpad, or unknown-placement window has focus
  (including same-ID tile-to-float transitions) and excludes floating background
  terminals from unselected sweeps. Returning to the same zoomed window emits
  zero commands.
- **Ignore workspace switch** (`--zoom-ignore-workspace-switch` /
  `--zoom-no-ignore-workspace-switch`, aliases `--ignore-workspace-switch` /
  `--no-ignore-workspace-switch` on `zk zoomer`,
  `ZK_ZOOM__IGNORE_WORKSPACE_SWITCH`, `[zoom] ignore_workspace_switch`): holds
  across workspace switches (and empty-workspace round-trips) until focus moves
  within the destination workspace, scoping unselected sweeps and retained zoom
  state to each workspace independently.

```bash
# Additive zoom: +6pt on focus, -6pt on blur
zk --zoom-additive 6

# Absolute: always use 18pt for the focused terminal
zk zoomer --zoom-absolute 18

# Multiplicative with stepped transitions
zk zoomer --zoom-multiplicative 1.5 --zoom-step-size 2

# Umbriel: +3pt on row moves within a column, leaving other columns sticky
zk zoomer --backend umbriel --zoom-focus-sizing sticky-columns --zoom-additive 3 --zoom-step-size 3

# Keep the selected terminal at baseline and shrink unselected siblings by -2pt in sticky columns
zk zoomer --backend umbriel --zoom-focus-sizing sticky-columns --zoom-additive 0 --zoom-additive-unselected -2 --zoom-step-size 2

# Follow-focus with unrestricted global triggers (opting out of both default guards)
zk zoomer --backend umbriel --no-ignore-floating --no-ignore-workspace-switch --zoom-additive 3 --zoom-step-size 3
```

Backend selection defaults to niri. Use Ctrl-C/SIGINT for orderly restoration
of this run's acknowledged font adjustments; source loss is not synthetic blur.
See the [terminal contract](terminal/README.md#run-alongside-longcat-on-umbriel)
for discovery, bounded delivery, shutdown deadlines and limitations.

### Longcat

Uses Taffy to allocate content space within reported compositor groups. The focused
window gets an emphasized share; siblings retain neutral relative weights.
Stock Umbriel supports both secondary axes, yields during movement and accepts
quiet user resize guidance. By default it only resizes when focus moves between
rows in the same reliably identified column. Startup, lateral focus moves,
workspace switches (including return), and shutdown leave achieved sizes in
place. `--focus-sizing follow-focus` restores the previous behavior, including
neutral sizing on blur/shutdown. The equivalent settings are
`ZK_LONGCAT__FOCUS_SIZING=follow-focus` and `[longcat] focus_sizing = "follow-focus"`.
Stock Umbriel (and `zk longcat diff`) also support two independent trigger
guards, separate from `[zoom]`:

- **Ignore floating** (`--ignore-floating` / `--no-ignore-floating`,
  `ZK_LONGCAT__IGNORE_FLOATING`, `[longcat] ignore_floating`, default `true`):
  pauses automatic sizing and shutdown restores while a floating, scratchpad, or
  unknown-placement window has focus, while draining in-flight receipts and
  accepting manual resize guidance.
- **Ignore workspace switch** (`--ignore-workspace-switch` /
  `--no-ignore-workspace-switch`, `ZK_LONGCAT__IGNORE_WORKSPACE_SWITCH`,
  `[longcat] ignore_workspace_switch`, default `true`): holds across workspace
  switches until focus moves within the destination workspace, scoping
  `follow-focus` writes to the active workspace and leaving other workspaces and
  shutdown sizes in place. Pass `--no-ignore-workspace-switch` with
  `--focus-sizing follow-focus` for unrestricted global restores across
  workspaces and shutdown.

Niri and explicitly selected conditional Umbriel keep immutable-baseline Episode
semantics; conflicting changes suspend those routes rather than learning.

```bash
zk longcat
zk longcat --active-height-proportion 0.7 --other-height-proportion 0.3
zk longcat --dry-run --limit 1
zk longcat --backend umbriel --dry-run --limit 1
zk longcat --backend umbriel --minimum-width 60
# Only for the separately preserved bespoke extension:
zk longcat --backend umbriel --umbriel-control conditional
```

`--socket` selects an explicit native endpoint. `--limit` counts ready decisions,
so startup waits and final shutdown records may add JSONL rows. Weights normalize
as `active / (active + other)`; explicit CLI values override file/environment
configuration. `--convergence-timeout-ms` and `--shutdown-timeout-ms` govern the
effect and conditional-shutdown deadlines.

Ordinary Umbriel control needs the working-line stock layout/output fields and
`--window`-qualified sizing, not the bespoke extension. It verifies that grammar
without targeting a live window. Unsupported/tabbed/maximized/ambiguous groups
wait; no focused fallback is used. `resize_debounce_ms` defaults to 500ms and is
the trailing quiet interval, separate from convergence. Height and width minima
remain distinct, both defaulting to 60. Native constraints can end a bounded
attempt as limited, rather than looping or teaching the failed target.

See the [stock native acceptance record](design/longcat/implementation-e0.gpt61s.md)
for the earlier follow-focus and manual-guidance checks.

See the [runner contract](app/zk/src/runner/README.md) for admission, retention
limits, partial effects, loss handling and diagnostics. Use dry-run to inspect
the current native input before enabling changes.

### Export

Exports raw niri state and event records as JSON or JSON Lines. By default, `export` prints a snapshot first, then continues with the niri event stream.

```bash
zk export
zk export --snapshot --format json
zk export --stream --filter type=window_layouts_changed
zk export --filter output --current-mode
```

Records use a flat `type` field, for example `window`, `workspace`, `output`, `cast`, or `window_layouts_changed`. Use `--filter` to select record kinds, IDs, or event types:

```bash
zk export --filter window=4,workspace=9,output=DP-3
zk export --stream --filter type=cast_started_or_changed
```

See [`doc/export.md`](doc/export.md) for record shapes, filter rules, stream IDs, and output format details.

### Font control

Direct font size manipulation for running kitty instances:

```bash
zk font inc          # increase font size
zk font dec --count 3  # decrease by 3 steps
zk font set 14       # set absolute size
zk font list         # show running kitty instances
```

### Utilities

- **conf-size** -- read the configured font size from `kitty.conf`
- **export** -- print raw niri snapshot and stream records
- **generate-systemd** -- produce a systemd user service file for auto-startup
- **cleanup** -- reap dead connections from the connection pool

## Install

### From source

```bash
cargo install --path app/zk
```

The checkout uses a domain-grouped Cargo workspace. `cargo run -- --help` and
`cargo build --release` at the root select the `zk` application; use
`cargo nextest run --workspace` to check all workspace packages.

The development workspace expects sibling checkouts of `../umbriel-rs`,
`../kubeless`, `../winstate` and `../handle-off` for Cargo path resolution.
Placement is compiled by the `umbriel` feature; it needs neither Kitty nor niri.

### Select backends

The application enables `niri`, `umbriel`, and `kitty` by default. Select only
the backends needed for an installation:

```sh
cargo build -p zooming-kittens --no-default-features --features umbriel
cargo build -p zooming-kittens --no-default-features --features niri
cargo build -p zooming-kittens --no-default-features --features niri,kitty
cargo build -p zooming-kittens --no-default-features --features umbriel,kitty
```

`kitty` enables terminal font commands; automatic font zoom additionally requires
either `niri` or `umbriel`, selected with `zoomer --backend`. `niri` enables
native export. `export-facet` enables niri/export as well as
its optional serialization scaffold. Disabled commands explain the required
features before opening sockets. Umbriel-only builds support Longcat control on
compatible compositors; see the [Longcat return effort](design/longcat/README.md)
for deployment progress.

## Configuration

Configuration is loaded via [figment2](https://docs.rs/figment2) from multiple sources, highest priority wins:

1. **CLI arguments**
2. **Environment variables** (prefixed `ZK_`, e.g. `ZK_APP_ID`, `ZK_ZOOM__ADDITIVE`)
3. **Config file** -- `$XDG_CONFIG_HOME/kitty-focus-tracker/config.toml`
4. **Defaults**

See [`config.example.toml`](config.example.toml) for a full annotated sample.

## Running as a systemd service

```bash
# Generate a service file
zk generate-systemd --output > ~/.config/systemd/user/kitty-focus-tracker.service

# Or use the helper script
./run.sh
./journal.sh   # tail logs
```

Generate a separate window-sizing unit explicitly:

```sh
zk generate-systemd --output longcat --backend umbriel --dry-run \
  --active-height-proportion 3 --other-height-proportion 2 \
  --minimum-height 80 > longcat.service
```

Add `--socket /path/to/umbriel.sock` to fix the endpoint; otherwise discovery uses
the service's environment. All Longcat options are supported. The generated unit
requires an already-running compositor, follows its session lifecycle, and sends
SIGINT with a stop budget allowing conditional restoration. Generation only prints
the unit; it does not install or start it. Bare `generate-systemd --output` retains
the font-tracker service. Remove `--dry-run` only after checking the intended
compositor's actual qualified stock capabilities and the acceptance record;
explicit conditional mode still requires its native allocation extension.

To run both policies today, launch Zoomer and Longcat separately. The
[shared Oracle proposal](design/oracle/README.md) describes a single
service for both, with Longcat beside the WinState source and the same focus
feed available to Zoomer in-process or over Varlink. Neither the combined
service nor that Varlink interface is available in the current executable.

## Architecture

### Umbriel activity

The sibling Umbriel project now supplies a
[reusable tracking library](file:///home/rektide/src/umbriel-rs/crates/tracking/README.md)
and a [structured activity service](file:///home/rektide/src/umbriel-rs/crates/activity/README.md).
The dedicated `umbriel-activity.service` is installed on this workspace's desktop.
Follow its structured records with:

```sh
journalctl --user _SYSTEMD_USER_UNIT=umbriel-activity.service \
  UMBRIEL_SCHEMA_VERSION=1 TARGET=umbriel::activity --all -o json --follow
```

Activity acceptance defaults to five seconds; Longcat consumes immediate native
state. Journal history/replay is tracked separately upstream. The
[Longcat effort map](design/longcat/README.md) links implementation and deployment
evidence, journald precedents and the optional Kopacetic integration.

### Workspace domains

The workspace separates native observation (`desktop/`), Taffy allocation and
Longcat policy (`layout/`), font control (`terminal/`), native export
(`inspection/`) and runtime composition (`app/`). Kubeless supplies selected
observed-state, before/after impact and direct scheduling mechanisms.

See [`ARCHITECTURE.md`](ARCHITECTURE.md) for details.

The [remake reading map](design/remake/README.md) preserves the design rationale
and [Kubeless handoff](design/remake/kubeless-asks0.gpt6a.md), including the
implementation findings and deferred upstream work.

## Verification

At the Kubeless 0.42.0 adoption the workspace suite ran 288 passing tests,
service generation included, and skipped two that need an isolated native
compositor. Strict Clippy was clean and all 14 distinct combinations of the
`niri`, `umbriel`, `kitty` and `export-facet` features passed `cargo check`.
Those results come from an isolated copy, because this checkout resolves only
beside siblings that agree on Kubeless versions: `umbriel-rs` must pin
`kubeless-view-memory` at 0.42.0 too. Workspace checks:

```sh
cargo nextest run --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --check -p zooming-kittens -p zk-desktop -p zk-niri -p zk-umbriel \
  -p zk-export -p zk-layout -p zk-longcat -p zk-kitty -p zk-zoomer
```

`cargo fmt --all` also covers local path-based dependencies, so from this
checkout it reaches the sibling `umbriel-rs` crates and reports their
formatting; the package-scoped form above checks this workspace alone. The
sibling did not pass the `--all` form at that adoption, so expect it to fail
until `umbriel-rs` is formatted.

Scripted peers cover failure and continuity handling. Real ZK/native headless tests
verify emphasis, focus switching, raw-weight restoration and external-edit
rejection, including four concurrent instances with titlebars and nonzero gaps.
The running desktop has not yet been upgraded or used for a sizing trial.

## License

SEE LICENSE IN LICENSE
