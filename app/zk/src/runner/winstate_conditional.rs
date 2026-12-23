//! Direct Winstate M3 conditional Umbriel Longcat runner.
//!
//! Consumes `(Arc<ReactiveCollector>, FollowReader, SourceId)` directly without
//! translating through `zk_desktop::DesktopCapture` / `Observer` / `Publisher`.
//! Splits observation (Winstate `DesktopView` + `UmbrielColumnRef` + `FollowReader`)
//! cleanly from actuation (`LayoutAllocation` CAS executor).
use std::{
    collections::BTreeMap,
    io,
    sync::Arc,
    time::Duration,
};

use futures::{
    FutureExt,
    future::{BoxFuture, poll_fn},
};
use kubeless_work_schedule::{ReadyWork, ScheduleOptions, ScheduleRequest, schedule};
use serde_json::{Value, json};
use tokio::{sync::oneshot, time::Instant};
use umbriel_protocol::model::{
    LayoutAllocation, LayoutAllocationResult, LayoutBasis, LayoutWeights,
    SecondaryAxis as ProtoAxis,
};
use winstate_layout_umbriel::{
    AllocatableColumn, SecondaryAxis, UmbrielActiveFocus, UmbrielColumnRef,
    UmbrielLayoutOutcome,
};
use winstate_model::{
    CommitSeq, Discontinuity, Epoch, SourceId, WindowId, WorkspaceId,
};
use winstate_reactive::{DesktopCut, FollowEnd, FollowItem, FollowReader, ReactiveCollector};
use winstate_umbriel::{
    model::{Selection, layout_state_available, to_protocol_layout_basis, validate_layout_column},
    reactive::{StepOutcome, UmbrielReactiveDriver, UmbrielReactiveOptions},
};
use zk_longcat::{
    Axis as PolicyAxis, CommandOutcome, Decision, Episode, Focus, Gaps as PolicyGaps,
    GroupKey as PolicyGroupKey, ObservedMember, Observation as PolicyObservation, Phase, Plan,
    PlanKind, Policy, Source as PolicySource, Target, WindowKey as PolicyWindowKey,
};

use super::conditional_authority::NativeAuthority;
use crate::{commands::longcat::LongcatCommand, config::LongcatConfig};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ColumnKey {
    pub source: SourceId,
    pub epoch: Epoch,
    pub workspace: WorkspaceId,
    pub column: i32,
}

#[derive(Clone, Debug)]
pub struct AcceptedColumn {
    pub basis: LayoutBasis,
    pub target_contents: Vec<u32>,
}

#[derive(Debug)]
pub enum ConditionalTransmission {
    Handled(AcceptedColumn),
    Unsent(String),
    Rejected(String),
    PossiblySent(String),
}

pub type ConditionalActuator =
    Arc<dyn Fn(LayoutAllocation) -> BoxFuture<'static, ConditionalTransmission> + Send + Sync>;

fn basis_context(basis: &LayoutBasis) -> LayoutBasis {
    let mut ctx = basis.clone();
    ctx.weights = LayoutWeights {
        rows: Vec::new(),
        top: 0.0,
        bottom: 0.0,
    };
    ctx
}

fn validate_accepted_column(
    reply: &LayoutAllocationResult,
    sent: &LayoutAllocation,
    expected_targets: &[u32],
) -> Result<AcceptedColumn, String> {
    if reply.version != 1
        || reply.previous_weights != sent.expected.weights
        || reply.accepted.basis.weights != sent.weights
    {
        return Err("invalid native allocation receipt".into());
    }
    let validated = validate_layout_column(&reply.accepted).map_err(|e| e.to_string())?;
    let alloc = validated.check_allocatable().map_err(|e| e.to_string())?;
    let decoded_basis = validated.to_protocol_basis();
    let target_contents: Vec<u32> = alloc
        .member_bounds
        .iter()
        .map(|m| m.target_content)
        .collect();
    if basis_context(&decoded_basis) != basis_context(&sent.expected)
        || target_contents != expected_targets
    {
        return Err("native receipt changed context or targets".into());
    }
    Ok(AcceptedColumn {
        basis: decoded_basis,
        target_contents,
    })
}

/// Concrete Umbriel `layout-allocate` CAS actuator.
pub fn umbriel_actuator(endpoint: zk_umbriel::Endpoint) -> ConditionalActuator {
    Arc::new(move |wire: LayoutAllocation| {
        let endpoint = endpoint.clone();
        async move {
            let expected_targets: Vec<u32> = match &wire.target_content_extents {
                Some(targets) => match targets
                    .iter()
                    .map(|&v| u32::try_from(v).map_err(|_| "negative target".to_string()))
                    .collect::<Result<Vec<_>, _>>()
                {
                    Ok(v) => v,
                    Err(e) => return ConditionalTransmission::Unsent(e),
                },
                None => return ConditionalTransmission::Unsent("missing target content extents".into()),
            };
            let result: Result<LayoutAllocationResult, _> = endpoint
                .query(wire.request(), &umbriel_client::Options::default())
                .await;
            match result {
                Ok(reply) => match validate_accepted_column(&reply, &wire, &expected_targets) {
                    Ok(accepted) => ConditionalTransmission::Handled(accepted),
                    Err(err) => ConditionalTransmission::PossiblySent(err),
                },
                Err(umbriel_client::Error::Remote(msg)) => ConditionalTransmission::Rejected(msg),
                Err(
                    err @ (umbriel_client::Error::Connect(_)
                    | umbriel_client::Error::ConnectTimeout
                    | umbriel_client::Error::Admission(_)
                    | umbriel_client::Error::TimedOut {
                        possibly_sent: false,
                        ..
                    }),
                ) => ConditionalTransmission::Unsent(err.to_string()),
                Err(err) => ConditionalTransmission::PossiblySent(err.to_string()),
            }
        }
        .boxed()
    })
}

struct ObservedColumn {
    key: ColumnKey,
    observation: PolicyObservation,
    basis: LayoutBasis,
    context: LayoutBasis,
    alloc: AllocatableColumn,
    edge_gaps: (u32, u32),
}

fn active_focus(cut: &DesktopCut, source: SourceId) -> UmbrielActiveFocus {
    cut.view(source).umbriel_active()
}

fn find_column_in_cut(
    cut: &DesktopCut,
    source: SourceId,
    epoch: Epoch,
    minimum: u32,
    key: &ColumnKey,
    active: &UmbrielActiveFocus,
) -> Result<ObservedColumn, String> {
    if key.source != source || key.epoch != epoch {
        return Err("source or epoch changed".into());
    }
    let view = cut.view(source);
    let checked = view.native_umbriel(&key.workspace);
    let UmbrielLayoutOutcome::Supported(layout) = checked.outcome else {
        return Err("workspace layout unavailable".into());
    };
    let col_ref = layout
        .column_at_ref(key.column)
        .ok_or_else(|| "column disappeared".to_string())?;
    build_observed_column(cut.seq(), source, epoch, minimum, col_ref, active)
}

fn build_observed_column(
    cut_seq: CommitSeq,
    source: SourceId,
    epoch: Epoch,
    minimum: u32,
    col_ref: UmbrielColumnRef<'_>,
    active: &UmbrielActiveFocus,
) -> Result<ObservedColumn, String> {
    if col_ref.axis != SecondaryAxis::Vertical {
        return Err("height control requires a vertical secondary axis".into());
    }
    if col_ref.members.len() < 2 || col_ref.members.len() > 128 {
        return Err("supported group size is 2..=128 members".into());
    }
    let alloc = col_ref.check_allocatable().map_err(|e| e.to_string())?;
    let basis = to_protocol_layout_basis(col_ref);
    let context = basis_context(&basis);
    let members: Vec<ObservedMember> = col_ref
        .members
        .iter()
        .zip(&alloc.member_bounds)
        .map(|(m, b)| ObservedMember {
            id: format!("text:{}", m.id.as_str()),
            extent: f64::from(m.geometry.committed_content.height),
            minimum: b.min_eff.max(minimum),
            maximum: b.max_eff,
        })
        .collect();
    let policy_source = PolicySource {
        id: format!("WinstateUmbriel:{}", source.0),
        epoch: epoch.0 + 1,
    };
    let ws_name = format!("text:{}", col_ref.workspace().as_str());
    let focus = match active {
        UmbrielActiveFocus::Observed(Some(id)) => {
            let workspace = if col_ref.members.iter().any(|m| &m.id == id) {
                ws_name.clone()
            } else {
                "outside-native-layout".to_owned()
            };
            Focus::Window(PolicyWindowKey {
                source: policy_source.clone(),
                workspace,
                id: format!("text:{}", id.as_str()),
            })
        }
        UmbrielActiveFocus::Observed(None) => Focus::None,
        UmbrielActiveFocus::Waiting | UmbrielActiveFocus::Lost => Focus::Unknown,
    };
    let observation = PolicyObservation {
        group: PolicyGroupKey {
            source: policy_source,
            workspace: ws_name,
            topology: format!("number:{}", col_ref.column),
            axis: PolicyAxis::Vertical,
        },
        version: cut_seq.0,
        available_extent: f64::from(alloc.content_budget),
        gaps: PolicyGaps::AlreadyExcluded,
        members,
        focus,
    };
    Ok(ObservedColumn {
        key: ColumnKey {
            source,
            epoch,
            workspace: col_ref.workspace().clone(),
            column: col_ref.column,
        },
        observation,
        basis,
        context,
        alloc,
        edge_gaps: (col_ref.top_gap as u32, col_ref.bottom_gap as u32),
    })
}

fn find_active_column(
    cut: &DesktopCut,
    source: SourceId,
    epoch: Epoch,
    minimum: u32,
    active_id: &WindowId,
    active: &UmbrielActiveFocus,
) -> Option<Result<ObservedColumn, String>> {
    let src_inputs = cut.layouts.umbriel.for_source(source)?;
    let view = cut.view(source);
    for ws_id in src_inputs.inputs().keys() {
        let checked = view.native_umbriel(ws_id);
        let UmbrielLayoutOutcome::Supported(layout) = checked.outcome else {
            continue;
        };
        if let Some(col_ref) = layout.column_for_id_ref(active_id) {
            return Some(build_observed_column(
                cut.seq(),
                source,
                epoch,
                minimum,
                col_ref,
                active,
            ));
        }
    }
    None
}

struct Slot {
    episode: Episode,
    baseline_context: LayoutBasis,
    baseline_weights: LayoutWeights,
    baseline_edge_gaps: (u32, u32),
    authority: NativeAuthority<LayoutBasis>,
}

#[derive(Clone)]
struct PendingPlan {
    key: ColumnKey,
    plan: Plan,
}

struct ConditionalControl {
    slots: BTreeMap<ColumnKey, Slot>,
    dry_run: bool,
    stopping: bool,
    minimum: u32,
    policy: Policy,
}

impl ConditionalControl {
    fn new(config: &LongcatConfig, dry_run: bool, timeout_ms: u64) -> Self {
        Self {
            slots: BTreeMap::new(),
            dry_run,
            stopping: false,
            minimum: config.minimum_height as u32,
            policy: Policy {
                active_share: config.active_height_proportion
                    / (config.active_height_proportion + config.other_height_proportion),
                convergence_timeout_ms: timeout_ms,
                ..Policy::default()
            },
        }
    }

    fn lose(&mut self, reason: &str) {
        for slot in self.slots.values_mut() {
            slot.authority.revoke(reason);
            slot.episode.lose(reason);
        }
    }

    /// Folds authority-relevant evidence on every ordered cut as it is drained
    /// from `FollowReader`, so a transient external basis edit (`A -> B -> A`)
    /// or column/member disappearance latches `Lost` immediately even when
    /// `evaluate()` is coalesced.
    fn observe_cut(&mut self, cut: &DesktopCut, source: SourceId, epoch: Epoch) {
        let active = active_focus(cut, source);
        for (key, slot) in &mut self.slots {
            if slot.authority.is_revoked() {
                continue;
            }
            match find_column_in_cut(cut, source, epoch, self.minimum, key, &active) {
                Ok(col) => {
                    if col.context != slot.baseline_context {
                        if let Some(reason) = slot
                            .authority
                            .observe_absent("independent layout context changed")
                        {
                            slot.episode.lose(reason);
                        }
                    } else if let Some(reason) = slot.authority.observe_basis(&col.basis) {
                        slot.episode.lose(reason);
                    }
                }
                Err(err) => {
                    if let Some(reason) = slot.authority.observe_absent(err) {
                        slot.episode.lose(reason);
                    }
                }
            }
        }
    }

    fn begin_in_flight(&mut self, pending: &PendingPlan, proposed: LayoutBasis) {
        let Some(slot) = self.slots.get_mut(&pending.key) else {
            return;
        };
        if let Err(reason) = slot.authority.begin_in_flight(Some(proposed)) {
            slot.authority.revoke(&reason);
            slot.episode.lose(reason);
        }
    }

    fn has_layout(cut: &DesktopCut, source: SourceId) -> bool {
        cut.layouts
            .umbriel
            .for_source(source)
            .is_some_and(|s| s.has_layout_state())
    }

    fn evaluate(
        &mut self,
        cut: &DesktopCut,
        source: SourceId,
        epoch: Epoch,
        now: u64,
        in_flight: Option<&PendingPlan>,
        reason: &str,
    ) -> io::Result<(Value, Option<PendingPlan>)> {
        let ready = Self::has_layout(cut, source);
        let active = active_focus(cut, source);
        let mut unsupported: Option<String> = None;

        if !ready {
            unsupported = Some("waiting for current layout-state family".into());
        } else if !self.stopping
            && let UmbrielActiveFocus::Observed(Some(active_id)) = &active
        {
            match find_active_column(cut, source, epoch, self.minimum, active_id, &active) {
                Some(Ok(col)) => {
                    if !self.slots.contains_key(&col.key) {
                        let overlapping_effect = self.slots.values().any(|slot| {
                            slot.episode.phase() != Phase::Restored
                                && slot
                                    .episode
                                    .effects()
                                    .iter()
                                    .any(|effect| effect.may_have_effect())
                                && slot.episode.baseline().observation.group.source
                                    == col.observation.group.source
                                && slot.episode.baseline().observation.members.iter().any(|m| {
                                    col.observation.members.iter().any(|n| n.id == m.id)
                                })
                        });
                        if overlapping_effect {
                            unsupported = Some(
                                "members overlap an episode with retained possible effects; restart/reacquire explicitly".into(),
                            );
                        } else if self.slots.len() >= 32 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "episode retention limit (32) reached; restart explicitly",
                            ));
                        } else if let Err(refusal) =
                            zk_umbriel::layout::check_restorable_weights(&col.basis.weights)
                        {
                            unsupported = Some(refusal);
                        } else if col
                            .observation
                            .members
                            .iter()
                            .zip(&col.alloc.member_bounds)
                            .any(|(m, b)| {
                                (m.extent - f64::from(b.target_content)).abs()
                                    > f64::from(self.policy.geometry_tolerance)
                            })
                        {
                            unsupported = Some(
                                "waiting for native baseline target/committed convergence".into(),
                            );
                        } else {
                            let targets: Vec<Target> = col
                                .observation
                                .members
                                .iter()
                                .zip(&col.alloc.member_bounds)
                                .map(|(m, b)| Target {
                                    member: m.id.clone(),
                                    extent: b.target_content,
                                })
                                .collect();
                            match Episode::new_group(col.observation, self.policy, targets) {
                                Ok(episode) => {
                                    self.slots.insert(
                                        col.key,
                                        Slot {
                                            episode,
                                            baseline_context: col.context,
                                            baseline_weights: col.basis.weights.clone(),
                                            baseline_edge_gaps: col.edge_gaps,
                                            authority: NativeAuthority::new(col.basis),
                                        },
                                    );
                                }
                                Err(err) => unsupported = Some(err.to_string()),
                            }
                        }
                    }
                }
                Some(Err(err)) => unsupported = Some(err),
                None => {
                    unsupported =
                        Some("active window is outside any supported native column".into());
                }
            }
        }

        // Idempotent fold of the current cut for direct evaluate() calls.
        self.observe_cut(cut, source, epoch);

        let mut rows = Vec::new();
        let mut selected: Option<PendingPlan> = None;

        for (key, slot) in &mut self.slots {
            let pending = in_flight.is_some_and(|p| &p.key == key)
                && slot
                    .episode
                    .requested()
                    .is_some_and(|effect| !effect.execution_finished);

            let current_col = find_column_in_cut(cut, source, epoch, self.minimum, key, &active);
            if !pending && slot.authority.is_awaiting_basis() {
                if slot
                    .episode
                    .next_reconsideration()
                    .is_some_and(|due| now >= due)
                {
                    let msg = "accepted native basis was not observed before deadline";
                    slot.authority.revoke(msg);
                    slot.episode.lose(msg);
                } else {
                    rows.push(json!({
                        "phase": slot.episode.phase(),
                        "waiting": "accepted native basis observation"
                    }));
                    continue;
                }
            }

            let can_record = !self.dry_run
                && selected.is_none()
                && in_flight.is_none_or(|p| &p.key == key);
            let preview = !can_record;
            let (observed, decision) = match current_col {
                Ok(col) if col.context == slot.baseline_context => {
                    let obs = col.observation;
                    let dec = if can_record {
                        if slot.episode.effects().len() >= 64 {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "episode effect retention limit (64) reached",
                            ));
                        }
                        if self.stopping {
                            slot.episode.request_restore(obs.clone(), now)
                        } else {
                            slot.episode.decide(obs.clone(), now)
                        }
                    } else {
                        slot.episode.preview(obs.clone(), now)
                    };
                    (Some(obs), dec)
                }
                Ok(col) => (
                    Some(col.observation),
                    slot.episode.lose("independent layout context changed"),
                ),
                Err(err) => (None, slot.episode.lose(err)),
            };

            if !preview
                && let Decision::Plan(plan) = &decision
            {
                selected = Some(PendingPlan {
                    key: key.clone(),
                    plan: (**plan).clone(),
                });
            }

            rows.push(json!({
                "observed": observed,
                "baseline": slot.episode.baseline(),
                "desired": decision,
                "preview": preview,
                "phase": slot.episode.phase(),
                "requested_effect": slot.episode.requested(),
                "retained_effect_count": slot.episode.effects().len(),
            }));
        }

        let active_str = match &active {
            UmbrielActiveFocus::Observed(Some(id)) => Some(format!("text:{}", id.as_str())),
            _ => None,
        };
        let record = json!({
            "type": "longcat",
            "engine": "winstate-umbriel-conditional",
            "reason": reason,
            "cut_seq": cut.seq().0,
            "source": format!("WinstateUmbriel:{}", source.0),
            "epoch": epoch.0 + 1,
            "ready": ready,
            "active_window": active_str,
            "dry_run": self.dry_run,
            "policy": self.policy,
            "unsupported": unsupported,
            "groups": rows,
        });
        Ok((record, selected))
    }

    fn build_request(
        &self,
        cut: &DesktopCut,
        source: SourceId,
        epoch: Epoch,
        pending: &PendingPlan,
    ) -> Result<LayoutAllocation, String> {
        let slot = self.slots.get(&pending.key).ok_or("episode missing")?;
        if matches!(slot.episode.phase(), Phase::Lost | Phase::Conflicted) {
            return Err("episode no longer owns mutation authority".into());
        }
        let active = active_focus(cut, source);
        let col = find_column_in_cut(cut, source, epoch, self.minimum, &pending.key, &active)?;
        if col.context != slot.baseline_context {
            return Err("independent layout context changed".into());
        }
        pending
            .plan
            .validate(&col.observation)
            .map_err(|e| format!("plan admission refused: {e:?}"))?;
        if !slot.authority.can_submit(&col.basis) {
            return Err("native basis no longer matches last accepted authority".into());
        }
        let expected_basis = slot
            .authority
            .accepted_basis()
            .ok_or("native authority revoked")?
            .clone();
        if col.basis.axis != ProtoAxis::Vertical
            || !col.basis.supported
            || pending.plan.targets.len() != col.basis.members.len()
        {
            return Err("native allocation target/context mismatch".into());
        }

        let expected_active = pending
            .plan
            .active
            .as_ref()
            .map(|a| {
                a.id.strip_prefix("text:")
                    .filter(|raw| col.basis.members.iter().any(|m| m.id == *raw))
                    .map(str::to_owned)
                    .ok_or_else(|| "active target is not a native group member".to_string())
            })
            .transpose()?;
        let target = expected_active
            .clone()
            .unwrap_or_else(|| col.basis.members[0].id.clone());

        let weights = if pending.plan.kind == PlanKind::Restore {
            slot.baseline_weights.clone()
        } else {
            LayoutWeights {
                rows: pending
                    .plan
                    .targets
                    .iter()
                    .zip(&col.basis.members)
                    .map(|(t, m)| f64::from(t.extent) + f64::from(m.title_bar_height))
                    .collect(),
                top: f64::from(slot.baseline_edge_gaps.0),
                bottom: f64::from(slot.baseline_edge_gaps.1),
            }
        };

        let target_content_extents = Some(
            pending
                .plan
                .targets
                .iter()
                .map(|t| i32::try_from(t.extent).map_err(|_| "target overflow".to_string()))
                .collect::<Result<Vec<_>, _>>()?,
        );

        Ok(LayoutAllocation {
            target,
            expected: expected_basis,
            weights,
            expected_active,
            target_content_extents,
        })
    }

    fn record(&mut self, pending: &PendingPlan, outcome: CommandOutcome) -> io::Result<()> {
        let slot = self
            .slots
            .get_mut(&pending.key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "episode missing"))?;
        let uncertain = matches!(outcome, CommandOutcome::PossiblySent { .. });
        let non_handled = !matches!(outcome, CommandOutcome::Handled);
        slot.episode
            .record_group(pending.plan.id, outcome)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("command evidence: {e:?}")))?;
        if non_handled
            && let Some(reason) = slot.authority.finish_without_commit(uncertain)
        {
            slot.episode.lose(reason);
        }
        Ok(())
    }

    fn accept_group(&mut self, pending: &PendingPlan, accepted: AcceptedColumn) -> io::Result<()> {
        let slot = self
            .slots
            .get_mut(&pending.key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "episode missing"))?;
        let wanted: Vec<u32> = pending.plan.targets.iter().map(|t| t.extent).collect();
        if basis_context(&accepted.basis) != slot.baseline_context
            || accepted.target_contents != wanted
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native receipt context/targets mismatch",
            ));
        }
        if let Some(reason) = slot.authority.accept_receipt(accepted.basis) {
            slot.episode.lose(reason);
        }
        self.record(pending, CommandOutcome::Handled)
    }

    fn finish(&mut self, pending: &PendingPlan) -> io::Result<()> {
        self.slots
            .get_mut(&pending.key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "episode missing"))?
            .episode
            .finish_execution(pending.plan.id)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("finish execution: {e:?}")))
    }

    fn next_deadline(&self) -> Option<u64> {
        self.slots
            .values()
            .filter_map(|s| s.episode.next_reconsideration())
            .min()
    }
}

/// Borrowed Winstate observation port handed to a hosted or standalone controller.
pub struct WinstateSource {
    pub collector: Arc<ReactiveCollector>,
    pub follow: FollowReader,
    pub source: SourceId,
}

/// Reusable direct Winstate M3 conditional Longcat loop.
///
/// Accepts [`WinstateSource`] directly so it runs identically in standalone
/// mode (`run_standalone`) and inside a future multi-controller Shared Oracle host.
pub async fn drive(
    input: WinstateSource,
    actuator: Option<ConditionalActuator>,
    command: &LongcatCommand,
    config: &LongcatConfig,
    sink: &mut impl FnMut(Value) -> io::Result<()>,
    mut stop: BoxFuture<'static, io::Result<()>>,
) -> io::Result<()> {
    let WinstateSource {
        collector,
        mut follow,
        source,
    } = input;
    let origin = Instant::now();
    let mut control = ConditionalControl::new(config, command.dry_run, command.convergence_timeout_ms);
    let mut in_flight: Option<PendingPlan> = None;
    let mut pending_fut: Option<BoxFuture<'static, ConditionalTransmission>> = None;
    let mut timer = schedule::<(), &'static str>(ScheduleOptions::default());
    timer
        .admit(ScheduleRequest {
            key: (),
            work: "startup",
            run_at: origin,
        })
        .expect("open schedule");

    let mut emitted = 0u64;
    let mut stopping_at: Option<Instant> = None;
    let mut failure: Option<io::Error> = None;
    let mut follow_closed = false;
    let mut seen_layout = false;
    let mut processed_cut = collector.cut();
    let mut processed_epoch = processed_cut
        .core
        .source(source)
        .map_or(Epoch::INITIAL, |s| s.epoch);

    let result: io::Result<()> = async {
        loop {
            let deadline = stopping_at.unwrap_or_else(|| Instant::now() + Duration::from_secs(86_400));
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline), if stopping_at.is_some() => {
                    break;
                }
                outcome = async {
                    match &mut pending_fut {
                        Some(fut) => fut.await,
                        None => std::future::pending().await,
                    }
                } => {
                    pending_fut = None;
                    let current = in_flight.take().expect("pending plan");
                    let native_receipt = format!("{outcome:?}");
                    let mut recorded = false;
                    let cmd_outcome = match outcome {
                        ConditionalTransmission::Handled(accepted) => match control.accept_group(&current, accepted) {
                            Ok(()) => { recorded = true; CommandOutcome::Handled }
                            Err(err) => CommandOutcome::PossiblySent { message: err.to_string() },
                        },
                        ConditionalTransmission::Rejected(message) => CommandOutcome::Rejected { message },
                        ConditionalTransmission::PossiblySent(message) => CommandOutcome::PossiblySent { message },
                        ConditionalTransmission::Unsent(message) => {
                            drop(message);
                            CommandOutcome::Unsent
                        }
                    };
                    if !recorded {
                        control.record(&current, cmd_outcome)?;
                    }
                    sink(json!({
                        "type": "longcat-group-command",
                        "engine": "winstate-umbriel-conditional",
                        "plan_id": current.plan.id,
                        "targets": current.plan.targets,
                        "native_receipt": native_receipt,
                    }))?;
                    control.finish(&current)?;
                    timer.admit(ScheduleRequest {
                        key: (),
                        work: "command-evidence",
                        run_at: Instant::now(),
                    }).expect("open schedule");
                }
                signal = &mut stop, if !control.stopping => {
                    signal?;
                    control.stopping = true;
                    stopping_at = Some(Instant::now() + Duration::from_millis(command.shutdown_timeout_ms));
                    timer.admit(ScheduleRequest {
                        key: (),
                        work: "shutdown",
                        run_at: Instant::now(),
                    }).expect("open schedule");
                }
                work = poll_fn(|cx| std::pin::Pin::new(&mut timer).poll_ready(cx, |_| Some(()))) => {
                    let reason = work.expect("open schedule").work.work;
                    let mut caught_up = follow_closed;
                    if !follow_closed {
                        for _ in 0..8 {
                            match follow.try_recv() {
                                Some(item) => {
                                    if !ingest_follow_item(
                                        &mut control,
                                        &collector,
                                        source,
                                        &mut processed_cut,
                                        &mut processed_epoch,
                                        &mut seen_layout,
                                        &mut follow_closed,
                                        &mut failure,
                                        &mut stopping_at,
                                        command.shutdown_timeout_ms,
                                        item,
                                    ) {
                                        caught_up = true;
                                        break;
                                    }
                                }
                                None => {
                                    caught_up = true;
                                    break;
                                }
                            }
                        }
                    }

                    let newest = collector.cut();
                    if !caught_up
                        || (!follow_closed && !newest.matches_publication(&processed_cut))
                    {
                        timer.admit(ScheduleRequest {
                            key: (),
                            work: "history-catchup",
                            run_at: Instant::now(),
                        }).expect("open schedule");
                        tokio::task::yield_now().await;
                        continue;
                    }

                    let (record, selected) = control.evaluate(
                        &processed_cut,
                        source,
                        processed_epoch,
                        origin.elapsed().as_millis() as u64,
                        in_flight.as_ref(),
                        reason,
                    )?;
                    sink(record)?;

                    if ConditionalControl::has_layout(&processed_cut, source) {
                        emitted += 1;
                    }
                    if in_flight.is_none() {
                        in_flight = selected;
                    }
                    if command.limit.is_some_and(|lim| emitted >= lim) && !control.stopping {
                        control.stopping = true;
                        stopping_at = Some(Instant::now() + Duration::from_millis(command.shutdown_timeout_ms));
                        if command.dry_run {
                            break;
                        }
                        if pending_fut.is_none()
                            && in_flight.as_ref().is_some_and(|p| p.plan.kind == PlanKind::Emphasize)
                        {
                            let cancelled = in_flight.take().expect("selected plan");
                            control.finish(&cancelled)?;
                        }
                    }
                    if control.stopping && in_flight.is_none() && control.next_deadline().is_none() {
                        let (record, selected) = control.evaluate(
                            &processed_cut,
                            source,
                            processed_epoch,
                            origin.elapsed().as_millis() as u64,
                            None,
                            "conditional-shutdown",
                        )?;
                        sink(record)?;
                        in_flight = selected;
                        if in_flight.is_none() && control.next_deadline().is_none() {
                            break;
                        }
                    }

                    if pending_fut.is_none()
                        && let Some(current) = in_flight.clone()
                    {
                        if matches!(
                            control.slots[&current.key].episode.phase(),
                            Phase::Lost | Phase::Conflicted
                        ) || (control.stopping && current.plan.kind == PlanKind::Emphasize)
                        {
                            control.finish(&current)?;
                            in_flight = None;
                            timer.admit(ScheduleRequest {
                                key: (),
                                work: "revoked-unsent-plan",
                                run_at: Instant::now(),
                            }).expect("open schedule");
                            continue;
                        }

                        // Pre-send race guard: any newly arrived receipt defers admission.
                        if let Some(item) = follow.try_recv() {
                            let _ = ingest_follow_item(
                                &mut control,
                                &collector,
                                source,
                                &mut processed_cut,
                                &mut processed_epoch,
                                &mut seen_layout,
                                &mut follow_closed,
                                &mut failure,
                                &mut stopping_at,
                                command.shutdown_timeout_ms,
                                item,
                            );
                            timer.admit(ScheduleRequest {
                                key: (),
                                work: "admission-history-catchup",
                                run_at: Instant::now(),
                            }).expect("open schedule");
                            continue;
                        }

                        let fresh = collector.cut();
                        if fresh.is_terminated() || !fresh.matches_publication(&processed_cut) {
                            timer.admit(ScheduleRequest {
                                key: (),
                                work: "admission-history-catchup",
                                run_at: Instant::now(),
                            }).expect("open schedule");
                            continue;
                        }

                        match control.build_request(&fresh, source, processed_epoch, &current) {
                            Ok(wire) if actuator.is_some() && !command.dry_run => {
                                let mut proposed = wire.expected.clone();
                                proposed.weights = wire.weights.clone();
                                control.begin_in_flight(&current, proposed);
                                pending_fut = Some(actuator.as_ref().expect("actuator")(wire));
                            }
                            result => {
                                if let Err(message) = result {
                                    sink(json!({
                                        "type": "longcat-admission-refused",
                                        "engine": "winstate-umbriel-conditional",
                                        "reason": message,
                                        "plan_id": current.plan.id,
                                    }))?;
                                }
                                control.finish(&current)?;
                                in_flight = None;
                                timer.admit(ScheduleRequest {
                                    key: (),
                                    work: "unsent-plan",
                                    run_at: Instant::now(),
                                }).expect("open schedule");
                            }
                        }
                    }

                    if let Some(due) = control.next_deadline() {
                        timer.admit(ScheduleRequest {
                            key: (),
                            work: "convergence-timer",
                            run_at: origin + Duration::from_millis(due),
                        }).expect("open schedule");
                    }
                }
                event = follow.recv(), if !follow_closed => {
                    match event {
                        Some(item) => {
                            let closed_cleanly = matches!(&item, Err(FollowEnd::Closed));
                            let _ = ingest_follow_item(
                                &mut control,
                                &collector,
                                source,
                                &mut processed_cut,
                                &mut processed_epoch,
                                &mut seen_layout,
                                &mut follow_closed,
                                &mut failure,
                                &mut stopping_at,
                                command.shutdown_timeout_ms,
                                item,
                            );
                            if pending_fut.is_none() && closed_cleanly {
                                break;
                            }
                        }
                        None => {
                            follow_closed = true;
                            control.lose("follow stream ended");
                            control.stopping = true;
                            stopping_at.get_or_insert(Instant::now() + Duration::from_millis(command.shutdown_timeout_ms));
                            processed_cut = collector.cut();
                            if pending_fut.is_none() {
                                break;
                            }
                        }
                    }
                    timer.admit(ScheduleRequest {
                        key: (),
                        work: "capture",
                        run_at: Instant::now(),
                    }).expect("open schedule");
                }
            }
        }
        Ok(())
    }
    .await;

    if let Some(current) = &in_flight {
        if pending_fut.is_some() {
            control.record(
                current,
                CommandOutcome::PossiblySent {
                    message: "runner stopped before native receipt; no replay".into(),
                },
            )?;
        }
        control.finish(current)?;
    }
    control.lose("runner lifecycle ended");
    let final_record = json!({
        "type": "longcat-stopped",
        "engine": "winstate-umbriel-conditional",
        "episodes": control.slots.values().map(|slot| json!({
            "phase": slot.episode.phase(),
            "baseline": slot.episode.baseline(),
            "requested_effect": slot.episode.requested(),
            "retained_effect_count": slot.episode.effects().len(),
        })).collect::<Vec<_>>(),
    });
    let final_output = sink(final_record);
    result.and(failure.map_or(Ok(()), Err)).and(final_output)
}

/// Folds one ordered `FollowReader` item into `control`, returning `false` if
/// the stream terminated.
#[allow(clippy::too_many_arguments)]
fn ingest_follow_item(
    control: &mut ConditionalControl,
    collector: &ReactiveCollector,
    source: SourceId,
    processed_cut: &mut Arc<DesktopCut>,
    processed_epoch: &mut Epoch,
    seen_layout: &mut bool,
    follow_closed: &mut bool,
    failure: &mut Option<io::Error>,
    stopping_at: &mut Option<Instant>,
    shutdown_timeout_ms: u64,
    item: Result<FollowItem, FollowEnd>,
) -> bool {
    match item {
        Ok(FollowItem::Initial(cut)) => {
            *processed_cut = cut;
            if let Some(src) = processed_cut.core.source(source) {
                *processed_epoch = src.epoch;
            }
            if ConditionalControl::has_layout(processed_cut, source) {
                *seen_layout = true;
                control.observe_cut(processed_cut, source, *processed_epoch);
            }
            true
        }
        Ok(FollowItem::Receipt(receipt)) => {
            *processed_cut = receipt.after.clone();
            if receipt.delta.source == source {
                *processed_epoch = receipt.delta.epoch;
            }
            let has_layout = ConditionalControl::has_layout(processed_cut, source);
            let lost_layout = *seen_layout && !has_layout;
            if has_layout {
                *seen_layout = true;
            }
            if let Some(disc) = &receipt.delta.discontinuity {
                let msg = match disc {
                    Discontinuity::Gap { cause } => format!("native gap: {cause}"),
                    Discontinuity::SourceReplaced(_) => "native source replaced".into(),
                    Discontinuity::Close { reason } => format!("native closed: {reason}"),
                };
                control.lose(&msg);
                control.stopping = true;
                failure.get_or_insert_with(|| io::Error::new(io::ErrorKind::ConnectionAborted, msg));
                stopping_at.get_or_insert(Instant::now() + Duration::from_millis(shutdown_timeout_ms));
            } else if lost_layout {
                control.lose("layout-state family rejected or cleared");
                control.stopping = true;
                failure.get_or_insert_with(|| {
                    io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "layout-state family invalidated",
                    )
                });
                stopping_at.get_or_insert(Instant::now() + Duration::from_millis(shutdown_timeout_ms));
            } else if has_layout {
                control.observe_cut(processed_cut, source, *processed_epoch);
            }
            true
        }
        Err(end) => {
            *follow_closed = true;
            let msg = format!("follow continuity ended: {end:?}");
            control.lose(&msg);
            control.stopping = true;
            if !matches!(end, FollowEnd::Closed) {
                failure.get_or_insert_with(|| io::Error::other(msg));
            }
            stopping_at.get_or_insert(Instant::now() + Duration::from_millis(shutdown_timeout_ms));
            *processed_cut = collector.cut();
            false
        }
    }
}

/// Standalone entry point for `zk longcat --backend winstate-umbriel --umbriel-control conditional`.
pub async fn run_standalone(
    command: &LongcatCommand,
    config: &LongcatConfig,
    sink: &mut impl FnMut(Value) -> io::Result<()>,
    stop: BoxFuture<'static, io::Result<()>>,
) -> io::Result<()> {
    let endpoint = match &command.socket {
        Some(path) => zk_umbriel::Endpoint::new(path.clone()),
        None => zk_umbriel::Discovery::from_env()
            .resolve()
            .map_err(io::Error::other)?,
    };
    let available = layout_state_available(&endpoint)
        .await
        .map_err(io::Error::other)?;
    if !available {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "explicit conditional control requires layout-state/layout-allocate; use ordinary stock control on the working line; no focus workaround",
        ));
    }

    let mut driver = UmbrielReactiveDriver::connect(
        endpoint.clone(),
        UmbrielReactiveOptions {
            selection: Selection::layout_state_only(),
            ..Default::default()
        },
    )
    .await
    .map_err(io::Error::other)?;

    let collector = driver.collector().clone();
    let follow = driver.follow();
    let source = driver.source_id();

    let (stop_driver_tx, mut stop_driver_rx) = oneshot::channel::<()>();
    let driver_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = &mut stop_driver_rx => break,
                step = driver.step() => {
                    match step {
                        Ok(StepOutcome::Observed { .. } | StepOutcome::Ignored) => {}
                        _ => break,
                    }
                }
            }
        }
        let _ = driver.close().await;
    });

    let actuator = (!command.dry_run).then(|| umbriel_actuator(endpoint));
    let result = drive(
        WinstateSource {
            collector,
            follow,
            source,
        },
        actuator,
        command,
        config,
        sink,
        stop,
    )
    .await;

    let _ = stop_driver_tx.send(());
    let shutdown = tokio::time::timeout(Duration::from_secs(3), driver_task)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "winstate driver shutdown deadline"))
        .and_then(|res| res.map_err(io::Error::other));

    result.and(shutdown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use umbriel_protocol::model::{
        LayoutBox, LayoutColumn, LayoutConstraints, LayoutGeometry, LayoutMember, LayoutState,
    };
    use winstate_model::{Cadence, Commit, CommitPayload, CommitTiming, CoreState, InstanceIdentity};
    use winstate_reactive::{LayoutWrites, Limits};
    use winstate_umbriel::model::UmbrielDecoder;

    fn make_state(
        active: Option<&str>,
        weights: [f64; 2],
        target_h: [i32; 2],
        committed_h: [i32; 2],
    ) -> LayoutState {
        let members = ["a", "b"]
            .into_iter()
            .map(|id| LayoutMember {
                id: id.into(),
                title_bar_height: 20,
                constraints: LayoutConstraints {
                    min_width: 1,
                    min_height: 70,
                    max_width: 0,
                    max_height: 520,
                },
                fullscreen: false,
                maximized: false,
                maximized_to_edges: false,
                floating: false,
            })
            .collect::<Vec<_>>();
        let geometry = ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| LayoutGeometry {
                id: id.into(),
                target_tile: LayoutBox {
                    x: 10,
                    y: 20 + (i as i32) * 340,
                    width: 624,
                    height: target_h[i] + 20,
                },
                target_content: LayoutBox {
                    x: 10,
                    y: 40 + (i as i32) * 340,
                    width: 624,
                    height: target_h[i],
                },
                committed_content: LayoutBox {
                    x: 0,
                    y: 0,
                    width: 624,
                    height: committed_h[i],
                },
            })
            .collect();
        LayoutState {
            version: 1,
            instance: "inst-1".into(),
            active: active.map(str::to_owned),
            unsupported_workspaces: Vec::new(),
            columns: vec![LayoutColumn {
                basis: LayoutBasis {
                    instance: "inst-1".into(),
                    workspace: "ws".into(),
                    output: "HEADLESS-1".into(),
                    column: 0,
                    axis: ProtoAxis::Vertical,
                    members,
                    weights: LayoutWeights {
                        rows: weights.to_vec(),
                        top: 10.0,
                        bottom: 20.0,
                    },
                    area: LayoutBox {
                        x: 0,
                        y: 0,
                        width: 1280,
                        height: 720,
                    },
                    edge_pad: 10,
                    gap: 12,
                    width_fraction: 0.5,
                    primary_extent: 624,
                    tabbed: false,
                    supported: true,
                },
                geometry,
                cross_span: 688,
                row_budget: 658,
                top_gap: 10,
                bottom_gap: 20,
            }],
        }
    }

    fn publish_state(
        collector: &ReactiveCollector,
        decoder: &mut UmbrielDecoder,
        source: SourceId,
        state: &LayoutState,
    ) {
        let mut raw = Vec::new();
        umbriel_protocol::codec::encode(state, &mut raw).unwrap();
        let seq = collector.next_seq();
        let epoch = collector.source_epoch(source);
        let commit = decoder
            .decode_layout_state(
                seq,
                source,
                epoch,
                CommitTiming {
                    received_mono_ns: seq.0 * 1_000_000,
                    wall_ns: None,
                    read_span: None,
                    cadence: Cadence::Events,
                },
                &raw,
            )
            .unwrap()
            .map_layout(|l| LayoutWrites {
                scrolling: l.scrolling,
                umbriel: l.umbriel,
            });
        collector.publish(commit).unwrap();
    }

    fn setup_collector() -> (Arc<ReactiveCollector>, SourceId, UmbrielDecoder) {
        let mut core = CoreState::new();
        core.mark_windows_not_selected();
        core.mark_workspaces_not_selected();
        core.mark_outputs_not_selected();
        core.mark_seats_not_selected();
        core.mark_groups_not_selected();
        let collector = Arc::new(ReactiveCollector::from_core(core, Limits::default()));
        let source = SourceId(1);
        collector
            .publish(Commit::new(
                CommitSeq(1),
                source,
                Epoch::INITIAL,
                CommitPayload::RegisterSource {
                    identity: InstanceIdentity::new("umbriel"),
                    continuous: true,
                },
            ))
            .unwrap();
        (collector, source, UmbrielDecoder::new())
    }

    fn test_cmd() -> LongcatCommand {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            cmd: LongcatCommand,
        }
        Cli::parse_from([
            "zk",
            "--backend",
            "winstate-umbriel",
            "--umbriel-control",
            "conditional",
            "--convergence-timeout-ms",
            "1500",
            "--shutdown-timeout-ms",
            "500",
        ])
        .cmd
    }

    #[tokio::test]
    async fn direct_winstate_conditional_emphasizes_observes_basis_and_restores_exact_raw_weights() {
        let (collector, source, mut decoder) = setup_collector();
        let follow = collector.follow();
        let raw_weights = [1.0_f64 / 11.0_f64, 10.0_f64 / 11.0_f64];
        let initial = make_state(Some("a"), raw_weights, [309, 309], [309, 309]);
        publish_state(&collector, &mut decoder, source, &initial);

        let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
        let sent_clone = Arc::clone(&sent);
        let collector_act = Arc::clone(&collector);
        let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
        let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
        let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
        let stop_tx_act = Arc::clone(&stop_tx);

        let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
            let sent = Arc::clone(&sent_clone);
            let collector = Arc::clone(&collector_act);
            let decoder = Arc::clone(&decoder_act);
            let stop_tx = Arc::clone(&stop_tx_act);
            async move {
                let call_idx = {
                    let mut guard = sent.lock().unwrap();
                    guard.push(wire.clone());
                    guard.len()
                };
                let targets: Vec<u32> = wire
                    .target_content_extents
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|&v| v as u32)
                    .collect();
                let mut accepted_basis = wire.expected.clone();
                accepted_basis.weights = wire.weights.clone();

                // After returning Handled, publish the observed new basis + converged geometry.
                let next_state = make_state(
                    if call_idx == 1 { Some("a") } else { None },
                    [wire.weights.rows[0], wire.weights.rows[1]],
                    [targets[0] as i32, targets[1] as i32],
                    [targets[0] as i32, targets[1] as i32],
                );
                let collector_bg = Arc::clone(&collector);
                let decoder_bg = Arc::clone(&decoder);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    {
                        let mut dec = decoder_bg.lock().unwrap();
                        publish_state(&collector_bg, &mut dec, source, &next_state);
                    }
                    if call_idx == 1 {
                        // Once settled, blur to trigger exact raw-weight restoration.
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        let mut blurred = next_state;
                        blurred.active = None;
                        let mut dec = decoder_bg.lock().unwrap();
                        publish_state(&collector_bg, &mut dec, source, &blurred);
                    } else {
                        // Once restored, stop cleanly.
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        if let Some(tx) = stop_tx.lock().unwrap().take() {
                            let _ = tx.send(Ok(()));
                        }
                    }
                });

                ConditionalTransmission::Handled(AcceptedColumn {
                    basis: accepted_basis,
                    target_contents: targets,
                })
            }
            .boxed()
        });

        let mut records = Vec::new();
        let mut sink = |val: Value| -> io::Result<()> {
            records.push(val);
            Ok(())
        };
        let cmd = test_cmd();
        let cfg = LongcatConfig::default();
        let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
        drive(
            WinstateSource {
                collector,
                follow,
                source,
            },
            Some(actuator),
            &cmd,
            &cfg,
            &mut sink,
            stop,
        )
        .await
        .unwrap();

        let requests = sent.lock().unwrap();
        assert_eq!(requests.len(), 2, "expected emphasize + restore, got {requests:?}");
        // Request 1: emphasize with exact 1/11 expected basis + expected_active = Some("a")
        assert_eq!(requests[0].expected_active.as_deref(), Some("a"));
        assert_eq!(
            requests[0].expected.weights.rows[0].to_bits(),
            raw_weights[0].to_bits()
        );
        // Request 2: restore with exact original 1/11 weights against accepted emphasis basis, no focus required
        assert_eq!(requests[1].expected_active, None);
        assert_eq!(requests[1].expected.weights, requests[0].weights);
        assert_eq!(
            requests[1].weights.rows[0].to_bits(),
            raw_weights[0].to_bits()
        );
        assert_eq!(
            requests[1].weights.rows[1].to_bits(),
            raw_weights[1].to_bits()
        );
        assert!(
            records.iter().any(|r| {
                r["type"] == "longcat" && r["groups"][0]["phase"] == "Restored"
            }),
            "expected episode to reach Restored before shutdown, records: {records:?}"
        );
    }

    #[tokio::test]
    async fn direct_winstate_conditional_revokes_authority_on_same_pixel_external_weight_edit() {
        let (collector, source, mut decoder) = setup_collector();
        let follow = collector.follow();
        let raw_weights = [1.0_f64 / 11.0_f64, 10.0_f64 / 11.0_f64];
        let initial = make_state(Some("a"), raw_weights, [309, 309], [309, 309]);
        publish_state(&collector, &mut decoder, source, &initial);

        let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
        let sent_clone = Arc::clone(&sent);
        let collector_act = Arc::clone(&collector);
        let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
        let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
        let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
        let stop_tx_act = Arc::clone(&stop_tx);

        let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
            let sent = Arc::clone(&sent_clone);
            let collector = Arc::clone(&collector_act);
            let decoder = Arc::clone(&decoder_act);
            let stop_tx = Arc::clone(&stop_tx_act);
            async move {
                sent.lock().unwrap().push(wire.clone());
                let targets: Vec<u32> = wire
                    .target_content_extents
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|&v| v as u32)
                    .collect();
                let mut accepted_basis = wire.expected.clone();
                accepted_basis.weights = wire.weights.clone();

                let settled = make_state(
                    Some("a"),
                    [wire.weights.rows[0], wire.weights.rows[1]],
                    [targets[0] as i32, targets[1] as i32],
                    [targets[0] as i32, targets[1] as i32],
                );
                let mut external_same_pixel = settled.clone();
                external_same_pixel.columns[0].basis.weights.rows[0] =
                    f64::from_bits(wire.weights.rows[0].to_bits() + 1);
                external_same_pixel.active = None;

                let collector_bg = Arc::clone(&collector);
                let decoder_bg = Arc::clone(&decoder);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    {
                        let mut dec = decoder_bg.lock().unwrap();
                        publish_state(&collector_bg, &mut dec, source, &settled);
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    {
                        let mut dec = decoder_bg.lock().unwrap();
                        publish_state(&collector_bg, &mut dec, source, &external_same_pixel);
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    if let Some(tx) = stop_tx.lock().unwrap().take() {
                        let _ = tx.send(Ok(()));
                    }
                });

                ConditionalTransmission::Handled(AcceptedColumn {
                    basis: accepted_basis,
                    target_contents: targets,
                })
            }
            .boxed()
        });

        let mut records = Vec::new();
        let mut sink = |val: Value| -> io::Result<()> {
            records.push(val);
            Ok(())
        };
        let cmd = test_cmd();
        let cfg = LongcatConfig::default();
        let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
        drive(
            WinstateSource {
                collector,
                follow,
                source,
            },
            Some(actuator),
            &cmd,
            &cfg,
            &mut sink,
            stop,
        )
        .await
        .unwrap();

        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "same-pixel external weight edit must prevent automatic restoration"
        );
        let stopped = records
            .iter()
            .find(|r| r["type"] == "longcat-stopped")
            .unwrap();
        assert_eq!(stopped["episodes"][0]["phase"], "Lost");
    }

    #[tokio::test]
    async fn direct_winstate_conditional_catches_queued_same_pixel_aba_edit_including_across_drain_boundary() {
        // Covers the exact Astra probe (external_same_pixel then settled under the same lock
        // before yielding) plus crossing the 8-item drain boundary in both directions.
        for (label, pre_dups, post_dups) in [
            ("astra-probe-B-then-A", 0usize, 1usize),
            ("across-8-boundary-A8-B-A", 8, 1),
            ("across-8-boundary-B-A9", 0, 9),
        ] {
            let (collector, source, mut decoder) = setup_collector();
            let follow = collector.follow();
            let raw_weights = [1.0_f64 / 11.0_f64, 10.0_f64 / 11.0_f64];
            let initial = make_state(Some("a"), raw_weights, [309, 309], [309, 309]);
            publish_state(&collector, &mut decoder, source, &initial);

            let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
            let sent_clone = Arc::clone(&sent);
            let collector_act = Arc::clone(&collector);
            let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
            let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
            let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
            let stop_tx_act = Arc::clone(&stop_tx);

            let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
                let sent = Arc::clone(&sent_clone);
                let collector = Arc::clone(&collector_act);
                let decoder = Arc::clone(&decoder_act);
                let stop_tx = Arc::clone(&stop_tx_act);
                async move {
                    let call_idx = {
                        let mut guard = sent.lock().unwrap();
                        guard.push(wire.clone());
                        guard.len()
                    };
                    if call_idx > 1 {
                        return ConditionalTransmission::Rejected(
                            "unexpected restore attempt after ABA edit".into(),
                        );
                    }
                    let targets: Vec<u32> = wire
                        .target_content_extents
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|&v| v as u32)
                        .collect();
                    let mut accepted_basis = wire.expected.clone();
                    accepted_basis.weights = wire.weights.clone();

                    let settled = make_state(
                        Some("a"),
                        [wire.weights.rows[0], wire.weights.rows[1]],
                        [targets[0] as i32, targets[1] as i32],
                        [targets[0] as i32, targets[1] as i32],
                    );
                    let mut external_same_pixel = settled.clone();
                    external_same_pixel.columns[0].basis.weights.rows[0] =
                        f64::from_bits(wire.weights.rows[0].to_bits() + 1);

                    let collector_bg = Arc::clone(&collector);
                    let decoder_bg = Arc::clone(&decoder);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        {
                            let mut dec = decoder_bg.lock().unwrap();
                            publish_state(&collector_bg, &mut dec, source, &settled);
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        {
                            // Publish B and return to A under the same lock before yielding!
                            let mut dec = decoder_bg.lock().unwrap();
                            for _ in 0..pre_dups {
                                publish_state(&collector_bg, &mut dec, source, &settled);
                            }
                            publish_state(&collector_bg, &mut dec, source, &external_same_pixel);
                            for _ in 0..post_dups {
                                publish_state(&collector_bg, &mut dec, source, &settled);
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        if let Some(tx) = stop_tx.lock().unwrap().take() {
                            let _ = tx.send(Ok(()));
                        }
                    });

                    ConditionalTransmission::Handled(AcceptedColumn {
                        basis: accepted_basis,
                        target_contents: targets,
                    })
                }
                .boxed()
            });

            let mut records = Vec::new();
            let mut sink = |val: Value| -> io::Result<()> {
                records.push(val);
                Ok(())
            };
            let cmd = test_cmd();
            let cfg = LongcatConfig::default();
            let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
            drive(
                WinstateSource {
                    collector,
                    follow,
                    source,
                },
                Some(actuator),
                &cmd,
                &cfg,
                &mut sink,
                stop,
            )
            .await
            .unwrap();

            assert_eq!(
                sent.lock().unwrap().len(),
                1,
                "{label}: queued same-pixel ABA edit must prevent automatic restoration"
            );
            let stopped = records
                .iter()
                .find(|r| r["type"] == "longcat-stopped")
                .unwrap();
            assert_eq!(stopped["episodes"][0]["phase"], "Lost", "{label}");
        }
    }

    #[tokio::test]
    async fn direct_winstate_conditional_duplicate_settled_basis_still_restores_cleanly() {
        let (collector, source, mut decoder) = setup_collector();
        let follow = collector.follow();
        let raw_weights = [1.0_f64 / 11.0_f64, 10.0_f64 / 11.0_f64];
        let initial = make_state(Some("a"), raw_weights, [309, 309], [309, 309]);
        publish_state(&collector, &mut decoder, source, &initial);

        let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
        let sent_clone = Arc::clone(&sent);
        let collector_act = Arc::clone(&collector);
        let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
        let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
        let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
        let stop_tx_act = Arc::clone(&stop_tx);

        let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
            let sent = Arc::clone(&sent_clone);
            let collector = Arc::clone(&collector_act);
            let decoder = Arc::clone(&decoder_act);
            let stop_tx = Arc::clone(&stop_tx_act);
            async move {
                let call_idx = {
                    let mut guard = sent.lock().unwrap();
                    guard.push(wire.clone());
                    guard.len()
                };
                let targets: Vec<u32> = wire
                    .target_content_extents
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|&v| v as u32)
                    .collect();
                let mut accepted_basis = wire.expected.clone();
                accepted_basis.weights = wire.weights.clone();

                let next_state = make_state(
                    if call_idx == 1 { Some("a") } else { None },
                    [wire.weights.rows[0], wire.weights.rows[1]],
                    [targets[0] as i32, targets[1] as i32],
                    [targets[0] as i32, targets[1] as i32],
                );
                let collector_bg = Arc::clone(&collector);
                let decoder_bg = Arc::clone(&decoder);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    {
                        let mut dec = decoder_bg.lock().unwrap();
                        publish_state(&collector_bg, &mut dec, source, &next_state);
                    }
                    if call_idx == 1 {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        {
                            // Publish 10 identical settled snapshots across the 8-item boundary.
                            let mut dec = decoder_bg.lock().unwrap();
                            for _ in 0..10 {
                                publish_state(&collector_bg, &mut dec, source, &next_state);
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        if let Some(tx) = stop_tx.lock().unwrap().take() {
                            let _ = tx.send(Ok(()));
                        }
                    }
                });

                ConditionalTransmission::Handled(AcceptedColumn {
                    basis: accepted_basis,
                    target_contents: targets,
                })
            }
            .boxed()
        });

        let mut records = Vec::new();
        let mut sink = |val: Value| -> io::Result<()> {
            records.push(val);
            Ok(())
        };
        let cmd = test_cmd();
        let cfg = LongcatConfig::default();
        let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
        drive(
            WinstateSource {
                collector,
                follow,
                source,
            },
            Some(actuator),
            &cmd,
            &cfg,
            &mut sink,
            stop,
        )
        .await
        .unwrap();

        let requests = sent.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "duplicate identical settled snapshots must NOT revoke authority"
        );
        assert_eq!(
            requests[1].weights.rows[0].to_bits(),
            raw_weights[0].to_bits()
        );
        assert!(
            records
                .iter()
                .any(|r| r["type"] == "longcat" && r["groups"][0]["phase"] == "Restored"),
            "expected episode to reach Restored cleanly"
        );
    }

    #[tokio::test]
    async fn direct_winstate_conditional_in_flight_excursion_stays_lost_after_late_handled_receipt() {
        let (collector, source, mut decoder) = setup_collector();
        let follow = collector.follow();
        let raw_weights = [1.0_f64 / 11.0_f64, 10.0_f64 / 11.0_f64];
        let initial = make_state(Some("a"), raw_weights, [309, 309], [309, 309]);
        publish_state(&collector, &mut decoder, source, &initial);

        let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
        let sent_clone = Arc::clone(&sent);
        let collector_act = Arc::clone(&collector);
        let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
        let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
        let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
        let stop_tx_act = Arc::clone(&stop_tx);

        let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
            let sent = Arc::clone(&sent_clone);
            let collector = Arc::clone(&collector_act);
            let decoder = Arc::clone(&decoder_act);
            let stop_tx = Arc::clone(&stop_tx_act);
            async move {
                sent.lock().unwrap().push(wire.clone());
                let targets: Vec<u32> = wire
                    .target_content_extents
                    .as_ref()
                    .unwrap()
                    .iter()
                    .map(|&v| v as u32)
                    .collect();
                let mut accepted_basis = wire.expected.clone();
                accepted_basis.weights = wire.weights.clone();

                let proposed = make_state(
                    Some("a"),
                    [wire.weights.rows[0], wire.weights.rows[1]],
                    [targets[0] as i32, targets[1] as i32],
                    [targets[0] as i32, targets[1] as i32],
                );
                let mut excursion = proposed.clone();
                excursion.columns[0].basis.weights.rows[0] =
                    f64::from_bits(wire.weights.rows[0].to_bits() + 1);

                // While RPC is still awaiting its reply: observe proposed, then external excursion,
                // then return to proposed — THEN return Handled(proposed) late!
                {
                    let mut dec = decoder.lock().unwrap();
                    publish_state(&collector, &mut dec, source, &proposed);
                    publish_state(&collector, &mut dec, source, &excursion);
                    publish_state(&collector, &mut dec, source, &proposed);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
                let stop_bg = Arc::clone(&stop_tx);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    if let Some(tx) = stop_bg.lock().unwrap().take() {
                        let _ = tx.send(Ok(()));
                    }
                });
                ConditionalTransmission::Handled(AcceptedColumn {
                    basis: accepted_basis,
                    target_contents: targets,
                })
            }
            .boxed()
        });

        let mut records = Vec::new();
        let mut sink = |val: Value| -> io::Result<()> {
            records.push(val);
            Ok(())
        };
        let cmd = test_cmd();
        let cfg = LongcatConfig::default();
        let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
        drive(
            WinstateSource {
                collector,
                follow,
                source,
            },
            Some(actuator),
            &cmd,
            &cfg,
            &mut sink,
            stop,
        )
        .await
        .unwrap();

        assert_eq!(sent.lock().unwrap().len(), 1, "late Handled must not revive authority");
        let stopped = records
            .iter()
            .find(|r| r["type"] == "longcat-stopped")
            .unwrap();
        assert_eq!(stopped["episodes"][0]["phase"], "Lost");
        assert_eq!(
            stopped["episodes"][0]["requested_effect"]["group_command"],
            "Handled",
            "late Handled receipt must still settle the transmission record"
        );
    }

    #[tokio::test]
    async fn direct_winstate_conditional_withholds_sub_005_baseline_and_allows_005() {
        // 1. Sub-0.05 (0.049): observed losslessly in winstate-umbriel, withheld by Longcat (0 calls).
        {
            let (collector, source, mut decoder) = setup_collector();
            let follow = collector.follow();
            let sub_state = make_state(Some("a"), [0.049, 0.951], [309, 309], [309, 309]);
            let validated = validate_layout_column(&sub_state.columns[0]).unwrap();
            assert_eq!(validated.weights.rows[0].get().to_bits(), 0.049_f64.to_bits());
            publish_state(&collector, &mut decoder, source, &sub_state);

            let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
            let sent_clone = Arc::clone(&sent);
            let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
                let sent = Arc::clone(&sent_clone);
                async move {
                    sent.lock().unwrap().push(wire);
                    ConditionalTransmission::Rejected("should never be called".into())
                }
                .boxed()
            });

            let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
            let mut stop_tx = Some(stop_tx);
            let mut records = Vec::new();
            let mut sink = |val: Value| -> io::Result<()> {
                let ready = val["type"] == "longcat" && val["ready"] == true;
                records.push(val);
                if ready
                    && let Some(tx) = stop_tx.take()
                {
                    let _ = tx.send(Ok(()));
                }
                Ok(())
            };
            let cmd = test_cmd();
            let cfg = LongcatConfig::default();
            let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
            drive(
                WinstateSource {
                    collector,
                    follow,
                    source,
                },
                Some(actuator),
                &cmd,
                &cfg,
                &mut sink,
                stop,
            )
            .await
            .unwrap();

            assert_eq!(
                sent.lock().unwrap().len(),
                0,
                "must withhold restore-dependent emphasis below 0.05 floor"
            );
            assert!(
                records.iter().any(|r| {
                    r["type"] == "longcat"
                        && r["unsupported"]
                            .as_str()
                            .is_some_and(|s| s.contains("0.049") && s.contains("0.05"))
                }),
                "expected clear restore floor refusal in unsupported, records: {records:?}"
            );
        }

        // 2. Exactly 0.05: proceeds normally with emphasis + restore.
        {
            let (collector, source, mut decoder) = setup_collector();
            let follow = collector.follow();
            let floor_weights = [0.05_f64, 0.95_f64];
            let initial = make_state(Some("a"), floor_weights, [309, 309], [309, 309]);
            publish_state(&collector, &mut decoder, source, &initial);

            let sent = Arc::new(Mutex::new(Vec::<LayoutAllocation>::new()));
            let sent_clone = Arc::clone(&sent);
            let collector_act = Arc::clone(&collector);
            let decoder_act = Arc::new(Mutex::new(UmbrielDecoder::new()));
            let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
            let stop_tx = Arc::new(Mutex::new(Some(stop_tx)));
            let stop_tx_act = Arc::clone(&stop_tx);

            let actuator: ConditionalActuator = Arc::new(move |wire: LayoutAllocation| {
                let sent = Arc::clone(&sent_clone);
                let collector = Arc::clone(&collector_act);
                let decoder = Arc::clone(&decoder_act);
                let stop_tx = Arc::clone(&stop_tx_act);
                async move {
                    let call_idx = {
                        let mut guard = sent.lock().unwrap();
                        guard.push(wire.clone());
                        guard.len()
                    };
                    let targets: Vec<u32> = wire
                        .target_content_extents
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|&v| v as u32)
                        .collect();
                    let mut accepted_basis = wire.expected.clone();
                    accepted_basis.weights = wire.weights.clone();
                    let next_state = make_state(
                        if call_idx == 1 { Some("a") } else { None },
                        [wire.weights.rows[0], wire.weights.rows[1]],
                        [targets[0] as i32, targets[1] as i32],
                        [targets[0] as i32, targets[1] as i32],
                    );
                    let collector_bg = Arc::clone(&collector);
                    let decoder_bg = Arc::clone(&decoder);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        {
                            let mut dec = decoder_bg.lock().unwrap();
                            publish_state(&collector_bg, &mut dec, source, &next_state);
                        }
                        if call_idx == 1 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            if let Some(tx) = stop_tx.lock().unwrap().take() {
                                let _ = tx.send(Ok(()));
                            }
                        }
                    });
                    ConditionalTransmission::Handled(AcceptedColumn {
                        basis: accepted_basis,
                        target_contents: targets,
                    })
                }
                .boxed()
            });

            let mut records = Vec::new();
            let mut sink = |val: Value| -> io::Result<()> {
                records.push(val);
                Ok(())
            };
            let cmd = test_cmd();
            let cfg = LongcatConfig::default();
            let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
            drive(
                WinstateSource {
                    collector,
                    follow,
                    source,
                },
                Some(actuator),
                &cmd,
                &cfg,
                &mut sink,
                stop,
            )
            .await
            .unwrap();

            let requests = sent.lock().unwrap();
            assert_eq!(requests.len(), 2, "0.05 baseline weight must emphasize and restore");
            assert_eq!(requests[1].weights.rows[0].to_bits(), 0.05_f64.to_bits());
        }
    }
}
