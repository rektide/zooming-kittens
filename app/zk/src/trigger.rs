//! Shared composable focus-trigger and filter pipeline over `zk_desktop::DesktopCapture`.
//!
//! Policy DTOs (`FocusSizing`, `TriggerPolicy`, `HoldReason`) are always compiled so CLI,
//! config, and systemd generation work regardless of backend Cargo features. The pure
//! `TriggerReducer` over `zk_desktop::DesktopCapture` is compiled whenever `niri` or
//! `umbriel` observation support is enabled.

use serde::{Deserialize, Serialize};

/// Focus-triggered sizing policy (`sticky-columns` or `follow-focus`).
///
/// Longcat defaults to `sticky-columns`; Zoomer keeps its own `ZoomFocusSizing`
/// (defaulting to `follow-focus`) so both remain independently configurable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum FocusSizing {
    #[default]
    StickyColumns,
    FollowFocus,
}

/// Composable focus-trigger policy shared by Zoomer and Longcat.
#[cfg(any(test, feature = "umbriel", all(feature = "niri", feature = "kitty")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerPolicy {
    pub focus_sizing: FocusSizing,
    pub ignore_floating: bool,
    pub ignore_workspace_switch: bool,
}

#[cfg(any(test, feature = "umbriel", all(feature = "niri", feature = "kitty")))]
impl TriggerPolicy {
    #[cfg(test)]
    pub const fn longcat_default() -> Self {
        Self {
            focus_sizing: FocusSizing::StickyColumns,
            ignore_floating: true,
            ignore_workspace_switch: true,
        }
    }

    #[cfg(test)]
    pub const fn zoomer_default() -> Self {
        Self {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: true,
            ignore_workspace_switch: true,
        }
    }

    pub const fn requires_workspaces(self) -> bool {
        matches!(self.focus_sizing, FocusSizing::StickyColumns) || self.ignore_workspace_switch
    }
}

/// Explicit reason a focus observation did not authorize sizing or font commands.
#[cfg(any(
    feature = "umbriel",
    all(feature = "niri", feature = "kitty"),
    all(test, feature = "niri")
))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldReason {
    NotReady,
    FloatingFocused,
    UnknownPlacement,
    WorkspaceUnavailable,
    WorkspaceFamilyMismatch,
    WorkspaceSwitch,
    NoActiveWindow,
    ColumnArmed,
    OutsideColumn,
}

#[cfg(any(
    feature = "umbriel",
    all(feature = "niri", feature = "kitty"),
    all(test, feature = "niri")
))]
mod reducer {
    use super::{FocusSizing, HoldReason, TriggerPolicy};
    use std::fmt;
    use zk_desktop::{
        DesktopCapture, GroupKey, GroupView, Health, ObservationVersion, Placement, Scope,
        WindowKey, WorkspaceKey, WorkspaceView,
    };
    #[cfg(any(
        test,
        all(any(feature = "niri", feature = "umbriel"), feature = "kitty")
    ))]
    use zk_desktop::{Evidence, WindowView};

    /// Reported tiled column snapshot within one capture. Not reused across
    /// workspace switches, column renumbering, or membership changes.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ColumnSnapshot {
        pub group: GroupKey,
        pub members: Vec<WindowKey>,
    }

    /// Scope of a qualifying focus trigger.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TriggerDomain {
        Global,
        Workspace(WorkspaceKey),
        Column(ColumnSnapshot),
    }

    /// Qualifying focus trigger emitted by [`TriggerReducer::observe`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TriggerEvent {
        pub domain: TriggerDomain,
        pub active: Option<WindowKey>,
        pub version: ObservationVersion,
        pub fresh: bool,
    }

    /// Result of evaluating one capture through [`TriggerReducer::observe`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TriggerDisposition {
        Trigger(TriggerEvent),
        Hold(HoldReason),
    }

    /// Hard freshness/continuity loss that callers must treat as terminal for the current run.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TriggerFreshnessError {
        Disconnected,
        WindowsStale,
        WorkspacesStale,
        ScopeChanged,
    }

    impl fmt::Display for TriggerFreshnessError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Disconnected => write!(f, "focus source disconnected"),
                Self::WindowsStale => write!(f, "windows observation family became stale"),
                Self::WorkspacesStale => write!(f, "workspaces observation family became stale"),
                Self::ScopeChanged => write!(f, "observation scope changed"),
            }
        }
    }

    impl std::error::Error for TriggerFreshnessError {}

    /// Consumer hook for qualifying tiled columns in `sticky-columns` mode.
    ///
    /// Returns an opaque context string when the column qualifies; a change in the
    /// returned context string invalidates the armed column cursor without firing.
    pub trait ColumnQualifier {
        fn qualify(
            &self,
            capture: &DesktopCapture,
            group_key: &GroupKey,
            group: &GroupView,
            active: &WindowKey,
            previous_active: Option<&WindowKey>,
        ) -> Option<String>;
    }

    /// Default column qualifier accepting any reported untabbed, non-fullscreen/maximized/minimized
    /// tiled column with at least two eligible members.
    #[cfg(any(
        test,
        all(any(feature = "niri", feature = "umbriel"), feature = "kitty")
    ))]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct DefaultColumnQualifier;

    #[cfg(any(
        test,
        all(any(feature = "niri", feature = "umbriel"), feature = "kitty")
    ))]
    fn eligible_column_window(window: &WindowView) -> bool {
        window.placement == Placement::Tiled
            && !matches!(window.presentation.tabbed, Some(true))
            && !matches!(window.presentation.tab_hidden, Some(true))
            && !matches!(window.presentation.fullscreen, Some(true))
            && !matches!(window.presentation.maximized, Some(true))
            && !matches!(window.presentation.maximized_to_edges, Some(true))
            && !matches!(window.presentation.minimized, Some(true))
    }

    #[cfg(any(
        test,
        all(any(feature = "niri", feature = "umbriel"), feature = "kitty")
    ))]
    impl ColumnQualifier for DefaultColumnQualifier {
        fn qualify(
            &self,
            capture: &DesktopCapture,
            group_key: &GroupKey,
            group: &GroupView,
            active: &WindowKey,
            _previous_active: Option<&WindowKey>,
        ) -> Option<String> {
            let ws_view = capture.workspaces.get(&group_key.workspace)?;
            if !ws_view.focused || !ws_view.active || ws_view.grouping != Evidence::Reported {
                return None;
            }
            if group.membership != Evidence::Reported
                || group.members.len() < 2
                || !group.members.contains(active)
            {
                return None;
            }
            if !group.members.iter().all(|member| {
                capture
                    .windows
                    .get(member)
                    .is_some_and(eligible_column_window)
            }) {
                return None;
            }
            Some(String::new())
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ColumnCursor {
        snapshot: ColumnSnapshot,
        context: String,
        active: WindowKey,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    enum WorkspaceGate {
        #[default]
        Unseen,
        SwitchedPending {
            workspace: WorkspaceKey,
        },
        ArmedHold {
            workspace: WorkspaceKey,
            armed_window: WindowKey,
        },
        Active {
            workspace: WorkspaceKey,
        },
    }

    /// Pure 3-stage focus-trigger reducer over [`DesktopCapture`]:
    /// 1. Freshness & scope gate
    /// 2. Independent guards (`ignore_floating`, `ignore_workspace_switch`)
    /// 3. Scope transition (`follow-focus` or `sticky-columns`)
    #[derive(Debug, Clone)]
    pub struct TriggerReducer {
        policy: TriggerPolicy,
        scope: Option<Scope>,
        workspace_gate: WorkspaceGate,
        column_cursor: Option<ColumnCursor>,
        active_transition: Option<ObservationVersion>,
        last_triggered_active: Option<Option<WindowKey>>,
        was_held: bool,
    }

    impl TriggerReducer {
        pub fn new(policy: TriggerPolicy) -> Self {
            Self {
                policy,
                scope: None,
                workspace_gate: WorkspaceGate::Unseen,
                column_cursor: None,
                active_transition: None,
                last_triggered_active: None,
                was_held: false,
            }
        }

        #[cfg(any(test, feature = "umbriel"))]
        pub fn reset(&mut self) {
            self.scope = None;
            self.workspace_gate = WorkspaceGate::Unseen;
            self.column_cursor = None;
            self.active_transition = None;
            self.last_triggered_active = None;
            self.was_held = false;
        }

        #[cfg(test)]
        pub fn policy(&self) -> TriggerPolicy {
            self.policy
        }

        #[cfg(all(test, feature = "kitty"))]
        pub fn scope(&self) -> Option<&Scope> {
            self.scope.as_ref()
        }

        fn hold_and_clear(&mut self, reason: HoldReason) -> TriggerDisposition {
            self.column_cursor = None;
            self.active_transition = None;
            self.was_held = true;
            TriggerDisposition::Hold(reason)
        }

        fn update_workspace_gate_on_non_window(&mut self, workspace: &WorkspaceKey) {
            match &self.workspace_gate {
                WorkspaceGate::Unseen => {
                    self.workspace_gate = WorkspaceGate::Active {
                        workspace: workspace.clone(),
                    };
                }
                WorkspaceGate::Active { workspace: prev }
                | WorkspaceGate::ArmedHold {
                    workspace: prev, ..
                }
                | WorkspaceGate::SwitchedPending { workspace: prev } => {
                    if prev != workspace {
                        self.workspace_gate = WorkspaceGate::SwitchedPending {
                            workspace: workspace.clone(),
                        };
                    }
                }
            }
        }

        pub fn observe(
            &mut self,
            capture: &DesktopCapture,
            qualifier: &impl ColumnQualifier,
        ) -> Result<TriggerDisposition, TriggerFreshnessError> {
            // Stage 1: Freshness & scope gate.
            if !capture.connected {
                return Err(TriggerFreshnessError::Disconnected);
            }
            if matches!(capture.windows_status.health, Health::Stale(_)) {
                return Err(TriggerFreshnessError::WindowsStale);
            }
            if self.policy.requires_workspaces()
                && matches!(capture.workspaces_status.health, Health::Stale(_))
            {
                return Err(TriggerFreshnessError::WorkspacesStale);
            }
            if self
                .scope
                .as_ref()
                .is_some_and(|scope| scope != &capture.scope)
            {
                return Err(TriggerFreshnessError::ScopeChanged);
            }

            if !capture.windows_status.is_current() {
                return Ok(TriggerDisposition::Hold(HoldReason::NotReady));
            }
            if self.policy.requires_workspaces() {
                let windows_epoch_ok = capture
                    .windows_status
                    .stamp
                    .is_some_and(|stamp| stamp.epoch == capture.scope.epoch);
                let workspaces_epoch_ok = capture
                    .workspaces_status
                    .stamp
                    .is_some_and(|stamp| stamp.epoch == capture.scope.epoch);
                if !capture.workspaces_status.is_current()
                    || !windows_epoch_ok
                    || !workspaces_epoch_ok
                {
                    return Ok(TriggerDisposition::Hold(HoldReason::NotReady));
                }
            }
            self.scope.get_or_insert_with(|| capture.scope.clone());

            // Stage 2: Independent guards.
            let raw_active = capture.active_window.as_ref();
            let resolved_active = raw_active.and_then(|key| capture.windows.get(key));

            let float_hold = if self.policy.ignore_floating {
                match raw_active {
                    None => None,
                    Some(key) => match capture.windows.get(key) {
                        None => Some(HoldReason::UnknownPlacement),
                        Some(window) => match window.placement {
                            Placement::Tiled => None,
                            Placement::Floating | Placement::Scratchpad(_) => {
                                Some(HoldReason::FloatingFocused)
                            }
                            Placement::Unknown => Some(HoldReason::UnknownPlacement),
                        },
                    },
                }
            } else {
                None
            };

            let active_workspace = if self.policy.ignore_workspace_switch {
                let Some(focused_ws) = unique_focused_workspace(capture) else {
                    return Ok(
                        self.hold_and_clear(float_hold.unwrap_or(HoldReason::WorkspaceUnavailable))
                    );
                };

                // Dangling active_window key: never mutate WorkspaceGate.
                if raw_active.is_some() && resolved_active.is_none() {
                    return Ok(
                        self.hold_and_clear(float_hold.unwrap_or(HoldReason::NoActiveWindow))
                    );
                }

                // Out-of-order family arrival or unplaced window: never mutate WorkspaceGate.
                if let Some(window) = resolved_active
                    && window.workspace.as_ref() != Some(&focused_ws.key)
                {
                    return Ok(self.hold_and_clear(
                        float_hold.unwrap_or(HoldReason::WorkspaceFamilyMismatch),
                    ));
                }

                // Update WorkspaceGate even while float-held so `ws1 -> ws2(float) -> ws1`
                // tracks workspace switches accurately.
                if let Some(reason) = float_hold {
                    self.update_workspace_gate_on_non_window(&focused_ws.key);
                    return Ok(self.hold_and_clear(reason));
                }

                // Empty workspace / no active window: preserve gate on same workspace, or
                // record SwitchedPending on a different workspace.
                let Some(window) = resolved_active else {
                    self.update_workspace_gate_on_non_window(&focused_ws.key);
                    return Ok(self.hold_and_clear(HoldReason::NoActiveWindow));
                };

                let ws_key = &focused_ws.key;
                let win_key = &window.key;
                let hold_workspace_switch = match &self.workspace_gate {
                    WorkspaceGate::Unseen => {
                        self.workspace_gate = WorkspaceGate::Active {
                            workspace: ws_key.clone(),
                        };
                        false
                    }
                    WorkspaceGate::Active { workspace } => {
                        if workspace == ws_key {
                            false
                        } else {
                            self.workspace_gate = WorkspaceGate::ArmedHold {
                                workspace: ws_key.clone(),
                                armed_window: win_key.clone(),
                            };
                            true
                        }
                    }
                    WorkspaceGate::SwitchedPending { .. } => {
                        self.workspace_gate = WorkspaceGate::ArmedHold {
                            workspace: ws_key.clone(),
                            armed_window: win_key.clone(),
                        };
                        true
                    }
                    WorkspaceGate::ArmedHold {
                        workspace,
                        armed_window,
                    } => {
                        if workspace != ws_key {
                            self.workspace_gate = WorkspaceGate::ArmedHold {
                                workspace: ws_key.clone(),
                                armed_window: win_key.clone(),
                            };
                            true
                        } else if armed_window == win_key {
                            true
                        } else {
                            self.workspace_gate = WorkspaceGate::Active {
                                workspace: ws_key.clone(),
                            };
                            false
                        }
                    }
                };

                if hold_workspace_switch {
                    // Arm column_cursor while in ArmedHold so `sticky-columns +
                    // ignore_workspace_switch` triggers on the very first row move C1 -> C2.
                    let prev_active = self.column_cursor.as_ref().map(|c| &c.active);
                    self.column_cursor = qualify_column(capture, qualifier, prev_active);
                    self.active_transition = None;
                    self.was_held = true;
                    return Ok(TriggerDisposition::Hold(HoldReason::WorkspaceSwitch));
                }

                Some(ws_key.clone())
            } else {
                if let Some(reason) = float_hold {
                    return Ok(self.hold_and_clear(reason));
                }
                None
            };

            // Stage 3: Scope transition stage.
            match self.policy.focus_sizing {
                FocusSizing::FollowFocus => {
                    let domain = match active_workspace {
                        Some(ws) => TriggerDomain::Workspace(ws),
                        None => TriggerDomain::Global,
                    };
                    let active = resolved_active.map(|w| w.key.clone());
                    let fresh =
                        self.was_held || self.last_triggered_active.as_ref() != Some(&active);
                    if fresh {
                        self.active_transition = Some(capture.version);
                    }
                    let version = self.active_transition.unwrap_or(capture.version);
                    self.last_triggered_active = Some(active.clone());
                    self.was_held = false;
                    Ok(TriggerDisposition::Trigger(TriggerEvent {
                        domain,
                        active,
                        version,
                        fresh,
                    }))
                }
                FocusSizing::StickyColumns => {
                    let prev_active = self.column_cursor.as_ref().map(|c| &c.active);
                    let next = qualify_column(capture, qualifier, prev_active);
                    match (&self.column_cursor, next) {
                        (Some(prev), Some(curr))
                            if prev.snapshot == curr.snapshot && prev.context == curr.context =>
                        {
                            if prev.active != curr.active {
                                let domain = TriggerDomain::Column(curr.snapshot.clone());
                                let active = Some(curr.active.clone());
                                self.column_cursor = Some(curr);
                                self.active_transition = Some(capture.version);
                                self.last_triggered_active = Some(active.clone());
                                self.was_held = false;
                                Ok(TriggerDisposition::Trigger(TriggerEvent {
                                    domain,
                                    active,
                                    version: capture.version,
                                    fresh: true,
                                }))
                            } else {
                                let snapshot = curr.snapshot.clone();
                                let active_key = curr.active.clone();
                                self.column_cursor = Some(curr);
                                if let Some(version) = self.active_transition {
                                    Ok(TriggerDisposition::Trigger(TriggerEvent {
                                        domain: TriggerDomain::Column(snapshot),
                                        active: Some(active_key),
                                        version,
                                        fresh: false,
                                    }))
                                } else {
                                    self.was_held = true;
                                    Ok(TriggerDisposition::Hold(HoldReason::ColumnArmed))
                                }
                            }
                        }
                        (_, Some(curr)) => {
                            self.column_cursor = Some(curr);
                            self.active_transition = None;
                            self.was_held = true;
                            Ok(TriggerDisposition::Hold(HoldReason::ColumnArmed))
                        }
                        (_, None) => Ok(self.hold_and_clear(HoldReason::OutsideColumn)),
                    }
                }
            }
        }
    }

    fn unique_focused_workspace(capture: &DesktopCapture) -> Option<&WorkspaceView> {
        let mut iter = capture
            .workspaces
            .values()
            .filter(|ws| ws.focused && ws.active);
        match (iter.next(), iter.next()) {
            (Some(ws), None) => Some(ws),
            _ => None,
        }
    }

    fn qualify_column(
        capture: &DesktopCapture,
        qualifier: &impl ColumnQualifier,
        previous_active: Option<&WindowKey>,
    ) -> Option<ColumnCursor> {
        let active = capture.active_window.as_ref()?;
        let window = capture.windows.get(active)?;
        let workspace = window.workspace.as_ref()?;
        let group_key = window.group.as_ref()?;
        if workspace != &group_key.workspace {
            return None;
        }
        let ws_view = capture.workspaces.get(workspace)?;
        if !ws_view.focused || !ws_view.active {
            return None;
        }
        let group_view = capture.groups.get(group_key)?;
        if !group_view.members.contains(active) {
            return None;
        }
        let context = qualifier.qualify(capture, group_key, group_view, active, previous_active)?;
        Some(ColumnCursor {
            snapshot: ColumnSnapshot {
                group: group_key.clone(),
                members: group_view.members.clone(),
            },
            context,
            active: active.clone(),
        })
    }
}

#[cfg(any(feature = "umbriel", all(test, feature = "niri")))]
pub use reducer::ColumnQualifier;
#[cfg(any(
    all(any(feature = "niri", feature = "umbriel"), feature = "kitty"),
    all(test, any(feature = "niri", feature = "umbriel"))
))]
pub use reducer::DefaultColumnQualifier;
#[cfg(all(test, any(feature = "niri", feature = "umbriel")))]
pub use reducer::{ColumnSnapshot, TriggerEvent, TriggerFreshnessError};
#[cfg(any(
    feature = "umbriel",
    all(feature = "niri", feature = "kitty"),
    all(test, feature = "niri")
))]
pub use reducer::{TriggerDisposition, TriggerDomain, TriggerReducer};

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn defaults_and_workspace_requirements_match_contract() {
        assert_eq!(
            TriggerPolicy::longcat_default(),
            TriggerPolicy {
                focus_sizing: FocusSizing::StickyColumns,
                ignore_floating: true,
                ignore_workspace_switch: true,
            }
        );
        assert_eq!(
            TriggerPolicy::zoomer_default(),
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: true,
                ignore_workspace_switch: true,
            }
        );
        assert!(TriggerPolicy::zoomer_default().requires_workspaces());
        assert!(TriggerPolicy::longcat_default().requires_workspaces());
        assert!(
            !TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: false,
                ignore_workspace_switch: false,
            }
            .requires_workspaces()
        );
        assert!(
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: false,
                ignore_workspace_switch: true,
            }
            .requires_workspaces()
        );
        assert!(
            !TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: true,
                ignore_workspace_switch: false,
            }
            .requires_workspaces()
        );
    }

    #[cfg(any(feature = "niri", feature = "umbriel"))]
    #[test]
    fn policy_enums_serialize_in_kebab_case() {
        assert_eq!(
            serde_json::to_string(&FocusSizing::StickyColumns).unwrap(),
            "\"sticky-columns\""
        );
        assert_eq!(
            serde_json::to_string(&FocusSizing::FollowFocus).unwrap(),
            "\"follow-focus\""
        );
        for (reason, expected) in [
            (HoldReason::NotReady, "\"not-ready\""),
            (HoldReason::FloatingFocused, "\"floating-focused\""),
            (HoldReason::UnknownPlacement, "\"unknown-placement\""),
            (
                HoldReason::WorkspaceUnavailable,
                "\"workspace-unavailable\"",
            ),
            (
                HoldReason::WorkspaceFamilyMismatch,
                "\"workspace-family-mismatch\"",
            ),
            (HoldReason::WorkspaceSwitch, "\"workspace-switch\""),
            (HoldReason::NoActiveWindow, "\"no-active-window\""),
            (HoldReason::ColumnArmed, "\"column-armed\""),
            (HoldReason::OutsideColumn, "\"outside-column\""),
        ] {
            assert_eq!(serde_json::to_string(&reason).unwrap(), expected);
        }
    }
}

#[cfg(all(test, any(feature = "niri", feature = "umbriel")))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use zk_desktop::*;

    fn scope(epoch: u64) -> Scope {
        Scope {
            source: SourceId::new(Backend::Umbriel, "test"),
            epoch: Epoch(epoch),
        }
    }

    fn ws_key(epoch: u64, id: u64) -> WorkspaceKey {
        WorkspaceKey {
            scope: scope(epoch),
            native: NativeId::Text(format!("ws-{id}")),
        }
    }

    fn win_key(epoch: u64, id: u64) -> WindowKey {
        WindowKey {
            scope: scope(epoch),
            native: NativeId::Text(format!("win-{id}")),
        }
    }

    fn group_key(epoch: u64, ws: u64, col: u64) -> GroupKey {
        GroupKey {
            workspace: ws_key(epoch, ws),
            position: NativeId::Number(col),
        }
    }

    struct WinSpec {
        id: u64,
        ws: Option<u64>,
        col: Option<u64>,
        placement: Placement,
    }

    impl WinSpec {
        fn tiled(id: u64, ws: u64, col: u64) -> Self {
            Self {
                id,
                ws: Some(ws),
                col: Some(col),
                placement: Placement::Tiled,
            }
        }

        fn floating(id: u64, ws: Option<u64>) -> Self {
            Self {
                id,
                ws,
                col: None,
                placement: Placement::Floating,
            }
        }

        fn scratchpad(id: u64, ws: Option<u64>) -> Self {
            Self {
                id,
                ws,
                col: None,
                placement: Placement::Scratchpad("term".into()),
            }
        }

        fn unknown(id: u64, ws: Option<u64>) -> Self {
            Self {
                id,
                ws,
                col: None,
                placement: Placement::Unknown,
            }
        }
    }

    fn make_capture(
        version: u64,
        workspaces: &[u64],
        focused_ws: Option<u64>,
        windows: &[WinSpec],
        active: Option<u64>,
    ) -> DesktopCapture {
        let s = scope(1);
        let mut capture = DesktopCapture::empty(s.clone(), Capabilities::READ_ONLY);
        capture.version = ObservationVersion(version);
        let stamp = Some(FamilyStamp {
            epoch: s.epoch,
            position: version,
        });
        capture.windows_status = FamilyStatus {
            stamp,
            health: Health::Current,
        };
        capture.workspaces_status = FamilyStatus {
            stamp,
            health: Health::Current,
        };

        for &ws in workspaces {
            let key = ws_key(1, ws);
            let focused = focused_ws == Some(ws);
            capture.workspaces.insert(
                key.clone(),
                WorkspaceView {
                    key,
                    name: Some(format!("ws-{ws}")),
                    output: Some("DP-1".into()),
                    active: focused,
                    focused,
                    layout: Some("scrolling".into()),
                    geometry: None,
                    grouping: Evidence::Reported,
                },
            );
        }

        let mut grouped: std::collections::BTreeMap<GroupKey, Vec<WindowKey>> =
            std::collections::BTreeMap::new();
        for spec in windows {
            let w_key = win_key(1, spec.id);
            let ws = spec.ws.map(|id| ws_key(1, id));
            let grp = match (spec.ws, spec.col) {
                (Some(w), Some(c)) => Some(group_key(1, w, c)),
                _ => None,
            };
            if let Some(gk) = &grp {
                grouped.entry(gk.clone()).or_default().push(w_key.clone());
            }
            let is_active = active == Some(spec.id);
            capture.windows.insert(
                w_key.clone(),
                WindowView {
                    key: w_key.clone(),
                    workspace: ws,
                    group: grp,
                    output: Some(OutputKey {
                        scope: s.clone(),
                        name: "DP-1".into(),
                    }),
                    presentation: Presentation {
                        tabbed: Some(false),
                        tab_hidden: Some(false),
                        fullscreen: Some(false),
                        maximized: Some(false),
                        maximized_to_edges: Some(false),
                        minimized: Some(false),
                        ..Presentation::default()
                    },
                    placement: spec.placement.clone(),
                    title: None,
                    app_id: Some("kitty".into()),
                    pid: Some(spec.id as i32 * 10),
                    active: is_active,
                    geometry: Geometry::default(),
                },
            );
            if is_active {
                capture.active_window = Some(w_key);
            }
        }

        for (gk, members) in grouped {
            capture.groups.insert(
                gk.clone(),
                GroupView {
                    key: gk,
                    members,
                    secondary_axis: Some(Axis::Vertical),
                    membership: Evidence::Reported,
                    bounds: None,
                    geometry_evidence: Evidence::Inferred,
                    edge_eligibility: EdgeEligibility::Eligible,
                },
            );
        }

        capture
    }

    fn standard_layout() -> Vec<WinSpec> {
        vec![
            // ws 1, col 0: A1(1), A2(2)
            WinSpec::tiled(1, 1, 0),
            WinSpec::tiled(2, 1, 0),
            // ws 1, col 1: B1(3), B2(4)
            WinSpec::tiled(3, 1, 1),
            WinSpec::tiled(4, 1, 1),
            // ws 1, floating F1(90)
            WinSpec::floating(90, Some(1)),
            // ws 2, col 0: C1(5), C2(6)
            WinSpec::tiled(5, 2, 0),
            WinSpec::tiled(6, 2, 0),
            // ws 2, col 1: D1(7), D2(8)
            WinSpec::tiled(7, 2, 1),
            WinSpec::tiled(8, 2, 1),
            // ws 2, floating F2(91)
            WinSpec::floating(91, Some(2)),
        ]
    }

    fn assert_trigger(
        disp: TriggerDisposition,
        expected_domain: TriggerDomain,
        expected_active: Option<u64>,
        expected_version: u64,
        expected_fresh: bool,
    ) {
        assert_eq!(
            disp,
            TriggerDisposition::Trigger(TriggerEvent {
                domain: expected_domain,
                active: expected_active.map(|id| win_key(1, id)),
                version: ObservationVersion(expected_version),
                fresh: expected_fresh,
            })
        );
    }

    fn col_domain(ws: u64, col: u64, ids: &[u64]) -> TriggerDomain {
        TriggerDomain::Column(ColumnSnapshot {
            group: group_key(1, ws, col),
            members: ids.iter().map(|&id| win_key(1, id)).collect(),
        })
    }

    // -------------------------------------------------------------------------
    // All 8 policy combinations:
    // (FollowFocus | StickyColumns) x (ignore_floating) x (ignore_workspace_switch)
    // -------------------------------------------------------------------------

    #[test]
    fn combo_1_follow_focus_plain() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: false,
        });
        // Startup on A1 triggers fresh.
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(1),
            1,
            true,
        );
        // Duplicate capture retains version 1 with fresh = false.
        assert_trigger(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(1),
            1,
            false,
        );
        // Float triggers immediately when ignore_floating = false.
        assert_trigger(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(90),
            3,
            true,
        );
        // Workspace switch triggers immediately when ignore_workspace_switch = false.
        assert_trigger(
            r.observe(&make_capture(4, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(5),
            4,
            true,
        );
        // Empty focus triggers Global with active = None.
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(2), &layout, None), &q)
                .unwrap(),
            TriggerDomain::Global,
            None,
            5,
            true,
        );
    }

    #[test]
    fn combo_2_follow_focus_ignore_floating() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: true,
            ignore_workspace_switch: false,
        });
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(1),
            1,
            true,
        );
        // Focusing float holds with FloatingFocused.
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        // Returning from float to same window produces fresh = true (new version).
        assert_trigger(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(1),
            3,
            true,
        );
        // Focusing float then returning to a different tiled window produces fresh = true.
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(3),
            5,
            true,
        );
        // Switching workspace to tiled window still triggers when ignore_workspace_switch = false.
        assert_trigger(
            r.observe(&make_capture(6, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDomain::Global,
            Some(5),
            6,
            true,
        );
        // Unfocusing (raw_active = None) is allowed (not a floating window).
        assert_trigger(
            r.observe(&make_capture(7, &[1, 2], Some(2), &layout, None), &q)
                .unwrap(),
            TriggerDomain::Global,
            None,
            7,
            true,
        );
    }

    #[test]
    fn combo_3_follow_focus_ignore_workspace_switch() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: true,
        });
        // Startup on ws1(A1) triggers scoped to Workspace(ws1).
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        // Lateral move A1 -> B1 within ws1 triggers scoped to Workspace(ws1).
        assert_trigger(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(3),
            2,
            true,
        );
        // Float on same workspace still triggers when ignore_floating = false.
        assert_trigger(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(90),
            3,
            true,
        );
        // Switch ws1 -> ws2(C1): holds with WorkspaceSwitch.
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Duplicate/title frame on C1 stays held in ArmedHold.
        assert_eq!(
            r.observe(&make_capture(5, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Return ws2 -> ws1(B1): holds with WorkspaceSwitch.
        assert_eq!(
            r.observe(&make_capture(6, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Move within ws1 B1 -> A1: exits ArmedHold and triggers!
        assert_trigger(
            r.observe(&make_capture(7, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            7,
            true,
        );
    }

    #[test]
    fn combo_4_follow_focus_ignore_floating_and_workspace_switch() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: true,
            ignore_workspace_switch: true,
        });
        // Startup on ws1(A1).
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        // ws1(A1) -> ws2(float F2) -> ws1(A1): WorkspaceGate tracks ws2 even while float-held!
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2], Some(2), &layout, Some(91)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Duplicate A1 on ws1 stays held.
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Move A1 -> B1 on ws1 triggers!
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(3),
            5,
            true,
        );
        // ws1(B1) -> ws2(float F2) -> ws2(tiled C1) -> ws2(tiled C2):
        // Unfocusing F2 onto C1 on the newly arrived ws2 still arms C1 with WorkspaceSwitch!
        assert_eq!(
            r.observe(&make_capture(6, &[1, 2], Some(2), &layout, Some(91)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        assert_eq!(
            r.observe(&make_capture(7, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        assert_trigger(
            r.observe(&make_capture(8, &[1, 2], Some(2), &layout, Some(6)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 2)),
            Some(6),
            8,
            true,
        );
    }

    #[test]
    fn combo_5_sticky_columns_plain() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::StickyColumns,
            ignore_floating: false,
            ignore_workspace_switch: false,
        });
        // Startup arms column A.
        assert_eq!(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Duplicate while only armed stays ColumnArmed.
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Row move A1 -> A2 triggers fresh.
        assert_trigger(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            3,
            true,
        );
        // Duplicate capture on A2 retains transition version 3 with fresh = false.
        assert_trigger(
            r.observe(&make_capture(4, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            3,
            false,
        );
        // Lateral move A2 -> B1 arms column B without triggering.
        assert_eq!(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Float produces OutsideColumn when ignore_floating = false.
        assert_eq!(
            r.observe(&make_capture(6, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::OutsideColumn)
        );
        // Returning to B1 only arms; B1 -> B2 triggers.
        assert_eq!(
            r.observe(&make_capture(7, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        assert_trigger(
            r.observe(&make_capture(8, &[1, 2], Some(1), &layout, Some(4)), &q)
                .unwrap(),
            col_domain(1, 1, &[3, 4]),
            Some(4),
            8,
            true,
        );
    }

    #[test]
    fn combo_6_sticky_columns_ignore_floating() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::StickyColumns,
            ignore_floating: true,
            ignore_workspace_switch: false,
        });
        assert_eq!(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        assert_trigger(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            2,
            true,
        );
        // Focusing float holds with explicit FloatingFocused and clears column cursor.
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2], Some(1), &layout, Some(90)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        // Returning to A2 only arms, does NOT revive old transition!
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Moving A2 -> A1 triggers fresh.
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(1),
            5,
            true,
        );
    }

    #[test]
    fn combo_7_sticky_columns_ignore_workspace_switch() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::StickyColumns,
            ignore_floating: false,
            ignore_workspace_switch: true,
        });
        // Startup on ws1(A1) -> ColumnArmed; A1 -> A2 triggers.
        assert_eq!(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        assert_trigger(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            2,
            true,
        );
        // Switch ws1 -> ws2(C1): holds with WorkspaceSwitch AND arms column C!
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Duplicate/title frame on C1 stays WorkspaceSwitch while keeping column C armed.
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Very first row move C1 -> C2 on ws2 triggers IMMEDIATELY!
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(2), &layout, Some(6)), &q)
                .unwrap(),
            col_domain(2, 0, &[5, 6]),
            Some(6),
            5,
            true,
        );
        // Switch back ws2 -> ws1(A2), then lateral move A2 -> B1: exits WorkspaceSwitch,
        // arms col B without firing (respects StickyColumns!).
        assert_eq!(
            r.observe(&make_capture(6, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        assert_eq!(
            r.observe(&make_capture(7, &[1, 2], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // B1 -> B2 triggers!
        assert_trigger(
            r.observe(&make_capture(8, &[1, 2], Some(1), &layout, Some(4)), &q)
                .unwrap(),
            col_domain(1, 1, &[3, 4]),
            Some(4),
            8,
            true,
        );
    }

    #[test]
    fn combo_8_sticky_columns_ignore_floating_and_workspace_switch() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let policy = TriggerPolicy::longcat_default();
        assert_eq!(
            policy,
            TriggerPolicy {
                focus_sizing: FocusSizing::StickyColumns,
                ignore_floating: true,
                ignore_workspace_switch: true,
            }
        );
        let mut r = TriggerReducer::new(policy);
        assert_eq!(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        assert_trigger(
            r.observe(&make_capture(2, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            2,
            true,
        );
        // Switch ws1 -> ws2(float F2) -> ws1(A2) -> A1:
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2], Some(2), &layout, Some(91)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        // Returning to ws1(A2) enters ArmedHold AND arms col A on A2!
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // First row move A2 -> A1 triggers immediately!
        assert_trigger(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(1),
            5,
            true,
        );
    }

    // -------------------------------------------------------------------------
    // Edge cases: out-of-order arrivals, empty workspaces, placements, qualifier
    // -------------------------------------------------------------------------

    #[test]
    fn out_of_order_windows_and_workspaces_arrivals_never_trigger_falsely() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;

        // Order A: workspaces arrives first (focused_ws = 2, active = A1 still on ws 1)
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: true,
            ignore_workspace_switch: true,
        });
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2], Some(2), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceFamilyMismatch)
        );
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Order B: windows arrives first on return (focused_ws = 2, active = A1 on ws 1)
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2], Some(2), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceFamilyMismatch)
        );
        assert_eq!(
            r.observe(&make_capture(5, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Within-workspace move resumes cleanly.
        assert_trigger(
            r.observe(&make_capture(6, &[1, 2], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(2),
            6,
            true,
        );
    }

    #[test]
    fn empty_workspace_round_trip_and_same_workspace_no_active_preserve_gate() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: true,
        });
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2, 3], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        // Switch ws1(A1) -> empty ws3(None) -> ws1(A1): zero triggers on round-trip!
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2, 3], Some(3), &layout, None), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::NoActiveWindow)
        );
        assert_eq!(
            r.observe(&make_capture(3, &[1, 2, 3], Some(3), &layout, None), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::NoActiveWindow)
        );
        assert_eq!(
            r.observe(&make_capture(4, &[1, 2, 3], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Transient None on the SAME workspace while in ArmedHold preserves ArmedHold!
        assert_eq!(
            r.observe(&make_capture(5, &[1, 2, 3], Some(1), &layout, None), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::NoActiveWindow)
        );
        assert_eq!(
            r.observe(&make_capture(6, &[1, 2, 3], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        // Moving to a different window on ws1 exits ArmedHold and triggers.
        assert_trigger(
            r.observe(&make_capture(7, &[1, 2, 3], Some(1), &layout, Some(3)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(3),
            7,
            true,
        );
        // Transient None on the SAME workspace while Active preserves Active.
        assert_eq!(
            r.observe(&make_capture(8, &[1, 2, 3], Some(1), &layout, None), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::NoActiveWindow)
        );
        assert_trigger(
            r.observe(&make_capture(9, &[1, 2, 3], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            9,
            true,
        );
    }

    #[test]
    fn duplicate_and_title_frames_in_armed_hold_stay_held() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: true,
        });
        assert_trigger(
            r.observe(&make_capture(1, &[1, 2], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        assert_eq!(
            r.observe(&make_capture(2, &[1, 2], Some(2), &layout, Some(5)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
        );
        for v in 3..=6 {
            let mut c = make_capture(v, &[1, 2], Some(2), &layout, Some(5));
            c.windows.get_mut(&win_key(1, 5)).unwrap().title = Some(format!("title-{v}"));
            assert_eq!(
                r.observe(&c, &q).unwrap(),
                TriggerDisposition::Hold(HoldReason::WorkspaceSwitch)
            );
        }
        // Moving to C2 releases ArmedHold.
        assert_trigger(
            r.observe(&make_capture(7, &[1, 2], Some(2), &layout, Some(6)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 2)),
            Some(6),
            7,
            true,
        );
    }

    #[test]
    fn same_id_tile_to_float_and_back_is_guarded() {
        let q = DefaultColumnQualifier;
        for focus_sizing in [FocusSizing::FollowFocus, FocusSizing::StickyColumns] {
            let mut r = TriggerReducer::new(TriggerPolicy {
                focus_sizing,
                ignore_floating: true,
                ignore_workspace_switch: false,
            });
            let tiled = vec![WinSpec::tiled(1, 1, 0), WinSpec::tiled(2, 1, 0)];
            // Arm/trigger on win 1 then win 2.
            let _ = r
                .observe(&make_capture(1, &[1], Some(1), &tiled, Some(1)), &q)
                .unwrap();
            let d2 = r
                .observe(&make_capture(2, &[1], Some(1), &tiled, Some(2)), &q)
                .unwrap();
            assert!(matches!(d2, TriggerDisposition::Trigger(_)));

            // Same ID (win 2) becomes floating!
            let floated = vec![WinSpec::tiled(1, 1, 0), WinSpec::floating(2, Some(1))];
            assert_eq!(
                r.observe(&make_capture(3, &[1], Some(1), &floated, Some(2)), &q)
                    .unwrap(),
                TriggerDisposition::Hold(HoldReason::FloatingFocused)
            );

            // Same ID (win 2) returns to tiled: FollowFocus resumes fresh; StickyColumns only arms.
            let d4 = r
                .observe(&make_capture(4, &[1], Some(1), &tiled, Some(2)), &q)
                .unwrap();
            match focus_sizing {
                FocusSizing::FollowFocus => {
                    assert_trigger(d4, TriggerDomain::Global, Some(2), 4, true);
                }
                FocusSizing::StickyColumns => {
                    assert_eq!(d4, TriggerDisposition::Hold(HoldReason::ColumnArmed));
                }
            }
        }
    }

    #[test]
    fn unknown_scratchpad_dangling_placement_and_unavailable_workspace_hold() {
        let q = DefaultColumnQualifier;
        let mut r = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: true,
            ignore_workspace_switch: true,
        });
        let windows = vec![
            WinSpec::tiled(1, 1, 0),
            WinSpec::scratchpad(2, None),
            WinSpec::unknown(3, None),
            WinSpec::unknown(4, Some(1)),
        ];

        assert_trigger(
            r.observe(&make_capture(1, &[1], Some(1), &windows, Some(1)), &q)
                .unwrap(),
            TriggerDomain::Workspace(ws_key(1, 1)),
            Some(1),
            1,
            true,
        );
        // Scratchpad with workspace = None -> FloatingFocused.
        assert_eq!(
            r.observe(&make_capture(2, &[1], Some(1), &windows, Some(2)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::FloatingFocused)
        );
        // Unknown placement (with or without workspace) -> UnknownPlacement.
        assert_eq!(
            r.observe(&make_capture(3, &[1], Some(1), &windows, Some(3)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::UnknownPlacement)
        );
        assert_eq!(
            r.observe(&make_capture(4, &[1], Some(1), &windows, Some(4)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::UnknownPlacement)
        );
        // Dangling active_window key not in capture.windows -> UnknownPlacement.
        let mut dangling = make_capture(5, &[1], Some(1), &windows, None);
        dangling.active_window = Some(win_key(1, 999));
        assert_eq!(
            r.observe(&dangling, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::UnknownPlacement)
        );
        // Zero focused workspaces -> WorkspaceUnavailable.
        assert_eq!(
            r.observe(&make_capture(6, &[1], None, &windows, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceUnavailable)
        );
        // Two focused+active workspaces -> WorkspaceUnavailable.
        let mut dup_ws = make_capture(7, &[1, 2], Some(1), &windows, Some(1));
        for ws in dup_ws.workspaces.values_mut() {
            ws.focused = true;
            ws.active = true;
        }
        assert_eq!(
            r.observe(&dup_ws, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::WorkspaceUnavailable)
        );
    }

    #[test]
    fn column_qualifier_context_invalidation_rearms_without_triggering() {
        struct ContextQualifier {
            ctx: RefCell<String>,
            seen_prev: RefCell<Vec<Option<WindowKey>>>,
        }
        impl ColumnQualifier for ContextQualifier {
            fn qualify(
                &self,
                capture: &DesktopCapture,
                group_key: &GroupKey,
                group: &GroupView,
                active: &WindowKey,
                previous_active: Option<&WindowKey>,
            ) -> Option<String> {
                self.seen_prev.borrow_mut().push(previous_active.cloned());
                DefaultColumnQualifier
                    .qualify(capture, group_key, group, active, previous_active)
                    .map(|_| self.ctx.borrow().clone())
            }
        }

        let layout = standard_layout();
        let q = ContextQualifier {
            ctx: RefCell::new("ctx-1".into()),
            seen_prev: RefCell::new(Vec::new()),
        };
        let mut r = TriggerReducer::new(TriggerPolicy::longcat_default());

        assert_eq!(
            r.observe(&make_capture(1, &[1], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        assert_trigger(
            r.observe(&make_capture(2, &[1], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            2,
            true,
        );
        // Context changes on row move A2 -> A1: invalidates cursor and rearms instead of firing!
        *q.ctx.borrow_mut() = "ctx-2".into();
        assert_eq!(
            r.observe(&make_capture(3, &[1], Some(1), &layout, Some(1)), &q)
                .unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Subsequent move within ctx-2 triggers.
        assert_trigger(
            r.observe(&make_capture(4, &[1], Some(1), &layout, Some(2)), &q)
                .unwrap(),
            col_domain(1, 0, &[1, 2]),
            Some(2),
            4,
            true,
        );
        assert_eq!(
            *q.seen_prev.borrow(),
            vec![
                None,
                Some(win_key(1, 1)),
                Some(win_key(1, 2)),
                Some(win_key(1, 1)),
            ]
        );
    }

    #[test]
    fn startup_readiness_freshness_errors_and_reset() {
        let layout = standard_layout();
        let q = DefaultColumnQualifier;

        // FollowFocus without workspaces (explicit opt-out) only requires windows_status.is_current().
        let mut ff = TriggerReducer::new(TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: false,
        });
        let mut not_ready = make_capture(1, &[1], Some(1), &layout, Some(1));
        not_ready.windows_status = FamilyStatus::default();
        not_ready.workspaces_status = FamilyStatus::default();
        assert_eq!(
            ff.observe(&not_ready, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::NotReady)
        );
        // Windows current (even with workspaces unseen and no stamp) is ready for plain FollowFocus.
        let mut win_only = make_capture(2, &[1], Some(1), &layout, Some(1));
        win_only.windows_status = FamilyStatus {
            stamp: None,
            health: Health::Current,
        };
        win_only.workspaces_status = FamilyStatus::default();
        assert_trigger(
            ff.observe(&win_only, &q).unwrap(),
            TriggerDomain::Global,
            Some(1),
            2,
            true,
        );
        // Stale workspaces does NOT error when !requires_workspaces().
        let mut stale_ws = win_only.clone();
        stale_ws.version = ObservationVersion(3);
        stale_ws.workspaces_status.health = Health::Stale(LossReason::Disconnected);
        assert_trigger(
            ff.observe(&stale_ws, &q).unwrap(),
            TriggerDomain::Global,
            Some(1),
            2,
            false,
        );

        // Zoomer's default (FollowFocus + ignore_workspace_switch = true) requires workspaces too.
        let mut zoom_default = TriggerReducer::new(TriggerPolicy::zoomer_default());
        assert_eq!(
            zoom_default.observe(&win_only, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::NotReady)
        );
        assert_eq!(
            zoom_default.observe(&stale_ws, &q),
            Err(TriggerFreshnessError::WorkspacesStale)
        );

        // StickyColumns / ignore_workspace_switch requires both families current in capture.scope.epoch.
        let mut sc = TriggerReducer::new(TriggerPolicy::longcat_default());
        assert_eq!(
            sc.observe(&win_only, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::NotReady)
        );
        // Mismatched stamp epoch -> NotReady (and scope not bound yet).
        let mut wrong_epoch = make_capture(2, &[1], Some(1), &layout, Some(1));
        wrong_epoch.workspaces_status.stamp = Some(FamilyStamp {
            epoch: Epoch(0),
            position: 1,
        });
        assert_eq!(
            sc.observe(&wrong_epoch, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::NotReady)
        );
        // Once ready, scope binds to epoch 1.
        let ready = make_capture(3, &[1], Some(1), &layout, Some(1));
        assert_eq!(
            sc.observe(&ready, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );

        // Freshness errors: Disconnected, WindowsStale, WorkspacesStale, ScopeChanged.
        let mut disc = ready.clone();
        disc.connected = false;
        assert_eq!(
            sc.observe(&disc, &q),
            Err(TriggerFreshnessError::Disconnected)
        );
        let mut w_stale = ready.clone();
        w_stale.windows_status.health = Health::Stale(LossReason::Disconnected);
        assert_eq!(
            sc.observe(&w_stale, &q),
            Err(TriggerFreshnessError::WindowsStale)
        );
        let mut ws_stale = ready.clone();
        ws_stale.workspaces_status.health = Health::Stale(LossReason::Disconnected);
        assert_eq!(
            sc.observe(&ws_stale, &q),
            Err(TriggerFreshnessError::WorkspacesStale)
        );
        let mut new_scope = ready.clone();
        new_scope.scope.epoch = Epoch(2);
        assert_eq!(
            sc.observe(&new_scope, &q),
            Err(TriggerFreshnessError::ScopeChanged)
        );

        // After reset(), a new scope can bind cleanly.
        sc.reset();
        assert_eq!(sc.policy(), TriggerPolicy::longcat_default());
        new_scope.windows_status.stamp = Some(FamilyStamp {
            epoch: Epoch(2),
            position: 1,
        });
        new_scope.workspaces_status.stamp = Some(FamilyStamp {
            epoch: Epoch(2),
            position: 1,
        });
        assert_eq!(
            sc.observe(&new_scope, &q).unwrap(),
            TriggerDisposition::Hold(HoldReason::ColumnArmed)
        );
        // Scope is now bound to epoch 2, so reverting to epoch 1 errors.
        assert_eq!(
            sc.observe(&ready, &q),
            Err(TriggerFreshnessError::ScopeChanged)
        );
    }
}
