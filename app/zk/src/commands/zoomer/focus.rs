//! App-owned semantic focus projection. Loss stops control, not a synthetic blur.
use crate::trigger::{
    DefaultColumnQualifier, TriggerDisposition, TriggerDomain, TriggerPolicy, TriggerReducer,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
use tokio::sync::mpsc;
use zk_desktop::{
    Backend, Continuity, DesktopCapture, DesktopUpdate, Epoch, LossReason, NativeId, Observer,
    Placement, WindowKey, WindowView, WorkspaceKey,
};
use zk_zoomer::{FocusEvent, FocusTarget};

pub(super) const QUEUE_CAPACITY: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZoomedWindow {
    target: FocusTarget,
    workspace: Option<WorkspaceKey>,
}

struct FocusProjection {
    policy: TriggerPolicy,
    reducer: TriggerReducer,
    emit_unselected: bool,
    /// Windows this run has emitted `Focus` for without a subsequent `Blur`,
    /// preserving the original `FocusTarget` for blur and the last observed
    /// workspace for workspace-scoped blur pruning.
    zoomed: BTreeMap<WindowKey, ZoomedWindow>,
    /// Live windows already notified as unselected so repeated follow-focus
    /// transitions do not re-sweep background windows on every focus move.
    unselected_notified: BTreeSet<WindowKey>,
}

#[cfg(test)]
impl Default for FocusProjection {
    fn default() -> Self {
        Self::new(TriggerPolicy::zoomer_default(), false)
    }
}

fn focus_target(window: &WindowView) -> FocusTarget {
    FocusTarget {
        id: match &window.key.native {
            NativeId::Number(id) => id.to_string(),
            NativeId::Text(id) => id.clone(),
        },
        pid: window.pid,
    }
}

fn in_scope_for_sweep(window: &WindowView, policy: TriggerPolicy, app_id: &str) -> bool {
    window.app_id.as_deref() == Some(app_id)
        && (!policy.ignore_floating || window.placement == Placement::Tiled)
}

impl FocusProjection {
    fn new(policy: TriggerPolicy, emit_unselected: bool) -> Self {
        Self {
            policy,
            reducer: TriggerReducer::new(policy),
            emit_unselected,
            zoomed: BTreeMap::new(),
            unselected_notified: BTreeSet::new(),
        }
    }

    fn apply(&mut self, capture: &DesktopCapture, app_id: &str) -> io::Result<Vec<FocusEvent>> {
        let event = match self.reducer.observe(capture, &DefaultColumnQualifier) {
            Err(error) => {
                return Err(io::Error::other(format!(
                    "focus source lost freshness ({error}); stopping zoomer"
                )));
            }
            Ok(TriggerDisposition::Hold(_)) => return Ok(Vec::new()),
            Ok(TriggerDisposition::Trigger(event)) => event,
        };
        if !event.fresh {
            return Ok(Vec::new());
        }

        let focused_window = event
            .active
            .as_ref()
            .and_then(|key| capture.windows.get(key))
            .filter(|window| window.app_id.as_deref() == Some(app_id));
        let focused_target = focused_window.map(focus_target);
        let mut events = Vec::new();

        if !self.emit_unselected {
            let to_blur: Vec<WindowKey> = match &event.domain {
                TriggerDomain::Global => self
                    .zoomed
                    .keys()
                    .filter(|key| Some(*key) != event.active.as_ref())
                    .cloned()
                    .collect(),
                TriggerDomain::Workspace(ws) => {
                    self.zoomed
                        .retain(|key, _| capture.windows.contains_key(key));
                    self.zoomed
                        .iter()
                        .filter(|(key, entry)| {
                            Some(*key) != event.active.as_ref()
                                && capture
                                    .windows
                                    .get(*key)
                                    .and_then(|w| w.workspace.as_ref())
                                    .or(entry.workspace.as_ref())
                                    == Some(ws)
                        })
                        .map(|(key, _)| key.clone())
                        .collect()
                }
                TriggerDomain::Column(col) => {
                    self.zoomed
                        .retain(|key, _| capture.windows.contains_key(key));
                    col.members
                        .iter()
                        .filter(|member| {
                            Some(*member) != event.active.as_ref()
                                && self.zoomed.contains_key(*member)
                        })
                        .cloned()
                        .collect()
                }
            };

            for key in to_blur {
                if let Some(entry) = self.zoomed.remove(&key) {
                    if focused_target
                        .as_ref()
                        .is_some_and(|next| next.pid.is_some() && next.pid == entry.target.pid)
                    {
                        continue;
                    }
                    events.push(FocusEvent::Blur {
                        window: entry.target,
                    });
                }
            }
        } else {
            let mut seen_blur_keys = BTreeSet::new();
            let mut seen_blur_pids = BTreeSet::new();
            let focused_pid = focused_target.as_ref().and_then(|t| t.pid);
            let mut push_blur =
                |key: WindowKey,
                 target: FocusTarget,
                 record_notified: bool,
                 unselected_notified: &mut BTreeSet<WindowKey>| {
                    if !seen_blur_keys.insert(key.clone()) {
                        return;
                    }
                    if focused_pid.is_some() && target.pid == focused_pid {
                        return;
                    }
                    if record_notified {
                        unselected_notified.insert(key);
                    }
                    if let Some(pid) = target.pid
                        && !seen_blur_pids.insert(pid)
                    {
                        return;
                    }
                    events.push(FocusEvent::Blur { window: target });
                };

            match &event.domain {
                TriggerDomain::Column(col) => {
                    self.zoomed
                        .retain(|key, _| capture.windows.contains_key(key));
                    self.unselected_notified
                        .retain(|key| capture.windows.contains_key(key));
                    for member in &col.members {
                        if Some(member) == event.active.as_ref() {
                            continue;
                        }
                        if let Some(entry) = self.zoomed.remove(member) {
                            push_blur(
                                member.clone(),
                                entry.target,
                                true,
                                &mut self.unselected_notified,
                            );
                        } else if let Some(window) = capture.windows.get(member)
                            && in_scope_for_sweep(window, self.policy, app_id)
                        {
                            push_blur(
                                member.clone(),
                                focus_target(window),
                                true,
                                &mut self.unselected_notified,
                            );
                        }
                    }
                }
                TriggerDomain::Workspace(ws) => {
                    self.zoomed
                        .retain(|key, _| capture.windows.contains_key(key));
                    self.unselected_notified
                        .retain(|key| capture.windows.contains_key(key));
                    let zoomed_on_ws: Vec<WindowKey> = self
                        .zoomed
                        .iter()
                        .filter(|(key, entry)| {
                            Some(*key) != event.active.as_ref()
                                && capture
                                    .windows
                                    .get(*key)
                                    .and_then(|w| w.workspace.as_ref())
                                    .or(entry.workspace.as_ref())
                                    == Some(ws)
                        })
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in zoomed_on_ws {
                        if let Some(entry) = self.zoomed.remove(&key) {
                            push_blur(key, entry.target, true, &mut self.unselected_notified);
                        }
                    }
                    for (key, window) in &capture.windows {
                        if Some(key) != event.active.as_ref()
                            && window.workspace.as_ref() == Some(ws)
                            && !self.unselected_notified.contains(key)
                            && in_scope_for_sweep(window, self.policy, app_id)
                        {
                            push_blur(
                                key.clone(),
                                focus_target(window),
                                true,
                                &mut self.unselected_notified,
                            );
                        }
                    }
                }
                TriggerDomain::Global => {
                    let zoomed_keys: Vec<WindowKey> = self
                        .zoomed
                        .keys()
                        .filter(|key| Some(*key) != event.active.as_ref())
                        .cloned()
                        .collect();
                    for key in zoomed_keys {
                        if let Some(entry) = self.zoomed.remove(&key) {
                            let is_live = capture.windows.contains_key(&key);
                            push_blur(key, entry.target, is_live, &mut self.unselected_notified);
                        }
                    }
                    for (key, window) in &capture.windows {
                        if Some(key) != event.active.as_ref()
                            && !self.unselected_notified.contains(key)
                            && in_scope_for_sweep(window, self.policy, app_id)
                        {
                            push_blur(
                                key.clone(),
                                focus_target(window),
                                true,
                                &mut self.unselected_notified,
                            );
                        }
                    }
                    self.unselected_notified
                        .retain(|key| capture.windows.contains_key(key));
                }
            }
        }

        if let (Some(window), Some(target)) = (focused_window, focused_target) {
            let focused_key = window.key.clone();
            let workspace = window.workspace.clone();
            let clear_unselected_for_focus =
                |unselected_notified: &mut BTreeSet<WindowKey>, focused_pid: Option<i32>| {
                    unselected_notified.remove(&focused_key);
                    if let Some(pid) = focused_pid {
                        unselected_notified
                            .retain(|k| capture.windows.get(k).and_then(|w| w.pid) != Some(pid));
                    }
                };
            match &event.domain {
                TriggerDomain::Column(_) => {
                    if self.emit_unselected {
                        clear_unselected_for_focus(&mut self.unselected_notified, target.pid);
                    }
                    // Always emit Focus on a qualifying column transition so a failed/partial
                    // earlier zoom can retry; ZoomResizer is idempotent when already zoomed.
                    let emit_target = if let Some(existing) = self.zoomed.get_mut(&focused_key) {
                        if workspace.is_some() {
                            existing.workspace = workspace;
                        }
                        existing.target.clone()
                    } else {
                        self.zoomed.insert(
                            focused_key,
                            ZoomedWindow {
                                target: target.clone(),
                                workspace,
                            },
                        );
                        target
                    };
                    events.push(FocusEvent::Focus {
                        window: emit_target,
                    });
                }
                TriggerDomain::Global | TriggerDomain::Workspace(_) => {
                    if let Some(existing) = self.zoomed.get_mut(&focused_key) {
                        if workspace.is_some() {
                            existing.workspace = workspace;
                        }
                    } else {
                        if self.emit_unselected {
                            clear_unselected_for_focus(&mut self.unselected_notified, target.pid);
                        }
                        self.zoomed.insert(
                            focused_key,
                            ZoomedWindow {
                                target: target.clone(),
                                workspace,
                            },
                        );
                        events.push(FocusEvent::Focus { window: target });
                    }
                }
            }
        }

        Ok(events)
    }
}

fn deliver(sender: &mpsc::Sender<Vec<FocusEvent>>, events: Vec<FocusEvent>) -> io::Result<()> {
    if !events.is_empty() {
        sender.try_send(events).map_err(|error| {
            io::Error::other(format!("focus delivery failed; stopping zoomer: {error}"))
        })?;
    }
    Ok(())
}

pub(super) async fn feed(
    mut observer: Observer,
    app_id: &str,
    policy: TriggerPolicy,
    emit_unselected: bool,
    sender: mpsc::Sender<Vec<FocusEvent>>,
) -> io::Result<()> {
    let mut projection = FocusProjection::new(policy, emit_unselected);
    let initial = observer.current();
    let mut version = initial.version;
    let mut initial_epoch_seen = false;
    let mut pending = None;
    // Check queued continuity evidence BEFORE acting on current(). A healthy
    // latest capture must not hide a loss/reconnect that happened during setup.
    // Native semantic capacity is 64; bound even this synchronous startup pass.
    for index in 0..=64 {
        let Some(update) = observer.try_recv().map_err(io::Error::other)? else {
            break;
        };
        if index == 64 {
            return Err(io::Error::other(
                "focus startup delivery exceeded bounded history",
            ));
        }
        check_continuity(&update, &mut initial_epoch_seen)?;
        if update.after.version > initial.version {
            pending = Some(update);
            break;
        }
    }
    deliver(&sender, projection.apply(&initial, app_id)?)?;
    loop {
        // Lag/closure is terminal: do not replay retained stale focus as fresh.
        let update = if let Some(update) = pending.take() {
            update
        } else {
            let update = observer.recv().await.map_err(io::Error::other)?;
            check_continuity(&update, &mut initial_epoch_seen)?;
            update
        };
        // current() may already include updates queued before feed started.
        if update.after.scope == initial.scope && update.after.version <= version {
            continue;
        }
        deliver(&sender, projection.apply(&update.after, app_id)?)?;
        version = update.after.version;
    }
}

fn check_continuity(update: &DesktopUpdate, initial_epoch_seen: &mut bool) -> io::Result<()> {
    if let Continuity::Discontinuous(reason) = &update.continuity {
        let before = &update.before;
        let after = &update.after;
        let first_umbriel_epoch = !*initial_epoch_seen
            && *reason == LossReason::EpochChanged
            && before.scope.source.backend == Backend::Umbriel
            && before.scope.source == after.scope.source
            && before.scope.epoch == Epoch(0)
            && before.connected
            && after.connected
            && before.windows_status == Default::default()
            && before.windows.is_empty()
            && before.active_window.is_none()
            && after.scope.epoch != Epoch(0);
        if !first_umbriel_epoch {
            return Err(io::Error::other(format!(
                "focus continuity lost: {reason:?}"
            )));
        }
        *initial_epoch_seen = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trigger::FocusSizing;
    use std::sync::Arc;
    use zk_desktop::*;

    fn follow_focus_unrestricted() -> TriggerPolicy {
        TriggerPolicy {
            focus_sizing: FocusSizing::FollowFocus,
            ignore_floating: false,
            ignore_workspace_switch: false,
        }
    }

    fn sticky_policy() -> TriggerPolicy {
        TriggerPolicy {
            focus_sizing: FocusSizing::StickyColumns,
            ignore_floating: false,
            ignore_workspace_switch: false,
        }
    }

    fn capture(active: Option<u64>) -> DesktopCapture {
        let scope = Scope {
            source: SourceId::new(Backend::Niri, "fixture"),
            epoch: Epoch(1),
        };
        let mut capture = DesktopCapture::empty(scope.clone(), Capabilities::READ_ONLY);
        capture.windows_status = FamilyStatus {
            stamp: Some(FamilyStamp {
                epoch: scope.epoch,
                position: 1,
            }),
            health: Health::Current,
        };
        for id in 1..=3 {
            let key = WindowKey {
                scope: scope.clone(),
                native: NativeId::Number(id),
            };
            capture.windows.insert(
                key.clone(),
                WindowView {
                    key: key.clone(),
                    workspace: None,
                    group: None,
                    output: None,
                    presentation: Default::default(),
                    placement: Placement::Tiled,
                    title: None,
                    app_id: Some(if id == 3 { "browser" } else { "kitty" }.into()),
                    pid: Some(id as i32 * 100),
                    active: active == Some(id),
                    geometry: Geometry::default(),
                },
            );
            if active == Some(id) {
                capture.active_window = Some(key);
            }
        }
        capture
    }

    fn target(id: u64) -> FocusTarget {
        FocusTarget {
            id: id.to_string(),
            pid: Some(id as i32 * 100),
        }
    }

    fn umbriel(active: Option<u64>) -> DesktopCapture {
        let mut capture = capture(active);
        capture.scope.source.backend = Backend::Umbriel;
        capture.windows = std::mem::take(&mut capture.windows)
            .into_values()
            .map(|mut window| {
                window.key.scope = capture.scope.clone();
                let NativeId::Number(id) = window.key.native else {
                    unreachable!()
                };
                window.key.native = NativeId::Text(format!("wayland:0x{id:x}"));
                (window.key.clone(), window)
            })
            .collect();
        capture.active_window = capture
            .windows
            .values()
            .find(|w| w.active)
            .map(|w| w.key.clone());
        capture
    }

    fn acquiring() -> DesktopCapture {
        DesktopCapture::empty(
            Scope {
                epoch: Epoch(0),
                ..umbriel(None).scope
            },
            Capabilities::READ_ONLY,
        )
    }

    fn epoch_start(before: Arc<DesktopCapture>) -> Arc<DesktopUpdate> {
        let mut after = DesktopCapture::empty(
            Scope {
                epoch: Epoch(1),
                ..before.scope.clone()
            },
            Capabilities::READ_ONLY,
        );
        after.version = ObservationVersion(1);
        Arc::new(DesktopUpdate::new(
            before,
            Arc::new(after),
            Continuity::Discontinuous(LossReason::EpochChanged),
        ))
    }

    #[test]
    fn umbriel_text_ids_preserve_pid_and_original_blur_target() {
        let mut projection = FocusProjection::new(follow_focus_unrestricted(), false);
        assert!(projection.apply(&acquiring(), "kitty").unwrap().is_empty());
        assert!(
            projection.reducer.scope().is_none(),
            "unseen epoch zero must not bind"
        );
        let first = FocusTarget {
            id: "wayland:0x1".into(),
            pid: Some(100),
        };
        let second = FocusTarget {
            id: "wayland:0x2".into(),
            pid: Some(200),
        };
        assert_eq!(
            projection.apply(&umbriel(Some(1)), "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: first.clone()
            }]
        );
        assert_eq!(
            projection.apply(&umbriel(Some(2)), "kitty").unwrap(),
            vec![
                FocusEvent::Blur { window: first },
                FocusEvent::Focus {
                    window: second.clone()
                }
            ]
        );
        assert_eq!(
            projection.apply(&umbriel(None), "kitty").unwrap(),
            vec![FocusEvent::Blur { window: second }]
        );
    }

    #[tokio::test]
    async fn umbriel_initial_epoch_acquires_live_or_already_queued() {
        for queued in [false, true] {
            let initial = Arc::new(acquiring());
            let (publisher, observer) = Publisher::new(initial.clone(), 8);
            let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
            let epoch = epoch_start(initial);
            let mut ready = umbriel(Some(1));
            ready.version = ObservationVersion(2);
            let ready = Arc::new(ready);
            let publish = || {
                publisher.publish((*epoch).clone());
                publisher.publish(DesktopUpdate::new(
                    epoch.after.clone(),
                    ready.clone(),
                    Continuity::Continuous,
                ));
            };
            if queued {
                publish();
            }
            let task = tokio::spawn(feed(
                observer,
                "kitty",
                follow_focus_unrestricted(),
                false,
                sender,
            ));
            if !queued {
                tokio::task::yield_now().await;
                publish();
            }
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(1), receiver.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                vec![FocusEvent::Focus {
                    window: FocusTarget {
                        id: "wayland:0x1".into(),
                        pid: Some(100)
                    }
                }]
            );
            let mut lost = (*ready).clone();
            lost.connected = false;
            lost.version = ObservationVersion(3);
            publisher.publish(DesktopUpdate::new(
                ready,
                Arc::new(lost),
                Continuity::Discontinuous(LossReason::Disconnected),
            ));
            assert!(task.await.unwrap().is_err());
            assert!(
                receiver.recv().await.is_none(),
                "loss must not synthesize blur"
            );
        }
    }

    #[tokio::test]
    async fn queued_loss_reconnect_never_focuses_a_healthy_latest_capture() {
        let initial = Arc::new(acquiring());
        let (publisher, observer) = Publisher::new(initial.clone(), 8);
        let epoch = epoch_start(initial);
        publisher.publish((*epoch).clone());
        let mut lost = (*epoch.after).clone();
        lost.connected = false;
        lost.version = ObservationVersion(2);
        let lost = Arc::new(lost);
        publisher.publish(DesktopUpdate::new(
            epoch.after.clone(),
            lost.clone(),
            Continuity::Discontinuous(LossReason::Disconnected),
        ));
        let mut latest = umbriel(Some(1));
        latest.version = ObservationVersion(3);
        publisher.publish(DesktopUpdate::new(
            lost,
            Arc::new(latest),
            Continuity::Discontinuous(LossReason::EpochChanged),
        ));
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        assert!(
            feed(
                observer,
                "kitty",
                follow_focus_unrestricted(),
                false,
                sender,
            )
            .await
            .is_err()
        );
        assert!(receiver.recv().await.is_none());
    }

    #[test]
    fn only_one_pristine_umbriel_acquisition_marker_is_permitted() {
        let initial = Arc::new(acquiring());
        let epoch = epoch_start(initial);
        let mut seen = false;
        check_continuity(&epoch, &mut seen).unwrap();
        assert!(check_continuity(&epoch, &mut seen).is_err());
        for reason in [
            LossReason::Disconnected,
            LossReason::ObserverLag,
            LossReason::InvalidSnapshot,
        ] {
            let mut update = (*epoch).clone();
            update.continuity = Continuity::Discontinuous(reason);
            assert!(check_continuity(&update, &mut false).is_err());
        }
        let mut update = (*epoch).clone();
        let mut before = (*update.before).clone();
        before.scope.epoch = Epoch(1);
        update.before = Arc::new(before);
        assert!(check_continuity(&update, &mut false).is_err());
    }

    #[test]
    fn a_to_b_blurs_original_before_focus() {
        let mut reducer = FocusProjection::new(follow_focus_unrestricted(), false);
        assert_eq!(
            reducer.apply(&capture(Some(1)), "kitty").unwrap(),
            vec![FocusEvent::Focus { window: target(1) }]
        );
        assert_eq!(
            reducer.apply(&capture(Some(2)), "kitty").unwrap(),
            vec![
                FocusEvent::Blur { window: target(1) },
                FocusEvent::Focus { window: target(2) },
            ]
        );
    }

    #[test]
    fn filter_boundary_and_return_preserve_blur_target() {
        let mut reducer = FocusProjection::new(follow_focus_unrestricted(), false);
        reducer.apply(&capture(Some(1)), "kitty").unwrap();
        assert_eq!(
            reducer.apply(&capture(Some(3)), "kitty").unwrap(),
            vec![FocusEvent::Blur { window: target(1) }]
        );
        assert_eq!(reducer.apply(&capture(Some(3)), "kitty").unwrap(), vec![]);
        assert_eq!(
            reducer.apply(&capture(Some(2)), "kitty").unwrap(),
            vec![FocusEvent::Focus { window: target(2) }]
        );
    }

    #[test]
    fn explicit_none_and_deleted_focused_window_blur_once() {
        for deleted in [false, true] {
            let mut reducer = FocusProjection::new(follow_focus_unrestricted(), false);
            let focused = capture(Some(1));
            reducer.apply(&focused, "kitty").unwrap();
            let mut after = capture(None);
            if deleted {
                // Also tolerate a dangling active key in a diagnostic capture.
                after.active_window = focused.active_window.clone();
                after
                    .windows
                    .remove(focused.active_window.as_ref().unwrap());
            }
            assert_eq!(
                reducer.apply(&after, "kitty").unwrap(),
                vec![FocusEvent::Blur { window: target(1) }]
            );
            assert!(reducer.apply(&after, "kitty").unwrap().is_empty());
        }
    }

    #[test]
    fn metadata_and_geometry_do_not_repeat_focus_or_rewrite_blur_target() {
        let mut reducer = FocusProjection::new(follow_focus_unrestricted(), false);
        let mut current = capture(Some(1));
        reducer.apply(&current, "kitty").unwrap();
        let key = current.active_window.clone().unwrap();
        let window = current.windows.get_mut(&key).unwrap();
        window.title = Some("changed".into());
        window.pid = Some(999);
        window.geometry.content_size = Some(Size {
            width: 100.,
            height: 200.,
        });
        assert!(reducer.apply(&current, "kitty").unwrap().is_empty());
        assert_eq!(
            reducer.apply(&capture(None), "kitty").unwrap(),
            vec![FocusEvent::Blur { window: target(1) }]
        );
    }

    #[test]
    fn unknown_is_not_none_and_loss_never_invents_blur() {
        let mut reducer = FocusProjection::new(follow_focus_unrestricted(), false);
        let mut current = capture(Some(1));
        current.windows_status = FamilyStatus::default();
        assert!(reducer.apply(&current, "kitty").unwrap().is_empty());
        current.windows_status.health = Health::Current;
        assert_eq!(
            reducer.apply(&current, "kitty").unwrap(),
            vec![FocusEvent::Focus { window: target(1) }]
        );
        for mode in 0..3 {
            let mut lost = current.clone();
            match mode {
                0 => lost.connected = false,
                1 => lost.windows_status.health = Health::Stale(LossReason::Disconnected),
                _ => lost.scope.epoch = Epoch(2),
            }
            assert!(reducer.apply(&lost, "kitty").is_err());
            assert_eq!(reducer.zoomed.len(), 1);
            assert_eq!(reducer.zoomed.values().next().unwrap().target, target(1));
        }
    }

    #[tokio::test]
    async fn bounded_delivery_reports_overflow_and_closed_consumer() {
        let (sender, mut receiver) = mpsc::channel(1);
        let events = vec![
            FocusEvent::Blur { window: target(1) },
            FocusEvent::Focus { window: target(2) },
        ];
        deliver(&sender, events.clone()).unwrap();
        assert!(deliver(&sender, events.clone()).is_err());
        assert_eq!(receiver.recv().await.unwrap(), events);
        drop(receiver);
        assert!(deliver(&sender, events).is_err());
    }

    #[tokio::test]
    async fn observer_lag_and_closure_are_explicit_errors() {
        let initial = Arc::new(capture(None));
        let (publisher, observer) = Publisher::new(initial.clone(), 1);
        for version in 1..=4 {
            let mut after = capture(Some(1));
            after.version = ObservationVersion(version);
            publisher.publish(DesktopUpdate::new(
                initial.clone(),
                Arc::new(after),
                Continuity::Continuous,
            ));
        }
        let (sender, _receiver) = mpsc::channel(QUEUE_CAPACITY);
        assert!(
            feed(
                observer,
                "kitty",
                follow_focus_unrestricted(),
                false,
                sender,
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("Lagged")
        );
        let (publisher, observer) = Publisher::new(initial, 1);
        drop(publisher);
        let (sender, _receiver) = mpsc::channel(QUEUE_CAPACITY);
        assert!(
            feed(
                observer,
                "kitty",
                follow_focus_unrestricted(),
                false,
                sender,
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("Closed")
        );
    }

    #[tokio::test]
    async fn startup_current_does_not_replay_older_queued_focus() {
        let initial = Arc::new(capture(None));
        let (publisher, observer) = Publisher::new(initial.clone(), 8);
        let mut before = initial;
        for (version, id) in [(1, 1), (2, 2)] {
            let mut after = capture(Some(id));
            after.version = ObservationVersion(version);
            let after = Arc::new(after);
            publisher.publish(DesktopUpdate::new(
                before,
                after.clone(),
                Continuity::Continuous,
            ));
            before = after;
        }
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        let task = tokio::spawn(feed(
            observer,
            "kitty",
            follow_focus_unrestricted(),
            false,
            sender,
        ));
        assert_eq!(
            receiver.recv().await.unwrap(),
            vec![FocusEvent::Focus { window: target(2) }]
        );
        drop(publisher);
        assert!(task.await.unwrap().is_err());
        assert!(receiver.recv().await.is_none());
    }

    #[tokio::test]
    async fn waiting_output_does_not_pause_observation_and_loss_invents_no_effect() {
        let initial = Arc::new(capture(Some(1)));
        let (publisher, observer) = Publisher::new(initial.clone(), 8);
        let (sender, mut receiver) = mpsc::channel(QUEUE_CAPACITY);
        let task = tokio::spawn(feed(
            observer,
            "kitty",
            follow_focus_unrestricted(),
            false,
            sender,
        ));
        assert_eq!(
            receiver.recv().await.unwrap(),
            vec![FocusEvent::Focus { window: target(1) }]
        );
        // Output is now busy handling focus A: it does not poll receiver again.
        let mut after = capture(Some(2));
        after.version = ObservationVersion(1);
        let after = Arc::new(after);
        publisher.publish(DesktopUpdate::new(
            initial,
            after.clone(),
            Continuity::Continuous,
        ));
        let mut lost = (*after).clone();
        lost.version = ObservationVersion(2);
        lost.connected = false;
        publisher.publish(DesktopUpdate::new(
            after,
            Arc::new(lost),
            Continuity::Discontinuous(LossReason::Disconnected),
        ));
        // Feed still reaches loss without waiting for output to finish.
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(
            receiver.recv().await.unwrap(),
            vec![
                FocusEvent::Blur { window: target(1) },
                FocusEvent::Focus { window: target(2) },
            ]
        );
        assert!(receiver.recv().await.is_none());
    }

    struct ColumnSpec<'a> {
        workspace: u64,
        column: u64,
        windows: &'a [(u64, &'a str, i32)],
    }

    fn tiled_capture(
        backend: Backend,
        focused_workspace: u64,
        active_window: Option<u64>,
        columns: &[ColumnSpec<'_>],
    ) -> DesktopCapture {
        let scope = Scope {
            source: SourceId::new(backend, "fixture"),
            epoch: Epoch(1),
        };
        let mut capture = DesktopCapture::empty(scope.clone(), Capabilities::READ_ONLY);
        let stamp = Some(FamilyStamp {
            epoch: scope.epoch,
            position: 1,
        });
        capture.windows_status = FamilyStatus {
            stamp,
            health: Health::Current,
        };
        capture.workspaces_status = FamilyStatus {
            stamp,
            health: Health::Current,
        };
        let make_ws = |ws: u64| WorkspaceKey {
            scope: scope.clone(),
            native: match backend {
                Backend::Niri => NativeId::Number(ws),
                Backend::Umbriel => NativeId::Text(format!("ws-{ws}")),
            },
        };
        let make_win = |id: u64| WindowKey {
            scope: scope.clone(),
            native: match backend {
                Backend::Niri => NativeId::Number(id),
                Backend::Umbriel => NativeId::Text(format!("wayland:0x{id:x}")),
            },
        };
        for spec in columns {
            let ws_key = make_ws(spec.workspace);
            capture
                .workspaces
                .entry(ws_key.clone())
                .or_insert_with(|| WorkspaceView {
                    key: ws_key.clone(),
                    name: Some(format!("ws-{}", spec.workspace)),
                    output: Some("DP-1".into()),
                    active: spec.workspace == focused_workspace,
                    focused: spec.workspace == focused_workspace,
                    layout: Some("scrolling".into()),
                    geometry: None,
                    grouping: Evidence::Reported,
                });
            let group_key = GroupKey {
                workspace: ws_key.clone(),
                position: NativeId::Number(spec.column),
            };
            let mut members = Vec::new();
            for &(id, app, pid) in spec.windows {
                let win_key = make_win(id);
                members.push(win_key.clone());
                let active = active_window == Some(id);
                capture.windows.insert(
                    win_key.clone(),
                    WindowView {
                        key: win_key.clone(),
                        workspace: Some(ws_key.clone()),
                        group: Some(group_key.clone()),
                        output: Some(OutputKey {
                            scope: scope.clone(),
                            name: "DP-1".into(),
                        }),
                        presentation: Presentation {
                            tabbed: (backend == Backend::Umbriel).then_some(false),
                            tab_hidden: (backend == Backend::Umbriel).then_some(false),
                            fullscreen: (backend == Backend::Umbriel).then_some(false),
                            maximized: (backend == Backend::Umbriel).then_some(false),
                            maximized_to_edges: (backend == Backend::Umbriel).then_some(false),
                            minimized: (backend == Backend::Umbriel).then_some(false),
                            ..Presentation::default()
                        },
                        placement: Placement::Tiled,
                        title: None,
                        app_id: Some(app.into()),
                        pid: Some(pid),
                        active,
                        geometry: Geometry::default(),
                    },
                );
                if active {
                    capture.active_window = Some(win_key);
                }
            }
            capture.groups.insert(
                group_key.clone(),
                GroupView {
                    key: group_key,
                    members,
                    secondary_axis: Some(Axis::Vertical),
                    membership: Evidence::Reported,
                    bounds: None,
                    geometry_evidence: Evidence::Inferred,
                    edge_eligibility: if backend == Backend::Umbriel {
                        EdgeEligibility::Eligible
                    } else {
                        EdgeEligibility::NotSupported
                    },
                },
            );
        }
        capture
    }

    fn sticky_target(backend: Backend, id: u64, pid: i32) -> FocusTarget {
        FocusTarget {
            id: match backend {
                Backend::Niri => id.to_string(),
                Backend::Umbriel => format!("wayland:0x{id:x}"),
            },
            pid: Some(pid),
        }
    }

    #[test]
    fn sticky_columns_triggers_only_on_same_column_row_moves_across_both_backends() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(3, "kitty", 103), (4, "kitty", 104)],
            },
            ColumnSpec {
                workspace: 1,
                column: 2,
                windows: &[(5, "kitty", 105)],
            },
            ColumnSpec {
                workspace: 2,
                column: 0,
                windows: &[(6, "kitty", 106), (7, "kitty", 107)],
            },
        ];
        for backend in [Backend::Niri, Backend::Umbriel] {
            let mut reducer = FocusProjection::new(sticky_policy(), false);
            // Startup on A1: arm only, zero events.
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            // A1 -> A2 in column A: zoom A2; A1 was never zoomed so no blur.
            assert_eq!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(2), &layout), "kitty")
                    .unwrap(),
                vec![FocusEvent::Focus {
                    window: sticky_target(backend, 2, 102)
                }]
            );
            // A2 -> A1 in column A: blur A2, focus A1.
            assert_eq!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap(),
                vec![
                    FocusEvent::Blur {
                        window: sticky_target(backend, 2, 102)
                    },
                    FocusEvent::Focus {
                        window: sticky_target(backend, 1, 101)
                    },
                ]
            );
            // Lateral move A1 -> B1: zero events; A1 stays zoomed.
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(3), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            // Row move B1 -> B2 in column B: zoom B2 only; A1 remains untouched.
            assert_eq!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(4), &layout), "kitty")
                    .unwrap(),
                vec![FocusEvent::Focus {
                    window: sticky_target(backend, 4, 104)
                }]
            );
            // Lateral move to single-window column C1: zero events.
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(5), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            // Workspace switch ws1 -> ws2 with workspaces arriving before windows: zero events.
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 2, Some(5), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 2, Some(6), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            // Within-column move D1 -> D2 on ws2: zooms D2 only.
            assert_eq!(
                reducer
                    .apply(&tiled_capture(backend, 2, Some(7), &layout), "kitty")
                    .unwrap(),
                vec![FocusEvent::Focus {
                    window: sticky_target(backend, 7, 107)
                }]
            );
            // Workspace return ws2 -> ws1 with windows arriving before workspaces: zero events.
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 2, Some(4), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            assert!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(4), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            // Within-column move B2 -> B1 on ws1: blurs B2 and focuses B1; A1 & D2 stay zoomed.
            assert_eq!(
                reducer
                    .apply(&tiled_capture(backend, 1, Some(3), &layout), "kitty")
                    .unwrap(),
                vec![
                    FocusEvent::Blur {
                        window: sticky_target(backend, 4, 104)
                    },
                    FocusEvent::Focus {
                        window: sticky_target(backend, 3, 103)
                    },
                ]
            );
        }
    }

    #[test]
    fn sticky_columns_handles_mixed_app_columns_and_nonadjacent_jumps() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "browser", 102), (3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(4, "browser", 104), (5, "kitty", 105)],
            },
        ];
        let mut reducer = FocusProjection::new(sticky_policy(), false);
        // Start on kitty1, jump to kitty3 in same column -> Focus(kitty3).
        assert!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(3), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 3, 103)
            }]
        );
        // Move up from kitty3 to browser in the SAME column -> Blur(kitty3).
        assert_eq!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Blur {
                window: sticky_target(Backend::Umbriel, 3, 103)
            }]
        );
        // Move up from browser to kitty1 in the SAME column -> Focus(kitty1).
        assert_eq!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 1, 101)
            }]
        );
        // Move laterally from kitty1 to browser2 in DIFFERENT column -> zero events.
        assert!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(4), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Re-enter col 0 on browser (cross-column -> arms browser, zero events; kitty1 still zoomed).
        assert!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Move browser -> kitty3 in col 0: blurs previously-zoomed sibling kitty1 and focuses kitty3.
        assert_eq!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(3), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
            ]
        );
    }

    #[test]
    fn sticky_columns_ignores_floats_tabbed_maximized_and_topology_churn() {
        let base_layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 101), (2, "kitty", 102)],
        }];
        let mut reducer = FocusProjection::new(sticky_policy(), false);
        let with_float = |active: Option<u64>, focus_float: bool| {
            let mut c = tiled_capture(Backend::Umbriel, 1, active, &base_layout);
            let float_key = WindowKey {
                scope: c.scope.clone(),
                native: NativeId::Text("wayland:0x99".into()),
            };
            let ws_key = c.workspaces.keys().next().unwrap().clone();
            c.windows.insert(
                float_key.clone(),
                WindowView {
                    key: float_key.clone(),
                    workspace: Some(ws_key),
                    group: None,
                    output: None,
                    presentation: Presentation::default(),
                    placement: Placement::Floating,
                    title: None,
                    app_id: Some("kitty".into()),
                    pid: Some(999),
                    active: focus_float,
                    geometry: Geometry::default(),
                },
            );
            if focus_float {
                c.active_window = Some(float_key);
            }
            c
        };

        // Background unfocused float does not prevent column navigation.
        assert!(
            reducer
                .apply(&with_float(Some(1), false), "kitty")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reducer.apply(&with_float(Some(2), false), "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 2, 102)
            }]
        );
        // Focusing the floating kitty disarms with zero events; returning to row 1 only arms.
        assert!(
            reducer
                .apply(&with_float(None, true), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            reducer
                .apply(&with_float(Some(1), false), "kitty")
                .unwrap()
                .is_empty()
        );
        // Now row 1 -> row 2 triggers (re-emitting Focus for row 2; ZoomResizer is idempotent).
        assert_eq!(
            reducer.apply(&with_float(Some(2), false), "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 2, 102)
            }]
        );

        // Tabbed column produces zero events even when switching active row.
        let mut tabbed1 = tiled_capture(Backend::Umbriel, 1, Some(1), &base_layout);
        for w in tabbed1.windows.values_mut() {
            w.presentation.tabbed = Some(true);
        }
        let mut tabbed2 = tiled_capture(Backend::Umbriel, 1, Some(2), &base_layout);
        for w in tabbed2.windows.values_mut() {
            w.presentation.tabbed = Some(true);
        }
        assert!(reducer.apply(&tabbed1, "kitty").unwrap().is_empty());
        assert!(reducer.apply(&tabbed2, "kitty").unwrap().is_empty());

        // Adding a 3rd window changes column membership -> rearms with zero events;
        // subsequent move to row 1 blurs previously-zoomed row 2 and focuses row 1.
        let expanded = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 101), (2, "kitty", 102), (3, "kitty", 103)],
        }];
        assert!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(3), &expanded),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reducer
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &expanded),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
            ]
        );
    }

    #[test]
    fn sticky_columns_shared_pid_siblings_avoid_redundant_blur_then_focus() {
        let layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 100), (2, "kitty", 100), (3, "kitty", 200)],
        }];
        let mut reducer = FocusProjection::new(sticky_policy(), false);
        assert!(
            reducer
                .apply(&tiled_capture(Backend::Niri, 1, Some(3), &layout), "kitty")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reducer
                .apply(&tiled_capture(Backend::Niri, 1, Some(1), &layout), "kitty")
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Niri, 1, 100)
            }]
        );
        // Move W1 (pid 100) -> W2 (pid 100): skip Blur(100), only emit Focus(W2).
        assert_eq!(
            reducer
                .apply(&tiled_capture(Backend::Niri, 1, Some(2), &layout), "kitty")
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Niri, 2, 100)
            }]
        );
        // Move W2 (pid 100) -> W3 (pid 200): now blur pid 100 and focus pid 200.
        assert_eq!(
            reducer
                .apply(&tiled_capture(Backend::Niri, 1, Some(3), &layout), "kitty")
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 2, 100)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
            ]
        );
    }

    #[test]
    fn sticky_columns_waits_for_both_families_and_errors_on_stale_workspaces() {
        let layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 101), (2, "kitty", 102)],
        }];
        let mut reducer = FocusProjection::new(sticky_policy(), false);
        let mut windows_only = tiled_capture(Backend::Umbriel, 1, Some(1), &layout);
        windows_only.workspaces_status = FamilyStatus::default();
        assert!(reducer.apply(&windows_only, "kitty").unwrap().is_empty());
        assert!(reducer.reducer.scope().is_none());

        let ready1 = tiled_capture(Backend::Umbriel, 1, Some(1), &layout);
        assert!(reducer.apply(&ready1, "kitty").unwrap().is_empty());
        assert!(reducer.reducer.scope().is_some());

        let ready2 = tiled_capture(Backend::Umbriel, 1, Some(2), &layout);
        assert_eq!(
            reducer.apply(&ready2, "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 2, 102)
            }]
        );

        let mut stale_ws = ready2;
        stale_ws.workspaces_status.health = Health::Stale(LossReason::Disconnected);
        assert!(reducer.apply(&stale_ws, "kitty").is_err());
    }

    #[tokio::test]
    async fn sticky_columns_resizer_keeps_columns_zoomed_and_restores_all_on_shutdown() {
        use futures::StreamExt;
        use std::sync::Mutex;
        use zk_kitty::{ZoomingResult, conf_parser::set_baseline_font_size};
        use zk_zoomer::{
            FontAdjustment, FontOp, FontPort, ZoomConfig, ZoomFocusSizing, ZoomResizer,
        };

        struct RecordingPort(Mutex<Vec<(i32, FontAdjustment)>>);
        impl FontPort for &RecordingPort {
            async fn adjust_font(
                &self,
                pid: i32,
                adjustment: FontAdjustment,
            ) -> Result<ZoomingResult, Box<dyn std::error::Error + Send + Sync>> {
                self.0.lock().unwrap().push((pid, adjustment));
                Ok(ZoomingResult::Success {
                    pid,
                    font_adjustment: String::new(),
                })
            }
        }

        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(3, "kitty", 103), (4, "kitty", 104)],
            },
        ];
        let mut projection = FocusProjection::new(sticky_policy(), false);
        let mut events = Vec::new();
        for active in [1, 2, 3, 4, 1, 2] {
            events.extend(
                projection
                    .apply(
                        &tiled_capture(Backend::Umbriel, 1, Some(active), &layout),
                        "kitty",
                    )
                    .unwrap(),
            );
        }

        set_baseline_font_size(12.0);
        let port = RecordingPort(Mutex::new(Vec::new()));
        let mut resizer = ZoomResizer::with_zoom_config(
            &port,
            ZoomConfig {
                focus_sizing: ZoomFocusSizing::StickyColumns,
                additive: Some(3.0),
                step_size: 3.0,
                ..ZoomConfig::default()
            },
        );
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let mut stop = Some(stop);
        let stream = futures::stream::iter(events).chain(futures::stream::poll_fn(move |_| {
            if let Some(stop) = stop.take() {
                let _ = stop.send(());
            }
            std::task::Poll::Pending
        }));
        resizer
            .process_events_until(stream, async {
                let _ = stopped.await;
            })
            .await
            .unwrap();

        // A1->A2 zooms 102 (+3); A2->B1 noop; B1->B2 zooms 104 (+3); B2->A1 noop;
        // A1->A2 is idempotent on already-zoomed 102 (zero commands); shutdown
        // restores both 102 (-3) and 104 (-3).
        assert_eq!(
            *port.0.lock().unwrap(),
            vec![
                (
                    102,
                    FontAdjustment {
                        op: FontOp::Add,
                        amount: 3.0
                    }
                ),
                (
                    104,
                    FontAdjustment {
                        op: FontOp::Add,
                        amount: 3.0
                    }
                ),
                (
                    102,
                    FontAdjustment {
                        op: FontOp::Sub,
                        amount: 3.0
                    }
                ),
                (
                    104,
                    FontAdjustment {
                        op: FontOp::Sub,
                        amount: 3.0
                    }
                ),
            ]
        );
    }

    fn insert_extra_window(
        capture: &mut DesktopCapture,
        id: u64,
        ws: Option<u64>,
        placement: Placement,
        app_id: &str,
        pid: i32,
        active: bool,
    ) -> WindowKey {
        let scope = capture.scope.clone();
        let backend = scope.source.backend;
        let win_key = WindowKey {
            scope: scope.clone(),
            native: match backend {
                Backend::Niri => NativeId::Number(id),
                Backend::Umbriel => NativeId::Text(format!("wayland:0x{id:x}")),
            },
        };
        let ws_key = ws.map(|w| WorkspaceKey {
            scope,
            native: match backend {
                Backend::Niri => NativeId::Number(w),
                Backend::Umbriel => NativeId::Text(format!("ws-{w}")),
            },
        });
        capture.windows.insert(
            win_key.clone(),
            WindowView {
                key: win_key.clone(),
                workspace: ws_key,
                group: None,
                output: None,
                presentation: Presentation::default(),
                placement,
                title: None,
                app_id: Some(app_id.into()),
                pid: Some(pid),
                active,
                geometry: Geometry::default(),
            },
        );
        if active {
            capture.active_window = Some(win_key.clone());
        }
        win_key
    }

    fn add_empty_workspace(capture: &mut DesktopCapture, backend: Backend, ws: u64, focused: bool) {
        let ws_key = WorkspaceKey {
            scope: capture.scope.clone(),
            native: match backend {
                Backend::Niri => NativeId::Number(ws),
                Backend::Umbriel => NativeId::Text(format!("ws-{ws}")),
            },
        };
        if focused {
            for view in capture.workspaces.values_mut() {
                view.focused = false;
                view.active = false;
            }
        }
        capture.workspaces.insert(
            ws_key.clone(),
            WorkspaceView {
                key: ws_key,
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

    #[test]
    fn follow_focus_ignore_floating_holds_zoomed_window_across_float_and_same_id_tile_to_float() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(3, "browser", 103)],
            },
        ];
        for backend in [Backend::Niri, Backend::Umbriel] {
            let mut projection = FocusProjection::new(
                TriggerPolicy {
                    focus_sizing: FocusSizing::FollowFocus,
                    ignore_floating: true,
                    ignore_workspace_switch: false,
                },
                false,
            );

            // Startup on tiled A1 zooms A1.
            assert_eq!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap(),
                vec![FocusEvent::Focus {
                    window: sticky_target(backend, 1, 101)
                }]
            );

            // Focusing a floating kitty is ignored; A1 stays zoomed with zero events.
            let mut float_focused = tiled_capture(backend, 1, None, &layout);
            insert_extra_window(
                &mut float_focused,
                90,
                Some(1),
                Placement::Floating,
                "kitty",
                900,
                true,
            );
            assert!(
                projection
                    .apply(&float_focused, "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Returning to the same zoomed window A1 emits zero events!
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Same-ID tile -> float holds without blurring A1.
            let mut same_id_floated = tiled_capture(backend, 1, Some(1), &layout);
            let a1_key = same_id_floated.active_window.clone().unwrap();
            same_id_floated.windows.get_mut(&a1_key).unwrap().placement = Placement::Floating;
            assert!(
                projection
                    .apply(&same_id_floated, "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Same-ID float -> tile returns silently (A1 still zoomed).
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Float -> different tiled kitty B1 blurs A1 and zooms B1.
            assert!(
                projection
                    .apply(&float_focused, "kitty")
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(2), &layout), "kitty")
                    .unwrap(),
                vec![
                    FocusEvent::Blur {
                        window: sticky_target(backend, 1, 101)
                    },
                    FocusEvent::Focus {
                        window: sticky_target(backend, 2, 102)
                    },
                ]
            );

            // Unknown placement holds without blurring B1.
            let mut unknown_focused = tiled_capture(backend, 1, None, &layout);
            insert_extra_window(
                &mut unknown_focused,
                91,
                Some(1),
                Placement::Unknown,
                "kitty",
                910,
                true,
            );
            assert!(
                projection
                    .apply(&unknown_focused, "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Dangling active_window key also holds without blurring B1.
            let mut dangling = tiled_capture(backend, 1, None, &layout);
            dangling.active_window = Some(WindowKey {
                scope: dangling.scope.clone(),
                native: NativeId::Text("missing-window".into()),
            });
            assert!(projection.apply(&dangling, "kitty").unwrap().is_empty());

            // Returning to B1 emits zero events; moving to non-kitty browser blurs B1.
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(2), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(3), &layout), "kitty")
                    .unwrap(),
                vec![FocusEvent::Blur {
                    window: sticky_target(backend, 2, 102)
                }]
            );
        }
    }

    #[tokio::test]
    async fn follow_focus_ignore_workspace_switch_retains_zoomed_per_workspace_across_switches_and_empty_ws()
     {
        use futures::StreamExt;
        use std::sync::Mutex;
        use zk_kitty::{ZoomingResult, conf_parser::set_baseline_font_size};
        use zk_zoomer::{FontAdjustment, FontOp, FontPort, ZoomConfig, ZoomResizer};

        struct RecordingPort(Mutex<Vec<(i32, FontAdjustment)>>);
        impl FontPort for &RecordingPort {
            async fn adjust_font(
                &self,
                pid: i32,
                adjustment: FontAdjustment,
            ) -> Result<ZoomingResult, Box<dyn std::error::Error + Send + Sync>> {
                self.0.lock().unwrap().push((pid, adjustment));
                Ok(ZoomingResult::Success {
                    pid,
                    font_adjustment: String::new(),
                })
            }
        }

        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 2,
                column: 0,
                windows: &[(3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 2,
                column: 1,
                windows: &[(4, "kitty", 104)],
            },
        ];

        let mut projection = FocusProjection::new(
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: false,
                ignore_workspace_switch: true,
            },
            false,
        );
        let mut all_events = Vec::new();
        let make = |focused_ws: u64, active: Option<u64>| {
            let mut c = tiled_capture(Backend::Umbriel, focused_ws, active, &layout);
            add_empty_workspace(&mut c, Backend::Umbriel, 3, focused_ws == 3);
            c
        };

        // Startup on ws1(A1): zooms A1.
        let e = projection.apply(&make(1, Some(1)), "kitty").unwrap();
        assert_eq!(
            e,
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 1, 101)
            }]
        );
        all_events.extend(e);

        // ws1 A1 -> B1: blurs A1, zooms B1.
        let e = projection.apply(&make(1, Some(2)), "kitty").unwrap();
        assert_eq!(
            e,
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
            ]
        );
        all_events.extend(e);

        // Switch ws1 -> ws2 with workspaces-first out-of-order arrival: emits 0.
        assert!(
            projection
                .apply(&make(2, Some(2)), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(2, Some(3)), "kitty")
                .unwrap()
                .is_empty()
        );

        // Duplicate and title frames on ws2(C1) stay silent.
        for title in ["c1-a", "c1-b"] {
            let mut c = make(2, Some(3));
            let key = c.active_window.clone().unwrap();
            c.windows.get_mut(&key).unwrap().title = Some(title.into());
            assert!(projection.apply(&c, "kitty").unwrap().is_empty());
        }

        // Move C1 -> D1 on ws2: zooms D1 while B1 on ws1 stays zoomed.
        let e = projection.apply(&make(2, Some(4)), "kitty").unwrap();
        assert_eq!(
            e,
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 4, 104)
            }]
        );
        all_events.extend(e);

        // Move D1 -> C1 -> D1 on ws2: blurs D1/zooms C1 then blurs C1/zooms D1; B1 untouched.
        let e = projection.apply(&make(2, Some(3)), "kitty").unwrap();
        assert_eq!(
            e,
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 4, 104)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
            ]
        );
        all_events.extend(e);
        let e = projection.apply(&make(2, Some(4)), "kitty").unwrap();
        assert_eq!(
            e,
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 4, 104)
                },
            ]
        );
        all_events.extend(e);

        // Switch ws2 -> ws1 with windows-first out-of-order arrival: emits 0.
        assert!(
            projection
                .apply(&make(2, Some(2)), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(1, Some(2)), "kitty")
                .unwrap()
                .is_empty()
        );

        // Empty workspace round-trip ws1(B1) -> ws3(None) -> ws1(B1): emits 0.
        assert!(
            projection
                .apply(&make(3, None), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(1, Some(2)), "kitty")
                .unwrap()
                .is_empty()
        );

        // SIGINT via ZoomResizer restores BOTH B1 (102) and D1 (104)!
        set_baseline_font_size(12.0);
        let port = RecordingPort(Mutex::new(Vec::new()));
        let mut resizer = ZoomResizer::with_zoom_config(
            &port,
            ZoomConfig {
                ignore_workspace_switch: true,
                additive: Some(3.0),
                step_size: 3.0,
                ..ZoomConfig::default()
            },
        );
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let mut stop = Some(stop);
        let stream = futures::stream::iter(all_events).chain(futures::stream::poll_fn(move |_| {
            if let Some(stop) = stop.take() {
                let _ = stop.send(());
            }
            std::task::Poll::Pending
        }));
        resizer
            .process_events_until(stream, async {
                let _ = stopped.await;
            })
            .await
            .unwrap();

        let calls = port.0.lock().unwrap();
        let tail = &calls[calls.len() - 2..];
        assert_eq!(
            tail,
            &[
                (
                    102,
                    FontAdjustment {
                        op: FontOp::Sub,
                        amount: 3.0
                    }
                ),
                (
                    104,
                    FontAdjustment {
                        op: FontOp::Sub,
                        amount: 3.0
                    }
                ),
            ]
        );
    }

    #[test]
    fn follow_focus_combined_ignore_floating_and_ignore_workspace_switch() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 2,
                column: 0,
                windows: &[(3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 2,
                column: 1,
                windows: &[(4, "kitty", 104)],
            },
        ];
        let mut projection = FocusProjection::default();
        assert_eq!(
            projection.policy,
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: true,
                ignore_workspace_switch: true,
            }
        );
        assert_eq!(projection.policy, TriggerPolicy::zoomer_default());

        let make = |focused_ws: u64, active: Option<u64>, float_on: Option<(u64, u64)>| {
            let mut c = tiled_capture(Backend::Umbriel, focused_ws, active, &layout);
            if let Some((float_id, ws)) = float_on {
                insert_extra_window(
                    &mut c,
                    float_id,
                    Some(ws),
                    Placement::Floating,
                    "kitty",
                    900,
                    active.is_none(),
                );
            }
            c
        };

        // Default Zoomer projection requires workspaces current before triggering.
        let mut ws_unseen = make(1, Some(1), None);
        ws_unseen.workspaces_status = FamilyStatus::default();
        assert!(projection.apply(&ws_unseen, "kitty").unwrap().is_empty());

        // Startup on ws1(A1): zooms A1.
        assert_eq!(
            projection.apply(&make(1, Some(1), None), "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 1, 101)
            }]
        );

        // ws1(A1) -> ws2(float F2) -> ws1(A1): emits 0 across the entire round-trip.
        assert!(
            projection
                .apply(&make(2, None, Some((91, 2))), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(1, Some(1), None), "kitty")
                .unwrap()
                .is_empty()
        );

        // ws1 -> float F1 on ws1 -> B1 on ws1: triggers on ws1 (blurs A1, zooms B1).
        assert!(
            projection
                .apply(&make(1, None, Some((90, 1))), "kitty")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            projection.apply(&make(1, Some(2), None), "kitty").unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
            ]
        );

        // While Active on ws1(B1): float F1 -> B1 emits 0; float F1 -> A1 blurs B1 & zooms A1.
        assert!(
            projection
                .apply(&make(1, None, Some((90, 1))), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(1, Some(2), None), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(1, None, Some((90, 1))), "kitty")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            projection.apply(&make(1, Some(1), None), "kitty").unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
            ]
        );

        // ws1(A1) -> ws2(float F2) -> ws2(C1) -> ws2(D1): holds through F2 & C1, zooms D1 only.
        assert!(
            projection
                .apply(&make(2, None, Some((91, 2))), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(&make(2, Some(3), None), "kitty")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            projection.apply(&make(2, Some(4), None), "kitty").unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 4, 104)
            }]
        );

        // Plain tiled workspace switch ws2(D1) -> ws1(A1) holds with zero events.
        assert!(
            projection
                .apply(&make(1, Some(1), None), "kitty")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn sticky_columns_with_ignore_workspace_switch_triggers_on_first_row_move_after_switch() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(3, "kitty", 103), (4, "kitty", 104)],
            },
            ColumnSpec {
                workspace: 2,
                column: 0,
                windows: &[(5, "kitty", 105), (6, "kitty", 106)],
            },
        ];
        let mut projection = FocusProjection::new(
            TriggerPolicy {
                focus_sizing: FocusSizing::StickyColumns,
                ignore_floating: false,
                ignore_workspace_switch: true,
            },
            false,
        );

        // Startup on ws1(A1): arms col A.
        assert!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Row move A1 -> A2: zooms A2.
        assert_eq!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 2, 102)
            }]
        );

        // Switch ws1 -> ws2(C1): holds WorkspaceSwitch AND arms col C.
        assert!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 2, Some(5), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Duplicate/title frame on C1 stays silent while keeping col C armed.
        let mut dup = tiled_capture(Backend::Umbriel, 2, Some(5), &layout);
        let c1_key = dup.active_window.clone().unwrap();
        dup.windows.get_mut(&c1_key).unwrap().title = Some("updated".into());
        assert!(projection.apply(&dup, "kitty").unwrap().is_empty());

        // Very first row move C1 -> C2 on ws2 triggers immediately; A2 stays zoomed!
        assert_eq!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 2, Some(6), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 6, 106)
            }]
        );

        // Switch back ws2 -> ws1(A2), then lateral move A2 -> B1 only arms col B.
        assert!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        assert!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(3), &layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Row move B1 -> B2 zooms B2 while A2 and C2 stay zoomed.
        assert_eq!(
            projection
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(4), &layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 4, 104)
            }]
        );
    }

    #[tokio::test]
    async fn sticky_columns_unselected_shrink_sweeps_active_column_and_restores_on_shutdown() {
        use futures::StreamExt;
        use std::sync::Mutex;
        use zk_kitty::{ZoomingResult, conf_parser::set_baseline_font_size};
        use zk_zoomer::{
            FontAdjustment, FontOp, FontPort, ZoomConfig, ZoomFocusSizing, ZoomResizer,
        };

        struct RecordingPort(Mutex<Vec<(i32, FontAdjustment)>>);
        impl FontPort for &RecordingPort {
            async fn adjust_font(
                &self,
                pid: i32,
                adjustment: FontAdjustment,
            ) -> Result<ZoomingResult, Box<dyn std::error::Error + Send + Sync>> {
                self.0.lock().unwrap().push((pid, adjustment));
                Ok(ZoomingResult::Success {
                    pid,
                    font_adjustment: String::new(),
                })
            }
        }

        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102), (3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(4, "kitty", 104), (5, "kitty", 105)],
            },
            ColumnSpec {
                workspace: 1,
                column: 2,
                windows: &[(6, "kitty", 106)],
            },
        ];

        for backend in [Backend::Niri, Backend::Umbriel] {
            let mut projection = FocusProjection::new(sticky_policy(), true);
            let mut all_events = Vec::new();

            // Startup on A1: zero events.
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(1), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Row move A1 -> A2: blurs A1 AND untouched A3 before Focus(A2).
            let e = projection
                .apply(&tiled_capture(backend, 1, Some(2), &layout), "kitty")
                .unwrap();
            assert_eq!(
                e,
                vec![
                    FocusEvent::Blur {
                        window: sticky_target(backend, 1, 101)
                    },
                    FocusEvent::Blur {
                        window: sticky_target(backend, 3, 103)
                    },
                    FocusEvent::Focus {
                        window: sticky_target(backend, 2, 102)
                    },
                ]
            );
            all_events.extend(e);

            // Lateral move A2 -> B1: silent.
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(4), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Row move B1 -> B2: blurs B1 only; col A stays untouched.
            let e = projection
                .apply(&tiled_capture(backend, 1, Some(5), &layout), "kitty")
                .unwrap();
            assert_eq!(
                e,
                vec![
                    FocusEvent::Blur {
                        window: sticky_target(backend, 4, 104)
                    },
                    FocusEvent::Focus {
                        window: sticky_target(backend, 5, 105)
                    },
                ]
            );
            all_events.extend(e);

            // Lateral move B2 -> single-window column C1: silent and C1 untouched.
            assert!(
                projection
                    .apply(&tiled_capture(backend, 1, Some(6), &layout), "kitty")
                    .unwrap()
                    .is_empty()
            );

            // Run through ZoomResizer with selected = 0.0, unselected = -2.0, step_size = 2.0.
            set_baseline_font_size(12.0);
            let port = RecordingPort(Mutex::new(Vec::new()));
            let mut resizer = ZoomResizer::with_zoom_config(
                &port,
                ZoomConfig {
                    focus_sizing: ZoomFocusSizing::StickyColumns,
                    additive: Some(0.0),
                    additive_unselected: Some(-2.0),
                    step_size: 2.0,
                    ..ZoomConfig::default()
                },
            );
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let mut stop = Some(stop);
            let stream =
                futures::stream::iter(all_events).chain(futures::stream::poll_fn(move |_| {
                    if let Some(stop) = stop.take() {
                        let _ = stop.send(());
                    }
                    std::task::Poll::Pending
                }));
            resizer
                .process_events_until(stream, async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();

            // A1 (101), A3 (103), and B1 (104) shrink by -2 (zero commands for A2/B2/C1);
            // SIGINT restores +2 to all three shrunk windows.
            assert_eq!(
                *port.0.lock().unwrap(),
                vec![
                    (
                        101,
                        FontAdjustment {
                            op: FontOp::Sub,
                            amount: 2.0
                        }
                    ),
                    (
                        103,
                        FontAdjustment {
                            op: FontOp::Sub,
                            amount: 2.0
                        }
                    ),
                    (
                        104,
                        FontAdjustment {
                            op: FontOp::Sub,
                            amount: 2.0
                        }
                    ),
                    (
                        101,
                        FontAdjustment {
                            op: FontOp::Add,
                            amount: 2.0
                        }
                    ),
                    (
                        103,
                        FontAdjustment {
                            op: FontOp::Add,
                            amount: 2.0
                        }
                    ),
                    (
                        104,
                        FontAdjustment {
                            op: FontOp::Add,
                            amount: 2.0
                        }
                    ),
                ]
            );
        }
    }

    #[test]
    fn sticky_columns_unselected_mixed_app_and_shared_pid_dedup() {
        // Mixed-app column: moving kitty1 -> browser blurs BOTH kitty1 and untouched kitty3.
        let mixed_layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 101), (2, "browser", 102), (3, "kitty", 103)],
        }];
        let mut mixed = FocusProjection::new(sticky_policy(), true);
        assert!(
            mixed
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &mixed_layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            mixed
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &mixed_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
            ]
        );

        // Shared-PID siblings: skip blur for focused PID and deduplicate duplicate blur PIDs.
        let shared_layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[
                (1, "kitty", 100),
                (2, "kitty", 100),
                (3, "kitty", 200),
                (4, "kitty", 200),
            ],
        }];
        let mut shared = FocusProjection::new(sticky_policy(), true);
        assert!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(1), &shared_layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Move W1 (pid 100) -> W2 (pid 100): never blur pid 100, blur pid 200 ONCE.
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(2), &shared_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 2, 100)
                },
            ]
        );
        // Move W2 (pid 100) -> W3 (pid 200): blur pid 100 ONCE, never blur pid 200.
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(3), &shared_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 1, 100)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
            ]
        );
    }

    #[test]
    fn follow_focus_unselected_sweeps_once_and_respects_guards_and_shared_pids() {
        let layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102), (3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 1,
                column: 1,
                windows: &[(4, "browser", 104)],
            },
        ];

        // Global follow-focus + ignore_floating:
        // - Startup sweeps unselected tiled kitties once and skips background floating kitties.
        // - Transitions blur only outgoing + brand-new windows without re-sweeping already-notified ones.
        // - Returning from a held float to the same zoomed window emits zero events.
        let mut global = FocusProjection::new(
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: true,
                ignore_workspace_switch: false,
            },
            true,
        );
        let make_with_bg_float = |active: Option<u64>, float_active: bool, extra_tiled: bool| {
            let mut c = tiled_capture(Backend::Umbriel, 1, active, &layout);
            insert_extra_window(
                &mut c,
                90,
                Some(1),
                Placement::Floating,
                "kitty",
                900,
                float_active,
            );
            if extra_tiled {
                insert_extra_window(&mut c, 5, Some(1), Placement::Tiled, "kitty", 105, false);
            }
            c
        };

        // Startup on W1: blurs W2 and W3 (skips background float 90 and browser 4), focuses W1.
        assert_eq!(
            global
                .apply(&make_with_bg_float(Some(1), false, false), "kitty")
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
            ]
        );

        // Move W1 -> W2: blurs ONLY W1 (not already-notified W3!), focuses W2 (restoring it).
        assert_eq!(
            global
                .apply(&make_with_bg_float(Some(2), false, false), "kitty")
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
            ]
        );

        // Focus background float -> held; return to W2 -> already zoomed, zero events!
        assert!(
            global
                .apply(&make_with_bg_float(None, true, false), "kitty")
                .unwrap()
                .is_empty()
        );
        assert!(
            global
                .apply(&make_with_bg_float(Some(2), false, false), "kitty")
                .unwrap()
                .is_empty()
        );

        // New tiled kitty W5 appears while moving W2 -> W4 (browser): blurs outgoing W2 and new W5 only.
        assert_eq!(
            global
                .apply(&make_with_bg_float(Some(4), false, true), "kitty")
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 5, 105)
                },
            ]
        );

        // Move browser W4 -> previously shrunk W3: restores W3 only.
        assert_eq!(
            global
                .apply(&make_with_bg_float(Some(3), false, true), "kitty")
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Umbriel, 3, 103)
            }]
        );

        // Workspace-scoped follow-focus (ignore_workspace_switch = true):
        // sweeps ONLY the active workspace, leaving other workspaces untouched.
        let ws_layout = [
            ColumnSpec {
                workspace: 1,
                column: 0,
                windows: &[(1, "kitty", 101), (2, "kitty", 102), (3, "kitty", 103)],
            },
            ColumnSpec {
                workspace: 2,
                column: 0,
                windows: &[(4, "kitty", 104), (5, "kitty", 105)],
            },
        ];
        let mut ws_proj = FocusProjection::new(
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: false,
                ignore_workspace_switch: true,
            },
            true,
        );
        // Startup on ws1(1): sweeps 2 & 3 on ws1 only; ws2 (4 & 5) untouched!
        assert_eq!(
            ws_proj
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(1), &ws_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 3, 103)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
            ]
        );
        // ws1 1 -> 2: blurs 1 only (3 already notified), focuses 2; ws2 untouched.
        assert_eq!(
            ws_proj
                .apply(
                    &tiled_capture(Backend::Umbriel, 1, Some(2), &ws_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 1, 101)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 2, 102)
                },
            ]
        );
        // Switch to ws2(4): held -> zero events.
        assert!(
            ws_proj
                .apply(
                    &tiled_capture(Backend::Umbriel, 2, Some(4), &ws_layout),
                    "kitty"
                )
                .unwrap()
                .is_empty()
        );
        // Move ws2 4 -> 5: sweeps ws2(4) only and focuses 5; ws1 (1, 2, 3) untouched!
        assert_eq!(
            ws_proj
                .apply(
                    &tiled_capture(Backend::Umbriel, 2, Some(5), &ws_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Umbriel, 4, 104)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Umbriel, 5, 105)
                },
            ]
        );

        // Shared-PID deduplication and unselected_notified clearing in Global mode.
        let shared_global_layout = [ColumnSpec {
            workspace: 1,
            column: 0,
            windows: &[(1, "kitty", 100), (2, "kitty", 100), (3, "kitty", 200)],
        }];
        let mut shared = FocusProjection::new(follow_focus_unrestricted(), true);
        // Startup on W3 (pid 200): blurs pid 100 ONCE (even though W1 and W2 share pid 100).
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(3), &shared_global_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 1, 100)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
            ]
        );
        // Move W3 -> W1 (pid 100): blurs W3, focuses W1 (clearing both W1 and W2 from unselected_notified).
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(1), &shared_global_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 1, 100)
                },
            ]
        );
        // Move W1 (pid 100) -> W2 (pid 100): skip blur for pid 100, emit Focus(W2).
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(2), &shared_global_layout),
                    "kitty"
                )
                .unwrap(),
            vec![FocusEvent::Focus {
                window: sticky_target(Backend::Niri, 2, 100)
            }]
        );
        // Move W2 (pid 100) -> W3 (pid 200): blur pid 100 ONCE, focus W3.
        assert_eq!(
            shared
                .apply(
                    &tiled_capture(Backend::Niri, 1, Some(3), &shared_global_layout),
                    "kitty"
                )
                .unwrap(),
            vec![
                FocusEvent::Blur {
                    window: sticky_target(Backend::Niri, 2, 100)
                },
                FocusEvent::Focus {
                    window: sticky_target(Backend::Niri, 3, 200)
                },
            ]
        );
    }
}
