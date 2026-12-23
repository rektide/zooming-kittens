use super::*;
use zk_desktop::*;
use zk_longcat::{Phase, PlanKind};

fn capture() -> DesktopCapture {
    let scope = Scope {
        source: SourceId::new(Backend::Umbriel, "test"),
        epoch: Epoch(1),
    };
    let workspace = WorkspaceKey {
        scope: scope.clone(),
        native: NativeId::Text("ws".into()),
    };
    let group = GroupKey {
        workspace: workspace.clone(),
        position: NativeId::Number(0),
    };
    let mut capture = DesktopCapture::empty(
        scope.clone(),
        Capabilities {
            reported_groups: true,
            height_by_id: false,
            relative_edge_by_id: false,
            atomic_multiwindow: true,
            native_revision_precondition: false,
            exact_restore: true,
        },
    );
    capture.control_status = Some(FamilyStatus {
        stamp: Some(FamilyStamp {
            epoch: Epoch(1),
            position: 1,
        }),
        health: Health::Current,
    });
    capture.version.0 = 1;
    let members = ["a", "b"]
        .into_iter()
        .map(|id| WindowKey {
            scope: scope.clone(),
            native: NativeId::Text(id.into()),
        })
        .collect::<Vec<_>>();
    // Native constraints can produce a baseline whose pixel total differs from
    // the conserving content budget. It must still be restored as native state.
    for (id, height) in members.iter().zip([400.0, 220.0]) {
        capture.windows.insert(
            id.clone(),
            WindowView {
                key: id.clone(),
                workspace: Some(workspace.clone()),
                group: Some(group.clone()),
                output: None,
                presentation: Presentation::default(),
                placement: Placement::Tiled,
                title: None,
                app_id: None,
                pid: None,
                active: id == &members[0],
                geometry: Geometry {
                    content_size: Some(Size {
                        width: 600.0,
                        height,
                    }),
                    tile_size: Some(Size {
                        width: 600.0,
                        height: height + 20.0,
                    }),
                    ..Geometry::default()
                },
            },
        );
    }
    capture.active_window = Some(members[0].clone());
    capture.workspaces.insert(
        workspace.clone(),
        WorkspaceView {
            key: workspace,
            name: None,
            output: Some("OUT".into()),
            active: true,
            focused: true,
            layout: Some("scrolling".into()),
            geometry: None,
            grouping: Evidence::Reported,
        },
    );
    capture.groups.insert(
        group.clone(),
        GroupView {
            key: group.clone(),
            members,
            secondary_axis: Some(Axis::Vertical),
            edge_eligibility: EdgeEligibility::NotSupported,
            membership: Evidence::Reported,
            bounds: None,
            geometry_evidence: Evidence::Reported,
        },
    );
    capture.allocations.insert(
        group,
        ConditionalAllocation {
            basis: Arc::from(&b"original-basis"[..]),
            context: Arc::from(&b"context"[..]),
            restore_payload: Arc::from(&b"raw-original-weights"[..]),
            content_budget: 618,
            members: vec![
                AllocationMember {
                    target_content: 400,
                    decoration: 20,
                    minimum: 50,
                    maximum: None,
                },
                AllocationMember {
                    target_content: 220,
                    decoration: 20,
                    minimum: 50,
                    maximum: None,
                },
            ],
            edge_gaps: (10, 20),
            restore_refusal: None,
        },
    );
    capture
}

fn changed(
    capture: &DesktopCapture,
    sequence: &Sequence,
    basis: &'static [u8],
) -> (DesktopCapture, ConditionalAllocation) {
    let mut next = capture.clone();
    next.version.0 += 1;
    let allocation = next.allocations.get_mut(&sequence.key).unwrap();
    allocation.basis = Arc::from(basis);
    for (member, target) in allocation.members.iter_mut().zip(&sequence.plan.targets) {
        member.target_content = target.extent;
    }
    let allocation = allocation.clone();
    for (id, target) in next.groups[&sequence.key]
        .members
        .iter()
        .zip(&sequence.plan.targets)
    {
        next.windows
            .get_mut(id)
            .unwrap()
            .geometry
            .content_size
            .as_mut()
            .unwrap()
            .height = f64::from(target.extent);
    }
    (next, allocation)
}

#[test]
fn group_receipt_restores_native_targets_and_original_weights_not_conserving_pixels() {
    let initial = capture();
    let mut control = Control::new(&LongcatConfig::default(), false, 1500);
    let (_, some) = control.evaluate(&initial, 0, None, "initial").unwrap();
    let emphasize = some.unwrap();
    assert!(emphasize.group_submission);
    assert_eq!(
        emphasize.plan.targets.iter().map(|t| t.extent).sum::<u32>(),
        618
    );
    let native::Request::Group(request) = control.request(&initial, &emphasize).unwrap() else {
        panic!("not group")
    };
    assert!(request.restore_payload.is_none());
    assert_eq!(request.edge_gaps, (10, 20));
    let (applied, receipt) = changed(&initial, &emphasize, b"accepted-emphasis");
    control.accept_group(&emphasize, receipt).unwrap();
    control.finish(&emphasize).unwrap();
    // Reply alone cannot settle before its basis is observed.
    assert!(
        control
            .evaluate(&initial, 1, None, "old capture")
            .unwrap()
            .1
            .is_none()
    );
    control.evaluate(&applied, 2, None, "applied").unwrap();
    let slot = &control.slots[&emphasize.key];
    assert_eq!(slot.episode.phase(), Phase::Settled);
    let effect = slot.episode.requested().unwrap();
    assert!(effect.commands.is_empty());
    assert_eq!(effect.group_command, Some(CommandOutcome::Handled));
    assert_eq!(
        slot.episode
            .baseline()
            .allocation
            .extents
            .iter()
            .sum::<u32>(),
        618
    );
    let mut blurred = applied.clone();
    blurred.version.0 += 1;
    blurred.active_window = None;
    let (_, restore) = control.evaluate(&blurred, 3, None, "blur").unwrap();
    let restore = restore.unwrap();
    assert_eq!(restore.plan.kind, PlanKind::Restore);
    assert_eq!(
        restore
            .plan
            .targets
            .iter()
            .map(|t| t.extent)
            .collect::<Vec<_>>(),
        [400, 220]
    );
    let native::Request::Group(request) = control.request(&blurred, &restore).unwrap() else {
        panic!("not group")
    };
    assert_eq!(&*request.expected, b"accepted-emphasis");
    assert_eq!(&*request.restore_payload.unwrap(), b"raw-original-weights");
    assert!(request.expected_active.is_none());
    let (restored, receipt) = changed(&blurred, &restore, b"accepted-restore");
    control.accept_group(&restore, receipt).unwrap();
    control.finish(&restore).unwrap();
    control.evaluate(&restored, 4, None, "restore").unwrap();
    assert_eq!(control.slots[&restore.key].episode.phase(), Phase::Restored);
}

#[test]
fn same_pixel_external_basis_change_and_uncertain_send_revoke_native_authority() {
    for uncertain in [false, true] {
        let initial = capture();
        let mut control = Control::new(&LongcatConfig::default(), false, 1500);
        let sequence = control
            .evaluate(&initial, 0, None, "initial")
            .unwrap()
            .1
            .unwrap();
        let (mut applied, receipt) = changed(&initial, &sequence, b"accepted");
        if uncertain {
            control
                .record(
                    &sequence,
                    CommandOutcome::PossiblySent {
                        message: "lost reply".into(),
                    },
                )
                .unwrap();
            control.finish(&sequence).unwrap();
        } else {
            control.accept_group(&sequence, receipt).unwrap();
            control.finish(&sequence).unwrap();
            control.evaluate(&applied, 1, None, "settled").unwrap();
            applied.allocations.get_mut(&sequence.key).unwrap().basis =
                Arc::from(&b"external-same-pixels"[..]);
        }
        applied.active_window = None;
        applied.version.0 += 1;
        assert!(
            control
                .evaluate(&applied, 2, None, "external/lost")
                .unwrap()
                .1
                .is_none()
        );
        assert_eq!(control.slots[&sequence.key].episode.phase(), Phase::Lost);
        assert!(control.request(&applied, &sequence).is_err());
    }
}

fn umbriel_test_cmd() -> LongcatCommand {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        cmd: LongcatCommand,
    }
    Cli::parse_from([
        "zk",
        "--backend",
        "umbriel",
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
async fn runner_drive_catches_queued_same_pixel_aba_edit_including_across_drain_boundary() {
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;

    // Test three orderings after emphasis settles at basis A:
    // 1. Immediate B then A before yielding
    // 2. 8 duplicate A's, then B, then A (B crosses the 8-item drain boundary)
    // 3. B, then 9 duplicate A's (B in first batch, final A in second batch)
    for (label, pre_dups, post_dups) in [
        ("immediate-BA", 0usize, 1usize),
        ("across-8-boundary-A8-B-A", 8, 1),
        ("across-8-boundary-B-A9", 0, 9),
    ] {
        let initial = Arc::new(capture());
        let (publisher, observer) = Publisher::new(initial.clone(), 64);
        let publisher = Arc::new(publisher);
        let pub_exec = Arc::clone(&publisher);

        let calls = Arc::new(Mutex::new(Vec::<GroupAllocationRequest>::new()));
        let calls_exec = Arc::clone(&calls);
        let settled_capture: Arc<Mutex<Option<DesktopCapture>>> = Arc::new(Mutex::new(None));
        let settled_exec = Arc::clone(&settled_capture);

        let executor: Executor = Arc::new(move |request| {
            let calls = Arc::clone(&calls_exec);
            let publisher = Arc::clone(&pub_exec);
            let settled_slot = Arc::clone(&settled_exec);
            let initial = Arc::clone(&initial);
            async move {
                let native::Request::Group(req) = request else {
                    panic!("expected group request");
                };
                let idx = {
                    let mut guard = calls.lock().unwrap();
                    guard.push(req.clone());
                    guard.len()
                };
                if idx > 1 {
                    return native::Transmission::Rejected("unexpected restore attempt".into());
                }
                let mut next = (*initial).clone();
                next.version.0 += 1;
                let alloc = next.allocations.get_mut(&req.group).unwrap();
                alloc.basis = Arc::from(&b"accepted-emphasis"[..]);
                for (m, &t) in alloc.members.iter_mut().zip(&req.targets) {
                    m.target_content = t;
                }
                let receipt = alloc.clone();
                for (id, &t) in next.groups[&req.group].members.iter().zip(&req.targets) {
                    next.windows
                        .get_mut(id)
                        .unwrap()
                        .geometry
                        .content_size
                        .as_mut()
                        .unwrap()
                        .height = f64::from(t);
                }
                *settled_slot.lock().unwrap() = Some(next.clone());
                let before = initial;
                let after = Arc::new(next);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    publisher.publish(DesktopUpdate::new(before, after, Continuity::Continuous));
                });
                native::Transmission::GroupHandled(receipt)
            }
            .boxed()
        });

        let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
        let mut stop_tx = Some(stop_tx);
        let mut records = Vec::new();
        let pub_sink = Arc::clone(&publisher);
        let settled_sink = Arc::clone(&settled_capture);
        let mut injected = false;
        let mut sink = |record: Value| -> io::Result<()> {
            let is_settled = record["type"] == "longcat"
                && record["groups"]
                    .as_array()
                    .is_some_and(|gs| gs.iter().any(|g| g["phase"] == "Settled"));
            records.push(record);
            if is_settled && !injected {
                injected = true;
                let base = settled_sink.lock().unwrap().clone().expect("settled capture");
                let mut prev = Arc::new(base.clone());
                let mut ver = base.version.0;
                // Optional leading identical A copies
                for _ in 0..pre_dups {
                    ver += 1;
                    let mut dup = base.clone();
                    dup.version.0 = ver;
                    let next = Arc::new(dup);
                    pub_sink.publish(DesktopUpdate::new(
                        prev,
                        next.clone(),
                        Continuity::Continuous,
                    ));
                    prev = next;
                }
                // External same-pixel weight edit B (pixels unchanged!)
                ver += 1;
                let mut ext = base.clone();
                ext.version.0 = ver;
                let group_key = ext.allocations.keys().next().unwrap().clone();
                ext.allocations.get_mut(&group_key).unwrap().basis =
                    Arc::from(&b"external-same-pixel-B"[..]);
                let ext_arc = Arc::new(ext);
                pub_sink.publish(DesktopUpdate::new(
                    prev,
                    ext_arc.clone(),
                    Continuity::Continuous,
                ));
                prev = ext_arc;
                // Immediately return every field to A before yielding
                for _ in 0..post_dups {
                    ver += 1;
                    let mut back = base.clone();
                    back.version.0 = ver;
                    let next = Arc::new(back);
                    pub_sink.publish(DesktopUpdate::new(
                        prev,
                        next.clone(),
                        Continuity::Continuous,
                    ));
                    prev = next;
                }
                if let Some(tx) = stop_tx.take() {
                    let _ = tx.send(Ok(()));
                }
            }
            Ok(())
        };

        let cmd = umbriel_test_cmd();
        let cfg = LongcatConfig::default();
        let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
        drive(observer, Some(executor), &cmd, &cfg, &mut sink, stop)
            .await
            .unwrap();

        let recorded_calls = calls.lock().unwrap();
        assert_eq!(
            recorded_calls.len(),
            1,
            "{label}: queued same-pixel ABA edit must revoke authority and prevent restore, got {} calls",
            recorded_calls.len()
        );
        let stopped = records
            .iter()
            .find(|r| r["type"] == "longcat-stopped")
            .unwrap();
        assert_eq!(stopped["episodes"][0]["phase"], "Lost", "{label}");
    }
}

#[tokio::test]
async fn runner_drive_duplicate_settled_basis_never_revokes_and_restores_cleanly() {
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;

    let initial = Arc::new(capture());
    let (publisher, observer) = Publisher::new(initial.clone(), 64);
    let publisher = Arc::new(publisher);
    let pub_exec = Arc::clone(&publisher);

    let calls = Arc::new(Mutex::new(Vec::<GroupAllocationRequest>::new()));
    let calls_exec = Arc::clone(&calls);
    let latest_capture: Arc<Mutex<Arc<DesktopCapture>>> = Arc::new(Mutex::new(initial.clone()));
    let latest_exec = Arc::clone(&latest_capture);

    let executor: Executor = Arc::new(move |request| {
        let calls = Arc::clone(&calls_exec);
        let publisher = Arc::clone(&pub_exec);
        let latest = Arc::clone(&latest_exec);
        async move {
            let native::Request::Group(req) = request else {
                panic!("expected group request");
            };
            let idx = {
                let mut guard = calls.lock().unwrap();
                guard.push(req.clone());
                guard.len()
            };
            let before = latest.lock().unwrap().clone();
            let mut next = (*before).clone();
            next.version.0 += 1;
            let alloc = next.allocations.get_mut(&req.group).unwrap();
            alloc.basis = if idx == 1 {
                Arc::from(&b"accepted-emphasis"[..])
            } else {
                Arc::from(&b"accepted-restore"[..])
            };
            for (m, &t) in alloc.members.iter_mut().zip(&req.targets) {
                m.target_content = t;
            }
            let receipt = alloc.clone();
            for (id, &t) in next.groups[&req.group].members.iter().zip(&req.targets) {
                next.windows
                    .get_mut(id)
                    .unwrap()
                    .geometry
                    .content_size
                    .as_mut()
                    .unwrap()
                    .height = f64::from(t);
            }
            let after = Arc::new(next);
            *latest.lock().unwrap() = after.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                publisher.publish(DesktopUpdate::new(before, after, Continuity::Continuous));
            });
            native::Transmission::GroupHandled(receipt)
        }
        .boxed()
    });

    let (stop_tx, stop_rx) = oneshot::channel::<io::Result<()>>();
    let mut stop_tx = Some(stop_tx);
    let mut records = Vec::new();
    let pub_sink = Arc::clone(&publisher);
    let latest_sink = Arc::clone(&latest_capture);
    let mut injected = false;
    let mut sink = |record: Value| -> io::Result<()> {
        let is_settled = record["type"] == "longcat"
            && record["groups"]
                .as_array()
                .is_some_and(|gs| gs.iter().any(|g| g["phase"] == "Settled"));
        records.push(record);
        if is_settled && !injected {
            injected = true;
            // Publish 10 identical A snapshots (crossing the 8-item drain boundary),
            // then signal stop -> must still restore cleanly!
            let mut prev = latest_sink.lock().unwrap().clone();
            for _ in 0..10 {
                let mut dup = (*prev).clone();
                dup.version.0 += 1;
                let next = Arc::new(dup);
                pub_sink.publish(DesktopUpdate::new(
                    prev,
                    next.clone(),
                    Continuity::Continuous,
                ));
                prev = next;
            }
            *latest_sink.lock().unwrap() = prev;
            if let Some(tx) = stop_tx.take() {
                let _ = tx.send(Ok(()));
            }
        }
        Ok(())
    };

    let cmd = umbriel_test_cmd();
    let cfg = LongcatConfig::default();
    let stop = async move { stop_rx.await.unwrap_or(Ok(())) }.boxed();
    drive(observer, Some(executor), &cmd, &cfg, &mut sink, stop)
        .await
        .unwrap();

    let recorded_calls = calls.lock().unwrap();
    assert_eq!(
        recorded_calls.len(),
        2,
        "duplicate identical basis must NOT revoke authority; expected emphasize + restore"
    );
    assert!(recorded_calls[1].restore_payload.is_some());
    assert!(
        records
            .iter()
            .any(|r| r["type"] == "longcat" && r["groups"][0]["phase"] == "Restored"),
        "expected episode to reach Restored before shutdown"
    );
}

#[test]
fn sub_floor_restore_weight_is_withheld_honestly_while_floor_weight_proceeds() {
    use umbriel_protocol::model as proto;

    let make_col = |w0: f64, w1: f64| -> proto::LayoutColumn {
        let members = ["a", "b"]
            .into_iter()
            .map(|id| proto::LayoutMember {
                id: id.into(),
                title_bar_height: 20,
                constraints: proto::LayoutConstraints {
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
            .map(|(row, id)| proto::LayoutGeometry {
                id: id.into(),
                target_tile: proto::LayoutBox {
                    x: 10,
                    y: 20 + row as i32 * 341,
                    width: 624,
                    height: 329,
                },
                target_content: proto::LayoutBox {
                    x: 10,
                    y: 40 + row as i32 * 341,
                    width: 624,
                    height: 309,
                },
                committed_content: proto::LayoutBox {
                    x: 0,
                    y: 0,
                    width: 624,
                    height: 309,
                },
            })
            .collect();
        proto::LayoutColumn {
            basis: proto::LayoutBasis {
                instance: "inst-1".into(),
                workspace: "ws".into(),
                output: "HEADLESS-1".into(),
                column: 0,
                axis: proto::SecondaryAxis::Vertical,
                members,
                weights: proto::LayoutWeights {
                    rows: vec![w0, w1],
                    top: 10.0,
                    bottom: 20.0,
                },
                area: proto::LayoutBox {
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
        }
    };

    // 1. 0.049 is observed losslessly by winstate-umbriel and layout::allocation,
    //    and Control withholds emphasis with a clear refusal instead of clamping.
    let sub_col = make_col(0.049, 0.951);
    let validated = winstate_umbriel::model::validate_layout_column(&sub_col).unwrap();
    assert_eq!(validated.weights.rows[0].get().to_bits(), 0.049_f64.to_bits());
    let projected_sub = zk_umbriel::layout::allocation(&sub_col).unwrap();
    let decoded_weights: proto::LayoutWeights =
        umbriel_protocol::codec::decode(&projected_sub.restore_payload).unwrap();
    assert_eq!(decoded_weights.rows[0].to_bits(), 0.049_f64.to_bits());
    assert!(
        projected_sub
            .restore_refusal
            .as_deref()
            .is_some_and(|r| r.contains("0.05")),
        "expected restore floor refusal, got: {:?}",
        projected_sub.restore_refusal
    );

    let mut cap_sub = capture();
    let group_key = cap_sub.allocations.keys().next().unwrap().clone();
    for id in &cap_sub.groups[&group_key].members {
        cap_sub
            .windows
            .get_mut(id)
            .unwrap()
            .geometry
            .content_size
            .as_mut()
            .unwrap()
            .height = 309.0;
    }
    cap_sub.allocations.insert(group_key.clone(), projected_sub);
    let mut ctrl_sub = Control::new(&LongcatConfig::default(), false, 1500);
    let (record_sub, plan_sub) = ctrl_sub.evaluate(&cap_sub, 0, None, "sub-floor").unwrap();
    assert!(plan_sub.is_none(), "must withhold emphasis below 0.05 floor");
    assert!(ctrl_sub.slots.is_empty());
    assert!(
        record_sub["unsupported"]
            .as_str()
            .is_some_and(|s| s.contains("0.049") && s.contains("0.05")),
        "expected clear refusal in unsupported, got: {record_sub}"
    );

    // 2. 0.05 proceeds normally!
    let ok_col = make_col(0.05, 0.95);
    let projected_ok = zk_umbriel::layout::allocation(&ok_col).unwrap();
    assert!(projected_ok.restore_refusal.is_none());
    let mut cap_ok = cap_sub;
    cap_ok.allocations.insert(group_key, projected_ok);
    let mut ctrl_ok = Control::new(&LongcatConfig::default(), false, 1500);
    let (_, plan_ok) = ctrl_ok.evaluate(&cap_ok, 0, None, "at-floor").unwrap();
    assert!(plan_ok.is_some(), "0.05 baseline weight must proceed normally");
}

#[test]
fn cramped_column_preserves_observed_member_and_reports_column_local_refusal() {
    let mut cap = capture();
    let group_key = cap.allocations.keys().next().unwrap().clone();
    cap.allocations.remove(&group_key);
    cap.groups.remove(&group_key);
    cap.allocation_refusals.insert(
        group_key,
        "insufficient secondary content budget: available 0px < required 100px".into(),
    );
    let mut ctrl = Control::new(&LongcatConfig::default(), false, 1500);
    let (record, plan) = ctrl.evaluate(&cap, 0, None, "cramped").unwrap();
    assert!(plan.is_none());
    assert_eq!(
        record["unsupported"].as_str(),
        Some("insufficient secondary content budget: available 0px < required 100px")
    );
}
