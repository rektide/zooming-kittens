//! Stock Umbriel observation backed directly by Winstate M3
//! (`UmbrielReactiveDriver` + `FollowReader` + `UmbrielRefreshHandle` + `DesktopView`).
//!
//! Zero `umbriel-tracking::Tracker` and zero `kubeless-view-impact`.
//! Exposes both [`attach_stock`] (for shared-source / Shared Oracle hosts that
//! already own an [`UmbrielReactiveDriver`]) and [`subscribe_stock`] (for
//! standalone `zk longcat --backend winstate-umbriel`).
use std::{collections::BTreeMap, sync::Arc};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};
use umbriel_client::{Endpoint, Reconnect};
use winstate_model::{
    BoxKind, CommitDelta, Discontinuity, Epoch as WinstateEpoch, Extent, Health as WinstateHealth,
    LossKind, SeatId, SourceId as WinstateSourceId,
};
use winstate_reactive::{DesktopCut, FollowEnd, FollowItem};
use winstate_umbriel::{
    model::{ModelError, RawSlot, Selection},
    reactive::{
        NativeFamilyPositions, ReactiveDriverError, StepOutcome, UmbrielReactiveDriver,
        UmbrielReactiveOptions, UmbrielSourceSession,
    },
};
use zk_desktop::*;

use crate::source::{Options, Source, WindowsRefresh};
use crate::stock::StockSlot;

/// Projects one Winstate [`DesktopCut`] + [`NativeFamilyPositions`] into a
/// stock [`DesktopCapture`] (windows, workspaces, outputs, scrolling groups,
/// inferred axis, and stock edge eligibility).
pub(crate) fn project_cut(
    origin: PublicationOrigin,
    scope: Scope,
    winstate_source: WinstateSourceId,
    version: ObservationVersion,
    connected: bool,
    cut: &DesktopCut,
    positions: NativeFamilyPositions,
) -> DesktopCapture {
    let view = cut.view(winstate_source);
    let epoch = scope.epoch;
    let mut after = DesktopCapture::empty(scope.clone(), Capabilities::READ_ONLY);
    after.origin = origin;
    after.version = version;
    after.connected = connected;
    after.windows_status = map_family_status(view.windows_health(), epoch, positions.windows);
    after.workspaces_status =
        map_family_status(view.workspaces_health(), epoch, positions.workspaces);
    after.outputs_status = Some(map_family_status(
        view.outputs_health(),
        epoch,
        positions.outputs,
    ));

    // Build per-window raw scrolling slot lookup from Winstate's raw scrolling inputs.
    // Preserves explicit slots, explicit outside (-1,-1), omitted, and malformed
    // coordinates across tiled, floating, and tab-hidden windows identically to
    // the legacy stock reader.
    let mut raw_slots_by_window: BTreeMap<&str, RawSlot> = BTreeMap::new();
    if let Some(src_scrolling) = cut.layouts.scrolling.for_source(winstate_source) {
        for ws_input in src_scrolling.inputs().values() {
            for (win_id, raw_slot) in &ws_input.raw_slots {
                raw_slots_by_window.insert(win_id.as_str(), *raw_slot);
            }
        }
    }

    let active_window_id = view
        .seat(&SeatId::from("default"))
        .and_then(|seat| seat.focused_window.value())
        .and_then(|opt| opt.as_ref());

    let mut slots: BTreeMap<WindowKey, StockSlot> = BTreeMap::new();
    let mut missing_required_stock_field = false;

    for w in view.windows() {
        let key = window_key(&scope, w.life.id.as_str());
        // Required non-Option stock-control fields in `umbriel_protocol::model::Window`
        // (`workspace`, `scratchpad`, `active`, `floating`, `x/y/w/h`) must be reported
        // on every window row; omitting any withholds stock readiness (`InvalidSnapshot`),
        // matching legacy `Reducer`. Working-line optional fields (`output`, `tabbed`,
        // `tab_hidden`, `fullscreen`, `maximized`, `maximized_to_edges`, `pinned`,
        // `minimized`, `title_bar`, `tab_index`, `visible`) stay `Option<_>` so
        // `stock::project_groups` refuses execution (`UnsupportedPresentation` /
        // `InconsistentMembership`) without rejecting older servers. Display-only
        // metadata (`title`, `app_id`, `pid`) remains optional.
        let ws_opt = match w.home.value() {
            Some(opt) => opt.as_ref().map(|ws| workspace_key(&scope, ws.as_str())),
            None => {
                missing_required_stock_field = true;
                None
            }
        };
        let scratchpad = match w.scratchpad.value() {
            Some(opt) => opt.as_ref(),
            None => {
                missing_required_stock_field = true;
                None
            }
        };
        let flags = w.flags.value();
        let active_flag = flags.and_then(|f| f.active);
        let floating = flags.and_then(|f| f.floating);
        if active_flag.is_none() || floating.is_none() {
            missing_required_stock_field = true;
        }
        let placement = if let Some(sp) = scratchpad {
            Placement::Scratchpad(sp.clone())
        } else {
            match floating {
                Some(true) => Placement::Floating,
                Some(false) if ws_opt.is_some() => Placement::Tiled,
                Some(false) | None => Placement::Unknown,
            }
        };
        let stock_slot = raw_slots_by_window
            .get(w.life.id.as_str())
            .copied()
            .map(StockSlot::from_winstate)
            .unwrap_or(StockSlot::Omitted);
        let group = stock_slot.group_key(ws_opt.as_ref());
        slots.insert(key.clone(), stock_slot);

        let mut target_position = None;
        let mut content_size = None;
        if let Some(meas) = w.measurements.value() {
            for m in meas {
                match (m.box_kind, &m.extent) {
                    (BoxKind::Frame, Extent::Point(p)) => {
                        target_position = Some(Point {
                            x: p.x.get(),
                            y: p.y.get(),
                        });
                    }
                    (BoxKind::ClientContent, Extent::Size(s)) => {
                        content_size = Some(Size {
                            width: s.w().get(),
                            height: s.h().get(),
                        });
                    }
                    _ => {}
                }
            }
        }
        if target_position.is_none() || content_size.is_none() {
            missing_required_stock_field = true;
        }

        let labels = w.labels.value();
        let active = active_flag.unwrap_or(false) && active_window_id.is_some_and(|id| *id == w.life.id);

        after.windows.insert(
            key.clone(),
            WindowView {
                key,
                workspace: ws_opt,
                group,
                placement,
                output: w
                    .main_output
                    .value()
                    .and_then(|opt| opt.as_ref())
                    .map(|out| OutputKey {
                        scope: scope.clone(),
                        name: out.as_str().to_owned(),
                    }),
                presentation: Presentation {
                    title_bar: flags.and_then(|f| f.title_bar),
                    tabbed: flags.and_then(|f| f.tabbed),
                    tab_index: flags.and_then(|f| f.tab_index),
                    tab_hidden: flags.and_then(|f| f.tab_hidden),
                    fullscreen: flags.and_then(|f| f.fullscreen),
                    maximized: flags.and_then(|f| f.maximized),
                    maximized_to_edges: flags.and_then(|f| f.maximized_to_edges),
                    pinned: flags.and_then(|f| f.pinned),
                    minimized: flags.and_then(|f| f.minimized),
                    visible: flags.and_then(|f| f.reported_visible),
                    parent: w
                        .parent
                        .value()
                        .and_then(|opt| opt.as_ref())
                        .map(|pid| window_key(&scope, pid.as_str())),
                    region: w.region.value().and_then(|opt| opt.clone()),
                },
                title: labels.and_then(|l| l.title.clone()),
                app_id: labels.and_then(|l| l.app_id.clone()),
                pid: labels.and_then(|l| l.pid),
                active,
                geometry: Geometry {
                    content_size,
                    target_position,
                    ..Geometry::default()
                },
            },
        );
    }

    after.active_window = after
        .windows
        .values()
        .find(|w| w.active)
        .map(|w| w.key.clone());

    for ws in view.workspaces() {
        let key = workspace_key(&scope, ws.life.id.as_str());
        after.workspaces.insert(
            key.clone(),
            WorkspaceView {
                key,
                name: Some(
                    ws.name
                        .value()
                        .and_then(|opt| opt.clone())
                        .unwrap_or_default(),
                ),
                output: ws
                    .output
                    .value()
                    .and_then(|opt| opt.as_ref())
                    .map(|o| o.as_str().to_owned()),
                active: ws.active.value().and_then(|o| *o).unwrap_or(false),
                focused: ws.focused.value().and_then(|o| *o).unwrap_or(false),
                layout: ws.layout_mode.value().and_then(|o| o.clone()),
                geometry: None,
                grouping: Evidence::Unavailable,
            },
        );
    }

    for out in view.outputs() {
        let key = OutputKey {
            scope: scope.clone(),
            name: out.life.id.as_str().to_owned(),
        };
        let logical = out.logical_rect.value().and_then(|o| *o);
        let usable = out.usable_area.value().and_then(|o| *o);
        after.outputs.insert(
            key.clone(),
            OutputView {
                key,
                enabled: out.enabled.value().and_then(|o| *o),
                powered: out.powered.value().and_then(|o| *o),
                position: logical.map(|r| Point {
                    x: r.x().get(),
                    y: r.y().get(),
                }),
                logical_size: logical.map(|r| Size {
                    width: r.size.w().get(),
                    height: r.size.h().get(),
                }),
                usable_area: usable.map(|r| Rect {
                    origin: Point {
                        x: r.x().get(),
                        y: r.y().get(),
                    },
                    size: Size {
                        width: r.size.w().get(),
                        height: r.size.h().get(),
                    },
                }),
                scale: out.scale.value().and_then(|o| o.map(|s| s.get())),
                transform: out.transform.value().and_then(|o| o.clone()),
            },
        );
    }

    if missing_required_stock_field && after.windows_status.is_current() {
        after.windows_status.health = Health::Stale(LossReason::InvalidSnapshot);
    }

    crate::stock::project_groups(&mut after, &slots);
    after
}

fn map_loss_kind(kind: LossKind) -> LossReason {
    match kind {
        LossKind::Disconnected | LossKind::Lagged => LossReason::Disconnected,
        LossKind::DecodeError => LossReason::InvalidSnapshot,
        LossKind::SourceReplaced => LossReason::EpochChanged,
        LossKind::ProtocolError | LossKind::Unsupported => {
            LossReason::Protocol(format!("{kind:?}"))
        }
    }
}

fn map_family_status(
    health: &WinstateHealth,
    epoch: Epoch,
    position: Option<u64>,
) -> FamilyStatus {
    let stamp = position.map(|position| FamilyStamp { epoch, position });
    match health {
        WinstateHealth::Waiting | WinstateHealth::NotSelected => FamilyStatus {
            stamp,
            health: Health::Unseen,
        },
        WinstateHealth::Current(_) => FamilyStatus {
            stamp,
            health: Health::Current,
        },
        WinstateHealth::Stale { cause, .. } => FamilyStatus {
            stamp,
            health: Health::Stale(map_loss_kind(cause.kind)),
        },
        WinstateHealth::Closed { .. } => FamilyStatus {
            stamp,
            health: Health::Stale(LossReason::Shutdown),
        },
    }
}

fn window_key(scope: &Scope, id: &str) -> WindowKey {
    WindowKey {
        scope: scope.clone(),
        native: NativeId::Text(id.to_owned()),
    }
}

fn workspace_key(scope: &Scope, id: &str) -> WorkspaceKey {
    WorkspaceKey {
        scope: scope.clone(),
        native: NativeId::Text(id.to_owned()),
    }
}

fn dirty_workspace_keys(scope: &Scope, delta: &CommitDelta) -> Vec<WorkspaceKey> {
    delta
        .dirty_workspaces
        .iter()
        .chain(delta.geometry_dirty_workspaces.iter())
        .map(|ws| workspace_key(scope, ws.as_str()))
        .collect()
}

fn active_source_in_cut(
    cut: &DesktopCut,
    fallback: WinstateSourceId,
) -> (WinstateSourceId, WinstateEpoch) {
    if let Some((&id, st)) = cut.core.sources().iter().rev().find(|(_, s)| s.is_active()) {
        (id, st.epoch)
    } else if let Some(st) = cut.core.source(fallback) {
        (fallback, st.epoch)
    } else {
        (fallback, WinstateEpoch::INITIAL)
    }
}

fn has_observed_stock_family(cut: &DesktopCut, source: WinstateSourceId) -> bool {
    let view = cut.view(source);
    let positions = cut.native_watermarks(source);
    !matches!(
        view.windows_health(),
        WinstateHealth::Waiting | WinstateHealth::NotSelected
    ) || !matches!(
        view.workspaces_health(),
        WinstateHealth::Waiting | WinstateHealth::NotSelected
    ) || !matches!(
        view.outputs_health(),
        WinstateHealth::Waiting | WinstateHealth::NotSelected
    ) || positions.windows.is_some()
        || positions.workspaces.is_some()
        || positions.outputs.is_some()
}

fn map_follow_end(end: &FollowEnd) -> LossReason {
    match end {
        FollowEnd::Lagged { .. } => LossReason::ObserverLag,
        FollowEnd::Closed => LossReason::Shutdown,
        FollowEnd::SourceLost { cause, .. } => map_loss_kind(cause.kind),
    }
}

/// Internal per-commit outcome produced by [`attach_stock_with_tap`].
#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum AttachCommitOutcome {
    Updated {
        capture: Arc<DesktopCapture>,
        rejected: bool,
    },
    Gap {
        capture: Arc<DesktopCapture>,
        already_retired: bool,
        reason: LossReason,
    },
    ReplacedSource {
        capture: Arc<DesktopCapture>,
        already_retired: bool,
    },
    Skipped(Arc<DesktopCapture>),
}

impl AttachCommitOutcome {
    pub fn capture(&self) -> &Arc<DesktopCapture> {
        match self {
            Self::Updated { capture, .. }
            | Self::Gap { capture, .. }
            | Self::ReplacedSource { capture, .. }
            | Self::Skipped(capture) => capture,
        }
    }
}

/// Internal non-blocking event emitted by [`attach_stock_with_tap`] for
/// CommitSeq-correlated Direction 2 live shadow verification.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum AttachTapEvent {
    Commit {
        seq: winstate_model::CommitSeq,
        outcome: AttachCommitOutcome,
    },
    Lost {
        reason: LossReason,
        capture: Arc<DesktopCapture>,
    },
}

#[doc(hidden)]
pub type AttachTap = Arc<dyn Fn(AttachTapEvent) + Send + Sync>;

/// Internal driver + attach taps for Direction 2 live passive shadow / trace recording.
#[doc(hidden)]
pub struct WinstateStockTaps {
    pub driver_tap: Option<winstate_umbriel::reactive::RawObservationTap>,
    pub attach_tap: Option<AttachTap>,
}

/// Attaches a stock Feedback consumer view onto an existing coherent
/// [`UmbrielSourceSession`].
///
/// The caller retains ownership of [`UmbrielReactiveDriver`]; this projection
/// binds the session's endpoint, ordered `FollowReader`, bounded same-stream
/// `UmbrielRefreshHandle`, and lock-free `AdmissionHandle` together so
/// unrelated components cannot be mixed, warm/late attach starts immediately
/// ready with pinned per-family native watermarks, and stale edge sends are
/// rejected lock-free in `request_if` even if this projection task is stalled.
pub fn attach_stock(
    session: UmbrielSourceSession,
    source: SourceId,
    options: Options,
) -> Result<(Source, Observer), umbriel_client::Error> {
    attach_stock_with_tap(session, source, options, None)
}

#[doc(hidden)]
pub fn attach_stock_with_tap(
    session: UmbrielSourceSession,
    source: SourceId,
    options: Options,
    attach_tap: Option<AttachTap>,
) -> Result<(Source, Observer), umbriel_client::Error> {
    if source.backend != Backend::Umbriel
        || options.observer_capacity == 0
        || options
            .observer_capacity
            .checked_next_power_of_two()
            .is_none()
    {
        return Err(umbriel_client::Error::InvalidOptions(
            "invalid desktop source/capacity",
        ));
    }

    let endpoint = session.endpoint().clone();
    let admission = session.admission();
    let refresh_handle = session.refresh_handle();
    let fallback_source = session.current_source();
    let mut follow = session.follow();

    let origin = PublicationOrigin::next();
    let mut empty = DesktopCapture::empty(
        Scope {
            source: source.clone(),
            epoch: Epoch(0),
        },
        Capabilities::READ_ONLY,
    );
    empty.origin = origin;
    empty.outputs_status = Some(FamilyStatus::default());
    let empty_arc = Arc::new(empty);
    let (publisher, observer) = Publisher::new(empty_arc.clone(), options.observer_capacity);

    let mut current = empty_arc.clone();
    let mut active_source = fallback_source;
    let mut seen_any_ready = false;
    let mut epoch_base_ws: u64 = 0;
    let mut epoch_base_zk: u64 = 1;
    let mut epoch_retired = false;
    let mut initial_coords = (active_source, WinstateEpoch::INITIAL, Epoch(0));
    let mut initial_token = (origin, ObservationVersion(0), None);
    let mut already_ended = false;

    // Synchronously process the pinned `FollowItem::Initial` (or immediate
    // post-loss `FollowEnd`) captured atomically at `session.follow()` so warm
    // late attach becomes ready immediately on a quiet running source using the
    // cut's own pinned per-family native watermarks.
    match follow.try_recv() {
        Some(Ok(FollowItem::Initial(init_cut))) => {
            let (init_source, init_ws_epoch) = active_source_in_cut(&init_cut, fallback_source);
            active_source = init_source;
            epoch_base_ws = init_ws_epoch.0;
            epoch_base_zk = init_ws_epoch.0.saturating_add(1);
            if has_observed_stock_family(&init_cut, active_source) {
                let positions = init_cut.native_watermarks(active_source);
                let init_epoch = Epoch(epoch_base_zk);
                let baseline = Arc::new(project_cut(
                    origin,
                    Scope {
                        source: source.clone(),
                        epoch: init_epoch,
                    },
                    active_source,
                    ObservationVersion(1),
                    !init_cut.is_terminated(),
                    &init_cut,
                    positions,
                ));
                let baseline_invalid = matches!(
                    baseline.windows_status.health,
                    Health::Stale(LossReason::InvalidSnapshot)
                ) || matches!(
                    baseline.workspaces_status.health,
                    Health::Stale(LossReason::InvalidSnapshot)
                ) || baseline.outputs_status.as_ref().is_some_and(|s| {
                    matches!(s.health, Health::Stale(LossReason::InvalidSnapshot))
                });
                initial_coords = (active_source, init_ws_epoch, init_epoch);
                initial_token = (
                    origin,
                    baseline.version,
                    (!baseline_invalid)
                        .then(|| init_cut.admission_token())
                        .flatten(),
                );
                seen_any_ready = baseline.is_ready();
                epoch_retired = !baseline.is_ready()
                    && (matches!(
                        baseline.windows_status.health,
                        Health::Stale(LossReason::Disconnected | LossReason::EpochChanged)
                    ) || matches!(
                        baseline.workspaces_status.health,
                        Health::Stale(LossReason::Disconnected | LossReason::EpochChanged)
                    ) || baseline.outputs_status.as_ref().is_some_and(|s| {
                        matches!(
                            s.health,
                            Health::Stale(LossReason::Disconnected | LossReason::EpochChanged)
                        )
                    }));
                let update =
                    DesktopUpdate::new(empty_arc.clone(), baseline.clone(), Continuity::Initial);
                current = baseline;
                publisher.publish(update);
            } else {
                initial_coords = (active_source, init_ws_epoch, Epoch(0));
            }
        }
        Some(Err(end)) => {
            let reason = map_follow_end(&end);
            let after = make_stale_capture(&current, &source, current.scope.epoch, reason.clone());
            initial_token = (origin, after.version, None);
            let mut update = DesktopUpdate::new(
                current,
                after.clone(),
                Continuity::Discontinuous(reason),
            );
            update.impact = Impact::between(&update.before, &update.after);
            current = after;
            publisher.publish(update);
            already_ended = true;
        }
        Some(Ok(FollowItem::Receipt(_))) | None => {}
    }

    let (token_tx, token_rx) = watch::channel(initial_token);
    let edge = Some(crate::edge::Factory {
        origin,
        endpoint,
        current: publisher.watch(),
        options: options.native.io,
        serial: Arc::new(tokio::sync::Semaphore::new(1)),
        source_admission: Some(crate::edge::SourceAdmission {
            origin,
            handle: admission,
            latest: token_rx,
        }),
    });
    let (coord_tx, coord_rx) = watch::channel(initial_coords);
    let refresh = Some(WindowsRefresh::from_winstate(
        refresh_handle,
        coord_rx,
        publisher.watch(),
    ));
    let (stop, mut stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        if already_ended {
            return;
        }
        let reason = loop {
            let item = tokio::select! {
                biased;
                _ = &mut stopped => break LossReason::Shutdown,
                item = follow.recv() => item,
            };
            match item {
                Some(Ok(FollowItem::Initial(_))) => {}
                Some(Ok(FollowItem::Receipt(receipt))) => {
                    let seq = receipt.seq;
                    let delta = &receipt.delta;
                    if let Some(disc) = &delta.discontinuity {
                        match disc {
                            Discontinuity::Gap { cause } => {
                                let reason = map_loss_kind(cause.kind);
                                let was_already_retired = epoch_retired && !current.connected;
                                if !epoch_retired || current.connected {
                                    epoch_base_zk = epoch_base_zk.saturating_add(1);
                                    epoch_retired = true;
                                }
                                epoch_base_ws = delta.epoch.0;
                                let next_epoch = Epoch(epoch_base_zk);
                                let _ = coord_tx.send((active_source, delta.epoch, next_epoch));
                                if was_already_retired {
                                    token_tx.send_replace((origin, current.version, None));
                                    if let Some(tap) = &attach_tap {
                                        tap(AttachTapEvent::Commit {
                                            seq,
                                            outcome: AttachCommitOutcome::Gap {
                                                capture: current.clone(),
                                                already_retired: true,
                                                reason,
                                            },
                                        });
                                    }
                                    continue;
                                }
                                let after = make_stale_capture(
                                    &current,
                                    &source,
                                    next_epoch,
                                    reason.clone(),
                                );
                                token_tx.send_replace((origin, after.version, None));
                                let mut update = DesktopUpdate::new(
                                    current.clone(),
                                    after.clone(),
                                    Continuity::Discontinuous(reason.clone()),
                                );
                                update.impact = Impact::between(&update.before, &update.after);
                                current = after;
                                publisher.publish(update);
                                if let Some(tap) = &attach_tap {
                                    tap(AttachTapEvent::Commit {
                                        seq,
                                        outcome: AttachCommitOutcome::Gap {
                                            capture: current.clone(),
                                            already_retired: false,
                                            reason,
                                        },
                                    });
                                }
                            }
                            Discontinuity::SourceReplaced(replaced) => {
                                active_source = replaced.new_source;
                                let was_already_retired = epoch_retired && !current.connected;
                                if !epoch_retired {
                                    epoch_base_zk = epoch_base_zk.saturating_add(1);
                                    epoch_retired = true;
                                }
                                epoch_base_ws = WinstateEpoch::INITIAL.0;
                                let next_epoch = Epoch(epoch_base_zk);
                                let _ = coord_tx.send((
                                    active_source,
                                    WinstateEpoch::INITIAL,
                                    next_epoch,
                                ));
                                if was_already_retired {
                                    // Already retired and disconnected by the preceding Gap in
                                    // this continuity epoch; bind the new source without bumping
                                    // Epoch or publishing a second retirement.
                                    token_tx.send_replace((origin, current.version, None));
                                    if let Some(tap) = &attach_tap {
                                        tap(AttachTapEvent::Commit {
                                            seq,
                                            outcome: AttachCommitOutcome::ReplacedSource {
                                                capture: current.clone(),
                                                already_retired: true,
                                            },
                                        });
                                    }
                                    continue;
                                }
                                let after = make_stale_capture(
                                    &current,
                                    &source,
                                    next_epoch,
                                    LossReason::EpochChanged,
                                );
                                token_tx.send_replace((origin, after.version, None));
                                let mut update = DesktopUpdate::new(
                                    current.clone(),
                                    after.clone(),
                                    Continuity::Discontinuous(LossReason::EpochChanged),
                                );
                                update.impact = Impact::between(&update.before, &update.after);
                                current = after;
                                publisher.publish(update);
                                if let Some(tap) = &attach_tap {
                                    tap(AttachTapEvent::Commit {
                                        seq,
                                        outcome: AttachCommitOutcome::ReplacedSource {
                                            capture: current.clone(),
                                            already_retired: false,
                                        },
                                    });
                                }
                            }
                            Discontinuity::Close { .. } => break LossReason::Shutdown,
                        }
                        continue;
                    }
                    if delta.source != active_source {
                        if let Some(tap) = &attach_tap {
                            tap(AttachTapEvent::Commit {
                                seq,
                                outcome: AttachCommitOutcome::Skipped(current.clone()),
                            });
                        }
                        continue;
                    }
                    // Skip RegisterSource / Tick commits that carry no family changes.
                    let family_touched = delta.changed.intersects(
                        winstate_model::ChangeMask::WINDOWS_CATALOG
                            | winstate_model::ChangeMask::WINDOW_LABELS
                            | winstate_model::ChangeMask::WINDOW_STATE
                            | winstate_model::ChangeMask::WINDOW_PLACEMENT
                            | winstate_model::ChangeMask::WINDOW_GEOMETRY
                            | winstate_model::ChangeMask::WORKSPACES
                            | winstate_model::ChangeMask::OUTPUTS
                            | winstate_model::ChangeMask::FOCUS
                            | winstate_model::ChangeMask::CONTINUITY,
                    );
                    if !family_touched && receipt.native_pos.is_none() {
                        if let Some(tap) = &attach_tap {
                            tap(AttachTapEvent::Commit {
                                seq,
                                outcome: AttachCommitOutcome::Skipped(current.clone()),
                            });
                        }
                        continue;
                    }

                    // Always use the per-family native watermarks pinned atomically
                    // onto this exact cut — never sample a side channel.
                    let positions = receipt.after.native_watermarks(active_source);

                    let epoch = Epoch(
                        epoch_base_zk
                            .saturating_add(delta.epoch.0.saturating_sub(epoch_base_ws)),
                    );
                    let next_version = ObservationVersion(
                        current
                            .version
                            .0
                            .checked_add(1)
                            .expect("observation version exhausted"),
                    );
                    let after = Arc::new(project_cut(
                        origin,
                        Scope {
                            source: source.clone(),
                            epoch,
                        },
                        active_source,
                        next_version,
                        true,
                        &receipt.after,
                        positions,
                    ));
                    let was_invalid = matches!(
                        after.windows_status.health,
                        Health::Stale(LossReason::InvalidSnapshot)
                    ) || matches!(
                        after.workspaces_status.health,
                        Health::Stale(LossReason::InvalidSnapshot)
                    ) || after.outputs_status.as_ref().is_some_and(|s| {
                        matches!(s.health, Health::Stale(LossReason::InvalidSnapshot))
                    });
                    let _ = coord_tx.send((active_source, delta.epoch, epoch));
                    token_tx.send_replace((
                        origin,
                        after.version,
                        (!was_invalid)
                            .then(|| receipt.after.admission_token())
                            .flatten(),
                    ));

                    let continuity = if was_invalid {
                        Continuity::Discontinuous(LossReason::InvalidSnapshot)
                    } else if !seen_any_ready && current.scope.epoch.0 == 0 {
                        Continuity::Initial
                    } else if current.scope.epoch != after.scope.epoch {
                        Continuity::Discontinuous(LossReason::EpochChanged)
                    } else {
                        Continuity::Continuous
                    };
                    if after.is_ready() {
                        seen_any_ready = true;
                        epoch_retired = false;
                    }
                    let mut update = DesktopUpdate::new(current.clone(), after.clone(), continuity);
                    update
                        .impact
                        .workspaces
                        .extend(dirty_workspace_keys(&after.scope, delta));
                    current = after;
                    publisher.publish(update);
                    if let Some(tap) = &attach_tap {
                        tap(AttachTapEvent::Commit {
                            seq,
                            outcome: AttachCommitOutcome::Updated {
                                capture: current.clone(),
                                rejected: was_invalid,
                            },
                        });
                    }
                }
                Some(Err(end)) => break map_follow_end(&end),
                None => break LossReason::Shutdown,
            }
        };
        let after = make_stale_capture(&current, &source, current.scope.epoch, reason.clone());
        token_tx.send_replace((origin, after.version, None));
        let mut update = DesktopUpdate::new(
            current,
            after.clone(),
            Continuity::Discontinuous(reason.clone()),
        );
        update.impact = Impact::between(&update.before, &update.after);
        publisher.publish(update);
        if reason != LossReason::Shutdown
            && let Some(tap) = &attach_tap
        {
            tap(AttachTapEvent::Lost {
                reason,
                capture: after,
            });
        }
    });

    Ok((
        Source::from_parts(stop, task, edge, refresh),
        observer,
    ))
}

fn make_stale_capture(
    current: &DesktopCapture,
    source: &SourceId,
    epoch: Epoch,
    reason: LossReason,
) -> Arc<DesktopCapture> {
    let mut after = current.clone();
    after.scope = Scope {
        source: source.clone(),
        epoch,
    };
    after.version.0 += 1;
    after.connected = false;
    after.windows_status.stale(reason.clone());
    after.workspaces_status.stale(reason.clone());
    if let Some(out) = after.outputs_status.as_mut() {
        out.stale(reason);
    }
    after.capabilities.relative_edge_by_id = false;
    for group in after.groups.values_mut() {
        group.edge_eligibility = EdgeEligibility::FamilyUnavailable;
    }
    Arc::new(after)
}

/// Standalone stock Umbriel subscription backed end-to-end by Winstate's
/// [`UmbrielReactiveDriver`] (`Selection::desktop()`) + [`UmbrielRefreshHandle`].
///
/// Honors `options.native.reconnect` (`Reconnect::Never` or `Reconnect::Retry`)
/// cleanly on transport `Gap` while keeping the `FollowReader` projection
/// decoupled from socket ownership.
pub async fn subscribe_stock(
    endpoint: Endpoint,
    source: SourceId,
    options: Options,
) -> Result<(Source, Observer), umbriel_client::Error> {
    subscribe_stock_with_tap(endpoint, source, options, None).await
}

#[doc(hidden)]
pub async fn subscribe_stock_with_tap(
    endpoint: Endpoint,
    source: SourceId,
    options: Options,
    taps: Option<WinstateStockTaps>,
) -> Result<(Source, Observer), umbriel_client::Error> {
    if source.backend != Backend::Umbriel
        || options.observer_capacity == 0
        || options
            .observer_capacity
            .checked_next_power_of_two()
            .is_none()
    {
        return Err(umbriel_client::Error::InvalidOptions(
            "invalid desktop source/capacity",
        ));
    }

    let reconnect_policy = options.native.reconnect.clone();
    let mut driver = UmbrielReactiveDriver::connect(
        endpoint,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            native: options.native.clone(),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| match err {
        ReactiveDriverError::LayoutStateUnsupported(msg) => umbriel_client::Error::Remote(msg),
        ReactiveDriverError::Client(err) => err,
        ReactiveDriverError::Model(ModelError::Client(err)) => err,
        ReactiveDriverError::Model(ModelError::Io(err)) => umbriel_client::Error::Connect(err),
        other => umbriel_client::Error::Remote(other.to_string()),
    })?;

    let attach_tap = if let Some(taps) = taps {
        if let Some(driver_tap) = taps.driver_tap {
            driver.set_raw_tap(driver_tap);
        }
        taps.attach_tap
    } else {
        None
    };

    let (attached_source, observer) =
        attach_stock_with_tap(driver.session(), source, options, attach_tap)?;

    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let driver_task: JoinHandle<()> = tokio::spawn(async move {
        let mut attempts = 0usize;
        loop {
            if !driver.is_connected() {
                match &reconnect_policy {
                    Reconnect::Never => break,
                    Reconnect::Retry { delay, max_attempts } => {
                        if attempts >= *max_attempts {
                            break;
                        }
                        attempts += 1;
                        tokio::select! {
                            biased;
                            _ = &mut stop_rx => break,
                            _ = tokio::time::sleep(*delay) => {}
                        }
                    }
                }
            }
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                step = driver.step() => {
                    match step {
                        Ok(StepOutcome::Observed { .. } | StepOutcome::Ignored | StepOutcome::FamilyRejected { .. }) => {}
                        Ok(StepOutcome::ReconnectedSameInstance { .. } | StepOutcome::ReplacedSource(_)) => {
                            attempts = 0;
                        }
                        Ok(StepOutcome::Gap(_)) => {
                            if matches!(reconnect_policy, Reconnect::Never) {
                                break;
                            }
                        }
                        Err(ReactiveDriverError::Client(_)) if !driver.is_connected() => {
                            // Failed reconnect attempt; retry loop handles max_attempts + delay.
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        let _ = driver.close().await;
    });

    // Combine shutdown of both driver_task and attached projection task cleanly.
    let (combined_stop, mut combined_stopped) = oneshot::channel::<()>();
    let (edge, refresh) = attached_source.clone_services();
    let combined_task = tokio::spawn(async move {
        let _ = (&mut combined_stopped).await;
        let _ = stop_tx.send(());
        let _ = driver_task.await;
        let _ = attached_source.shutdown().await;
    });

    Ok((
        Source::from_parts(combined_stop, combined_task, edge, refresh),
        observer,
    ))
}

/// Pure, synchronous Winstate M3 stock reducer (`UmbrielDecoder` +
/// `ReactiveCollector` + `project_cut`) requiring zero sockets, zero tasks,
/// and zero Tokio runtime.
///
/// Mirrors the exact decode, invalid-snapshot, `Gap`, `ReplaceSource`,
/// per-family watermark, and projection semantics of live
/// `UmbrielReactiveDriver` + [`attach_stock`] for deterministic offline
/// replay and differential verification.
pub struct WinstateStockReducer {
    origin: PublicationOrigin,
    source: SourceId,
    collector: winstate_reactive::ReactiveCollector,
    decoder: winstate_umbriel::model::UmbrielDecoder,
    ws_source: WinstateSourceId,
    current: Arc<DesktopCapture>,
    seen_any_ready: bool,
    epoch_base_ws: u64,
    epoch_base_zk: u64,
    epoch_retired: bool,
}

impl WinstateStockReducer {
    pub fn new(source: SourceId) -> Self {
        Self::new_at_epoch(source, 1)
    }

    /// Creates a fresh synchronous reducer whose first continuity interval maps
    /// to `initial_epoch` (at least `1`), used when resyncing a passive shadow
    /// cleanly at a post-gap epoch boundary.
    pub fn new_at_epoch(source: SourceId, initial_epoch: u64) -> Self {
        assert_eq!(source.backend, Backend::Umbriel);
        let mut core = winstate_model::CoreState::new();
        core.mark_groups_not_selected();
        let collector = winstate_reactive::ReactiveCollector::from_core(
            core,
            winstate_reactive::Limits::default(),
        );
        let ws_source = WinstateSourceId(1);
        collector
            .publish_payload(
                ws_source,
                sync_timing(std::time::Duration::ZERO),
                winstate_model::CommitPayload::RegisterSource {
                    identity: winstate_model::InstanceIdentity::new("umbriel"),
                    continuous: true,
                },
            )
            .expect("register initial synchronous Winstate stock source");

        let origin = PublicationOrigin::next();
        let mut initial = DesktopCapture::empty(
            Scope {
                source: source.clone(),
                epoch: Epoch(0),
            },
            Capabilities::READ_ONLY,
        );
        initial.origin = origin;
        initial.outputs_status = Some(FamilyStatus::default());

        Self {
            origin,
            source,
            collector,
            decoder: winstate_umbriel::model::UmbrielDecoder::new(),
            ws_source,
            current: Arc::new(initial),
            seen_any_ready: false,
            epoch_base_ws: 0,
            epoch_base_zk: initial_epoch.max(1),
            epoch_retired: false,
        }
    }

    pub fn capture(&self) -> Arc<DesktopCapture> {
        self.current.clone()
    }

    pub fn winstate_source(&self) -> WinstateSourceId {
        self.ws_source
    }

    pub fn cut(&self) -> Arc<DesktopCut> {
        self.collector.cut()
    }

    /// Feeds one raw `umbriel_client::Observation` (`Epoch`, `Frame`, `Gap`)
    /// synchronously through `UmbrielDecoder`, `ReactiveCollector`, and
    /// `project_cut`.
    pub fn apply(
        &mut self,
        now: std::time::Duration,
        observation: umbriel_client::Observation,
    ) -> Result<Option<DesktopUpdate>, crate::ReduceError> {
        use umbriel_client::Observation;
        use umbriel_protocol::envelope::Family as NativeFamily;
        use winstate_layout_scrolling::ScrollingWrite;
        use winstate_layout_umbriel::UmbrielLayoutWrite;
        use winstate_model::{Commit, CommitPayload, FamilyWrite, Loss};
        use winstate_reactive::LayoutWrites;

        let timing = sync_timing(now);
        match observation {
            // Mirrors live `UmbrielReactiveDriver::step()`: Epoch announcements
            // are ignored because epoch progression is driven by Gap / ReplaceSource.
            Observation::Epoch { .. } => Ok(None),
            Observation::Gap { terminal, .. } => {
                self.decoder.reset();
                let delta = self
                    .collector
                    .publish_payload(
                        self.ws_source,
                        timing,
                        CommitPayload::Gap {
                            cause: Loss::new(
                                LossKind::Disconnected,
                                format!("Umbriel gap: {terminal:?}"),
                            ),
                        },
                    )
                    .map_err(|e| crate::ReduceError(e.to_string()))?;
                if !self.epoch_retired || self.current.connected {
                    self.epoch_base_zk = self.epoch_base_zk.saturating_add(1);
                    self.epoch_retired = true;
                }
                self.epoch_base_ws = delta.epoch.0;
                let next_epoch = Epoch(self.epoch_base_zk);
                let after = make_stale_capture(
                    &self.current,
                    &self.source,
                    next_epoch,
                    LossReason::Disconnected,
                );
                let mut update = DesktopUpdate::new(
                    self.current.clone(),
                    after.clone(),
                    Continuity::Discontinuous(LossReason::Disconnected),
                );
                update.impact = Impact::between(&update.before, &update.after);
                self.current = after;
                Ok(Some(update))
            }
            Observation::Frame {
                position, bytes, ..
            } => {
                let seq = self.collector.next_seq();
                let epoch = self.collector.source_epoch(self.ws_source);
                match self.decoder.decode_event_frame_classified(
                    Selection::desktop(),
                    seq,
                    self.ws_source,
                    epoch,
                    timing,
                    &bytes,
                ) {
                    Ok(Some(commit)) => {
                        let mapped = commit.map_layout(|w| LayoutWrites {
                            scrolling: w.scrolling,
                            umbriel: w.umbriel,
                        });
                        let delta = self
                            .collector
                            .publish_with_native_pos(mapped, Some(position))
                            .map_err(|e| crate::ReduceError(e.to_string()))?;
                        Ok(self.project_observed_delta(&delta, Some(position)))
                    }
                    Ok(None) => Ok(None),
                    Err((Some(family), err)) => {
                        let cause = Loss::new(LossKind::DecodeError, err.to_string());
                        let (windows, workspaces, outputs, seats, scrolling) = match family {
                            NativeFamily::Windows => {
                                self.decoder.clear_windows();
                                (
                                    Some(FamilyWrite::Unavailable {
                                        cause: cause.clone(),
                                    }),
                                    None,
                                    None,
                                    Some(FamilyWrite::Unavailable { cause }),
                                    ScrollingWrite::ReplaceAll(Vec::new()),
                                )
                            }
                            NativeFamily::Workspaces => {
                                self.decoder.clear_workspaces();
                                (
                                    None,
                                    Some(FamilyWrite::Unavailable { cause }),
                                    None,
                                    None,
                                    ScrollingWrite::ReplaceAll(Vec::new()),
                                )
                            }
                            NativeFamily::Outputs => {
                                self.decoder.clear_outputs();
                                (
                                    None,
                                    None,
                                    Some(FamilyWrite::Unavailable { cause }),
                                    None,
                                    ScrollingWrite::None,
                                )
                            }
                            _ => return Ok(None),
                        };
                        let commit = Commit::new(
                            seq,
                            self.ws_source,
                            epoch,
                            CommitPayload::Observe {
                                windows,
                                workspaces,
                                outputs,
                                seats,
                                groups: None,
                                layout: LayoutWrites {
                                    scrolling,
                                    umbriel: UmbrielLayoutWrite::None,
                                },
                            },
                        )
                        .with_timing(timing);
                        let delta = self
                            .collector
                            .publish_with_native_pos(commit, Some(position))
                            .map_err(|e| crate::ReduceError(e.to_string()))?;
                        Ok(self.project_observed_delta(&delta, Some(position)))
                    }
                    Err((None, err)) => {
                        self.decoder.reset();
                        let delta = self
                            .collector
                            .publish_payload(
                                self.ws_source,
                                timing,
                                CommitPayload::Gap {
                                    cause: Loss::new(LossKind::DecodeError, err.to_string()),
                                },
                            )
                            .map_err(|e| crate::ReduceError(e.to_string()))?;
                        if !self.epoch_retired || self.current.connected {
                            self.epoch_base_zk = self.epoch_base_zk.saturating_add(1);
                            self.epoch_retired = true;
                        }
                        self.epoch_base_ws = delta.epoch.0;
                        let next_epoch = Epoch(self.epoch_base_zk);
                        let after = make_stale_capture(
                            &self.current,
                            &self.source,
                            next_epoch,
                            LossReason::InvalidSnapshot,
                        );
                        let mut update = DesktopUpdate::new(
                            self.current.clone(),
                            after.clone(),
                            Continuity::Discontinuous(LossReason::InvalidSnapshot),
                        );
                        update.impact = Impact::between(&update.before, &update.after);
                        self.current = after;
                        Ok(Some(update))
                    }
                }
            }
        }
    }

    /// Mirrors live `UmbrielReactiveDriver::reconnect` on compositor restart
    /// (`CommitPayload::ReplaceSource` -> fresh `WinstateSourceId` and
    /// `LossReason::EpochChanged`).
    pub fn replace_source(
        &mut self,
        now: std::time::Duration,
        reason: impl Into<String>,
    ) -> Result<DesktopUpdate, crate::ReduceError> {
        let old_source = self.ws_source;
        let new_source = old_source.next();
        self.decoder.reset();
        self.ws_source = new_source;
        self.collector
            .publish_payload(
                new_source,
                sync_timing(now),
                winstate_model::CommitPayload::ReplaceSource {
                    old_source,
                    new_identity: winstate_model::InstanceIdentity::new("umbriel"),
                    continuous: true,
                    cause: winstate_model::Loss::new(LossKind::SourceReplaced, reason.into()),
                },
            )
            .map_err(|e| crate::ReduceError(e.to_string()))?;
        if !self.epoch_retired {
            self.epoch_base_zk = self.epoch_base_zk.saturating_add(1);
            self.epoch_retired = true;
        }
        self.epoch_base_ws = WinstateEpoch::INITIAL.0;
        let next_epoch = Epoch(self.epoch_base_zk);
        let after = make_stale_capture(
            &self.current,
            &self.source,
            next_epoch,
            LossReason::EpochChanged,
        );
        let mut update = DesktopUpdate::new(
            self.current.clone(),
            after.clone(),
            Continuity::Discontinuous(LossReason::EpochChanged),
        );
        update.impact = Impact::between(&update.before, &update.after);
        self.current = after;
        Ok(update)
    }

    /// Explicitly marks the synchronous source lost with `reason`, mirroring
    /// `Reducer::loss`.
    pub fn loss(
        &mut self,
        now: std::time::Duration,
        reason: LossReason,
    ) -> Result<DesktopUpdate, crate::ReduceError> {
        self.decoder.reset();
        let kind = match &reason {
            LossReason::InvalidSnapshot => LossKind::DecodeError,
            LossReason::EpochChanged => LossKind::SourceReplaced,
            LossReason::ObserverLag => LossKind::Lagged,
            LossReason::Protocol(_) => LossKind::ProtocolError,
            LossReason::Disconnected | LossReason::Shutdown => LossKind::Disconnected,
        };
        let delta = self
            .collector
            .publish_payload(
                self.ws_source,
                sync_timing(now),
                winstate_model::CommitPayload::Gap {
                    cause: winstate_model::Loss::new(kind, format!("{reason:?}")),
                },
            )
            .map_err(|e| crate::ReduceError(e.to_string()))?;
        if !self.epoch_retired || self.current.connected {
            self.epoch_base_zk = self.epoch_base_zk.saturating_add(1);
            self.epoch_retired = true;
        }
        self.epoch_base_ws = delta.epoch.0;
        let next_epoch = Epoch(self.epoch_base_zk);
        let after = make_stale_capture(&self.current, &self.source, next_epoch, reason.clone());
        let mut update = DesktopUpdate::new(
            self.current.clone(),
            after.clone(),
            Continuity::Discontinuous(reason),
        );
        update.impact = Impact::between(&update.before, &update.after);
        self.current = after;
        Ok(update)
    }

    fn project_observed_delta(
        &mut self,
        delta: &CommitDelta,
        native_pos: Option<u64>,
    ) -> Option<DesktopUpdate> {
        if delta.source != self.ws_source {
            return None;
        }
        let family_touched = delta.changed.intersects(
            winstate_model::ChangeMask::WINDOWS_CATALOG
                | winstate_model::ChangeMask::WINDOW_LABELS
                | winstate_model::ChangeMask::WINDOW_STATE
                | winstate_model::ChangeMask::WINDOW_PLACEMENT
                | winstate_model::ChangeMask::WINDOW_GEOMETRY
                | winstate_model::ChangeMask::WORKSPACES
                | winstate_model::ChangeMask::OUTPUTS
                | winstate_model::ChangeMask::FOCUS
                | winstate_model::ChangeMask::CONTINUITY,
        );
        if !family_touched && native_pos.is_none() {
            return None;
        }
        let cut = self.collector.cut();
        let positions = cut.native_watermarks(self.ws_source);
        let epoch = Epoch(
            self.epoch_base_zk
                .saturating_add(delta.epoch.0.saturating_sub(self.epoch_base_ws)),
        );
        let next_version = ObservationVersion(
            self.current
                .version
                .0
                .checked_add(1)
                .expect("observation version exhausted"),
        );
        let after = Arc::new(project_cut(
            self.origin,
            Scope {
                source: self.source.clone(),
                epoch,
            },
            self.ws_source,
            next_version,
            true,
            &cut,
            positions,
        ));
        let was_invalid = matches!(
            after.windows_status.health,
            Health::Stale(LossReason::InvalidSnapshot)
        ) || matches!(
            after.workspaces_status.health,
            Health::Stale(LossReason::InvalidSnapshot)
        ) || after
            .outputs_status
            .as_ref()
            .is_some_and(|s| matches!(s.health, Health::Stale(LossReason::InvalidSnapshot)));

        let continuity = if was_invalid {
            Continuity::Discontinuous(LossReason::InvalidSnapshot)
        } else if !self.seen_any_ready && self.current.scope.epoch.0 == 0 {
            Continuity::Initial
        } else if self.current.scope.epoch != after.scope.epoch {
            Continuity::Discontinuous(LossReason::EpochChanged)
        } else {
            Continuity::Continuous
        };
        if after.is_ready() {
            self.seen_any_ready = true;
            self.epoch_retired = false;
        }
        let mut update = DesktopUpdate::new(self.current.clone(), after.clone(), continuity);
        update
            .impact
            .workspaces
            .extend(dirty_workspace_keys(&after.scope, delta));
        self.current = after;
        Some(update)
    }
}

fn sync_timing(now: std::time::Duration) -> winstate_model::CommitTiming {
    winstate_model::CommitTiming {
        received_mono_ns: now.as_nanos().try_into().unwrap_or(u64::MAX),
        wall_ns: None,
        read_span: None,
        cadence: winstate_model::Cadence::Events,
    }
}
