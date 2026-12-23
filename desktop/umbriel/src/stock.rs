//! Stock projection. Native placement is reported; physical axis is inferred
//! from separated content rectangles, NOT from coincident x coordinates.
use std::collections::{BTreeMap, BTreeSet};
use winstate_umbriel::model::RawSlot;
use zk_desktop::*;

/// Raw per-window stock `(column, row)` slot evidence fed identically by both
/// the legacy Umbriel reducer and the Winstate stock adapter into the shared
/// stock grouping and eligibility rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StockSlot {
    /// Explicit non-negative `(column, row)` slot.
    Slot { column: usize, row: usize },
    /// Explicit outside-the-scrolling-strip sentinel `(-1, -1)`.
    Outside,
    /// Both `column` and `row` omitted (`(None, None)`).
    Omitted,
    /// Half-reported or out-of-range coordinate pair.
    Malformed,
}

impl StockSlot {
    pub(crate) fn from_i32(column: Option<i32>, row: Option<i32>) -> Self {
        match (column, row) {
            (Some(c), Some(r)) if c >= 0 && r >= 0 => Self::Slot {
                column: c as usize,
                row: r as usize,
            },
            (Some(-1), Some(-1)) => Self::Outside,
            (None, None) => Self::Omitted,
            _ => Self::Malformed,
        }
    }

    pub(crate) fn from_winstate(raw: RawSlot) -> Self {
        match raw {
            RawSlot::Slot(pos) => Self::Slot {
                column: pos.column,
                row: pos.row,
            },
            RawSlot::Outside => Self::Outside,
            RawSlot::Omitted => Self::Omitted,
            RawSlot::Malformed { .. } => Self::Malformed,
        }
    }

    pub(crate) fn group_key(self, workspace: Option<&WorkspaceKey>) -> Option<GroupKey> {
        match (workspace, self) {
            (Some(ws), Self::Slot { column, .. }) => Some(GroupKey {
                workspace: ws.clone(),
                position: NativeId::Number(column as u64),
            }),
            _ => None,
        }
    }
}

pub(crate) fn project_groups(
    capture: &mut DesktopCapture,
    slots: &BTreeMap<WindowKey, StockSlot>,
) {
    // Reported (-1,-1) means explicit outside the scrolling strip, not a
    // missing sibling. An omitted, malformed, or half-reported slot on any
    // workspace window withholds complete membership for that workspace.
    let mut incomplete = BTreeSet::new();
    let mut groups: BTreeMap<GroupKey, Vec<(usize, WindowKey)>> = BTreeMap::new();
    for w in capture.windows.values() {
        let slot = slots.get(&w.key).copied().unwrap_or(StockSlot::Omitted);
        match slot {
            StockSlot::Slot { row, .. } => {
                if let Some(group) = &w.group {
                    groups
                        .entry(group.clone())
                        .or_default()
                        .push((row, w.key.clone()));
                } else if w.workspace.is_some() {
                    incomplete.extend(w.workspace.clone());
                }
            }
            StockSlot::Outside => {
                // Explicit (-1, -1) nonmember is permitted by the stock contract.
            }
            StockSlot::Omitted | StockSlot::Malformed => {
                if !matches!(w.placement, Placement::Scratchpad(_)) {
                    incomplete.extend(w.workspace.clone());
                }
            }
        }
    }
    for workspace in capture.workspaces.values_mut() {
        let complete = !incomplete.contains(&workspace.key);
        if complete
            && workspace.layout.as_deref() == Some("scrolling")
            && capture.windows_status.is_current()
            && capture.workspaces_status.is_current()
        {
            workspace.grouping = Evidence::Reported;
        }
    }
    for (key, mut rows) in groups {
        rows.sort();
        let complete = rows
            .iter()
            .enumerate()
            .all(|(index, (row, _))| *row == index)
            && !incomplete.contains(&key.workspace);
        let members: Vec<_> = rows.into_iter().map(|(_, id)| id).collect();
        let windows: Vec<_> = members.iter().map(|id| &capture.windows[id]).collect();
        let axis = infer_axis(&windows);
        let eligible = eligibility(capture, &key, &windows, complete, axis);
        capture.groups.insert(
            key.clone(),
            GroupView {
                key,
                members,
                secondary_axis: axis,
                membership: if complete {
                    Evidence::Reported
                } else {
                    Evidence::Unavailable
                },
                bounds: None,
                geometry_evidence: if axis.is_some() {
                    Evidence::Inferred
                } else {
                    Evidence::Unavailable
                },
                edge_eligibility: eligible,
            },
        );
    }
    capture.capabilities.reported_groups = capture
        .groups
        .values()
        .any(|g| g.membership == Evidence::Reported);
    capture.capabilities.relative_edge_by_id = capture
        .groups
        .values()
        .any(|g| g.edge_eligibility == EdgeEligibility::Eligible);
}

pub(crate) fn eligibility(
    c: &DesktopCapture,
    key: &GroupKey,
    windows: &[&WindowView],
    complete: bool,
    axis: Option<Axis>,
) -> EdgeEligibility {
    if !c.is_ready() {
        return EdgeEligibility::FamilyUnavailable;
    }
    if !complete {
        return EdgeEligibility::InconsistentMembership;
    }
    let Some(ws) = c.workspaces.get(&key.workspace) else {
        return EdgeEligibility::InconsistentMembership;
    };
    if ws.layout.as_deref() != Some("scrolling") {
        return EdgeEligibility::UnsupportedLayout;
    }
    let Some(name) = &ws.output else {
        return EdgeEligibility::OutputUnavailable;
    };
    let output_key = OutputKey {
        scope: key.workspace.scope.clone(),
        name: name.clone(),
    };
    let Some(output) = c.outputs.get(&output_key) else {
        return EdgeEligibility::OutputUnavailable;
    };
    if output.enabled != Some(true)
        || output.powered != Some(true)
        || !output
            .usable_area
            .is_some_and(|r| r.size.width > 0. && r.size.height > 0.)
        || !output
            .logical_size
            .is_some_and(|s| s.width > 0. && s.height > 0.)
        || output.position.is_none()
    {
        return EdgeEligibility::OutputUnavailable;
    }
    if windows
        .iter()
        .any(|w| w.output.as_ref() != Some(&output_key))
    {
        return EdgeEligibility::InconsistentMembership;
    }
    if windows
        .iter()
        .any(|w| w.placement != Placement::Tiled || !w.presentation.ordinary_untabbed())
    {
        return EdgeEligibility::UnsupportedPresentation;
    }
    if windows.len() < 2 {
        return EdgeEligibility::TooFewMembers;
    }
    if axis.is_none() {
        return EdgeEligibility::AmbiguousAxis;
    }
    EdgeEligibility::Eligible
}

/// Candidate evidence only: the controller must also wait for relevant geometry
/// quietness. Mixed target-position/committed-size frames are not allocations.
pub fn infer_axis(windows: &[&WindowView]) -> Option<Axis> {
    if windows.len() < 2 {
        return None;
    }
    let rects = windows
        .iter()
        .map(|w| Some((w.geometry.target_position?, w.geometry.content_size?)))
        .collect::<Option<Vec<_>>>()?;
    if rects.iter().any(|(p, s)| {
        ![p.x, p.y, s.width, s.height]
            .into_iter()
            .all(f64::is_finite)
            || s.width <= 0.
            || s.height <= 0.
    }) {
        return None;
    }
    let separated = |vertical: bool| {
        let along = |(p, s): &(Point, Size)| {
            if vertical {
                (p.y, s.height)
            } else {
                (p.x, s.width)
            }
        };
        let across = |(p, s): &(Point, Size)| {
            if vertical {
                (p.x, s.width)
            } else {
                (p.y, s.height)
            }
        };
        let start = rects
            .iter()
            .map(|r| across(r).0)
            .fold(f64::NEG_INFINITY, f64::max);
        let end = rects
            .iter()
            .map(|r| {
                let (p, h) = across(r);
                p + h
            })
            .fold(f64::INFINITY, f64::min);
        start < end
            && rects.windows(2).all(|pair| {
                let (p, h) = along(&pair[0]);
                p + h <= along(&pair[1]).0
            })
    };
    match (separated(false), separated(true)) {
        (true, false) => Some(Axis::Horizontal),
        (false, true) => Some(Axis::Vertical),
        _ => None,
    }
}
