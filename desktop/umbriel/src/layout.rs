//! Native layout authority and allocation compilation, powered by
//! `winstate-layout-umbriel` and `winstate-umbriel`. Opaque semantic-model
//! payloads are produced and consumed here; no other adapter interprets them.
use std::sync::Arc;
use umbriel_protocol::{codec, model::*};
use winstate_layout_umbriel::{
    ColumnIneligible, SecondaryAxis as WinstateSecondaryAxis, UmbrielActiveFocus, UmbrielColumn,
    UmbrielColumnRef, UmbrielLayoutOutcome,
};
use winstate_model::SourceId as WinstateSourceId;
use winstate_reactive::DesktopCut;
use winstate_umbriel::model::{
    ModelError, layout_state_available, to_protocol_layout_basis, validate_layout_column,
};
use zk_desktop::*;

/// Current Umbriel `ScrollingLayout::setColumnWeights` minimum row weight floor.
///
/// Positive raw weights below this floor are valid observed state and preserved
/// losslessly by Winstate, but cannot currently be submitted back to
/// `layout-allocate` on restore without clamping.
pub const COMPOSITOR_MIN_ROW_WEIGHT: f64 = 0.05;

/// Verifies that raw native weights can be submitted back to the compositor's
/// current `setColumnWeights` write floor (`>= 0.05`) without clamping.
pub fn check_restorable_weights(weights: &LayoutWeights) -> Result<(), String> {
    if weights.rows.is_empty() {
        return Err("baseline column has no row weights to restore".into());
    }
    if !weights.top.is_finite()
        || weights.top < 0.0
        || !weights.bottom.is_finite()
        || weights.bottom < 0.0
    {
        return Err("baseline edge weights are not restorable on the current compositor".into());
    }
    let mut total = weights.top + weights.bottom;
    for (row, &weight) in weights.rows.iter().enumerate() {
        if !weight.is_finite() || weight < COMPOSITOR_MIN_ROW_WEIGHT {
            return Err(format!(
                "baseline row {row} weight {weight} is below compositor restore floor ({COMPOSITOR_MIN_ROW_WEIGHT}); withholding restore-dependent emphasis rather than clamping"
            ));
        }
        total += weight;
    }
    if !total.is_finite() {
        return Err(
            "baseline weight sum is not finite; withholding restore-dependent emphasis".into(),
        );
    }
    Ok(())
}

fn encode(value: &impl serde::Serialize) -> Result<Arc<[u8]>, String> {
    let mut bytes = Vec::new();
    codec::encode(value, &mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.into())
}

#[derive(Debug)]
enum ProjectionError {
    Ineligible(ColumnIneligible),
    Encode(String),
}

fn allocation_from_column(
    col: &UmbrielColumn,
    basis: LayoutBasis,
) -> Result<ConditionalAllocation, ProjectionError> {
    let alloc = col
        .check_allocatable()
        .map_err(ProjectionError::Ineligible)?;
    let mut context = basis.clone();
    context.weights = LayoutWeights {
        rows: Vec::new(),
        top: 0.0,
        bottom: 0.0,
    };
    let restore_refusal = check_restorable_weights(&basis.weights).err();
    let members = alloc
        .member_bounds
        .into_iter()
        .map(|b| AllocationMember {
            target_content: b.target_content,
            decoration: b.decoration,
            minimum: b.min_eff,
            maximum: b.max_eff,
        })
        .collect();
    Ok(ConditionalAllocation {
        basis: encode(&basis).map_err(ProjectionError::Encode)?,
        context: encode(&context).map_err(ProjectionError::Encode)?,
        restore_payload: encode(&basis.weights).map_err(ProjectionError::Encode)?,
        content_budget: alloc.content_budget,
        members,
        edge_gaps: (col.top_gap as u32, col.bottom_gap as u32),
        restore_refusal,
    })
}

/// Projects one coupled Winstate [`UmbrielColumnRef`] into ZK's
/// [`ConditionalAllocation`], using Winstate's canonical solver-feasibility
/// check (`check_allocatable`) and lossless CAS basis reconstruction
/// (`to_protocol_layout_basis`).
pub fn allocation_from_winstate(col_ref: UmbrielColumnRef<'_>) -> Result<ConditionalAllocation, String> {
    allocation_from_column(col_ref.column(), to_protocol_layout_basis(col_ref)).map_err(|e| match e {
        ProjectionError::Ineligible(err) => err.to_string(),
        ProjectionError::Encode(err) => err,
    })
}

/// Validates and projects a standalone wire [`LayoutColumn`] (e.g. from a
/// `LayoutAllocationResult` receipt or unit test) directly through Winstate's
/// typed `validate_layout_column` + `check_allocatable` pipeline without
/// synthesizing a `LayoutState` or `CoreState`.
pub fn allocation(column: &LayoutColumn) -> Result<ConditionalAllocation, String> {
    let validated = validate_layout_column(column).map_err(|e| e.to_string())?;
    allocation_from_column(validated.column(), validated.to_protocol_basis()).map_err(|e| match e {
        ProjectionError::Ineligible(err) => err.to_string(),
        ProjectionError::Encode(err) => err,
    })
}

/// Computes the exact serialized post-commit `LayoutBasis` bytes expected if
/// `request` is accepted by the compositor, so the runner can distinguish its
/// own in-flight commit from third-party excursions before the RPC reply returns.
pub fn expected_post_commit_basis(request: &GroupAllocationRequest) -> Result<Arc<[u8]>, String> {
    let wire = compile(request)?;
    let mut proposed = wire.expected;
    proposed.weights = wire.weights;
    encode(&proposed)
}

/// Projects a live Winstate [`DesktopCut`] (running in `layout-state`-only mode)
/// into ZK's [`DesktopCapture`].
pub(crate) fn project_from_cut(
    capture: &mut DesktopCapture,
    cut: &DesktopCut,
    source: WinstateSourceId,
) -> Result<(), String> {
    let view = cut.view(source);
    let scope = capture.scope.clone();

    capture.active_window = match view.umbriel_active() {
        UmbrielActiveFocus::Observed(Some(id)) => Some(WindowKey {
            scope: scope.clone(),
            native: NativeId::Text(id.as_str().to_owned()),
        }),
        UmbrielActiveFocus::Observed(None)
        | UmbrielActiveFocus::Waiting
        | UmbrielActiveFocus::Lost => None,
    };

    let Some(src_inputs) = cut.layouts.umbriel.for_source(source) else {
        return Ok(());
    };

    for ws_id in src_inputs.inputs().keys() {
        let checked = view.native_umbriel(ws_id);
        let layout = match checked.outcome {
            UmbrielLayoutOutcome::Supported(layout) => layout,
            UmbrielLayoutOutcome::Unsupported { .. } => continue,
            UmbrielLayoutOutcome::Invalid(err) => return Err(err.to_string()),
            UmbrielLayoutOutcome::MissingEvidence(_) | UmbrielLayoutOutcome::RetiredLife => {
                continue;
            }
        };

        for col_ref in layout.column_refs() {
            let workspace = WorkspaceKey {
                scope: scope.clone(),
                native: NativeId::Text(col_ref.workspace().as_str().to_owned()),
            };
            let key = GroupKey {
                workspace: workspace.clone(),
                position: NativeId::Number(col_ref.column as u64),
            };
            capture.workspaces.insert(
                workspace.clone(),
                WorkspaceView {
                    key: workspace.clone(),
                    name: None,
                    output: Some(col_ref.output.as_str().to_owned()),
                    active: false,
                    focused: false,
                    layout: Some("scrolling".into()),
                    geometry: None,
                    grouping: Evidence::Reported,
                },
            );
            let mut members = Vec::with_capacity(col_ref.members.len());
            for member in &col_ref.members {
                let id = WindowKey {
                    scope: scope.clone(),
                    native: NativeId::Text(member.id.as_str().to_owned()),
                };
                members.push(id.clone());
                capture.windows.insert(
                    id.clone(),
                    WindowView {
                        key: id.clone(),
                        workspace: Some(workspace.clone()),
                        group: Some(key.clone()),
                        output: None,
                        presentation: Presentation::default(),
                        placement: if member.floating {
                            Placement::Floating
                        } else {
                            Placement::Tiled
                        },
                        title: None,
                        app_id: None,
                        pid: None,
                        active: capture.active_window.as_ref() == Some(&id),
                        geometry: Geometry {
                            content_size: Some(Size {
                                width: member.geometry.committed_content.width as f64,
                                height: member.geometry.committed_content.height as f64,
                            }),
                            tile_size: Some(Size {
                                width: member.geometry.target_tile.width as f64,
                                height: member.geometry.target_tile.height as f64,
                            }),
                            target_position: Some(Point {
                                x: member.geometry.target_content.x as f64,
                                y: member.geometry.target_content.y as f64,
                            }),
                            ..Geometry::default()
                        },
                    },
                );
            }

            // Keep observation separate from column-level solver eligibility:
            // cramped/tabbed/unsupported columns keep their observed members
            // and record a column-local refusal, while unexpected encoding
            // errors propagate instead of being swallowed.
            match allocation_from_column(col_ref.column(), to_protocol_layout_basis(col_ref)) {
                Ok(evidence) => {
                    if capture
                        .groups
                        .insert(
                            key.clone(),
                            GroupView {
                                key: key.clone(),
                                members,
                                secondary_axis: Some(match col_ref.axis {
                                    WinstateSecondaryAxis::Vertical => Axis::Vertical,
                                    WinstateSecondaryAxis::Horizontal => Axis::Horizontal,
                                }),
                                edge_eligibility: EdgeEligibility::NotSupported,
                                membership: Evidence::Reported,
                                bounds: None,
                                geometry_evidence: Evidence::Reported,
                            },
                        )
                        .is_some()
                    {
                        return Err("duplicate native column".into());
                    }
                    capture.allocations.insert(key, evidence);
                }
                Err(ProjectionError::Ineligible(err)) => {
                    capture.allocation_refusals.insert(key, err.to_string());
                }
                Err(ProjectionError::Encode(err)) => return Err(err),
            }
        }
    }
    Ok(())
}

pub fn compile(request: &GroupAllocationRequest) -> Result<LayoutAllocation, String> {
    let basis: LayoutBasis = codec::decode(&request.expected).map_err(|e| e.to_string())?;
    if request.group.workspace.scope.source.backend != Backend::Umbriel
        || request.group.workspace.native != NativeId::Text(basis.workspace.clone())
        || request.group.position != NativeId::Number(basis.column as u64)
        || basis.axis != SecondaryAxis::Vertical
        || !basis.supported
        || request.targets.len() != basis.members.len()
    {
        return Err("native allocation target/context mismatch".into());
    }
    let expected_active = request
        .expected_active
        .as_ref()
        .map(|id| match &id.native {
            NativeId::Text(value)
                if id.scope == request.group.workspace.scope
                    && basis.members.iter().any(|m| &m.id == value) =>
            {
                Ok(value.clone())
            }
            _ => Err("active target is not a native group member".to_string()),
        })
        .transpose()?;
    let target = expected_active
        .clone()
        .unwrap_or_else(|| basis.members[0].id.clone());
    let weights = if let Some(payload) = &request.restore_payload {
        codec::decode(payload).map_err(|e| e.to_string())?
    } else {
        LayoutWeights {
            rows: request
                .targets
                .iter()
                .zip(&basis.members)
                .map(|(extent, member)| f64::from(*extent) + f64::from(member.title_bar_height))
                .collect(),
            top: request.edge_gaps.0 as f64,
            bottom: request.edge_gaps.1 as f64,
        }
    };
    let target_content_extents = Some(
        request
            .targets
            .iter()
            .map(|v| i32::try_from(*v).map_err(|_| "target overflow".to_string()))
            .collect::<Result<_, _>>()?,
    );
    Ok(LayoutAllocation {
        target,
        expected: basis,
        weights,
        expected_active,
        target_content_extents,
    })
}

#[derive(Debug)]
pub enum Transmission {
    Handled(ConditionalAllocation),
    Unsent(String),
    Rejected(String),
    PossiblySent(String),
}

pub async fn available(endpoint: &umbriel_client::Endpoint) -> Result<bool, umbriel_client::Error> {
    match layout_state_available(endpoint).await {
        Ok(avail) => Ok(avail),
        Err(ModelError::Client(err)) => Err(err),
        Err(ModelError::Io(err)) => Err(umbriel_client::Error::Connect(err)),
        Err(err) => Err(umbriel_client::Error::Remote(err.to_string())),
    }
}

pub async fn execute(
    endpoint: &umbriel_client::Endpoint,
    request: GroupAllocationRequest,
) -> Transmission {
    let wire = match compile(&request) {
        Ok(wire) => wire,
        Err(e) => return Transmission::Unsent(e),
    };
    let result: Result<LayoutAllocationResult, _> = endpoint
        .query(wire.request(), &umbriel_client::Options::default())
        .await;
    match result {
        Ok(reply) => {
            let checked = (|| {
                if reply.version != 1
                    || reply.previous_weights != wire.expected.weights
                    || reply.accepted.basis.weights != wire.weights
                {
                    return Err("invalid native allocation receipt".into());
                }
                let accepted = allocation(&reply.accepted)?;
                let mut expected_context = wire.expected.clone();
                expected_context.weights = LayoutWeights {
                    rows: Vec::new(),
                    top: 0.0,
                    bottom: 0.0,
                };
                if accepted.context != encode(&expected_context)?
                    || accepted
                        .members
                        .iter()
                        .map(|m| m.target_content)
                        .collect::<Vec<_>>()
                        != request.targets
                {
                    return Err("native receipt changed context or targets".into());
                }
                Ok(accepted)
            })();
            match checked {
                Ok(value) => Transmission::Handled(value),
                Err(e) => Transmission::PossiblySent(e),
            }
        }
        Err(umbriel_client::Error::Remote(message)) => Transmission::Rejected(message),
        Err(
            error @ (umbriel_client::Error::Connect(_)
            | umbriel_client::Error::ConnectTimeout
            | umbriel_client::Error::Admission(_)
            | umbriel_client::Error::TimedOut {
                possibly_sent: false,
                ..
            }),
        ) => Transmission::Unsent(error.to_string()),
        Err(error) => Transmission::PossiblySent(error.to_string()),
    }
}
