use crate::Reducer;
use std::sync::Arc;
use tokio::{sync::oneshot, task::JoinHandle, time::Instant};
use umbriel_client::{Endpoint, SubscriptionOptions};
use winstate_model::{Epoch as WinstateEpoch, SourceId as WinstateSourceId};
use winstate_umbriel::{
    model::{ModelError, Selection},
    reactive::{
        ReactiveDriverError, StepOutcome, UmbrielReactiveDriver, UmbrielReactiveOptions,
        UmbrielRefreshHandle,
    },
};
use zk_desktop::*;

#[derive(Debug, Clone)]
pub struct Options {
    pub native: SubscriptionOptions,
    pub observer_capacity: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            native: SubscriptionOptions::default(),
            observer_capacity: 64,
        }
    }
}
pub struct Source {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    edge: Option<crate::edge::Factory>,
    refresh: Option<WindowsRefresh>,
}

/// Read-only handle bound to one semantic source owner, not a source keepalive.
/// Clones share a no-queue refresh permit. Dropping Source still shuts native I/O.
#[derive(Clone)]
pub struct WindowsRefresh {
    inner: WindowsRefreshInner,
}

#[derive(Clone)]
enum WindowsRefreshInner {
    Native {
        native: umbriel_client::Subscription,
        current: tokio::sync::watch::Receiver<std::sync::Arc<DesktopCapture>>,
        serial: std::sync::Arc<tokio::sync::Semaphore>,
    },
    Winstate {
        handle: UmbrielRefreshHandle,
        coords: tokio::sync::watch::Receiver<(WinstateSourceId, WinstateEpoch, Epoch)>,
        current: tokio::sync::watch::Receiver<std::sync::Arc<DesktopCapture>>,
    },
}

impl WindowsRefresh {
    pub(crate) fn from_winstate(
        handle: UmbrielRefreshHandle,
        coords: tokio::sync::watch::Receiver<(WinstateSourceId, WinstateEpoch, Epoch)>,
        current: tokio::sync::watch::Receiver<std::sync::Arc<DesktopCapture>>,
    ) -> Self {
        Self {
            inner: WindowsRefreshInner::Winstate {
                handle,
                coords,
                current,
            },
        }
    }

    /// Timed one-off query through the native stream owner. Tracker/Winstate installs its
    /// normalized reply in receive order. Return only after that position (or a
    /// later windows census) is visible; a reply alone never means installation.
    pub async fn refresh(
        &self,
        scope: &Scope,
        timeout: std::time::Duration,
    ) -> Result<std::sync::Arc<DesktopCapture>, String> {
        match &self.inner {
            WindowsRefreshInner::Native {
                native,
                current,
                serial,
            } => {
                let _permit = serial
                    .try_acquire()
                    .map_err(|_| "windows refresh busy")?;
                tokio::time::timeout(timeout, async {
                    if current.has_changed().is_err()
                        || !current.borrow().is_ready()
                        || current.borrow().scope != *scope
                    {
                        return Err("windows refresh source unavailable".into());
                    }
                    let reply = native
                        .refresh_windows(scope.epoch.0, timeout)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Remote errors and malformed native payloads remain errors, not a
                    // successful freshness signal. Tracker independently validates rows.
                    reply
                        .decode::<umbriel_protocol::model::Windows>()
                        .map_err(|e| e.to_string())?;
                    let position = reply.local_receive_position();
                    let mut current = current.clone();
                    loop {
                        let capture = current.borrow_and_update().clone();
                        if capture.scope != *scope || !capture.is_ready() {
                            return Err("windows refresh lost source authority".into());
                        }
                        if capture
                            .windows_status
                            .stamp
                            .is_some_and(|stamp| stamp.epoch == scope.epoch && stamp.position >= position)
                        {
                            return Ok(capture);
                        }
                        current
                            .changed()
                            .await
                            .map_err(|_| "windows refresh source closed")?;
                    }
                })
                .await
                .map_err(|_| "windows refresh deadline elapsed".to_string())?
            }
            WindowsRefreshInner::Winstate {
                handle,
                coords,
                current,
            } => {
                let (winstate_source, winstate_epoch, mapped_epoch) = *coords.borrow();
                if mapped_epoch != scope.epoch || scope.epoch.0 == 0 {
                    return Err("windows refresh source unavailable".to_string());
                }
                tokio::time::timeout(timeout, async {
                    let res = handle
                        .refresh_windows(winstate_source, winstate_epoch, timeout)
                        .await
                        .map_err(|e| match e {
                            winstate_umbriel::reactive::RefreshError::Busy => {
                                "windows refresh busy".to_string()
                            }
                            other => other.to_string(),
                        })?;
                    let mut current = current.clone();
                    loop {
                        let capture = current.borrow_and_update().clone();
                        if capture.scope != *scope || !capture.is_ready() {
                            return Err("windows refresh lost source authority".into());
                        }
                        if capture.windows_status.stamp.is_some_and(|stamp| {
                            stamp.epoch == scope.epoch && stamp.position >= res.reply_position
                        }) {
                            return Ok(capture);
                        }
                        current
                            .changed()
                            .await
                            .map_err(|_| "windows refresh source closed")?;
                    }
                })
                .await
                .map_err(|_| "windows refresh deadline elapsed".to_string())?
            }
        }
    }
}
impl Source {
    pub(crate) fn from_parts(
        stop: oneshot::Sender<()>,
        task: JoinHandle<()>,
        edge: Option<crate::edge::Factory>,
        refresh: Option<WindowsRefresh>,
    ) -> Self {
        Self {
            stop: Some(stop),
            task: Some(task),
            edge,
            refresh,
        }
    }

    pub(crate) fn clone_services(&self) -> (Option<crate::edge::Factory>, Option<WindowsRefresh>) {
        (self.edge.clone(), self.refresh.clone())
    }

    pub fn windows_refresh(&self) -> Option<WindowsRefresh> {
        self.refresh.clone()
    }
    /// Explicit stock capability check using an impossible stale ID; never a
    /// focused resize. Reverify after native epoch changes. Observation itself
    /// remains read-only and never implicitly probes the command surface.
    pub async fn edge_actuator(
        &self,
    ) -> Result<crate::edge::EdgeActuator, crate::edge::AdmissionError> {
        self.edge
            .as_ref()
            .ok_or(crate::edge::AdmissionError::NotStock)?
            .verify()
            .await
    }
    pub async fn shutdown(mut self) -> Result<(), tokio::task::JoinError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.take().expect("source task").await
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

/// Actual primary intake outcome emitted by legacy [`subscribe_with_tap`].
#[derive(Debug, Clone)]
pub enum PrimaryIntakeOutcome {
    Ignored,
    Rejected {
        capture: Arc<DesktopCapture>,
        message: String,
    },
    Updated(Arc<DesktopCapture>),
    Lost {
        capture: Arc<DesktopCapture>,
        reason: LossReason,
    },
}

/// One non-blocking observation record emitted at legacy stock intake.
#[derive(Debug, Clone)]
pub struct IntakeTapEvent {
    pub run_id: u64,
    pub connection: u64,
    pub at_ms: u64,
    pub observation: Option<umbriel_client::Observation>,
    pub outcome: PrimaryIntakeOutcome,
}

/// Non-blocking callback invoked at legacy stock intake when shadowing or trace
/// recording is explicitly enabled.
pub type IntakeTap = Arc<dyn Fn(IntakeTapEvent) + Send + Sync>;

/// The native source drains independently; this adapter owns one bounded native
/// observer and republishes semantic captures without blocking on consumers.
pub async fn subscribe(
    endpoint: Endpoint,
    source: SourceId,
    options: Options,
) -> Result<(Source, Observer), umbriel_client::Error> {
    subscribe_with_tap(endpoint, source, options, 0, None).await
}

/// Same as [`subscribe`], with an optional non-blocking [`IntakeTap`] emitting
/// each raw observation alongside its actual primary intake outcome.
pub async fn subscribe_with_tap(
    endpoint: Endpoint,
    source: SourceId,
    options: Options,
    run_id: u64,
    tap: Option<IntakeTap>,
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
    let edge_options = options.native.io.clone();
    let (native, mut observations) = endpoint
        .subscribe(crate::reducer::STOCK_FAMILIES, options.native)
        .await?;
    let mut reducer = Reducer::new(source);
    let origin = reducer.capture().origin;
    let (publisher, observer) = Publisher::new(reducer.capture(), options.observer_capacity);
    let edge = Some(crate::edge::Factory {
        origin,
        endpoint,
        current: publisher.watch(),
        options: edge_options,
        serial: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        source_admission: None,
    });
    let refresh = Some(WindowsRefresh {
        inner: WindowsRefreshInner::Native {
            native: native.clone(),
            current: publisher.watch(),
            serial: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        },
    });
    let (stop, mut stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        let origin = Instant::now();
        let mut connection: u64 = 0;
        let reason = loop {
            let item = tokio::select! {
                biased;
                _ = &mut stopped => break LossReason::Shutdown,
                item = observations.recv() => item,
            };
            match item {
                Ok(item) => {
                    let is_epoch = matches!(item, umbriel_client::Observation::Epoch { .. });
                    let is_gap = matches!(item, umbriel_client::Observation::Gap { .. });
                    if is_epoch {
                        connection = connection.saturating_add(1);
                    } else if connection == 0 {
                        connection = 1;
                    }
                    let tapped_obs = tap.as_ref().map(|_| item.clone());
                    let elapsed = origin.elapsed();
                    let at_ms = elapsed.as_millis() as u64;
                    match reducer.apply(elapsed, item) {
                        Ok(Some(update)) => {
                            let tap_outcome = tap.as_ref().map(|_| {
                                if is_gap {
                                    PrimaryIntakeOutcome::Lost {
                                        capture: update.after.clone(),
                                        reason: LossReason::Disconnected,
                                    }
                                } else if matches!(
                                    update.continuity,
                                    Continuity::Discontinuous(LossReason::InvalidSnapshot)
                                ) {
                                    PrimaryIntakeOutcome::Rejected {
                                        capture: update.after.clone(),
                                        message: "invalid snapshot".into(),
                                    }
                                } else {
                                    PrimaryIntakeOutcome::Updated(update.after.clone())
                                }
                            });
                            publisher.publish(update);
                            if let (Some(tap_fn), Some(outcome)) = (&tap, tap_outcome) {
                                tap_fn(IntakeTapEvent {
                                    run_id,
                                    connection,
                                    at_ms,
                                    observation: tapped_obs,
                                    outcome,
                                });
                            }
                        }
                        Ok(None) => {
                            if let Some(tap_fn) = &tap {
                                tap_fn(IntakeTapEvent {
                                    run_id,
                                    connection,
                                    at_ms,
                                    observation: tapped_obs,
                                    outcome: PrimaryIntakeOutcome::Ignored,
                                });
                            }
                        }
                        Err(error) => break LossReason::Protocol(error.to_string()),
                    }
                }
                Err(umbriel_client::DeliveryEnd::Lagged { .. }) => break LossReason::ObserverLag,
                Err(umbriel_client::DeliveryEnd::Source(_)) => break LossReason::Disconnected,
                Err(umbriel_client::DeliveryEnd::DriverLost) => {
                    break LossReason::Protocol("native observation driver lost".into());
                }
            }
        };
        let loss_update = reducer.loss(reason.clone());
        let after = loss_update.after.clone();
        publisher.publish(loss_update);
        if reason != LossReason::Shutdown
            && let Some(tap_fn) = &tap
        {
            tap_fn(IntakeTapEvent {
                run_id,
                connection,
                at_ms: origin.elapsed().as_millis() as u64,
                observation: None,
                outcome: PrimaryIntakeOutcome::Lost {
                    capture: after,
                    reason,
                },
            });
        }
        native.shutdown().await;
    });
    Ok((
        Source {
            stop: Some(stop),
            task: Some(task),
            edge,
            refresh,
        },
        observer,
    ))
}

/// Conditional Umbriel `layout-state` subscription backed directly by
/// Winstate's [`UmbrielReactiveDriver`] (`Selection::layout_state_only()`).
pub async fn subscribe_layout(
    endpoint: Endpoint,
    source: SourceId,
    options: Options,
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
    if !matches!(options.native.reconnect, umbriel_client::Reconnect::Never) {
        return Err(umbriel_client::Error::InvalidOptions(
            "conditional layout subscription does not support automatic reconnect",
        ));
    }
    let mut driver = UmbrielReactiveDriver::connect(
        endpoint,
        UmbrielReactiveOptions {
            selection: Selection::layout_state_only(),
            native: options.native,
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

    let origin = PublicationOrigin::next();
    let mut initial = DesktopCapture::empty(
        Scope {
            source: source.clone(),
            epoch: Epoch(0),
        },
        Capabilities::READ_ONLY,
    );
    initial.origin = origin;
    initial.control_status = Some(FamilyStatus::default());
    let mut current = Arc::new(initial);
    let (publisher, observer) = Publisher::new(current.clone(), options.observer_capacity);
    let (stop, mut stopped) = oneshot::channel();

    let task = tokio::spawn(async move {
        let mut seen_first = false;
        let reason = loop {
            let step = tokio::select! {
                biased;
                _ = &mut stopped => break LossReason::Shutdown,
                step = driver.step() => step,
            };
            match step {
                Ok(StepOutcome::Ignored) => {}
                Ok(StepOutcome::Observed {
                    delta,
                    native_position,
                }) => {
                    let epoch = Epoch(delta.epoch.0.saturating_add(1));
                    let continuity = if !seen_first {
                        seen_first = true;
                        Continuity::Initial
                    } else if current.scope.epoch != epoch {
                        Continuity::Discontinuous(LossReason::EpochChanged)
                    } else {
                        Continuity::Continuous
                    };
                    let mut after = DesktopCapture::empty(
                        Scope {
                            source: source.clone(),
                            epoch,
                        },
                        Capabilities {
                            reported_groups: true,
                            height_by_id: false,
                            relative_edge_by_id: false,
                            atomic_multiwindow: true,
                            native_revision_precondition: false,
                            exact_restore: true,
                        },
                    );
                    after.origin = origin;
                    after.version.0 = current.version.0 + 1;
                    after.connected = true;
                    after.control_status = Some(FamilyStatus {
                        stamp: Some(FamilyStamp {
                            epoch,
                            position: native_position.unwrap_or(delta.seq.0),
                        }),
                        health: Health::Current,
                    });
                    let cut = driver.cut();
                    if let Err(err) =
                        crate::layout::project_from_cut(&mut after, &cut, driver.source_id())
                    {
                        break LossReason::Protocol(err);
                    }
                    let after = Arc::new(after);
                    let update = DesktopUpdate::new(current.clone(), after.clone(), continuity);
                    current = after;
                    publisher.publish(update);
                }
                Ok(StepOutcome::FamilyRejected { .. }) => break LossReason::InvalidSnapshot,
                Ok(StepOutcome::Gap(_)) => break LossReason::Disconnected,
                Ok(StepOutcome::ReplacedSource(_)) | Ok(StepOutcome::ReconnectedSameInstance { .. }) => {
                    break LossReason::EpochChanged;
                }
                Err(err) => break LossReason::Protocol(err.to_string()),
            }
        };
        let mut after = (*current).clone();
        after.connected = false;
        after
            .control_status
            .as_mut()
            .expect("control family")
            .stale(reason.clone());
        after.version.0 += 1;
        let after = Arc::new(after);
        publisher.publish(DesktopUpdate::new(
            current,
            after,
            Continuity::Discontinuous(reason),
        ));
        let _ = driver.close().await;
    });
    Ok((
        Source {
            stop: Some(stop),
            task: Some(task),
            edge: None,
            refresh: None,
        },
        observer,
    ))
}
