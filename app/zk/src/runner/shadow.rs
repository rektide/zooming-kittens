//! Lean live passive `observe` capture shadow and explicit bounded `--record-trace`
//! wire recorder for stock Umbriel Longcat.
//!
//! Invariants:
//! - Single compositor subscription, single writer (zero shadow commands/probes/refreshes).
//! - Bounded items (default 256) AND bounded retained bytes (default 4 MiB); `try_send`
//!   only, never blocking primary.
//! - Dedicated OS threads for shadow comparison and trace I/O so stalled sinks or
//!   panics never starve Tokio workers or propagate errors to primary.
//! - After any queue drop, marks `inconclusive = true`, emits `lagged`, and stops
//!   claiming capture parity until a clean post-gap reset checkpoint.

use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{self, BufWriter, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use umbriel_client::Observation;
use winstate_model::CommitSeq;
use winstate_umbriel::reactive::{RawObservationTap, RawTapOutcome, RawTapRecord};
use zk_desktop::{
    Backend as DesktopBackend, Capabilities, DesktopCapture, EdgeEligibility, Epoch, FamilyStatus,
    LossReason, Scope, SourceId,
};
use zk_umbriel::{
    AttachCommitOutcome, AttachTap, AttachTapEvent, Reducer, WinstateStockTaps,
    diff::{CaptureMismatch, TraceStep, compare_captures, compare_non_ready_invariants},
};
#[cfg(test)]
use zk_umbriel::{IntakeTap, IntakeTapEvent, PrimaryIntakeOutcome, WinstateStockReducer};

use crate::{
    commands::longcat::{Backend, LongcatCommand, ShadowDiffMode},
    config::LongcatConfig,
};

pub const DEFAULT_ITEM_CAPACITY: usize = 256;
pub const DEFAULT_BYTE_CAPACITY: usize = 4 * 1024 * 1024; // 4 MiB
pub const SHADOW_SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const MAX_CORRELATION_BUFFER: usize = 512;

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

fn allocate_run_id() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
    millis.wrapping_mul(1000).wrapping_add(seq % 1000)
}

/// Lightweight atomic writer-side decision telemetry updated on every stock
/// runner evaluation without locks or channel contention.
#[derive(Debug, Default)]
pub struct WriterTelemetry {
    pub evaluations: AtomicU64,
    pub holds: AtomicU64,
    pub rejected_preparations: AtomicU64,
    pub actual_sends: AtomicU64,
    pub superseded: AtomicU64,
    pub completions: AtomicU64,
}

impl WriterTelemetry {
    pub fn record_evaluation(&self, is_hold: bool) {
        self.evaluations.fetch_add(1, Ordering::Relaxed);
        if is_hold {
            self.holds.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_rejected_preparation(&self) {
        self.rejected_preparations.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_actual_send(&self) {
        self.actual_sends.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_superseded(&self) {
        self.superseded.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_completion(&self) {
        self.completions.fetch_add(1, Ordering::Relaxed);
    }
}

/// Shared non-blocking item+byte backpressure accounting for shadow and trace queues.
#[derive(Debug)]
pub struct QueueBudget {
    retained_bytes: AtomicUsize,
    byte_limit: usize,
    dropped_events: AtomicU64,
    dropped_bytes: AtomicU64,
    closed: AtomicBool,
}

impl QueueBudget {
    pub fn new(byte_limit: usize) -> Self {
        Self {
            retained_bytes: AtomicUsize::new(0),
            byte_limit,
            dropped_events: AtomicU64::new(0),
            dropped_bytes: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes.load(Ordering::Acquire)
    }

    pub fn dropped(&self) -> (u64, u64) {
        (
            self.dropped_events.load(Ordering::Acquire),
            self.dropped_bytes.load(Ordering::Acquire),
        )
    }

    pub fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn record_drop(&self, bytes: usize) {
        self.dropped_events.fetch_add(1, Ordering::AcqRel);
        self.dropped_bytes.fetch_add(bytes as u64, Ordering::AcqRel);
    }
}

/// Envelope releasing its reserved byte budget unconditionally on drop.
struct QueuedItem<T> {
    item: Option<T>,
    bytes: usize,
    budget: Arc<QueueBudget>,
}

impl<T> QueuedItem<T> {
    fn into_inner(mut self) -> T {
        self.item.take().expect("queued item present")
    }
}

impl<T> Drop for QueuedItem<T> {
    fn drop(&mut self) {
        self.budget
            .retained_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Non-blocking bounded sender enforcing BOTH item capacity and byte capacity.
pub struct BoundedByteSender<T> {
    tx: mpsc::Sender<QueuedItem<T>>,
    budget: Arc<QueueBudget>,
}

impl<T> Clone for BoundedByteSender<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            budget: Arc::clone(&self.budget),
        }
    }
}

impl<T> BoundedByteSender<T> {
    pub fn channel(
        item_limit: usize,
        byte_limit: usize,
    ) -> (Self, BoundedByteReceiver<T>, Arc<QueueBudget>) {
        let (tx, rx) = mpsc::channel(item_limit.max(1));
        let budget = Arc::new(QueueBudget::new(byte_limit.max(1)));
        (
            Self {
                tx,
                budget: Arc::clone(&budget),
            },
            BoundedByteReceiver { rx },
            budget,
        )
    }

    pub fn try_push(&self, item: T, approx_bytes: usize) -> bool {
        let bytes = approx_bytes.max(1);
        if self.budget.closed.load(Ordering::Acquire) {
            self.budget.record_drop(bytes);
            return false;
        }
        let mut current = self.budget.retained_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                self.budget.record_drop(bytes);
                return false;
            };
            if next > self.budget.byte_limit {
                self.budget.record_drop(bytes);
                return false;
            }
            match self.budget.retained_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        let queued = QueuedItem {
            item: Some(item),
            bytes,
            budget: Arc::clone(&self.budget),
        };
        match self.tx.try_send(queued) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                // `queued` dropped above, releasing reserved bytes automatically.
                self.budget.record_drop(bytes);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.budget.mark_closed();
                self.budget.record_drop(bytes);
                false
            }
        }
    }
}

pub struct BoundedByteReceiver<T> {
    rx: mpsc::Receiver<QueuedItem<T>>,
}

impl<T> BoundedByteReceiver<T> {
    fn blocking_recv(&mut self) -> Option<QueuedItem<T>> {
        self.rx.blocking_recv()
    }
}

fn approx_observation_bytes(obs: Option<&Observation>) -> usize {
    match obs {
        Some(Observation::Frame { bytes, .. }) => bytes.len().saturating_add(256),
        Some(Observation::Epoch { .. } | Observation::Gap { .. }) | None => 256,
    }
}

fn approx_capture_bytes(cap: &DesktopCapture) -> usize {
    cap.windows
        .len()
        .saturating_mul(256)
        .saturating_add(cap.workspaces.len().saturating_mul(128))
        .saturating_add(cap.outputs.len().saturating_mul(128))
        .saturating_add(512)
}

#[cfg(test)]
fn approx_intake_bytes(event: &IntakeTapEvent) -> usize {
    let obs_bytes = approx_observation_bytes(event.observation.as_ref());
    let cap_bytes = match &event.outcome {
        PrimaryIntakeOutcome::Ignored => 0,
        PrimaryIntakeOutcome::Updated(cap)
        | PrimaryIntakeOutcome::Rejected { capture: cap, .. }
        | PrimaryIntakeOutcome::Lost { capture: cap, .. } => approx_capture_bytes(cap),
    };
    obs_bytes.saturating_add(cap_bytes)
}

fn approx_attach_bytes(event: &AttachTapEvent) -> usize {
    match event {
        AttachTapEvent::Commit { outcome, .. } => approx_capture_bytes(outcome.capture()),
        AttachTapEvent::Lost { capture, .. } => approx_capture_bytes(capture),
    }
}

/// Direction of live passive shadow comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowDirection {
    /// Primary = legacy `umbriel`, Shadow = `WinstateStockReducer` (unit tests).
    #[cfg(test)]
    LegacyToWinstate,
    /// Primary = Winstate M3 `umbriel`, Shadow = legacy `Reducer`.
    WinstateToLegacy,
}

impl ShadowDirection {
    fn label(self) -> &'static str {
        match self {
            #[cfg(test)]
            Self::LegacyToWinstate => "umbriel->winstate",
            Self::WinstateToLegacy => "winstate->umbriel",
        }
    }
}

#[derive(Debug)]
enum ShadowInput {
    #[cfg(test)]
    LegacyIntake(IntakeTapEvent),
    WinstateDriver(RawTapRecord),
    WinstateAttach(AttachTapEvent),
}

enum SinkTarget {
    Stderr,
    File(PathBuf),
    #[cfg(test)]
    Custom(Box<dyn Write + Send>),
}

impl SinkTarget {
    fn open(self) -> io::Result<Box<dyn Write + Send>> {
        match self {
            Self::Stderr => Ok(Box::new(io::stderr())),
            Self::File(path) => Ok(Box::new(BufWriter::new(File::create(path)?))),
            #[cfg(test)]
            Self::Custom(writer) => Ok(writer),
        }
    }
}

struct JsonlSink {
    writer: Option<Box<dyn Write + Send>>,
    failed: bool,
}

impl JsonlSink {
    fn open(target: SinkTarget, label: &str) -> Self {
        match target.open() {
            Ok(writer) => Self {
                writer: Some(writer),
                failed: false,
            },
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "zk {label} sink open failed (isolated): {err}"
                );
                Self {
                    writer: None,
                    failed: true,
                }
            }
        }
    }

    fn write_json(&mut self, value: &Value, label: &str) -> bool {
        if self.failed {
            return false;
        }
        let Some(writer) = self.writer.as_mut() else {
            self.failed = true;
            return false;
        };
        let res = serde_json::to_writer(&mut *writer, value)
            .map_err(io::Error::other)
            .and_then(|()| writer.write_all(b"\n"))
            .and_then(|()| writer.flush());
        if let Err(err) = res {
            self.failed = true;
            self.writer = None;
            let _ = writeln!(
                io::stderr(),
                "zk {label} sink write failed (isolated): {err}"
            );
            return false;
        }
        true
    }

    fn write_trace_step(&mut self, step: &TraceStep) -> bool {
        if self.failed {
            return false;
        }
        let Some(writer) = self.writer.as_mut() else {
            self.failed = true;
            return false;
        };
        let res = serde_json::to_writer(&mut *writer, step)
            .map_err(io::Error::other)
            .and_then(|()| writer.write_all(b"\n"));
        if let Err(err) = res {
            self.failed = true;
            self.writer = None;
            let _ = writeln!(io::stderr(), "zk trace sink write failed (isolated): {err}");
            return false;
        }
        true
    }

    fn flush(&mut self) {
        if let Some(writer) = self.writer.as_mut()
            && let Err(err) = writer.flush()
        {
            self.failed = true;
            self.writer = None;
            let _ = writeln!(io::stderr(), "zk trace sink flush failed (isolated): {err}");
        }
    }
}

/// Active live shadow comparator + optional wire trace recorder bound to one
/// `zk longcat` stock run.
pub struct LiveObservationSession {
    #[cfg(test)]
    run_id: u64,
    telemetry: Option<Arc<WriterTelemetry>>,
    #[cfg(test)]
    legacy_tap: Option<IntakeTap>,
    winstate_taps: Option<WinstateStockTaps>,
    shadow_done: Option<oneshot::Receiver<()>>,
    trace_done: Option<oneshot::Receiver<()>>,
    #[cfg(test)]
    shadow_budget: Option<Arc<QueueBudget>>,
    #[cfg(test)]
    trace_budget: Option<Arc<QueueBudget>>,
    #[cfg(test)]
    shadow_tx_test: Option<BoundedByteSender<ShadowInput>>,
}

impl LiveObservationSession {
    /// Constructs a live observation session when `--shadow-diff` and/or
    /// `--record-trace` is requested. Returns `None` when both are disabled
    /// (zero allocations, zero threads, zero overhead).
    pub fn start(command: &LongcatCommand, config: &LongcatConfig) -> Option<Self> {
        let shadow_enabled = matches!(command.shadow_diff, Some(ShadowDiffMode::Observe));
        let trace_path = command.record_trace.clone();
        if !shadow_enabled && trace_path.is_none() {
            return None;
        }
        let direction = match command.backend {
            Backend::Umbriel => ShadowDirection::WinstateToLegacy,
            Backend::Niri => return None,
        };
        let backend_name = match command.backend {
            Backend::Umbriel => "umbriel",
            Backend::Niri => "niri",
        };
        let shadow_target = shadow_enabled.then(|| match &command.shadow_log {
            Some(path) => SinkTarget::File(path.clone()),
            None => SinkTarget::Stderr,
        });
        let trace_target = trace_path.map(SinkTarget::File);
        let config_json = json!({
            "focus_sizing": format!("{:?}", config.focus_sizing),
            "ignore_floating": config.ignore_floating,
            "ignore_workspace_switch": config.ignore_workspace_switch,
            "active_height_proportion": config.active_height_proportion,
            "other_height_proportion": config.other_height_proportion,
            "minimum_height": config.minimum_height,
            "minimum_width": config.minimum_width,
            "resize_debounce_ms": config.resize_debounce_ms,
            "convergence_timeout_ms": command.convergence_timeout_ms,
            "dry_run": command.dry_run,
        });
        Some(Self::start_inner(
            direction,
            backend_name,
            config_json,
            shadow_target,
            trace_target,
            DEFAULT_ITEM_CAPACITY,
            DEFAULT_BYTE_CAPACITY,
            SourceId::new(DesktopBackend::Umbriel, "longcat"),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_inner(
        direction: ShadowDirection,
        backend_name: &str,
        config_json: Value,
        shadow_target: Option<SinkTarget>,
        trace_target: Option<SinkTarget>,
        item_capacity: usize,
        byte_capacity: usize,
        source_id: SourceId,
    ) -> Self {
        let run_id = allocate_run_id();
        let started = Instant::now();

        let (shadow_tx, shadow_done, telemetry, shadow_budget) = if let Some(target) = shadow_target
        {
            let telemetry = Arc::new(WriterTelemetry::default());
            let (tx, rx, budget) =
                BoundedByteSender::<ShadowInput>::channel(item_capacity, byte_capacity);
            let (done_tx, done_rx) = oneshot::channel();
            let thread_telemetry = Arc::clone(&telemetry);
            let thread_budget = Arc::clone(&budget);
            let thread_source = source_id.clone();
            let spawn_res = std::thread::Builder::new()
                .name("zk-shadow".into())
                .spawn(move || {
                    let _ = catch_unwind(AssertUnwindSafe(move || {
                        run_shadow_thread(
                            run_id,
                            direction,
                            thread_source,
                            started,
                            rx,
                            thread_budget,
                            thread_telemetry,
                            target,
                        );
                    }));
                    let _ = done_tx.send(());
                });
            if spawn_res.is_err() {
                budget.mark_closed();
                (None, None, Some(telemetry), Some(budget))
            } else {
                (Some(tx), Some(done_rx), Some(telemetry), Some(budget))
            }
        } else {
            (None, None, None, None)
        };

        let (trace_tx, trace_done, trace_budget) = if let Some(target) = trace_target {
            let (tx, rx, budget) =
                BoundedByteSender::<TraceStep>::channel(item_capacity, byte_capacity);
            let (done_tx, done_rx) = oneshot::channel();
            let thread_budget = Arc::clone(&budget);
            let backend = backend_name.to_owned();
            let spawn_res = std::thread::Builder::new()
                .name("zk-trace".into())
                .spawn(move || {
                    let _ = catch_unwind(AssertUnwindSafe(move || {
                        run_trace_thread(
                            run_id,
                            backend,
                            config_json,
                            started,
                            rx,
                            thread_budget,
                            target,
                        );
                    }));
                    let _ = done_tx.send(());
                });
            if spawn_res.is_err() {
                budget.mark_closed();
                (None, None, Some(budget))
            } else {
                (Some(tx), Some(done_rx), Some(budget))
            }
        } else {
            (None, None, None)
        };

        #[cfg(test)]
        let shadow_tx_test = shadow_tx.clone();
        #[cfg(test)]
        let mut legacy_tap: Option<IntakeTap> = None;
        let winstate_taps = match direction {
            #[cfg(test)]
            ShadowDirection::LegacyToWinstate => {
                let tap: IntakeTap = Arc::new(move |event: IntakeTapEvent| {
                    if let Some(tx) = &trace_tx {
                        if let Some(obs) = &event.observation {
                            let step = TraceStep::from_observation(
                                event.at_ms,
                                Some(event.connection),
                                obs,
                            );
                            let bytes = approx_observation_bytes(Some(obs));
                            let _ = tx.try_push(step, bytes);
                        } else if let PrimaryIntakeOutcome::Lost { reason, .. } = &event.outcome {
                            let step =
                                TraceStep::gap(event.at_ms, None, Some(format!("{reason:?}")))
                                    .with_connection(event.connection);
                            let _ = tx.try_push(step, 256);
                        }
                    }
                    if let Some(tx) = &shadow_tx {
                        let bytes = approx_intake_bytes(&event);
                        let _ = tx.try_push(ShadowInput::LegacyIntake(event), bytes);
                    }
                });
                legacy_tap = Some(tap);
                None
            }
            ShadowDirection::WinstateToLegacy => {
                let driver_shadow = shadow_tx.clone();
                let driver_trace = trace_tx;
                let driver_tap = RawObservationTap::new(move |rec: RawTapRecord| {
                    if let Some(tx) = &driver_trace {
                        if let Some(obs) = &rec.observation {
                            let step =
                                TraceStep::from_observation(rec.at_ms, Some(rec.connection), obs);
                            let bytes = approx_observation_bytes(Some(obs));
                            let _ = tx.try_push(step, bytes);
                        } else if let RawTapOutcome::Gap { message, .. } = &rec.outcome {
                            let step = TraceStep::gap(rec.at_ms, None, Some(message.clone()))
                                .with_connection(rec.connection);
                            let _ = tx.try_push(step, 256);
                        }
                    }
                    if let Some(tx) = &driver_shadow {
                        let bytes = approx_observation_bytes(rec.observation.as_ref());
                        let _ = tx.try_push(ShadowInput::WinstateDriver(rec), bytes);
                    }
                });
                let attach_tap = shadow_tx.map(|tx| -> AttachTap {
                    Arc::new(move |event: AttachTapEvent| {
                        let bytes = approx_attach_bytes(&event);
                        let _ = tx.try_push(ShadowInput::WinstateAttach(event), bytes);
                    })
                });
                Some(WinstateStockTaps {
                    driver_tap: Some(driver_tap),
                    attach_tap,
                })
            }
        };

        let _ = (&shadow_budget, &trace_budget);
        Self {
            #[cfg(test)]
            run_id,
            telemetry,
            #[cfg(test)]
            legacy_tap,
            winstate_taps,
            shadow_done,
            trace_done,
            #[cfg(test)]
            shadow_budget,
            #[cfg(test)]
            trace_budget,
            #[cfg(test)]
            shadow_tx_test,
        }
    }

    #[cfg(test)]
    pub fn run_id(&self) -> u64 {
        self.run_id
    }

    pub fn telemetry(&self) -> Option<Arc<WriterTelemetry>> {
        self.telemetry.clone()
    }

    #[cfg(test)]
    pub fn take_legacy_tap(&mut self) -> Option<IntakeTap> {
        self.legacy_tap.take()
    }

    pub fn take_winstate_taps(&mut self) -> Option<WinstateStockTaps> {
        self.winstate_taps.take()
    }

    /// Awaits clean shadow & trace flush up to `grace` AFTER primary source
    /// shutdown has closed all tap senders. Never returns an error or blocks
    /// primary shutdown past `grace`.
    pub async fn finish(mut self, grace: Duration) {
        #[cfg(test)]
        {
            self.legacy_tap = None;
        }
        self.winstate_taps = None;
        #[cfg(test)]
        {
            self.shadow_tx_test = None;
        }
        let deadline = tokio::time::Instant::now() + grace;
        if let Some(rx) = self.shadow_done.take() {
            let _ = tokio::time::timeout_at(deadline, rx).await;
        }
        if let Some(rx) = self.trace_done.take() {
            let _ = tokio::time::timeout_at(deadline, rx).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_trace_thread(
    run_id: u64,
    backend: String,
    config: Value,
    started: Instant,
    mut rx: BoundedByteReceiver<TraceStep>,
    budget: Arc<QueueBudget>,
    target: SinkTarget,
) {
    let mut sink = JsonlSink::open(target, "trace");
    if sink.failed {
        budget.mark_closed();
        return;
    }
    let header = TraceStep::Header {
        version: 1,
        run_id,
        backend,
        started_at_ms: 0,
        config,
    };
    if !sink.write_trace_step(&header) {
        budget.mark_closed();
        return;
    }
    sink.flush();

    let mut seen_dropped_events = 0u64;
    let mut seen_dropped_bytes = 0u64;

    while let Some(queued) = rx.blocking_recv() {
        let step = queued.into_inner();

        let (dropped_events, dropped_bytes) = budget.dropped();
        if dropped_events > seen_dropped_events {
            let missing = TraceStep::MissingRange {
                at_ms: step.at_ms(),
                dropped_events: dropped_events - seen_dropped_events,
                dropped_bytes: dropped_bytes.saturating_sub(seen_dropped_bytes),
            };
            seen_dropped_events = dropped_events;
            seen_dropped_bytes = dropped_bytes;
            if !sink.write_trace_step(&missing) {
                budget.mark_closed();
                return;
            }
        }
        if !sink.write_trace_step(&step) {
            budget.mark_closed();
            return;
        }
    }

    let (dropped_events, dropped_bytes) = budget.dropped();
    let end_ms = started.elapsed().as_millis() as u64;
    if dropped_events > seen_dropped_events {
        let missing = TraceStep::MissingRange {
            at_ms: end_ms,
            dropped_events: dropped_events - seen_dropped_events,
            dropped_bytes: dropped_bytes.saturating_sub(seen_dropped_bytes),
        };
        let _ = sink.write_trace_step(&missing);
    }
    let end = TraceStep::End {
        at_ms: end_ms,
        complete: dropped_events == 0 && !sink.failed,
        dropped_events,
        dropped_bytes,
    };
    let _ = sink.write_trace_step(&end);
    sink.flush();
    budget.mark_closed();
}

struct ShadowStats {
    compared_frames: u64,
    ready_frames: u64,
    eligible_frames: u64,
    mismatches: u64,
    mismatches_by_category: BTreeMap<String, u64>,
    inconclusive: bool,
    parity_lost: bool,
    seen_dropped_events: u64,
    saw_post_lag_gap: bool,
    dropped_at_gap: u64,
}

impl ShadowStats {
    fn new() -> Self {
        Self {
            compared_frames: 0,
            ready_frames: 0,
            eligible_frames: 0,
            mismatches: 0,
            mismatches_by_category: BTreeMap::new(),
            inconclusive: false,
            parity_lost: false,
            seen_dropped_events: 0,
            saw_post_lag_gap: false,
            dropped_at_gap: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_mismatch(
        &mut self,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
        at_ms: u64,
        connection: Option<u64>,
        raw_epoch: Option<u64>,
        raw_position: Option<u64>,
        continuity_epoch: u64,
        category: &str,
        mismatches: &[CaptureMismatch],
    ) -> bool {
        let count = mismatches.len() as u64;
        self.mismatches = self.mismatches.saturating_add(count);
        *self
            .mismatches_by_category
            .entry(category.to_owned())
            .or_insert(0) += count;
        sink.write_json(
            &json!({
                "type": "longcat-shadow-mismatch",
                "run_id": run_id,
                "direction": direction.label(),
                "at_ms": at_ms,
                "connection": connection,
                "raw_epoch": raw_epoch,
                "raw_position": raw_position,
                "continuity_epoch": continuity_epoch,
                "category": category,
                "mismatches": mismatches,
            }),
            "shadow",
        )
    }

    fn check_drops(
        &mut self,
        budget: &QueueBudget,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
        at_ms: u64,
    ) -> bool {
        let (dropped_events, dropped_bytes) = budget.dropped();
        if dropped_events > self.seen_dropped_events {
            self.seen_dropped_events = dropped_events;
            self.inconclusive = true;
            self.parity_lost = true;
            self.saw_post_lag_gap = false;
            sink.write_json(
                &json!({
                    "type": "longcat-shadow-status",
                    "run_id": run_id,
                    "direction": direction.label(),
                    "state": "lagged",
                    "at_ms": at_ms,
                    "dropped_events": dropped_events,
                    "dropped_bytes": dropped_bytes,
                    "inconclusive": true,
                }),
                "shadow",
            );
            return true;
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_pair(
        &mut self,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
        at_ms: u64,
        connection: Option<u64>,
        raw_epoch: Option<u64>,
        raw_position: Option<u64>,
        continuity_epoch: u64,
        legacy: &DesktopCapture,
        winstate: &DesktopCapture,
        was_gap: bool,
    ) -> bool {
        self.compared_frames += 1;
        let either_ready = legacy.is_ready() || winstate.is_ready();
        if either_ready {
            self.ready_frames += 1;
            let has_eligible = legacy
                .groups
                .values()
                .chain(winstate.groups.values())
                .any(|g| g.edge_eligibility == EdgeEligibility::Eligible);
            if has_eligible {
                self.eligible_frames += 1;
            }
        }
        let diffs = if either_ready {
            compare_captures(legacy, winstate)
        } else {
            compare_non_ready_invariants(legacy, winstate, was_gap)
        };
        if !diffs.is_empty() {
            return self.record_mismatch(
                sink,
                run_id,
                direction,
                at_ms,
                connection,
                raw_epoch,
                raw_position,
                continuity_epoch,
                "capture",
                &diffs,
            );
        }
        true
    }
}

fn obs_coords(obs: Option<&Observation>) -> (Option<u64>, Option<u64>) {
    match obs {
        Some(Observation::Epoch { epoch }) | Some(Observation::Gap { epoch, .. }) => {
            (Some(*epoch), None)
        }
        Some(Observation::Frame {
            epoch, position, ..
        }) => (Some(*epoch), Some(*position)),
        None => (None, None),
    }
}

fn empty_capture(source: &SourceId) -> Arc<DesktopCapture> {
    let mut cap = DesktopCapture::empty(
        Scope {
            source: source.clone(),
            epoch: Epoch(0),
        },
        Capabilities::READ_ONLY,
    );
    cap.outputs_status = Some(FamilyStatus::default());
    Arc::new(cap)
}

#[allow(clippy::too_many_arguments)]
fn run_shadow_thread(
    run_id: u64,
    direction: ShadowDirection,
    source_id: SourceId,
    started: Instant,
    mut rx: BoundedByteReceiver<ShadowInput>,
    budget: Arc<QueueBudget>,
    telemetry: Arc<WriterTelemetry>,
    target: SinkTarget,
) {
    let mut sink = JsonlSink::open(target, "shadow");
    if sink.failed {
        budget.mark_closed();
        return;
    }

    let mut stats = ShadowStats::new();
    match direction {
        #[cfg(test)]
        ShadowDirection::LegacyToWinstate => {
            let mut engine = LegacyToWinstateShadow::new(source_id);
            while let Some(queued) = rx.blocking_recv() {
                let ShadowInput::LegacyIntake(event) = queued.into_inner() else {
                    continue;
                };
                let at_ms = event.at_ms;
                stats.check_drops(&budget, &mut sink, run_id, direction, at_ms);
                if sink.failed {
                    budget.mark_closed();
                    return;
                }
                engine.handle_event(&event, &budget, &mut stats, &mut sink, run_id, direction);
                if sink.failed {
                    budget.mark_closed();
                    return;
                }
            }
        }
        ShadowDirection::WinstateToLegacy => {
            let mut engine = WinstateToLegacyShadow::new(source_id);
            while let Some(queued) = rx.blocking_recv() {
                let input = queued.into_inner();
                let at_ms = match &input {
                    ShadowInput::WinstateDriver(rec) => rec.at_ms,
                    ShadowInput::WinstateAttach(_) => started.elapsed().as_millis() as u64,
                    #[cfg(test)]
                    ShadowInput::LegacyIntake(_) => continue,
                };
                if stats.check_drops(&budget, &mut sink, run_id, direction, at_ms) {
                    engine.clear_correlation();
                }
                if sink.failed {
                    budget.mark_closed();
                    return;
                }
                engine.handle_input(
                    input, at_ms, &budget, &mut stats, &mut sink, run_id, direction,
                );
                if sink.failed {
                    budget.mark_closed();
                    return;
                }
            }
        }
    }

    // Final drop check before summary.
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let (dropped_events, dropped_bytes) = budget.dropped();
    if dropped_events > 0 {
        stats.inconclusive = true;
    }

    let summary = json!({
        "type": "longcat-shadow-summary",
        "run_id": run_id,
        "direction": direction.label(),
        "compared_frames": stats.compared_frames,
        "ready_frames": stats.ready_frames,
        "eligible_frames": stats.eligible_frames,
        "mismatches": stats.mismatches,
        "mismatches_by_category": stats.mismatches_by_category,
        "dropped_events": dropped_events,
        "dropped_bytes": dropped_bytes,
        "inconclusive": stats.inconclusive,
        "evaluations": telemetry.evaluations.load(Ordering::Relaxed),
        "holds": telemetry.holds.load(Ordering::Relaxed),
        "rejected_preparations": telemetry.rejected_preparations.load(Ordering::Relaxed),
        "actual_sends": telemetry.actual_sends.load(Ordering::Relaxed),
        "superseded": telemetry.superseded.load(Ordering::Relaxed),
        "completions": telemetry.completions.load(Ordering::Relaxed),
        "elapsed_ms": elapsed_ms,
    });
    let _ = sink.write_json(&summary, "shadow");
    budget.mark_closed();
}

#[cfg(test)]
struct LegacyToWinstateShadow {
    source_id: SourceId,
    winstate: WinstateStockReducer,
    logical_epoch: u64,
    current_connection: Option<u64>,
    current_raw_epoch: Option<u64>,
    awaiting_new_interval: bool,
}

#[cfg(test)]
impl LegacyToWinstateShadow {
    fn new(source_id: SourceId) -> Self {
        let winstate = WinstateStockReducer::new(source_id.clone());
        Self {
            source_id,
            winstate,
            logical_epoch: 0,
            current_connection: None,
            current_raw_epoch: None,
            awaiting_new_interval: false,
        }
    }

    fn handle_event(
        &mut self,
        event: &IntakeTapEvent,
        budget: &QueueBudget,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        let (raw_epoch, raw_position) = obs_coords(event.observation.as_ref());
        let now = Duration::from_millis(event.at_ms);

        // If parity was lost due to queue drops, stay suspended until a clean
        // post-gap Epoch boundary arrives with zero intervening drops.
        if stats.parity_lost {
            let is_loss = matches!(event.outcome, PrimaryIntakeOutcome::Lost { .. })
                || matches!(event.observation, Some(Observation::Gap { .. }));
            if is_loss {
                stats.saw_post_lag_gap = true;
                stats.dropped_at_gap = budget.dropped().0;
                return;
            }
            if stats.saw_post_lag_gap
                && let Some(Observation::Epoch { epoch: raw_ep }) = &event.observation
                && let PrimaryIntakeOutcome::Updated(primary_cap) = &event.outcome
                && budget.dropped().0 == stats.dropped_at_gap
            {
                let synced_epoch = primary_cap.scope.epoch.0.max(1);
                self.winstate =
                    WinstateStockReducer::new_at_epoch(self.source_id.clone(), synced_epoch);
                self.logical_epoch = synced_epoch;
                self.current_connection = Some(event.connection);
                self.current_raw_epoch = Some(*raw_ep);
                self.awaiting_new_interval = false;
                stats.parity_lost = false;
                stats.saw_post_lag_gap = false;
                let (dropped_events, dropped_bytes) = budget.dropped();
                let _ = sink.write_json(
                    &json!({
                        "type": "longcat-shadow-status",
                        "run_id": run_id,
                        "direction": direction.label(),
                        "state": "resynced",
                        "at_ms": event.at_ms,
                        "dropped_events": dropped_events,
                        "dropped_bytes": dropped_bytes,
                        "inconclusive": true,
                    }),
                    "shadow",
                );
                // Proceed to compare this clean baseline epoch step below.
            } else {
                return;
            }
        }

        let conn_changed = self
            .current_connection
            .is_some_and(|prev| prev != event.connection);

        let shadow_result = match &event.observation {
            Some(Observation::Gap { epoch: raw_ep, .. }) => {
                self.current_connection = Some(event.connection);
                self.current_raw_epoch = Some(*raw_ep);
                self.awaiting_new_interval = true;
                self.winstate
                    .apply(now, event.observation.clone().expect("gap"))
            }
            Some(Observation::Epoch { epoch: raw_ep }) => {
                let needs_new_interval = self.logical_epoch == 0
                    || self.awaiting_new_interval
                    || conn_changed
                    || self.current_raw_epoch.is_some_and(|prev| *raw_ep != prev);
                let needs_replace =
                    self.logical_epoch > 0 && !self.awaiting_new_interval && needs_new_interval;
                if needs_new_interval {
                    self.logical_epoch = self.logical_epoch.saturating_add(1);
                    self.awaiting_new_interval = false;
                }
                self.current_connection = Some(event.connection);
                self.current_raw_epoch = Some(*raw_ep);
                if needs_replace {
                    self.winstate
                        .replace_source(
                            now,
                            format!(
                                "shadow continuity interval {} (conn={}, raw_epoch={})",
                                self.logical_epoch, event.connection, raw_ep
                            ),
                        )
                        .map(Some)
                } else {
                    self.winstate
                        .apply(now, Observation::Epoch { epoch: *raw_ep })
                }
            }
            Some(obs @ Observation::Frame { epoch: raw_ep, .. }) => {
                let needs_new_interval = self.awaiting_new_interval
                    || conn_changed
                    || (self.logical_epoch > 0
                        && self.current_raw_epoch.is_some_and(|prev| *raw_ep != prev));
                let needs_replace =
                    self.logical_epoch > 0 && !self.awaiting_new_interval && needs_new_interval;
                if self.logical_epoch == 0 {
                    self.logical_epoch = *raw_ep;
                    self.current_connection = Some(event.connection);
                    self.current_raw_epoch = Some(*raw_ep);
                } else if needs_new_interval {
                    self.logical_epoch = self.logical_epoch.saturating_add(1);
                    self.awaiting_new_interval = false;
                    self.current_connection = Some(event.connection);
                    self.current_raw_epoch = Some(*raw_ep);
                    if needs_replace
                        && let Err(err) = self.winstate.replace_source(
                            now,
                            format!(
                                "shadow frame continuity interval {} (conn={}, raw_epoch={})",
                                self.logical_epoch, event.connection, raw_ep
                            ),
                        )
                    {
                        let _ = stats.record_mismatch(
                            sink,
                            run_id,
                            direction,
                            event.at_ms,
                            Some(event.connection),
                            raw_epoch,
                            raw_position,
                            self.logical_epoch,
                            "intake_outcome",
                            &[CaptureMismatch::new(
                                "winstate.replace_source",
                                "ok",
                                err.to_string(),
                            )],
                        );
                        return;
                    }
                } else {
                    self.current_connection = Some(event.connection);
                }
                self.winstate.apply(now, obs.clone())
            }
            None => match &event.outcome {
                PrimaryIntakeOutcome::Lost { reason, .. } => {
                    self.awaiting_new_interval = true;
                    self.winstate.loss(now, reason.clone()).map(Some)
                }
                _ => Ok(None),
            },
        };

        let shadow_update = match shadow_result {
            Ok(update) => update,
            Err(err) => {
                let _ = stats.record_mismatch(
                    sink,
                    run_id,
                    direction,
                    event.at_ms,
                    Some(event.connection),
                    raw_epoch,
                    raw_position,
                    self.logical_epoch,
                    "intake_outcome",
                    &[CaptureMismatch::new(
                        "winstate.apply",
                        format!("{:?}", event.outcome),
                        err.to_string(),
                    )],
                );
                return;
            }
        };

        match &event.outcome {
            PrimaryIntakeOutcome::Ignored => {
                if shadow_update.is_some() {
                    let _ = stats.record_mismatch(
                        sink,
                        run_id,
                        direction,
                        event.at_ms,
                        Some(event.connection),
                        raw_epoch,
                        raw_position,
                        self.logical_epoch,
                        "intake_outcome",
                        &[CaptureMismatch::new("ignored_frame", "Ignored", "Updated")],
                    );
                }
            }
            PrimaryIntakeOutcome::Updated(primary_cap)
            | PrimaryIntakeOutcome::Rejected {
                capture: primary_cap,
                ..
            } => {
                let shadow_cap = self.winstate.capture();
                let _ = stats.compare_pair(
                    sink,
                    run_id,
                    direction,
                    event.at_ms,
                    Some(event.connection),
                    raw_epoch,
                    raw_position,
                    self.logical_epoch,
                    primary_cap,
                    &shadow_cap,
                    false,
                );
            }
            PrimaryIntakeOutcome::Lost {
                capture: primary_cap,
                reason,
            } => {
                let shadow_cap = self.winstate.capture();
                let was_gap = *reason == LossReason::Disconnected;
                let _ = stats.compare_pair(
                    sink,
                    run_id,
                    direction,
                    event.at_ms,
                    Some(event.connection),
                    raw_epoch,
                    raw_position,
                    self.logical_epoch,
                    primary_cap,
                    &shadow_cap,
                    was_gap,
                );
            }
        }
    }
}

struct WinstateToLegacyShadow {
    source_id: SourceId,
    legacy: Reducer,
    latest_primary: Arc<DesktopCapture>,
    pending_driver: VecDeque<RawTapRecord>,
    attach_by_seq: BTreeMap<CommitSeq, AttachCommitOutcome>,
    logical_epoch: u64,
    current_connection: Option<u64>,
    current_raw_epoch: Option<u64>,
    awaiting_new_interval: bool,
}

impl WinstateToLegacyShadow {
    fn new(source_id: SourceId) -> Self {
        let latest_primary = empty_capture(&source_id);
        let legacy = Reducer::new(source_id.clone());
        Self {
            source_id,
            legacy,
            latest_primary,
            pending_driver: VecDeque::new(),
            attach_by_seq: BTreeMap::new(),
            logical_epoch: 0,
            current_connection: None,
            current_raw_epoch: None,
            awaiting_new_interval: false,
        }
    }

    fn clear_correlation(&mut self) {
        self.pending_driver.clear();
        self.attach_by_seq.clear();
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_input(
        &mut self,
        input: ShadowInput,
        at_ms: u64,
        budget: &QueueBudget,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        match input {
            ShadowInput::WinstateDriver(rec) => {
                if stats.parity_lost {
                    self.handle_post_lag_driver(&rec, budget, stats, sink, run_id, direction);
                    return;
                }
                self.pending_driver.push_back(rec);
            }
            ShadowInput::WinstateAttach(AttachTapEvent::Commit { seq, outcome }) => {
                self.latest_primary = outcome.capture().clone();
                if stats.parity_lost {
                    if matches!(outcome, AttachCommitOutcome::Gap { .. }) {
                        stats.saw_post_lag_gap = true;
                        stats.dropped_at_gap = budget.dropped().0;
                    }
                    return;
                }
                self.attach_by_seq.insert(seq, outcome);
            }
            ShadowInput::WinstateAttach(AttachTapEvent::Lost { reason, capture }) => {
                self.latest_primary = capture.clone();
                if stats.parity_lost {
                    stats.saw_post_lag_gap = true;
                    stats.dropped_at_gap = budget.dropped().0;
                    return;
                }
                self.awaiting_new_interval = true;
                let _ = self.legacy.loss(reason.clone());
                let legacy_cap = self.legacy.capture();
                let _ = stats.compare_pair(
                    sink,
                    run_id,
                    direction,
                    at_ms,
                    self.current_connection,
                    self.current_raw_epoch,
                    None,
                    self.logical_epoch,
                    &legacy_cap,
                    &capture,
                    reason == LossReason::Disconnected,
                );
                return;
            }
            #[cfg(test)]
            ShadowInput::LegacyIntake(_) => return,
        }

        if self.pending_driver.len() > MAX_CORRELATION_BUFFER
            || self.attach_by_seq.len() > MAX_CORRELATION_BUFFER
        {
            self.clear_correlation();
            stats.inconclusive = true;
            stats.parity_lost = true;
            stats.saw_post_lag_gap = false;
            let (dropped_events, dropped_bytes) = budget.dropped();
            let _ = sink.write_json(
                &json!({
                    "type": "longcat-shadow-status",
                    "run_id": run_id,
                    "direction": direction.label(),
                    "state": "lagged",
                    "at_ms": at_ms,
                    "dropped_events": dropped_events,
                    "dropped_bytes": dropped_bytes,
                    "inconclusive": true,
                }),
                "shadow",
            );
            return;
        }

        self.drain_correlated(stats, sink, run_id, direction);
    }

    fn handle_post_lag_driver(
        &mut self,
        rec: &RawTapRecord,
        budget: &QueueBudget,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        if matches!(rec.outcome, RawTapOutcome::Gap { .. }) {
            stats.saw_post_lag_gap = true;
            stats.dropped_at_gap = budget.dropped().0;
            return;
        }
        if stats.saw_post_lag_gap
            && let Some(Observation::Epoch { epoch: raw_ep }) = &rec.observation
            && budget.dropped().0 == stats.dropped_at_gap
        {
            let synced_epoch = self.latest_primary.scope.epoch.0.max(1);
            self.legacy = Reducer::new(self.source_id.clone());
            self.clear_correlation();
            self.logical_epoch = synced_epoch;
            self.current_connection = Some(rec.connection);
            self.current_raw_epoch = Some(*raw_ep);
            self.awaiting_new_interval = false;
            let _ = self.legacy.apply(
                Duration::from_millis(rec.at_ms),
                Observation::Epoch {
                    epoch: self.logical_epoch,
                },
            );
            stats.parity_lost = false;
            stats.saw_post_lag_gap = false;
            let (dropped_events, dropped_bytes) = budget.dropped();
            let _ = sink.write_json(
                &json!({
                    "type": "longcat-shadow-status",
                    "run_id": run_id,
                    "direction": direction.label(),
                    "state": "resynced",
                    "at_ms": rec.at_ms,
                    "dropped_events": dropped_events,
                    "dropped_bytes": dropped_bytes,
                    "inconclusive": true,
                }),
                "shadow",
            );
        }
    }

    fn drain_correlated(
        &mut self,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        while let Some(front) = self.pending_driver.front() {
            match &front.outcome {
                RawTapOutcome::Ignored | RawTapOutcome::ReconnectedSameInstance { .. } => {
                    let rec = self.pending_driver.pop_front().expect("front");
                    self.process_unsequenced(rec, stats, sink, run_id, direction);
                }
                RawTapOutcome::Observed { seq, .. }
                | RawTapOutcome::FamilyRejected { seq, .. }
                | RawTapOutcome::Gap { seq, .. } => {
                    let seq = *seq;
                    let Some(attach) = self.attach_by_seq.remove(&seq) else {
                        break;
                    };
                    let rec = self.pending_driver.pop_front().expect("front");
                    self.process_sequenced(rec, attach, None, stats, sink, run_id, direction);
                }
                RawTapOutcome::ReplacedSource {
                    replace_seq,
                    observed_seq,
                    ..
                } => {
                    let rseq = *replace_seq;
                    let oseq = *observed_seq;
                    if !self.attach_by_seq.contains_key(&rseq) {
                        break;
                    }
                    if let Some(os) = oseq
                        && !self.attach_by_seq.contains_key(&os)
                    {
                        break;
                    }
                    let replace_attach = self.attach_by_seq.remove(&rseq).expect("checked");
                    let obs_attach =
                        oseq.map(|os| self.attach_by_seq.remove(&os).expect("checked"));
                    let rec = self.pending_driver.pop_front().expect("front");
                    self.process_sequenced(
                        rec,
                        replace_attach,
                        obs_attach,
                        stats,
                        sink,
                        run_id,
                        direction,
                    );
                }
            }
            if sink.failed {
                return;
            }
        }
    }

    fn process_unsequenced(
        &mut self,
        rec: RawTapRecord,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        let now = Duration::from_millis(rec.at_ms);
        let (raw_epoch, raw_position) = obs_coords(rec.observation.as_ref());
        match rec.outcome {
            RawTapOutcome::ReconnectedSameInstance { .. } => {
                self.current_connection = Some(rec.connection);
                self.awaiting_new_interval = true;
            }
            RawTapOutcome::Ignored => match rec.observation {
                Some(Observation::Epoch { epoch: raw_ep }) => {
                    let conn_changed = self
                        .current_connection
                        .is_some_and(|prev| prev != rec.connection);
                    let needs_new_interval = self.logical_epoch == 0
                        || self.awaiting_new_interval
                        || conn_changed
                        || self.current_raw_epoch.is_some_and(|prev| raw_ep != prev);
                    if needs_new_interval {
                        self.logical_epoch = self.logical_epoch.saturating_add(1);
                        self.awaiting_new_interval = false;
                    }
                    self.current_connection = Some(rec.connection);
                    self.current_raw_epoch = Some(raw_ep);
                    if let Err(err) = self.legacy.apply(
                        now,
                        Observation::Epoch {
                            epoch: self.logical_epoch,
                        },
                    ) {
                        let _ = stats.record_mismatch(
                            sink,
                            run_id,
                            direction,
                            rec.at_ms,
                            Some(rec.connection),
                            raw_epoch,
                            raw_position,
                            self.logical_epoch,
                            "intake_outcome",
                            &[CaptureMismatch::new("legacy.apply(Epoch)", err, "Ignored")],
                        );
                        return;
                    }
                    let legacy_cap = self.legacy.capture();
                    let _ = stats.compare_pair(
                        sink,
                        run_id,
                        direction,
                        rec.at_ms,
                        Some(rec.connection),
                        raw_epoch,
                        raw_position,
                        self.logical_epoch,
                        &legacy_cap,
                        &self.latest_primary,
                        false,
                    );
                }
                Some(Observation::Frame {
                    epoch: raw_ep,
                    position,
                    bytes,
                }) => {
                    let mapped_epoch = if self.logical_epoch == 0 {
                        raw_ep
                    } else {
                        self.logical_epoch
                    };
                    match self.legacy.apply(
                        now,
                        Observation::Frame {
                            epoch: mapped_epoch,
                            position,
                            bytes,
                        },
                    ) {
                        Ok(None) => {}
                        Ok(Some(_)) => {
                            let _ = stats.record_mismatch(
                                sink,
                                run_id,
                                direction,
                                rec.at_ms,
                                Some(rec.connection),
                                raw_epoch,
                                raw_position,
                                self.logical_epoch,
                                "intake_outcome",
                                &[CaptureMismatch::new("ignored_frame", "Updated", "Ignored")],
                            );
                        }
                        Err(err) => {
                            let _ = stats.record_mismatch(
                                sink,
                                run_id,
                                direction,
                                rec.at_ms,
                                Some(rec.connection),
                                raw_epoch,
                                raw_position,
                                self.logical_epoch,
                                "intake_outcome",
                                &[CaptureMismatch::new("ignored_frame", err, "Ignored")],
                            );
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_sequenced(
        &mut self,
        rec: RawTapRecord,
        attach: AttachCommitOutcome,
        obs_attach: Option<AttachCommitOutcome>,
        stats: &mut ShadowStats,
        sink: &mut JsonlSink,
        run_id: u64,
        direction: ShadowDirection,
    ) {
        let now = Duration::from_millis(rec.at_ms);
        let (raw_epoch, raw_position) = obs_coords(rec.observation.as_ref());
        let primary_cap = obs_attach.as_ref().unwrap_or(&attach).capture().clone();
        self.latest_primary = primary_cap.clone();

        let was_gap = match &rec.outcome {
            RawTapOutcome::Gap { .. } => {
                self.current_connection = Some(rec.connection);
                self.awaiting_new_interval = true;
                match rec.observation {
                    Some(Observation::Gap {
                        epoch: raw_ep,
                        terminal,
                    }) => {
                        let legacy_epoch = if self.logical_epoch == 0 {
                            raw_ep
                        } else {
                            self.logical_epoch
                        };
                        let _ = self.legacy.apply(
                            now,
                            Observation::Gap {
                                epoch: legacy_epoch,
                                terminal,
                            },
                        );
                        true
                    }
                    Some(Observation::Frame {
                        epoch: raw_ep,
                        position,
                        bytes,
                    }) => {
                        let legacy_epoch = if self.logical_epoch == 0 {
                            raw_ep
                        } else {
                            self.logical_epoch
                        };
                        match self.legacy.apply(
                            now,
                            Observation::Frame {
                                epoch: legacy_epoch,
                                position,
                                bytes,
                            },
                        ) {
                            Ok(Some(_)) => {}
                            _ => {
                                let _ = self.legacy.loss(LossReason::InvalidSnapshot);
                            }
                        }
                        false
                    }
                    _ => {
                        let _ = self.legacy.loss(LossReason::Disconnected);
                        true
                    }
                }
            }
            RawTapOutcome::ReplacedSource { observed_seq, .. } => {
                self.current_connection = Some(rec.connection);
                if observed_seq.is_none() {
                    self.awaiting_new_interval = true;
                    false
                } else {
                    self.apply_frame_to_legacy(now, rec.connection, rec.observation, true);
                    false
                }
            }
            RawTapOutcome::Observed { .. } | RawTapOutcome::FamilyRejected { .. } => {
                self.apply_frame_to_legacy(now, rec.connection, rec.observation, false);
                false
            }
            RawTapOutcome::Ignored | RawTapOutcome::ReconnectedSameInstance { .. } => false,
        };

        let legacy_cap = self.legacy.capture();
        let _ = stats.compare_pair(
            sink,
            run_id,
            direction,
            rec.at_ms,
            Some(rec.connection),
            raw_epoch,
            raw_position,
            self.logical_epoch,
            &legacy_cap,
            &primary_cap,
            was_gap,
        );
    }

    fn apply_frame_to_legacy(
        &mut self,
        now: Duration,
        connection: u64,
        observation: Option<Observation>,
        force_new_interval: bool,
    ) {
        let Some(Observation::Frame {
            epoch: raw_ep,
            position,
            bytes,
        }) = observation
        else {
            return;
        };
        let conn_changed = self
            .current_connection
            .is_some_and(|prev| prev != connection);
        let needs_new_interval = force_new_interval
            || self.awaiting_new_interval
            || conn_changed
            || (self.logical_epoch > 0
                && self.current_raw_epoch.is_some_and(|prev| raw_ep != prev));
        if self.logical_epoch == 0 {
            self.logical_epoch = raw_ep;
            self.current_connection = Some(connection);
            self.current_raw_epoch = Some(raw_ep);
        } else if needs_new_interval {
            self.logical_epoch = self.logical_epoch.saturating_add(1);
            self.awaiting_new_interval = false;
            self.current_connection = Some(connection);
            self.current_raw_epoch = Some(raw_ep);
            let _ = self.legacy.apply(
                now,
                Observation::Epoch {
                    epoch: self.logical_epoch,
                },
            );
        } else {
            self.current_connection = Some(connection);
        }
        let _ = self.legacy.apply(
            now,
            Observation::Frame {
                epoch: self.logical_epoch,
                position,
                bytes,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use zk_desktop::{
        Axis, GroupKey, GroupView, NativeId, OutputKey, OutputView, Placement, Point, Presentation,
        Rect, Size, WindowKey, WindowView, WorkspaceKey, WorkspaceView,
    };

    #[derive(Clone)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl SharedBuf {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Vec::new())))
        }
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
        fn jsonl(&self) -> Vec<Value> {
            self.text()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct BlockingWriter {
        inner: SharedBuf,
        gate: Arc<(Mutex<bool>, Condvar)>,
        entered: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            {
                let (lock, cv) = &*self.entered;
                let mut e = lock.lock().unwrap();
                *e = true;
                cv.notify_all();
            }
            let (lock, cv) = &*self.gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            self.inner.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    fn frame_obs(epoch: u64, pos: u64, family: &str, data: Value) -> Observation {
        let bytes = serde_json::to_vec(&json!({"event": family, "data": data})).unwrap();
        Observation::Frame {
            epoch,
            position: pos,
            bytes: Arc::from(bytes),
        }
    }

    fn sample_window(id: &str, row: i32, y: i32, h: i32, active: bool) -> Value {
        json!({
            "id": id, "workspace": "ws", "scratchpad": "", "active": active,
            "app_id": "app", "title": id, "xdg_tag": "", "content_type": "none",
            "floating": false, "focused": active, "urgent": false, "xwayland": false,
            "pid": -1, "x": 20, "y": y, "w": 800, "h": h, "output": "OUT", "parent": "",
            "column": 0, "row": row, "tabbed": false, "tab_index": -1, "tab_hidden": false,
            "title_bar": true, "fullscreen": false, "maximized": false,
            "maximized_to_edges": false, "pinned": false, "visible": true,
            "minimizable": true, "minimized": false, "region": null
        })
    }

    fn sample_workspace() -> Value {
        json!({
            "id": "ws", "name": "ws", "named": true, "index": 1, "output": "OUT",
            "active": true, "focused": true, "occupied": true, "layout": "scrolling",
            "window_count": 2, "focused_window": "upper", "urgent": false,
            "layout_override": false
        })
    }

    fn sample_output() -> Value {
        json!({
            "name": "OUT", "enabled": true, "powered": true, "focused": true,
            "active_workspace": "ws", "position": {"x": 0, "y": 0},
            "logical_size": {"width": 1920, "height": 1080},
            "usable_area": {"x": 0, "y": 30, "width": 1920, "height": 1050},
            "scale": 1.0, "transform": "normal"
        })
    }

    #[tokio::test]
    async fn stalled_shadow_sink_never_blocks_primary_bounds_bytes_and_emits_lagged_inconclusive() {
        let out_buf = SharedBuf::new();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let blocking = BlockingWriter {
            inner: out_buf.clone(),
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        };

        let source_id = SourceId::new(DesktopBackend::Umbriel, "longcat");
        let mut session = LiveObservationSession::start_inner(
            ShadowDirection::LegacyToWinstate,
            "umbriel",
            json!({}),
            Some(SinkTarget::Custom(Box::new(blocking))),
            None,
            16,        // small item bound
            32 * 1024, // 32 KiB byte bound
            source_id.clone(),
        );
        let budget = session.shadow_budget.clone().unwrap();
        let tap = session.take_legacy_tap().unwrap();
        let telemetry = session.telemetry().unwrap();

        let mut primary = Reducer::new(source_id);
        let run_id = session.run_id();

        // Feed Epoch + initial 3 families, then 250 updates while sink blocks on first mismatch/write!
        // First trigger a status/write by overflowing the tiny 16-item / 32 KiB queue,
        // while verifying primary never blocks and retained_bytes stays strictly <= 32 KiB.
        let mut max_retained = 0usize;
        let epoch_obs = Observation::Epoch { epoch: 1 };
        let upd = primary
            .apply(Duration::ZERO, epoch_obs.clone())
            .unwrap()
            .unwrap();
        tap(IntakeTapEvent {
            run_id,
            connection: 1,
            at_ms: 0,
            observation: Some(epoch_obs),
            outcome: PrimaryIntakeOutcome::Updated(upd.after),
        });

        let ws_obs = frame_obs(1, 1, "workspaces", json!([sample_workspace()]));
        let upd = primary
            .apply(Duration::from_millis(1), ws_obs.clone())
            .unwrap()
            .unwrap();
        tap(IntakeTapEvent {
            run_id,
            connection: 1,
            at_ms: 1,
            observation: Some(ws_obs),
            outcome: PrimaryIntakeOutcome::Updated(upd.after),
        });

        let out_obs = frame_obs(1, 2, "outputs", json!([sample_output()]));
        let upd = primary
            .apply(Duration::from_millis(2), out_obs.clone())
            .unwrap()
            .unwrap();
        tap(IntakeTapEvent {
            run_id,
            connection: 1,
            at_ms: 2,
            observation: Some(out_obs),
            outcome: PrimaryIntakeOutcome::Updated(upd.after),
        });

        // Send a perturbed frame first so the shadow sink immediately enters BlockingWriter::write
        // and stalls the shadow thread completely!
        let win_obs = frame_obs(
            1,
            3,
            "windows",
            json!([
                sample_window("upper", 0, 40, 300, true),
                sample_window("lower", 1, 360, 300, false),
            ]),
        );
        let upd = primary
            .apply(Duration::from_millis(3), win_obs.clone())
            .unwrap()
            .unwrap();
        let mut perturbed = (*upd.after).clone();
        perturbed.active_window = None;
        tap(IntakeTapEvent {
            run_id,
            connection: 1,
            at_ms: 3,
            observation: Some(win_obs),
            outcome: PrimaryIntakeOutcome::Updated(Arc::new(perturbed)),
        });

        // Wait until the shadow thread is genuinely blocked inside BlockingWriter::write.
        {
            let (lock, cv) = &*entered;
            let mut e = lock.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !*e {
                let (guard, res) = cv
                    .wait_timeout(e, deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                e = guard;
                assert!(
                    !res.timed_out(),
                    "shadow thread never entered blocking sink"
                );
            }
        }

        // Now blast 250 frames through primary while shadow is completely stalled!
        let blast_start = Instant::now();
        for i in 0..250u64 {
            let pos = 4 + i;
            let obs = frame_obs(
                1,
                pos,
                "windows",
                json!([
                    sample_window("upper", 0, 40, 300, i % 2 == 0),
                    sample_window("lower", 1, 360, 300, i % 2 == 1),
                ]),
            );
            let upd = primary
                .apply(Duration::from_millis(10 + i), obs.clone())
                .unwrap()
                .unwrap();
            tap(IntakeTapEvent {
                run_id,
                connection: 1,
                at_ms: 10 + i,
                observation: Some(obs),
                outcome: PrimaryIntakeOutcome::Updated(upd.after),
            });
            telemetry.record_evaluation(true);
            max_retained = max_retained.max(budget.retained_bytes());
        }
        let blast_elapsed = blast_start.elapsed();
        assert!(
            blast_elapsed < Duration::from_secs(2),
            "primary was slowed by stalled shadow: {blast_elapsed:?}"
        );
        assert!(
            max_retained <= 32 * 1024,
            "retained bytes exceeded 32 KiB cap: {max_retained}"
        );
        let (dropped_events, dropped_bytes) = budget.dropped();
        assert!(
            dropped_events > 0 && dropped_bytes > 0,
            "expected bounded queue drops while shadow stalled: events={dropped_events} bytes={dropped_bytes}"
        );

        // Unblock the sink right before shutdown so shadow drains and emits lagged + summary.
        drop(tap);
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        session.finish(Duration::from_secs(2)).await;
        assert_eq!(
            budget.retained_bytes(),
            0,
            "all queued byte reservations must be released on drain/drop"
        );

        let rows = out_buf.jsonl();
        assert!(
            rows.iter()
                .any(|r| r["type"] == "longcat-shadow-status" && r["state"] == "lagged"),
            "expected lagged status record: {rows:?}"
        );
        let summary = rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-summary")
            .expect("summary record");
        assert_eq!(summary["inconclusive"], json!(true));
        assert!(summary["dropped_events"].as_u64().unwrap() > 0);
        assert!(summary["dropped_bytes"].as_u64().unwrap() > 0);
        assert_eq!(summary["evaluations"], json!(250));
        assert_eq!(summary["holds"], json!(250));
        // Must have stopped comparing after lag (only the 4 pre-lag frames compared, NOT 254!).
        assert!(
            summary["compared_frames"].as_u64().unwrap() < 20,
            "shadow must stop claiming parity after loss: {summary}"
        );
    }

    #[tokio::test]
    async fn permanently_stalled_shadow_sink_does_not_hang_primary_shutdown() {
        let out_buf = SharedBuf::new();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let blocking = BlockingWriter {
            inner: out_buf,
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        };

        let source_id = SourceId::new(DesktopBackend::Umbriel, "longcat");
        let mut session = LiveObservationSession::start_inner(
            ShadowDirection::LegacyToWinstate,
            "umbriel",
            json!({}),
            Some(SinkTarget::Custom(Box::new(blocking))),
            None,
            16,
            64 * 1024,
            source_id.clone(),
        );
        let tap = session.take_legacy_tap().unwrap();
        let mut primary = Reducer::new(source_id);
        let run_id = session.run_id();
        for (pos, obs) in [
            (0, Observation::Epoch { epoch: 1 }),
            (
                1,
                frame_obs(1, 1, "workspaces", json!([sample_workspace()])),
            ),
            (2, frame_obs(1, 2, "outputs", json!([sample_output()]))),
            (
                3,
                frame_obs(
                    1,
                    3,
                    "windows",
                    json!([
                        sample_window("upper", 0, 40, 300, true),
                        sample_window("lower", 1, 360, 300, false),
                    ]),
                ),
            ),
        ] {
            let upd = primary
                .apply(Duration::from_millis(pos), obs.clone())
                .unwrap()
                .unwrap();
            let mut cap = (*upd.after).clone();
            if pos == 3 {
                cap.active_window = None; // trigger mismatch write to enter blocking sink
            }
            tap(IntakeTapEvent {
                run_id,
                connection: 1,
                at_ms: pos,
                observation: Some(obs),
                outcome: PrimaryIntakeOutcome::Updated(Arc::new(cap)),
            });
        }
        drop(tap);

        // Do NOT unblock gate! Verify `finish` respects bounded grace window.
        let shutdown_start = Instant::now();
        session.finish(Duration::from_millis(120)).await;
        let elapsed = shutdown_start.elapsed();
        assert!(
            elapsed < Duration::from_millis(600),
            "shutdown hung on stalled shadow sink: {elapsed:?}"
        );

        // Clean up the background OS thread so test process exits tidily.
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    #[tokio::test]
    async fn non_vacuity_perturbed_capture_emits_shadow_mismatch_with_exact_field() {
        let out_buf = SharedBuf::new();
        let source_id = SourceId::new(DesktopBackend::Umbriel, "longcat");
        let mut session = LiveObservationSession::start_inner(
            ShadowDirection::LegacyToWinstate,
            "umbriel",
            json!({}),
            Some(SinkTarget::Custom(Box::new(out_buf.clone()))),
            None,
            DEFAULT_ITEM_CAPACITY,
            DEFAULT_BYTE_CAPACITY,
            source_id.clone(),
        );
        let tap = session.take_legacy_tap().unwrap();
        let mut primary = Reducer::new(source_id);
        let run_id = session.run_id();

        let frames = [
            (0u64, Observation::Epoch { epoch: 1 }),
            (
                10,
                frame_obs(
                    1,
                    1,
                    "windows",
                    json!([
                        sample_window("upper", 0, 40, 300, true),
                        sample_window("lower", 1, 360, 300, false),
                    ]),
                ),
            ),
            (
                20,
                frame_obs(1, 2, "workspaces", json!([sample_workspace()])),
            ),
            (30, frame_obs(1, 3, "outputs", json!([sample_output()]))),
        ];
        for (i, (at_ms, obs)) in frames.into_iter().enumerate() {
            let upd = primary
                .apply(Duration::from_millis(at_ms), obs.clone())
                .unwrap()
                .unwrap();
            let cap = if i == 3 {
                // Perturb edge_eligibility on the ready capture!
                let mut mutated = (*upd.after).clone();
                for g in mutated.groups.values_mut() {
                    g.edge_eligibility = EdgeEligibility::InconsistentMembership;
                }
                Arc::new(mutated)
            } else {
                upd.after
            };
            tap(IntakeTapEvent {
                run_id,
                connection: 1,
                at_ms,
                observation: Some(obs),
                outcome: PrimaryIntakeOutcome::Updated(cap),
            });
        }
        drop(tap);
        session.finish(Duration::from_secs(2)).await;

        let rows = out_buf.jsonl();
        let mismatch = rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-mismatch")
            .expect("expected mismatch record");
        assert_eq!(mismatch["category"], json!("capture"));
        assert!(
            mismatch["mismatches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["field"].as_str().unwrap().ends_with(".edge_eligibility")),
            "expected edge_eligibility field mismatch: {mismatch}"
        );
        let summary = rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-summary")
            .expect("summary");
        assert_eq!(summary["mismatches"], json!(1));
        assert_eq!(summary["mismatches_by_category"]["capture"], json!(1));
        assert_eq!(summary["inconclusive"], json!(false));
        assert_eq!(summary["dropped_events"], json!(0));
    }

    #[tokio::test]
    async fn direction2_non_vacuity_perturbed_attach_capture_emits_mismatch() {
        let out_buf = SharedBuf::new();
        let source_id = SourceId::new(DesktopBackend::Umbriel, "longcat");
        let mut session = LiveObservationSession::start_inner(
            ShadowDirection::WinstateToLegacy,
            "winstate-umbriel",
            json!({}),
            Some(SinkTarget::Custom(Box::new(out_buf.clone()))),
            None,
            DEFAULT_ITEM_CAPACITY,
            DEFAULT_BYTE_CAPACITY,
            source_id.clone(),
        );
        let taps = session.take_winstate_taps().unwrap();
        let attach_tap = taps.attach_tap.unwrap();
        let shadow_tx = session.shadow_tx_test.take().unwrap();
        drop(taps.driver_tap);
        let emit_driver = |rec: RawTapRecord| {
            let bytes = approx_observation_bytes(rec.observation.as_ref());
            assert!(shadow_tx.try_push(ShadowInput::WinstateDriver(rec), bytes));
        };

        let mut ws_reducer = WinstateStockReducer::new(source_id);

        // Epoch(1) -> driver Ignored
        emit_driver(RawTapRecord {
            connection: 1,
            at_ms: 0,
            observation: Some(Observation::Epoch { epoch: 1 }),
            outcome: RawTapOutcome::Ignored,
        });

        let frames = [
            (
                2u64,
                10u64,
                frame_obs(
                    1,
                    1,
                    "windows",
                    json!([
                        sample_window("upper", 0, 40, 300, true),
                        sample_window("lower", 1, 360, 300, false),
                    ]),
                ),
            ),
            (
                3,
                20,
                frame_obs(1, 2, "workspaces", json!([sample_workspace()])),
            ),
            (4, 30, frame_obs(1, 3, "outputs", json!([sample_output()]))),
        ];

        for (seq_raw, at_ms, obs) in frames {
            let upd = ws_reducer
                .apply(Duration::from_millis(at_ms), obs.clone())
                .unwrap()
                .unwrap();
            let seq = CommitSeq(seq_raw);
            let pos = match &obs {
                Observation::Frame { position, .. } => Some(*position),
                _ => None,
            };
            // Deliberately perturb seq 4 (ready capture) on attach side!
            let cap = if seq_raw == 4 {
                let mut mutated = (*upd.after).clone();
                mutated.active_window = None;
                Arc::new(mutated)
            } else {
                upd.after
            };
            // Deliver attach BEFORE driver on seq 3 to also exercise out-of-order CommitSeq correlation!
            if seq_raw == 3 {
                attach_tap(AttachTapEvent::Commit {
                    seq,
                    outcome: AttachCommitOutcome::Updated {
                        capture: cap,
                        rejected: false,
                    },
                });
                emit_driver(RawTapRecord {
                    connection: 1,
                    at_ms,
                    observation: Some(obs),
                    outcome: RawTapOutcome::Observed {
                        seq,
                        native_position: pos,
                    },
                });
            } else {
                emit_driver(RawTapRecord {
                    connection: 1,
                    at_ms,
                    observation: Some(obs),
                    outcome: RawTapOutcome::Observed {
                        seq,
                        native_position: pos,
                    },
                });
                attach_tap(AttachTapEvent::Commit {
                    seq,
                    outcome: AttachCommitOutcome::Updated {
                        capture: cap,
                        rejected: false,
                    },
                });
            }
        }
        drop(shadow_tx);
        drop(attach_tap);
        session.finish(Duration::from_secs(2)).await;

        let rows = out_buf.jsonl();
        let mismatch = rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-mismatch")
            .expect("expected direction 2 mismatch");
        assert_eq!(mismatch["direction"], json!("winstate->umbriel"));
        assert!(
            mismatch["mismatches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["field"] == json!("active_window")),
            "expected active_window field mismatch: {mismatch}"
        );
        let summary = rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-summary")
            .expect("summary");
        assert_eq!(summary["mismatches"], json!(1));
        assert_eq!(summary["inconclusive"], json!(false));
    }

    #[tokio::test]
    async fn stalled_trace_sink_bounds_bytes_emits_missing_range_and_marks_end_incomplete() {
        let out_buf = SharedBuf::new();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let blocking = BlockingWriter {
            inner: out_buf.clone(),
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        };

        let source_id = SourceId::new(DesktopBackend::Umbriel, "longcat");
        let mut session = LiveObservationSession::start_inner(
            ShadowDirection::LegacyToWinstate,
            "umbriel",
            json!({
                "focus_sizing": "StickyColumns",
                "ignore_floating": true,
                "ignore_workspace_switch": false,
            }),
            None,
            Some(SinkTarget::Custom(Box::new(blocking))),
            8,
            16 * 1024,
            source_id,
        );
        let trace_budget = session.trace_budget.clone().unwrap();
        let tap = session.take_legacy_tap().unwrap();
        let run_id = session.run_id();

        // Wait until trace thread enters BlockingWriter::write on the Header record!
        {
            let (lock, cv) = &*entered;
            let mut e = lock.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !*e {
                let (guard, res) = cv
                    .wait_timeout(e, deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                e = guard;
                assert!(!res.timed_out(), "trace thread never entered blocking sink");
            }
        }

        let mut max_retained = 0usize;
        for i in 0..220u64 {
            let obs = frame_obs(
                1,
                i + 1,
                "windows",
                json!([sample_window("upper", 0, 40, 300, true)]),
            );
            tap(IntakeTapEvent {
                run_id,
                connection: 1,
                at_ms: i,
                observation: Some(obs),
                outcome: PrimaryIntakeOutcome::Ignored,
            });
            max_retained = max_retained.max(trace_budget.retained_bytes());
        }
        assert!(
            max_retained <= 16 * 1024,
            "trace byte cap exceeded: {max_retained}"
        );
        assert!(trace_budget.dropped().0 > 0);

        drop(tap);
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        session.finish(Duration::from_secs(2)).await;
        assert_eq!(trace_budget.retained_bytes(), 0);

        let rows = out_buf.jsonl();
        assert_eq!(rows.first().unwrap()["type"], json!("header"));
        assert!(rows.iter().any(|r| r["type"] == json!("missing_range")));
        let end = rows.last().unwrap();
        assert_eq!(end["type"], json!("end"));
        assert_eq!(end["complete"], json!(false));
        assert!(end["dropped_events"].as_u64().unwrap() > 0);
    }

    #[test]
    fn approx_capture_bytes_scales_with_entities() {
        let scope = Scope {
            source: SourceId::new(DesktopBackend::Umbriel, "longcat"),
            epoch: Epoch(1),
        };
        let mut cap = DesktopCapture::empty(scope.clone(), Capabilities::READ_ONLY);
        let base = approx_capture_bytes(&cap);
        let ws = WorkspaceKey {
            scope: scope.clone(),
            native: NativeId::Text("ws".into()),
        };
        let out = OutputKey {
            scope: scope.clone(),
            name: "OUT".into(),
        };
        let grp = GroupKey {
            workspace: ws.clone(),
            position: NativeId::Number(0),
        };
        cap.workspaces.insert(
            ws.clone(),
            WorkspaceView {
                key: ws.clone(),
                name: None,
                output: None,
                active: true,
                focused: true,
                layout: None,
                geometry: None,
                grouping: zk_desktop::Evidence::Unavailable,
            },
        );
        cap.outputs.insert(
            out.clone(),
            OutputView {
                key: out.clone(),
                enabled: Some(true),
                powered: Some(true),
                position: Some(Point { x: 0., y: 0. }),
                logical_size: Some(Size {
                    width: 100.,
                    height: 100.,
                }),
                usable_area: Some(Rect {
                    origin: Point { x: 0., y: 0. },
                    size: Size {
                        width: 100.,
                        height: 100.,
                    },
                }),
                scale: Some(1.),
                transform: None,
            },
        );
        cap.windows.insert(
            WindowKey {
                scope: scope.clone(),
                native: NativeId::Text("w1".into()),
            },
            WindowView {
                key: WindowKey {
                    scope,
                    native: NativeId::Text("w1".into()),
                },
                workspace: Some(ws),
                group: Some(grp.clone()),
                placement: Placement::Tiled,
                output: Some(out),
                presentation: Presentation::default(),
                title: None,
                app_id: None,
                pid: None,
                active: true,
                geometry: zk_desktop::Geometry::default(),
            },
        );
        cap.groups.insert(
            grp.clone(),
            GroupView {
                key: grp,
                members: vec![],
                secondary_axis: Some(Axis::Vertical),
                membership: zk_desktop::Evidence::Reported,
                bounds: None,
                geometry_evidence: zk_desktop::Evidence::Inferred,
                edge_eligibility: EdgeEligibility::Eligible,
            },
        );
        assert!(approx_capture_bytes(&cap) > base);
    }
}
