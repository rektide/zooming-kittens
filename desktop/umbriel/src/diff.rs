//! Pure recorded-frame differential comparison between the legacy stock
//! [`Reducer`] and the Winstate M3 [`WinstateStockReducer`].
//!
//! Designed with zero sockets, zero tasks, and zero Tokio runtime requirements
//! so both offline trace replay and a future live passive shadow mode can reuse
//! [`compare_captures`], [`DualReader`], and [`TraceStep`] directly.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use umbriel_client::Observation;
use umbriel_session::{EndReason, Terminal};
use zk_desktop::*;

use crate::{ReduceError, Reducer, WinstateStockReducer};

/// Recorded or simulated execution receipt for a stock edge command during
/// deterministic replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceCommandOutcome {
    Handled,
    Superseded,
    Unsent,
    Rejected { message: String },
    PossiblySent { message: String },
}

/// One chronological record in a recorded Umbriel stock JSONL trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TraceStep {
    /// Native subscription epoch announcement.
    Epoch { at_ms: u64, epoch: u64 },
    /// Native wire frame — either structured `{ family, data }` or a raw JSON
    /// event envelope string in `raw` (e.g. `{"event":"windows","data":[...]}`).
    Frame {
        at_ms: u64,
        position: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        family: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
    },
    /// Native stream disconnect / gap.
    Gap {
        at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Advance replay clock without injecting a new wire frame (drives
    /// debounce, quiet acquisition, refresh, and convergence timers).
    Tick { at_ms: u64 },
    /// Recorded or simulated execution receipt delivered identically to both
    /// control arms.
    CommandReceipt {
        at_ms: u64,
        outcome: TraceCommandOutcome,
    },
}

impl TraceStep {
    /// Monotonic replay timestamp in milliseconds.
    pub fn at_ms(&self) -> u64 {
        match self {
            Self::Epoch { at_ms, .. }
            | Self::Frame { at_ms, .. }
            | Self::Gap { at_ms, .. }
            | Self::Tick { at_ms }
            | Self::CommandReceipt { at_ms, .. } => *at_ms,
        }
    }

    /// Convenience constructor for a structured family frame.
    pub fn frame(at_ms: u64, position: u64, family: impl Into<String>, data: Value) -> Self {
        Self::Frame {
            at_ms,
            position,
            epoch: None,
            family: Some(family.into()),
            data: Some(data),
            raw: None,
        }
    }

    /// Convenience constructor for a raw JSON envelope frame.
    pub fn raw_frame(at_ms: u64, position: u64, raw: impl Into<String>) -> Self {
        Self::Frame {
            at_ms,
            position,
            epoch: None,
            family: None,
            data: None,
            raw: Some(raw.into()),
        }
    }

    /// Converts an observation-bearing trace step (`Epoch`, `Frame`, `Gap`) into
    /// an [`umbriel_client::Observation`]. Returns `Ok(None)` for `Tick` and
    /// `CommandReceipt`.
    pub fn to_observation(&self, current_epoch: u64) -> Result<Option<Observation>, String> {
        match self {
            Self::Epoch { epoch, .. } => Ok(Some(Observation::Epoch { epoch: *epoch })),
            Self::Frame {
                position,
                epoch,
                family,
                data,
                raw,
                ..
            } => {
                let bytes: Vec<u8> = if let Some(raw) = raw {
                    raw.as_bytes().to_vec()
                } else {
                    let family = family
                        .as_deref()
                        .ok_or("frame step must specify either `raw` or both `family` and `data`")?;
                    let data = data
                        .as_ref()
                        .ok_or("frame step must specify either `raw` or both `family` and `data`")?;
                    serde_json::to_vec(&json!({ "event": family, "data": data }))
                        .map_err(|e| format!("failed to serialize frame envelope: {e}"))?
                };
                Ok(Some(Observation::Frame {
                    epoch: epoch.unwrap_or(current_epoch),
                    position: *position,
                    bytes: Arc::from(bytes),
                }))
            }
            Self::Gap { epoch, reason, .. } => Ok(Some(Observation::Gap {
                epoch: epoch.unwrap_or(current_epoch),
                terminal: Terminal {
                    reason: match reason.as_deref() {
                        Some(msg) if !msg.is_empty() => EndReason::TransportLost(msg.to_owned()),
                        _ => EndReason::Eof,
                    },
                    unresolved: None,
                },
            })),
            Self::Tick { .. } | Self::CommandReceipt { .. } => Ok(None),
        }
    }
}

/// Parses one non-empty JSONL line into a [`TraceStep`].
///
/// Accepts both typed [`TraceStep`] records (`{"type": "frame" | "epoch" | ...}`)
/// and bare Umbriel wire event lines (`{"event": "windows", "data": [...]}`),
/// assigning monotonically increasing `position` values and `default_at_ms` to
/// bare event lines.
pub fn parse_trace_line(
    line: &str,
    default_at_ms: u64,
    next_position: &mut u64,
) -> Result<TraceStep, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty trace line".into());
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
    let Some(obj) = value.as_object() else {
        return Err("trace line must be a JSON object".into());
    };
    if obj.contains_key("type") {
        let step: TraceStep =
            serde_json::from_value(value).map_err(|e| format!("invalid trace step: {e}"))?;
        if let TraceStep::Frame { position, .. } = &step {
            *next_position = (*next_position).max(position.saturating_add(1));
        } else if matches!(step, TraceStep::Epoch { .. } | TraceStep::Gap { .. }) {
            *next_position = 1;
        }
        Ok(step)
    } else if obj.contains_key("event") {
        let pos = *next_position;
        *next_position = pos.saturating_add(1);
        Ok(TraceStep::raw_frame(default_at_ms, pos, trimmed))
    } else {
        Err("trace object must contain either `type` or raw Umbriel `event`".into())
    }
}

/// One semantic field discrepancy between legacy and Winstate stock captures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureMismatch {
    pub field: String,
    pub legacy: String,
    pub winstate: String,
}

impl CaptureMismatch {
    pub fn new(
        field: impl Into<String>,
        legacy: impl std::fmt::Debug,
        winstate: impl std::fmt::Debug,
    ) -> Self {
        Self {
            field: field.into(),
            legacy: format!("{legacy:?}"),
            winstate: format!("{winstate:?}"),
        }
    }
}

/// Strictly compares two [`DesktopCapture`] snapshots across every semantic
/// field, ignoring only opaque per-run [`PublicationOrigin`] and adapter-local
/// [`ObservationVersion`].
///
/// Compared fields:
/// - `is_ready`, `connected`, `scope`
/// - `windows_status`, `workspaces_status`, `outputs_status`
/// - `active_window`, `capabilities`
/// - `windows`, `workspaces`, `outputs`
/// - `groups` (`members`, `secondary_axis`, `membership`, `bounds`,
///   `geometry_evidence`, `edge_eligibility`)
pub fn compare_captures(
    legacy: &DesktopCapture,
    winstate: &DesktopCapture,
) -> Vec<CaptureMismatch> {
    let mut mismatches = Vec::new();

    if legacy.is_ready() != winstate.is_ready() {
        mismatches.push(CaptureMismatch::new(
            "is_ready",
            legacy.is_ready(),
            winstate.is_ready(),
        ));
    }
    if legacy.connected != winstate.connected {
        mismatches.push(CaptureMismatch::new(
            "connected",
            legacy.connected,
            winstate.connected,
        ));
    }
    if legacy.scope != winstate.scope {
        mismatches.push(CaptureMismatch::new(
            "scope",
            &legacy.scope,
            &winstate.scope,
        ));
    }
    if legacy.windows_status != winstate.windows_status {
        mismatches.push(CaptureMismatch::new(
            "windows_status",
            &legacy.windows_status,
            &winstate.windows_status,
        ));
    }
    if legacy.workspaces_status != winstate.workspaces_status {
        mismatches.push(CaptureMismatch::new(
            "workspaces_status",
            &legacy.workspaces_status,
            &winstate.workspaces_status,
        ));
    }
    if legacy.outputs_status != winstate.outputs_status {
        mismatches.push(CaptureMismatch::new(
            "outputs_status",
            &legacy.outputs_status,
            &winstate.outputs_status,
        ));
    }
    if legacy.active_window != winstate.active_window {
        mismatches.push(CaptureMismatch::new(
            "active_window",
            &legacy.active_window,
            &winstate.active_window,
        ));
    }
    if legacy.capabilities != winstate.capabilities {
        mismatches.push(CaptureMismatch::new(
            "capabilities",
            legacy.capabilities,
            winstate.capabilities,
        ));
    }

    // Per-window diff
    let win_keys: BTreeSet<&WindowKey> = legacy
        .windows
        .keys()
        .chain(winstate.windows.keys())
        .collect();
    for key in win_keys {
        match (legacy.windows.get(key), winstate.windows.get(key)) {
            (Some(l), Some(w)) if l == w => {}
            (l, w) => mismatches.push(CaptureMismatch::new(
                format!("windows[{:?}]", key.native),
                l,
                w,
            )),
        }
    }

    // Per-workspace diff
    let ws_keys: BTreeSet<&WorkspaceKey> = legacy
        .workspaces
        .keys()
        .chain(winstate.workspaces.keys())
        .collect();
    for key in ws_keys {
        match (legacy.workspaces.get(key), winstate.workspaces.get(key)) {
            (Some(l), Some(w)) if l == w => {}
            (l, w) => mismatches.push(CaptureMismatch::new(
                format!("workspaces[{:?}]", key.native),
                l,
                w,
            )),
        }
    }

    // Per-output diff
    let out_keys: BTreeSet<&OutputKey> = legacy
        .outputs
        .keys()
        .chain(winstate.outputs.keys())
        .collect();
    for key in out_keys {
        match (legacy.outputs.get(key), winstate.outputs.get(key)) {
            (Some(l), Some(w)) if l == w => {}
            (l, w) => mismatches.push(CaptureMismatch::new(
                format!("outputs[{}]", key.name),
                l,
                w,
            )),
        }
    }

    // Per-group diff (detailed by field so eligibility/axis/members differences stand out)
    let group_keys: BTreeSet<&GroupKey> = legacy
        .groups
        .keys()
        .chain(winstate.groups.keys())
        .collect();
    for key in group_keys {
        let label = format!("groups[{:?}/{:?}]", key.workspace.native, key.position);
        match (legacy.groups.get(key), winstate.groups.get(key)) {
            (Some(l), Some(w)) => {
                if l.members != w.members {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.members"),
                        &l.members,
                        &w.members,
                    ));
                }
                if l.secondary_axis != w.secondary_axis {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.secondary_axis"),
                        l.secondary_axis,
                        w.secondary_axis,
                    ));
                }
                if l.membership != w.membership {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.membership"),
                        l.membership,
                        w.membership,
                    ));
                }
                if l.bounds != w.bounds {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.bounds"),
                        l.bounds,
                        w.bounds,
                    ));
                }
                if l.geometry_evidence != w.geometry_evidence {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.geometry_evidence"),
                        l.geometry_evidence,
                        w.geometry_evidence,
                    ));
                }
                if l.edge_eligibility != w.edge_eligibility {
                    mismatches.push(CaptureMismatch::new(
                        format!("{label}.edge_eligibility"),
                        l.edge_eligibility,
                        w.edge_eligibility,
                    ));
                }
            }
            (l, w) => mismatches.push(CaptureMismatch::new(label, l, w)),
        }
    }

    mismatches
}

/// Checks non-ready stream invariants when BOTH captures are `!is_ready()`.
///
/// While a stream is not yet ready (initial `Epoch` announcement, `Gap`,
/// partial post-reconnect reacquisition, or `InvalidSnapshot`), legacy `Reducer`
/// and Winstate `UmbrielReactiveDriver` intentionally differ in transient
/// lifecycle details (e.g., Winstate ignores `Observation::Epoch`, retires stale
/// entries on `Gap`, and bumps `Epoch` immediately on `Gap`; legacy keeps prior
/// stale rows and bumps `Epoch` only on the next `Observation::Epoch`).
///
/// Even during non-ready states, both arms MUST agree on:
/// - `is_ready == false`
/// - `capabilities.relative_edge_by_id == false`
/// - no group reporting `EdgeEligibility::Eligible`
/// - `InvalidSnapshot` family health parity
/// - `Gap` disconnect parity (`connected == false` and all seen families `Stale(Disconnected)`)
/// - exact equality for any family that is `Current` in both arms.
fn compare_non_ready_invariants(
    legacy: &DesktopCapture,
    winstate: &DesktopCapture,
    was_gap: bool,
) -> Vec<CaptureMismatch> {
    let mut mismatches = Vec::new();
    if legacy.capabilities.relative_edge_by_id || winstate.capabilities.relative_edge_by_id {
        mismatches.push(CaptureMismatch::new(
            "capabilities.relative_edge_by_id(non_ready)",
            legacy.capabilities.relative_edge_by_id,
            winstate.capabilities.relative_edge_by_id,
        ));
    }
    for (label, cap) in [("legacy", legacy), ("winstate", winstate)] {
        for (key, group) in &cap.groups {
            if group.edge_eligibility == EdgeEligibility::Eligible {
                mismatches.push(CaptureMismatch::new(
                    format!("non_ready_eligible_group({label})[{:?}/{:?}]", key.workspace.native, key.position),
                    legacy.groups.get(key).map(|g| g.edge_eligibility),
                    winstate.groups.get(key).map(|g| g.edge_eligibility),
                ));
            }
        }
    }

    // InvalidSnapshot family-health parity.
    let check_invalid = |name: &str, l: &Health, w: &Health, out: &mut Vec<CaptureMismatch>| {
        let l_inv = matches!(l, Health::Stale(LossReason::InvalidSnapshot));
        let w_inv = matches!(w, Health::Stale(LossReason::InvalidSnapshot));
        if l_inv != w_inv {
            out.push(CaptureMismatch::new(
                format!("{name}.invalid_snapshot"),
                l,
                w,
            ));
        }
    };
    check_invalid(
        "windows_status",
        &legacy.windows_status.health,
        &winstate.windows_status.health,
        &mut mismatches,
    );
    check_invalid(
        "workspaces_status",
        &legacy.workspaces_status.health,
        &winstate.workspaces_status.health,
        &mut mismatches,
    );
    if let (Some(l), Some(w)) = (&legacy.outputs_status, &winstate.outputs_status) {
        check_invalid("outputs_status", &l.health, &w.health, &mut mismatches);
    }

    // Gap disconnect parity.
    if was_gap {
        if legacy.connected != winstate.connected || legacy.connected {
            mismatches.push(CaptureMismatch::new(
                "connected(gap)",
                legacy.connected,
                winstate.connected,
            ));
        }
        let check_disc = |name: &str, l: &FamilyStatus, w: &FamilyStatus, out: &mut Vec<CaptureMismatch>| {
            if l.health != w.health {
                out.push(CaptureMismatch::new(format!("{name}.health(gap)"), &l.health, &w.health));
            }
        };
        check_disc(
            "windows_status",
            &legacy.windows_status,
            &winstate.windows_status,
            &mut mismatches,
        );
        check_disc(
            "workspaces_status",
            &legacy.workspaces_status,
            &winstate.workspaces_status,
            &mut mismatches,
        );
        if let (Some(l), Some(w)) = (&legacy.outputs_status, &winstate.outputs_status) {
            check_disc("outputs_status", l, w, &mut mismatches);
        }
    }

    // Any family that is Current in BOTH arms must already agree completely.
    if legacy.windows_status.is_current() && winstate.windows_status.is_current() {
        if legacy.windows_status != winstate.windows_status {
            mismatches.push(CaptureMismatch::new(
                "windows_status(current)",
                &legacy.windows_status,
                &winstate.windows_status,
            ));
        }
        if legacy.windows != winstate.windows {
            mismatches.push(CaptureMismatch::new(
                "windows(current)",
                &legacy.windows,
                &winstate.windows,
            ));
        }
        if legacy.active_window != winstate.active_window {
            mismatches.push(CaptureMismatch::new(
                "active_window(current)",
                &legacy.active_window,
                &winstate.active_window,
            ));
        }
    }
    if legacy.workspaces_status.is_current() && winstate.workspaces_status.is_current() {
        if legacy.workspaces_status != winstate.workspaces_status {
            mismatches.push(CaptureMismatch::new(
                "workspaces_status(current)",
                &legacy.workspaces_status,
                &winstate.workspaces_status,
            ));
        }
        if legacy.workspaces != winstate.workspaces {
            mismatches.push(CaptureMismatch::new(
                "workspaces(current)",
                &legacy.workspaces,
                &winstate.workspaces,
            ));
        }
    }
    if let (Some(lo), Some(wo)) = (&legacy.outputs_status, &winstate.outputs_status)
        && lo.is_current()
        && wo.is_current()
    {
        if lo != wo {
            mismatches.push(CaptureMismatch::new("outputs_status(current)", lo, wo));
        }
        if legacy.outputs != winstate.outputs {
            mismatches.push(CaptureMismatch::new(
                "outputs(current)",
                &legacy.outputs,
                &winstate.outputs,
            ));
        }
    }

    mismatches
}

/// Output of feeding one [`Observation`] to both stock readers in [`DualReader`].
#[derive(Debug, Clone)]
pub struct DualStep {
    pub legacy_update: Option<DesktopUpdate>,
    pub winstate_update: Option<DesktopUpdate>,
    pub legacy_capture: Arc<DesktopCapture>,
    pub winstate_capture: Arc<DesktopCapture>,
    /// Semantic parity mismatches for this step: full [`compare_captures`]
    /// whenever either arm is ready, or strict non-ready safety/health
    /// invariants when both arms are not ready.
    pub mismatches: Vec<CaptureMismatch>,
    /// Full raw [`compare_captures`] differences observed while both arms are
    /// `!is_ready()` (retained transparently for diagnostics).
    pub transient_non_ready_diffs: Vec<CaptureMismatch>,
}

/// Pure synchronous dual-arm stock reader feeding each [`Observation`] into both
/// the legacy [`Reducer`] and the Winstate M3 [`WinstateStockReducer`].
pub struct DualReader {
    legacy: Reducer,
    winstate: WinstateStockReducer,
}

impl DualReader {
    pub fn new(source: SourceId) -> Self {
        Self {
            legacy: Reducer::new(source.clone()),
            winstate: WinstateStockReducer::new(source),
        }
    }

    pub fn legacy(&self) -> &Reducer {
        &self.legacy
    }

    pub fn winstate(&self) -> &WinstateStockReducer {
        &self.winstate
    }

    pub fn legacy_capture(&self) -> Arc<DesktopCapture> {
        self.legacy.capture()
    }

    pub fn winstate_capture(&self) -> Arc<DesktopCapture> {
        self.winstate.capture()
    }

    pub fn apply(
        &mut self,
        now: Duration,
        observation: Observation,
    ) -> Result<DualStep, ReduceError> {
        let was_gap = matches!(observation, Observation::Gap { .. });
        let legacy_update = self.legacy.apply(now, observation.clone())?;
        let winstate_update = self.winstate.apply(now, observation)?;
        Ok(self.finish_step(legacy_update, winstate_update, was_gap))
    }

    pub fn loss(&mut self, now: Duration, reason: LossReason) -> Result<DualStep, ReduceError> {
        let was_gap = reason == LossReason::Disconnected;
        let legacy_update = Some(self.legacy.loss(reason.clone()));
        let winstate_update = Some(self.winstate.loss(now, reason)?);
        Ok(self.finish_step(legacy_update, winstate_update, was_gap))
    }

    fn finish_step(
        &self,
        legacy_update: Option<DesktopUpdate>,
        winstate_update: Option<DesktopUpdate>,
        was_gap: bool,
    ) -> DualStep {
        let legacy_capture = self.legacy.capture();
        let winstate_capture = self.winstate.capture();
        let (mismatches, transient_non_ready_diffs) =
            if legacy_capture.is_ready() || winstate_capture.is_ready() {
                (compare_captures(&legacy_capture, &winstate_capture), Vec::new())
            } else {
                let mismatches =
                    compare_non_ready_invariants(&legacy_capture, &winstate_capture, was_gap);
                let transient = compare_captures(&legacy_capture, &winstate_capture);
                (mismatches, transient)
            };
        DualStep {
            legacy_update,
            winstate_update,
            legacy_capture,
            winstate_capture,
            mismatches,
            transient_non_ready_diffs,
        }
    }
}
