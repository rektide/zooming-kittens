//! Synchronous decision-level differential runner comparing legacy
//! `zk_umbriel::Reducer` against Winstate M3 `zk_umbriel::WinstateStockReducer`
//! through two independent [`super::feedback::Control`] arms.
//!
//! Zero sockets, zero tasks, zero Tokio runtime required.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use zk_desktop::{Backend, DesktopCapture, SourceId};
use zk_longcat::{
    CommandOutcome,
    feedback::{CommandKey, FeedbackAttempt, FeedbackDecision, Preference, WaitReason},
};
use zk_umbriel::diff::{
    CaptureMismatch, DualReader, TraceCommandOutcome, TraceStep, parse_trace_line,
};

use super::{bridge, feedback::Control, native::Request};
use crate::config::LongcatConfig;

/// Configuration for a synchronous differential replay run.
#[derive(Debug, Clone)]
pub struct DiffOptions {
    pub config: LongcatConfig,
    pub convergence_timeout_ms: u64,
    pub dry_run: bool,
    pub simulate_handled: bool,
    pub fail_fast: bool,
    pub verbose: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            config: LongcatConfig::default(),
            convergence_timeout_ms: 1500,
            dry_run: false,
            simulate_handled: false,
            fail_fast: false,
            verbose: false,
        }
    }
}

/// Summary of one compiled stock edge intent (origin/basis-free for cross-arm parity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledEdgeSummary {
    pub group: String,
    pub boundary: usize,
    pub target: String,
    pub following: String,
    pub axis: String,
    pub travel: f64,
    pub fraction: f64,
}

/// Outcome of calling `Control::prepare` when a arm emits `FeedbackDecision::Drive`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum IntentOutcome {
    Compiled(CompiledEdgeSummary),
    Refused { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionMismatch {
    pub field: String,
    pub legacy: String,
    pub winstate: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentMismatch {
    pub field: String,
    pub legacy: String,
    pub winstate: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreferenceMismatch {
    pub field: String,
    pub legacy: String,
    pub winstate: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionMismatch {
    pub field: String,
    pub legacy: String,
    pub winstate: String,
}

/// Structured mismatch emitted at any layer of the differential comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "category", rename_all = "snake_case")]
pub enum DiffMismatch {
    Capture {
        step_index: usize,
        at_ms: u64,
        detail: CaptureMismatch,
    },
    Decision {
        step_index: usize,
        at_ms: u64,
        detail: DecisionMismatch,
    },
    Intent {
        step_index: usize,
        at_ms: u64,
        detail: IntentMismatch,
    },
    Preference {
        step_index: usize,
        at_ms: u64,
        detail: PreferenceMismatch,
    },
    Completion {
        step_index: usize,
        at_ms: u64,
        detail: CompletionMismatch,
    },
}

/// Per-step diagnostic record (emitted in `--verbose` mode as JSONL).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffStepRecord {
    pub step_index: usize,
    pub at_ms: u64,
    pub step_type: &'static str,
    pub legacy_ready: bool,
    pub winstate_ready: bool,
    pub decision: FeedbackDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentOutcome>,
    pub preference_generation: u64,
    pub completed_attempts: Vec<FeedbackAttempt>,
    pub mismatches: Vec<DiffMismatch>,
}

/// Final compact summary report emitted by `zk longcat diff`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffReport {
    pub steps_processed: usize,
    pub ready_steps: usize,
    pub matched_decisions: usize,
    pub matched_intents: usize,
    pub completed_attempts: usize,
    pub preference_generation: u64,
    pub preferences: Vec<Preference>,
    pub mismatches: Vec<DiffMismatch>,
    pub stopped_early: bool,
    #[serde(default)]
    pub inconclusive: bool,
    #[serde(default)]
    pub missing_ranges: usize,
    #[serde(default)]
    pub has_header: bool,
    #[serde(default)]
    pub has_end: bool,
}

impl DiffReport {
    pub fn mismatch_count(&self) -> usize {
        self.mismatches.len()
    }
}

/// Normalizes adapter-local observation version numbers out of a
/// [`FeedbackDecision`] so two independent adapters observing the exact same
/// frames can be compared strictly on semantic decision content.
pub fn normalize_decision(decision: &FeedbackDecision) -> FeedbackDecision {
    match decision {
        FeedbackDecision::Drive(goal) => {
            let mut normalized = (**goal).clone();
            normalized.basis_version = 0;
            FeedbackDecision::Drive(Box::new(normalized))
        }
        other => other.clone(),
    }
}

/// Normalizes adapter-local observation version numbers out of a completed
/// [`FeedbackAttempt`] while retaining goal inputs, targets, commands,
/// achieved sizes, blocked edges, and end reasons intact.
pub fn normalize_attempt(attempt: &FeedbackAttempt) -> FeedbackAttempt {
    let mut normalized = attempt.clone();
    normalized.goal.basis_version = 0;
    for cmd in &mut normalized.commands {
        cmd.intent.basis_version = 0;
        if let Some(resp) = &mut cmd.response {
            resp.observed_version = 0;
        }
    }
    if let Some(result) = &mut normalized.result {
        for blocked in &mut result.blocked_edges {
            blocked.observed_version = 0;
        }
    }
    normalized
}

/// Compares two [`FeedbackDecision`] values (ignoring adapter-local `basis_version`).
pub fn compare_decisions(
    legacy: &FeedbackDecision,
    winstate: &FeedbackDecision,
) -> Vec<DecisionMismatch> {
    let l = normalize_decision(legacy);
    let w = normalize_decision(winstate);
    if l == w {
        return Vec::new();
    }
    match (&l, &w) {
        (FeedbackDecision::Drive(lg), FeedbackDecision::Drive(wg)) => {
            let mut out = Vec::new();
            if lg.id != wg.id {
                out.push(DecisionMismatch {
                    field: "drive.id".into(),
                    legacy: format!("{}", lg.id),
                    winstate: format!("{}", wg.id),
                });
            }
            if lg.inputs != wg.inputs {
                out.push(DecisionMismatch {
                    field: "drive.inputs".into(),
                    legacy: format!("{:?}", lg.inputs),
                    winstate: format!("{:?}", wg.inputs),
                });
            }
            if lg.targets != wg.targets {
                out.push(DecisionMismatch {
                    field: "drive.targets".into(),
                    legacy: format!("{:?}", lg.targets),
                    winstate: format!("{:?}", wg.targets),
                });
            }
            if lg.preference_generation != wg.preference_generation {
                out.push(DecisionMismatch {
                    field: "drive.preference_generation".into(),
                    legacy: format!("{}", lg.preference_generation),
                    winstate: format!("{}", wg.preference_generation),
                });
            }
            if lg.deadline_ms != wg.deadline_ms
                || lg.geometry_tolerance != wg.geometry_tolerance
                || lg.submission_limit != wg.submission_limit
            {
                out.push(DecisionMismatch {
                    field: "drive.budget".into(),
                    legacy: format!(
                        "deadline={} tol={} limit={}",
                        lg.deadline_ms, lg.geometry_tolerance, lg.submission_limit
                    ),
                    winstate: format!(
                        "deadline={} tol={} limit={}",
                        wg.deadline_ms, wg.geometry_tolerance, wg.submission_limit
                    ),
                });
            }
            if out.is_empty() {
                out.push(DecisionMismatch {
                    field: "drive".into(),
                    legacy: format!("{l:?}"),
                    winstate: format!("{w:?}"),
                });
            }
            out
        }
        _ => vec![DecisionMismatch {
            field: "decision".into(),
            legacy: format!("{l:?}"),
            winstate: format!("{w:?}"),
        }],
    }
}

/// Compares compiled edge intents (or refusal outcomes) across both arms.
pub fn compare_intents(
    legacy: Option<&IntentOutcome>,
    winstate: Option<&IntentOutcome>,
) -> Vec<IntentMismatch> {
    if legacy == winstate {
        return Vec::new();
    }
    match (legacy, winstate) {
        (Some(IntentOutcome::Compiled(l)), Some(IntentOutcome::Compiled(w))) => {
            let mut out = Vec::new();
            if l.group != w.group {
                out.push(IntentMismatch {
                    field: "intent.group".into(),
                    legacy: l.group.clone(),
                    winstate: w.group.clone(),
                });
            }
            if l.boundary != w.boundary {
                out.push(IntentMismatch {
                    field: "intent.boundary".into(),
                    legacy: l.boundary.to_string(),
                    winstate: w.boundary.to_string(),
                });
            }
            if l.target != w.target {
                out.push(IntentMismatch {
                    field: "intent.target".into(),
                    legacy: l.target.clone(),
                    winstate: w.target.clone(),
                });
            }
            if l.following != w.following {
                out.push(IntentMismatch {
                    field: "intent.following".into(),
                    legacy: l.following.clone(),
                    winstate: w.following.clone(),
                });
            }
            if l.axis != w.axis {
                out.push(IntentMismatch {
                    field: "intent.axis".into(),
                    legacy: l.axis.clone(),
                    winstate: w.axis.clone(),
                });
            }
            if (l.travel - w.travel).abs() > 1e-9 || l.travel.is_nan() != w.travel.is_nan() {
                out.push(IntentMismatch {
                    field: "intent.travel".into(),
                    legacy: format!("{:?}", l.travel),
                    winstate: format!("{:?}", w.travel),
                });
            }
            if (l.fraction - w.fraction).abs() > 1e-9 || l.fraction.is_nan() != w.fraction.is_nan()
            {
                out.push(IntentMismatch {
                    field: "intent.fraction".into(),
                    legacy: format!("{:?}", l.fraction),
                    winstate: format!("{:?}", w.fraction),
                });
            }
            if out.is_empty() {
                out.push(IntentMismatch {
                    field: "intent".into(),
                    legacy: format!("{l:?}"),
                    winstate: format!("{w:?}"),
                });
            }
            out
        }
        _ => vec![IntentMismatch {
            field: "intent".into(),
            legacy: format!("{legacy:?}"),
            winstate: format!("{winstate:?}"),
        }],
    }
}

/// Compares learned preference state (`preferences` and `preference_generation`)
/// across both arms.
pub fn compare_preferences(
    legacy_prefs: &[Preference],
    legacy_gen: u64,
    winstate_prefs: &[Preference],
    winstate_gen: u64,
) -> Vec<PreferenceMismatch> {
    let mut out = Vec::new();
    if legacy_gen != winstate_gen {
        out.push(PreferenceMismatch {
            field: "preference_generation".into(),
            legacy: legacy_gen.to_string(),
            winstate: winstate_gen.to_string(),
        });
    }
    if legacy_prefs != winstate_prefs {
        if legacy_prefs.len() != winstate_prefs.len() {
            out.push(PreferenceMismatch {
                field: "preferences.len".into(),
                legacy: format!("{legacy_prefs:?}"),
                winstate: format!("{winstate_prefs:?}"),
            });
        } else {
            for (i, (l, w)) in legacy_prefs.iter().zip(winstate_prefs).enumerate() {
                if l != w {
                    out.push(PreferenceMismatch {
                        field: format!("preferences[{i}]"),
                        legacy: format!("{l:?}"),
                        winstate: format!("{w:?}"),
                    });
                }
            }
        }
    }
    out
}

/// Compares completed attempt summaries (achieved sizes, end reasons, commands,
/// blocked edges) across both arms.
pub fn compare_completions(
    legacy: &[FeedbackAttempt],
    winstate: &[FeedbackAttempt],
) -> Vec<CompletionMismatch> {
    let norm_l: Vec<_> = legacy.iter().map(normalize_attempt).collect();
    let norm_w: Vec<_> = winstate.iter().map(normalize_attempt).collect();
    if norm_l == norm_w {
        return Vec::new();
    }
    if norm_l.len() != norm_w.len() {
        return vec![CompletionMismatch {
            field: "completed.len".into(),
            legacy: format!("{norm_l:?}"),
            winstate: format!("{norm_w:?}"),
        }];
    }
    let mut out = Vec::new();
    for (i, (l, w)) in norm_l.iter().zip(&norm_w).enumerate() {
        if l != w {
            out.push(CompletionMismatch {
                field: format!("completed[{i}]"),
                legacy: format!("{l:?}"),
                winstate: format!("{w:?}"),
            });
        }
    }
    out
}

fn map_trace_outcome(outcome: &TraceCommandOutcome) -> CommandOutcome {
    match outcome {
        TraceCommandOutcome::Handled => CommandOutcome::Handled,
        TraceCommandOutcome::Superseded => CommandOutcome::Superseded,
        TraceCommandOutcome::Unsent => CommandOutcome::Unsent,
        TraceCommandOutcome::Rejected { message } => CommandOutcome::Rejected {
            message: message.clone(),
        },
        TraceCommandOutcome::PossiblySent { message } => CommandOutcome::PossiblySent {
            message: message.clone(),
        },
    }
}

fn drain_completions(
    control: &mut Control,
    at_ms: u64,
) -> io::Result<(Vec<FeedbackAttempt>, FeedbackDecision)> {
    let mut completed = Vec::new();
    loop {
        if let Some(attempt) = control.feedback.take_completed() {
            completed.push(attempt);
        }
        let decision = control
            .feedback
            .reconsider(at_ms)
            .map_err(io::Error::other)?;
        if !matches!(
            decision,
            FeedbackDecision::Wait {
                reason: WaitReason::Completion,
                ..
            }
        ) {
            return Ok((completed, decision));
        }
    }
}

fn prepare_intent(
    control: &mut Control,
    capture: &DesktopCapture,
    decision: &FeedbackDecision,
    at_ms: u64,
) -> io::Result<Option<(Option<CommandKey>, IntentOutcome)>> {
    let FeedbackDecision::Drive(goal) = decision else {
        return Ok(None);
    };
    if !control.usable(capture) || control.feedback.completed().is_some() {
        return Ok(None);
    }
    if let Some(Request::Edge(edge)) = control.prepare(capture, goal, at_ms)? {
        let pending = control
            .feedback
            .current()
            .and_then(|a| a.pending())
            .expect("admitted stock command");
        let key = pending.key;
        let summary = CompiledEdgeSummary {
            group: format!(
                "{}/{}",
                bridge::native_id(&edge.request.group.workspace.native),
                bridge::native_id(&edge.request.group.position)
            ),
            boundary: pending.intent.boundary,
            target: bridge::native_id(&edge.request.target.native),
            following: bridge::native_id(&edge.request.following.native),
            axis: format!("{:?}", edge.request.axis),
            travel: edge.travel,
            fraction: edge.request.fraction,
        };
        Ok(Some((Some(key), IntentOutcome::Compiled(summary))))
    } else {
        let reason = control
            .feedback
            .current()
            .and_then(|a| a.stopping.as_ref())
            .map(|end| format!("{end:?}"))
            .or_else(|| {
                control
                    .feedback
                    .completed()
                    .and_then(|a| a.result.as_ref())
                    .map(|r| format!("{:?}", r.end))
            })
            .unwrap_or_else(|| "no_edge_selected".into());
        Ok(Some((None, IntentOutcome::Refused { reason })))
    }
}

fn step_type_label(step: &TraceStep) -> &'static str {
    match step {
        TraceStep::Epoch { .. } => "epoch",
        TraceStep::Frame { .. } => "frame",
        TraceStep::Gap { .. } => "gap",
        TraceStep::Tick { .. } => "tick",
        TraceStep::CommandReceipt { .. } => "command_receipt",
        TraceStep::Header { .. } => "header",
        TraceStep::MissingRange { .. } => "missing_range",
        TraceStep::End { .. } => "end",
    }
}

/// Dual-arm differential engine wrapping [`DualReader`] + two independent
/// [`Control`] instances.
pub struct DiffRunner {
    options: DiffOptions,
    reader: DualReader,
    legacy_control: Control,
    winstate_control: Control,
    pending_legacy: Option<CommandKey>,
    pending_winstate: Option<CommandKey>,
    current_epoch: u64,
    steps_processed: usize,
    ready_steps: usize,
    matched_decisions: usize,
    matched_intents: usize,
    completed_attempts: usize,
    mismatches: Vec<DiffMismatch>,
    stopped_early: bool,
    has_header: bool,
    has_end: bool,
    end_complete: Option<bool>,
    end_dropped_events: u64,
    missing_ranges: usize,
    parity_suspended: bool,
}

impl DiffRunner {
    pub fn new(options: DiffOptions) -> io::Result<Self> {
        let legacy_control = Control::new(&options.config, options.convergence_timeout_ms)?;
        let winstate_control = Control::new(&options.config, options.convergence_timeout_ms)?;
        let reader = DualReader::new(SourceId::new(Backend::Umbriel, "longcat-diff"));
        Ok(Self {
            options,
            reader,
            legacy_control,
            winstate_control,
            pending_legacy: None,
            pending_winstate: None,
            current_epoch: 1,
            steps_processed: 0,
            ready_steps: 0,
            matched_decisions: 0,
            matched_intents: 0,
            completed_attempts: 0,
            mismatches: Vec::new(),
            stopped_early: false,
            has_header: false,
            has_end: false,
            end_complete: None,
            end_dropped_events: 0,
            missing_ranges: 0,
            parity_suspended: false,
        })
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn reader(&self) -> &DualReader {
        &self.reader
    }

    pub fn step(&mut self, step: &TraceStep) -> io::Result<DiffStepRecord> {
        let step_index = self.steps_processed;
        self.steps_processed += 1;
        let at_ms = step.at_ms();
        let mut step_mismatches = Vec::new();

        match step {
            TraceStep::Header { .. } => {
                self.has_header = true;
                return Ok(self.non_parity_record(step_index, at_ms, step));
            }
            TraceStep::MissingRange { .. } => {
                self.missing_ranges += 1;
                // Stop claiming capture/decision parity across a missing range.
                self.parity_suspended = true;
                return Ok(self.non_parity_record(step_index, at_ms, step));
            }
            TraceStep::End {
                complete,
                dropped_events,
                ..
            } => {
                self.has_end = true;
                self.end_complete = Some(*complete);
                self.end_dropped_events = self.end_dropped_events.saturating_add(*dropped_events);
                return Ok(self.non_parity_record(step_index, at_ms, step));
            }
            _ if self.parity_suspended => {
                // Never claim parity across or after an unrecovered missing range.
                return Ok(self.non_parity_record(step_index, at_ms, step));
            }
            TraceStep::Epoch { epoch, .. } => {
                self.current_epoch = *epoch;
                let obs = step
                    .to_observation(self.current_epoch)
                    .map_err(bridge::invalid)?
                    .expect("epoch observation");
                let dual = self
                    .reader
                    .apply_with_connection(Duration::from_millis(at_ms), step.connection(), obs)
                    .map_err(io::Error::other)?;
                for m in dual.mismatches {
                    step_mismatches.push(DiffMismatch::Capture {
                        step_index,
                        at_ms,
                        detail: m,
                    });
                }
                if let Some(upd) = &dual.legacy_update {
                    self.legacy_control.update(upd, at_ms)?;
                } else {
                    self.legacy_control.install(&dual.legacy_capture, at_ms)?;
                }
                if let Some(upd) = &dual.winstate_update {
                    self.winstate_control.update(upd, at_ms)?;
                } else {
                    self.winstate_control
                        .install(&dual.winstate_capture, at_ms)?;
                }
            }
            TraceStep::Frame { .. } | TraceStep::Gap { .. } => {
                let obs = step
                    .to_observation(self.current_epoch)
                    .map_err(bridge::invalid)?
                    .expect("frame/gap observation");
                let dual = self
                    .reader
                    .apply_with_connection(Duration::from_millis(at_ms), step.connection(), obs)
                    .map_err(io::Error::other)?;
                for m in dual.mismatches {
                    step_mismatches.push(DiffMismatch::Capture {
                        step_index,
                        at_ms,
                        detail: m,
                    });
                }
                if let Some(upd) = &dual.legacy_update {
                    self.legacy_control.update(upd, at_ms)?;
                } else {
                    self.legacy_control.install(&dual.legacy_capture, at_ms)?;
                }
                if let Some(upd) = &dual.winstate_update {
                    self.winstate_control.update(upd, at_ms)?;
                } else {
                    self.winstate_control
                        .install(&dual.winstate_capture, at_ms)?;
                }
            }
            TraceStep::Tick { .. } => {
                let l_cap = self.reader.legacy_capture();
                let w_cap = self.reader.winstate_capture();
                self.legacy_control.install(&l_cap, at_ms)?;
                self.winstate_control.install(&w_cap, at_ms)?;
                let l_refresh = self.legacy_control.timer(&l_cap, at_ms, false)?;
                let w_refresh = self.winstate_control.timer(&w_cap, at_ms, false)?;
                if l_refresh != w_refresh {
                    step_mismatches.push(DiffMismatch::Decision {
                        step_index,
                        at_ms,
                        detail: DecisionMismatch {
                            field: "timer.refresh_windows".into(),
                            legacy: format!("{l_refresh:?}"),
                            winstate: format!("{w_refresh:?}"),
                        },
                    });
                }
            }
            TraceStep::CommandReceipt { outcome, .. } => {
                let mapped = map_trace_outcome(outcome);
                match (self.pending_legacy.take(), self.pending_winstate.take()) {
                    (Some(lk), Some(wk)) => {
                        if lk != wk {
                            step_mismatches.push(DiffMismatch::Intent {
                                step_index,
                                at_ms,
                                detail: IntentMismatch {
                                    field: "receipt.command_key".into(),
                                    legacy: format!("{lk:?}"),
                                    winstate: format!("{wk:?}"),
                                },
                            });
                        }
                        self.legacy_control.receipt(lk, mapped.clone())?;
                        self.winstate_control.receipt(wk, mapped)?;
                    }
                    (None, None) => {
                        return Err(bridge::invalid(format!(
                            "step {step_index} (at_ms={at_ms}): command_receipt arrived with no pending command on either arm"
                        )));
                    }
                    (l, w) => {
                        step_mismatches.push(DiffMismatch::Intent {
                            step_index,
                            at_ms,
                            detail: IntentMismatch {
                                field: "receipt.pending_presence".into(),
                                legacy: format!("{l:?}"),
                                winstate: format!("{w:?}"),
                            },
                        });
                        if let Some(lk) = l {
                            self.legacy_control.receipt(lk, mapped.clone())?;
                        }
                        if let Some(wk) = w {
                            self.winstate_control.receipt(wk, mapped)?;
                        }
                    }
                }
                let l_cap = self.reader.legacy_capture();
                let w_cap = self.reader.winstate_capture();
                self.legacy_control.install(&l_cap, at_ms)?;
                self.winstate_control.install(&w_cap, at_ms)?;
            }
        }

        // Reconsider and drain completed attempts on both arms.
        let (mut l_completed, mut l_decision) =
            drain_completions(&mut self.legacy_control, at_ms)?;
        let (mut w_completed, mut w_decision) =
            drain_completions(&mut self.winstate_control, at_ms)?;

        // Compare decisions.
        let decision_diffs = compare_decisions(&l_decision, &w_decision);
        if decision_diffs.is_empty() {
            self.matched_decisions += 1;
        } else {
            for d in decision_diffs {
                step_mismatches.push(DiffMismatch::Decision {
                    step_index,
                    at_ms,
                    detail: d,
                });
            }
        }

        // Compare completions from intake / receipt / timer.
        for c in compare_completions(&l_completed, &w_completed) {
            step_mismatches.push(DiffMismatch::Completion {
                step_index,
                at_ms,
                detail: c,
            });
        }

        // Compile edge intent when driving (unless dry-run or already pending).
        let l_cap = self.reader.legacy_capture();
        let w_cap = self.reader.winstate_capture();
        let mut step_intent: Option<IntentOutcome> = None;

        if !self.options.dry_run {
            let l_prepared = if self.pending_legacy.is_none() {
                prepare_intent(&mut self.legacy_control, &l_cap, &l_decision, at_ms)?
            } else {
                None
            };
            let w_prepared = if self.pending_winstate.is_none() {
                prepare_intent(&mut self.winstate_control, &w_cap, &w_decision, at_ms)?
            } else {
                None
            };

            if l_prepared.is_some() || w_prepared.is_some() {
                let l_out = l_prepared.as_ref().map(|(_, out)| out);
                let w_out = w_prepared.as_ref().map(|(_, out)| out);
                let intent_diffs = compare_intents(l_out, w_out);
                if intent_diffs.is_empty() {
                    self.matched_intents += 1;
                } else {
                    for d in intent_diffs {
                        step_mismatches.push(DiffMismatch::Intent {
                            step_index,
                            at_ms,
                            detail: d,
                        });
                    }
                }
                step_intent = l_out.cloned().or_else(|| w_out.cloned());

                let l_key = l_prepared.and_then(|(k, _)| k);
                let w_key = w_prepared.and_then(|(k, _)| k);

                if self.options.simulate_handled {
                    if let Some(lk) = l_key {
                        self.legacy_control.receipt(lk, CommandOutcome::Handled)?;
                    }
                    if let Some(wk) = w_key {
                        self.winstate_control
                            .receipt(wk, CommandOutcome::Handled)?;
                    }
                } else {
                    if let Some(lk) = l_key {
                        self.pending_legacy = Some(lk);
                    }
                    if let Some(wk) = w_key {
                        self.pending_winstate = Some(wk);
                    }
                }

                // Drain any completions produced by prepare refusal or simulated receipt.
                let (l_more, l_next_dec) = drain_completions(&mut self.legacy_control, at_ms)?;
                let (w_more, w_next_dec) = drain_completions(&mut self.winstate_control, at_ms)?;
                for c in compare_completions(&l_more, &w_more) {
                    step_mismatches.push(DiffMismatch::Completion {
                        step_index,
                        at_ms,
                        detail: c,
                    });
                }
                if self.options.simulate_handled || !l_more.is_empty() || !w_more.is_empty() {
                    for d in compare_decisions(&l_next_dec, &w_next_dec) {
                        step_mismatches.push(DiffMismatch::Decision {
                            step_index,
                            at_ms,
                            detail: d,
                        });
                    }
                    l_decision = l_next_dec;
                    w_decision = w_next_dec;
                }
                l_completed.extend(l_more);
                w_completed.extend(w_more);
            }
        }

        // Compare preference snapshots & generation on every step.
        for p in compare_preferences(
            self.legacy_control.feedback.preferences(),
            self.legacy_control.feedback.preference_generation(),
            self.winstate_control.feedback.preferences(),
            self.winstate_control.feedback.preference_generation(),
        ) {
            step_mismatches.push(DiffMismatch::Preference {
                step_index,
                at_ms,
                detail: p,
            });
        }

        let legacy_ready = l_cap.is_ready();
        let winstate_ready = w_cap.is_ready();
        if legacy_ready && winstate_ready {
            self.ready_steps += 1;
        }
        self.completed_attempts += l_completed.len().max(w_completed.len());
        self.mismatches.extend(step_mismatches.clone());

        let _ = w_decision; // compared above
        Ok(DiffStepRecord {
            step_index,
            at_ms,
            step_type: step_type_label(step),
            legacy_ready,
            winstate_ready,
            decision: normalize_decision(&l_decision),
            intent: step_intent,
            preference_generation: self.legacy_control.feedback.preference_generation(),
            completed_attempts: l_completed.iter().map(normalize_attempt).collect(),
            mismatches: step_mismatches,
        })
    }

    /// Replays a slice of [`TraceStep`]s, optionally invoking `on_step` after
    /// each step and halting immediately on the first mismatch if `fail_fast`
    /// is enabled.
    pub fn run_steps(
        &mut self,
        steps: &[TraceStep],
        mut on_step: impl FnMut(&DiffStepRecord) -> io::Result<()>,
    ) -> io::Result<DiffReport> {
        for step in steps {
            let record = self.step(step)?;
            let had_mismatch = !record.mismatches.is_empty();
            on_step(&record)?;
            if had_mismatch && self.options.fail_fast {
                self.stopped_early = true;
                break;
            }
        }
        Ok(self.report())
    }

    fn non_parity_record(
        &self,
        step_index: usize,
        at_ms: u64,
        step: &TraceStep,
    ) -> DiffStepRecord {
        DiffStepRecord {
            step_index,
            at_ms,
            step_type: step_type_label(step),
            legacy_ready: false,
            winstate_ready: false,
            decision: FeedbackDecision::Wait {
                phase: zk_longcat::feedback::FeedbackPhase::Unavailable,
                reason: WaitReason::NoEligibleGroup,
            },
            intent: None,
            preference_generation: self.legacy_control.feedback.preference_generation(),
            completed_attempts: Vec::new(),
            mismatches: Vec::new(),
        }
    }

    /// Returns the cumulative [`DiffReport`] for all steps processed so far.
    pub fn report(&self) -> DiffReport {
        let inconclusive = self.missing_ranges > 0
            || (self.has_header && !self.has_end)
            || self.end_complete == Some(false)
            || self.end_dropped_events > 0;
        DiffReport {
            steps_processed: self.steps_processed,
            ready_steps: self.ready_steps,
            matched_decisions: self.matched_decisions,
            matched_intents: self.matched_intents,
            completed_attempts: self.completed_attempts,
            preference_generation: self.legacy_control.feedback.preference_generation(),
            preferences: self.legacy_control.feedback.preferences().to_vec(),
            mismatches: self.mismatches.clone(),
            stopped_early: self.stopped_early,
            inconclusive,
            missing_ranges: self.missing_ranges,
            has_header: self.has_header,
            has_end: self.has_end,
        }
    }

    /// Inspect current group eligibility summary on the legacy arm (useful in tests).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn legacy_group_eligibility(&self, workspace: &str) -> Option<zk_desktop::EdgeEligibility> {
        self.reader
            .legacy_capture()
            .groups
            .values()
            .find(|g| g.key.workspace.native == zk_desktop::NativeId::Text(workspace.into()))
            .map(|g| g.edge_eligibility)
    }

    /// Inspect current group eligibility summary on the Winstate arm (useful in tests).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn winstate_group_eligibility(&self, workspace: &str) -> Option<zk_desktop::EdgeEligibility> {
        self.reader
            .winstate_capture()
            .groups
            .values()
            .find(|g| g.key.workspace.native == zk_desktop::NativeId::Text(workspace.into()))
            .map(|g| g.edge_eligibility)
    }
}

/// Parses a JSONL trace stream into [`TraceStep`]s.
///
/// Supports both typed [`TraceStep`] JSONL and bare Umbriel wire event lines.
/// If a trace begins with bare event lines and has no leading `Epoch` step,
/// synthesizes `Epoch { at_ms: 0, epoch: 1 }` so both readers start on Epoch 1.
pub fn parse_trace_reader(reader: impl BufRead) -> io::Result<Vec<TraceStep>> {
    let mut steps = Vec::new();
    let mut next_position = 1u64;
    let mut last_at_ms = 0u64;
    let mut saw_any = false;
    let mut saw_event_step = false;

    for (line_no, line) in reader.lines().enumerate() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let step = parse_trace_line(trimmed, last_at_ms, &mut next_position).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("trace line {}: {e}", line_no + 1),
            )
        })?;
        saw_any = true;
        let is_meta = matches!(
            step,
            TraceStep::Header { .. } | TraceStep::MissingRange { .. } | TraceStep::End { .. }
        );
        if !is_meta && !saw_event_step {
            saw_event_step = true;
            if !matches!(step, TraceStep::Epoch { .. }) {
                steps.push(TraceStep::Epoch {
                    at_ms: step.at_ms(),
                    epoch: 1,
                    connection: step.connection(),
                });
            }
        }
        last_at_ms = step.at_ms();
        steps.push(step);
    }

    if !saw_any {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trace input is empty",
        ));
    }
    Ok(steps)
}

/// Replays a parsed trace and writes JSONL/JSON output to `out`.
/// Returns `Err` when any mismatch is found so CLI callers exit non-zero.
pub fn run_trace_to_writer(
    steps: &[TraceStep],
    options: DiffOptions,
    mut out: impl Write,
) -> io::Result<DiffReport> {
    let verbose = options.verbose;
    let mut runner = DiffRunner::new(options)?;
    let report = runner.run_steps(steps, |record| {
        if verbose {
            serde_json::to_writer(&mut out, record).map_err(io::Error::other)?;
            out.write_all(b"\n")?;
        }
        Ok(())
    })?;
    finish_diff_output(&report, &mut out)?;
    Ok(report)
}

/// Writes the compact summary JSON (including any mismatches) and converts a
/// non-zero mismatch count or inconclusive trace into an `io::Error` for
/// non-zero CLI exit status.
pub fn finish_diff_output(report: &DiffReport, mut out: impl Write) -> io::Result<()> {
    serde_json::to_writer(&mut out, report).map_err(io::Error::other)?;
    out.write_all(b"\n")?;
    out.flush()?;
    if report.mismatch_count() > 0 {
        return Err(io::Error::other(format!(
            "differential check found {} mismatch(es)",
            report.mismatch_count()
        )));
    }
    if report.inconclusive {
        return Err(io::Error::other(format!(
            "differential check inconclusive (missing_ranges={}, has_header={}, has_end={})",
            report.missing_ranges, report.has_header, report.has_end
        )));
    }
    Ok(())
}

/// CLI entrypoint for `zk longcat diff <TRACE>`.
pub fn run_cli(trace_path: &Path, options: DiffOptions) -> io::Result<()> {
    let steps = if trace_path == Path::new("-") {
        let stdin = io::stdin();
        parse_trace_reader(stdin.lock())?
    } else {
        let file = File::open(trace_path)?;
        parse_trace_reader(BufReader::new(file))?
    };
    let stdout = io::stdout();
    run_trace_to_writer(&steps, options, stdout.lock()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zk_desktop::{
        Capabilities, DesktopCapture, EdgeEligibility, Epoch, GroupKey, GroupView, NativeId, Scope,
    };
    use zk_longcat::{
        Axis, GroupKey as PolicyGroupKey, Source, Target, WindowKey,
        feedback::{FeedbackGoal, FeedbackPhase, GoalInputs, GoalMember},
    };
    use zk_umbriel::diff::compare_captures;

    fn sample_window(
        id: &str,
        workspace: &str,
        row: i32,
        y: i32,
        h: i32,
        active: bool,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "workspace": workspace,
            "scratchpad": "",
            "active": active,
            "app_id": "app",
            "title": id,
            "xdg_tag": "",
            "content_type": "none",
            "floating": false,
            "focused": false,
            "urgent": false,
            "xwayland": false,
            "pid": -1,
            "x": 20,
            "y": y,
            "w": 800,
            "h": h,
            "output": "OUT",
            "parent": "",
            "column": 0,
            "row": row,
            "tabbed": false,
            "tab_index": -1,
            "tab_hidden": false,
            "title_bar": true,
            "fullscreen": false,
            "maximized": false,
            "maximized_to_edges": false,
            "pinned": false,
            "visible": true,
            "minimizable": true,
            "minimized": false,
            "region": null
        })
    }

    fn sample_workspace(id: &str, focused: bool) -> serde_json::Value {
        json!({
            "id": id,
            "name": id,
            "named": true,
            "index": 1,
            "output": "OUT",
            "active": focused,
            "focused": focused,
            "occupied": true,
            "layout": "scrolling",
            "window_count": 2,
            "focused_window": "upper",
            "urgent": false,
            "layout_override": false
        })
    }

    fn sample_output() -> serde_json::Value {
        json!({
            "name": "OUT",
            "enabled": true,
            "powered": true,
            "focused": true,
            "active_workspace": "ws",
            "position": { "x": 0, "y": 0 },
            "logical_size": { "width": 1920, "height": 1080 },
            "usable_area": { "x": 0, "y": 30, "width": 1920, "height": 1050 },
            "scale": 1.0,
            "transform": "normal"
        })
    }

    #[test]
    fn non_vacuity_perturbed_capture_decision_intent_and_preference_report_exact_mismatches() {
        // 1. Perturbed capture: altered edge_eligibility -> exact CaptureMismatch.
        let scope = Scope {
            source: SourceId::new(Backend::Umbriel, "mut"),
            epoch: Epoch(1),
        };
        let ws = zk_desktop::WorkspaceKey {
            scope: scope.clone(),
            native: NativeId::Text("ws".into()),
        };
        let gkey = GroupKey {
            workspace: ws,
            position: NativeId::Number(0),
        };
        let mut legacy = DesktopCapture::empty(scope.clone(), Capabilities::READ_ONLY);
        legacy.groups.insert(
            gkey.clone(),
            GroupView {
                key: gkey.clone(),
                members: vec![],
                secondary_axis: Some(zk_desktop::Axis::Vertical),
                membership: zk_desktop::Evidence::Reported,
                bounds: None,
                geometry_evidence: zk_desktop::Evidence::Inferred,
                edge_eligibility: EdgeEligibility::Eligible,
            },
        );
        let mut winstate = legacy.clone();
        winstate.groups.get_mut(&gkey).unwrap().edge_eligibility =
            EdgeEligibility::InconsistentMembership;
        let cap_diffs = compare_captures(&legacy, &winstate);
        assert_eq!(cap_diffs.len(), 1);
        assert!(cap_diffs[0].field.ends_with(".edge_eligibility"));

        // 2. Perturbed compiled intent: altered travel and fraction -> exact IntentMismatches.
        let intent_l = IntentOutcome::Compiled(CompiledEdgeSummary {
            group: "text:ws/number:0".into(),
            boundary: 0,
            target: "text:upper".into(),
            following: "text:lower".into(),
            axis: "Vertical".into(),
            travel: 120.0,
            fraction: 0.12,
        });
        let intent_w = IntentOutcome::Compiled(CompiledEdgeSummary {
            group: "text:ws/number:0".into(),
            boundary: 0,
            target: "text:upper".into(),
            following: "text:lower".into(),
            axis: "Vertical".into(),
            travel: 115.0,
            fraction: 0.10,
        });
        let intent_diffs = compare_intents(Some(&intent_l), Some(&intent_w));
        assert_eq!(intent_diffs.len(), 2);
        assert_eq!(intent_diffs[0].field, "intent.travel");
        assert_eq!(intent_diffs[1].field, "intent.fraction");

        // 3. Perturbed preference: altered active_share -> exact PreferenceMismatch.
        let p_l = Preference {
            window: WindowKey {
                source: Source {
                    id: "Umbriel:mut".into(),
                    epoch: 1,
                },
                workspace: "text:ws".into(),
                id: "text:upper".into(),
            },
            neutral_weight: 0.5,
            active_share: Some(0.7),
            manual_floor: None,
            context: "ctx".into(),
        };
        let mut p_w = p_l.clone();
        p_w.active_share = Some(0.62);
        let pref_diffs = compare_preferences(&[p_l], 1, &[p_w], 1);
        assert_eq!(pref_diffs.len(), 1);
        assert_eq!(pref_diffs[0].field, "preferences[0]");

        // 4. Perturbed decision: Drive vs Wait -> exact DecisionMismatch.
        let g = PolicyGroupKey {
            source: Source {
                id: "Umbriel:mut".into(),
                epoch: 1,
            },
            workspace: "text:ws".into(),
            topology: "number:0".into(),
            axis: Axis::Vertical,
        };
        let dec_l = FeedbackDecision::Drive(Box::new(FeedbackGoal {
            id: 1,
            inputs: GoalInputs {
                group: g,
                context: "ctx".into(),
                content_budget: 600.0,
                members: vec![
                    GoalMember {
                        id: "text:upper".into(),
                        neutral_weight: 0.5,
                        learned_share: None,
                        minimum_extent: 60,
                        maximum_extent: None,
                    },
                    GoalMember {
                        id: "text:lower".into(),
                        neutral_weight: 0.5,
                        learned_share: None,
                        minimum_extent: 60,
                        maximum_extent: None,
                    },
                ],
                active: Some("text:lower".into()),
            },
            preference_generation: 0,
            basis_version: 5,
            targets: vec![
                Target {
                    member: "text:upper".into(),
                    extent: 180,
                },
                Target {
                    member: "text:lower".into(),
                    extent: 420,
                },
            ],
            created_at_ms: 650,
            deadline_ms: 2150,
            geometry_tolerance: 2,
            submission_limit: 8,
        }));
        let dec_w = FeedbackDecision::Wait {
            phase: FeedbackPhase::Ready,
            reason: WaitReason::Stable,
        };
        let dec_diffs = compare_decisions(&dec_l, &dec_w);
        assert_eq!(dec_diffs.len(), 1);
        assert_eq!(dec_diffs[0].field, "decision");

        // 5. finish_diff_output MUST return Err when mismatches is non-empty!
        let report = DiffReport {
            steps_processed: 1,
            ready_steps: 1,
            matched_decisions: 0,
            matched_intents: 0,
            completed_attempts: 0,
            preference_generation: 0,
            preferences: vec![],
            mismatches: vec![DiffMismatch::Intent {
                step_index: 0,
                at_ms: 0,
                detail: intent_diffs[0].clone(),
            }],
            stopped_early: false,
            inconclusive: false,
            missing_ranges: 0,
            has_header: false,
            has_end: false,
        };
        let mut buf = Vec::new();
        let err = finish_diff_output(&report, &mut buf).unwrap_err();
        assert!(err.to_string().contains("1 mismatch"));
        let parsed: DiffReport = serde_json::from_slice(&buf).unwrap();
        assert_eq!(parsed.mismatch_count(), 1);
    }

    #[test]
    fn unit_smoke_dual_control_parity_and_intent_compilation() {
        let steps = vec![
            TraceStep::epoch(0, 1),
            TraceStep::frame(
                10,
                1,
                "windows",
                json!([
                    sample_window("upper", "ws", 0, 40, 300, true),
                    sample_window("lower", "ws", 1, 360, 300, false),
                ]),
            ),
            TraceStep::frame(20, 2, "workspaces", json!([sample_workspace("ws", true)])),
            TraceStep::frame(30, 3, "outputs", json!([sample_output()])),
            // Wait past resize_debounce_ms (500ms) for quiet acquisition.
            TraceStep::Tick { at_ms: 600 },
            // Switch focus to lower row -> triggers row transition & Drive + CompiledEdge!
            TraceStep::frame(
                650,
                4,
                "windows",
                json!([
                    sample_window("upper", "ws", 0, 40, 300, false),
                    sample_window("lower", "ws", 1, 360, 300, true),
                ]),
            ),
            TraceStep::CommandReceipt {
                at_ms: 660,
                outcome: TraceCommandOutcome::Handled,
            },
        ];

        let mut runner = DiffRunner::new(DiffOptions::default()).unwrap();
        let report = runner.run_steps(&steps, |_| Ok(())).unwrap();
        assert_eq!(report.mismatch_count(), 0, "mismatches: {:?}", report.mismatches);
        assert!(report.matched_intents >= 1, "expected at least 1 compiled edge intent");
        assert!(report.matched_decisions >= steps.len());
    }
}
