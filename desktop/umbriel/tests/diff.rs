mod common;

use common::*;
use serde_json::json;
use std::time::Duration;
use zk_desktop::*;
use zk_umbriel::{
    WinstateStockReducer,
    diff::{DualReader, TraceCommandOutcome, TraceStep, compare_captures, parse_trace_line},
};

fn group_for(capture: &DesktopCapture, ws_name: &str) -> Option<GroupView> {
    capture
        .groups
        .values()
        .find(|g| g.key.workspace.native == NativeId::Text(ws_name.into()))
        .cloned()
}

fn horizontal_window(id: &str, workspace: &str, row: i32, active: bool) -> serde_json::Value {
    let mut w = window(id, workspace, row);
    w["active"] = json!(active);
    w["x"] = json!(40 + row * 340);
    w["y"] = json!(20);
    w["w"] = json!(320);
    w["h"] = json!(800);
    w
}

#[test]
fn dual_reader_matches_across_all_six_adverse_census_rows_and_isolates_second_workspace() {
    let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "adverse-corpus"));
    let mut pos = 0u64;

    let step = |dual: &mut DualReader, pos: &mut u64, epoch: u64, family: &str, data: serde_json::Value| {
        *pos += 1;
        dual.apply(Duration::from_millis(*pos * 10), frame(epoch, *pos, family, data))
            .unwrap()
    };

    let init = dual
        .apply(Duration::ZERO, umbriel_client::Observation::Epoch { epoch: 1 })
        .unwrap();
    assert!(init.mismatches.is_empty(), "{:?}", init.mismatches);

    let mut ws_other = workspace("ws-other", "OUT");
    ws_other["active"] = json!(false);
    ws_other["focused"] = json!(false);
    ws_other["focused_window"] = json!("other-upper");

    let mut other_u = window("other-upper", "ws-other", 0);
    other_u["active"] = json!(false);
    let mut other_l = window("other-lower", "ws-other", 1);
    other_l["active"] = json!(false);

    let s1 = step(
        &mut dual,
        &mut pos,
        1,
        "windows",
        json!([
            window("upper", "ws", 0),
            window("lower", "ws", 1),
            other_u.clone(),
            other_l.clone(),
        ]),
    );
    assert!(s1.mismatches.is_empty(), "{:?}", s1.mismatches);

    let s2 = step(
        &mut dual,
        &mut pos,
        1,
        "workspaces",
        json!([workspace("ws", "OUT"), ws_other]),
    );
    assert!(s2.mismatches.is_empty(), "{:?}", s2.mismatches);

    let s3 = step(&mut dual, &mut pos, 1, "outputs", json!([output("OUT")]));
    assert!(s3.mismatches.is_empty(), "{:?}", s3.mismatches);
    assert!(s3.legacy_capture.is_ready());
    assert!(s3.winstate_capture.is_ready());

    let cases: [(&str, EdgeEligibility, bool, EdgeEligibility); 6] = [
        ("clean", EdgeEligibility::Eligible, true, EdgeEligibility::Eligible),
        (
            "missing floating",
            EdgeEligibility::FamilyUnavailable,
            false,
            EdgeEligibility::FamilyUnavailable,
        ),
        (
            "float with slot",
            EdgeEligibility::UnsupportedPresentation,
            true,
            EdgeEligibility::Eligible,
        ),
        (
            "duplicate slot",
            EdgeEligibility::InconsistentMembership,
            true,
            EdgeEligibility::Eligible,
        ),
        (
            "hidden with slot",
            EdgeEligibility::UnsupportedPresentation,
            true,
            EdgeEligibility::Eligible,
        ),
        (
            "explicit outside (-1,-1)",
            EdgeEligibility::Eligible,
            true,
            EdgeEligibility::Eligible,
        ),
    ];

    for (variant, expected_ws, expected_ready, expected_other) in cases {
        let mut rows = json!([
            window("upper", "ws", 0),
            window("lower", "ws", 1),
            other_u.clone(),
            other_l.clone(),
        ]);
        let mut extra = window("third", "ws", 2);
        extra["active"] = json!(false);
        match variant {
            "clean" => {}
            "missing floating" => {
                rows[0].as_object_mut().unwrap().remove("floating");
            }
            "float with slot" => {
                extra["floating"] = json!(true);
                rows.as_array_mut().unwrap().push(extra);
            }
            "duplicate slot" => {
                extra["floating"] = json!(true);
                extra["row"] = json!(1);
                rows.as_array_mut().unwrap().push(extra);
            }
            "hidden with slot" => {
                extra["tab_hidden"] = json!(true);
                extra["tabbed"] = json!(true);
                rows.as_array_mut().unwrap().push(extra);
            }
            "explicit outside (-1,-1)" => {
                extra["column"] = json!(-1);
                extra["row"] = json!(-1);
                rows.as_array_mut().unwrap().push(extra);
            }
            _ => unreachable!(),
        }

        let res = step(&mut dual, &mut pos, 1, "windows", rows);
        assert!(
            res.mismatches.is_empty(),
            "{variant}: unexpected capture mismatches: {:?}",
            res.mismatches
        );
        assert_eq!(res.legacy_capture.is_ready(), expected_ready, "{variant}: legacy ready");
        assert_eq!(res.winstate_capture.is_ready(), expected_ready, "{variant}: winstate ready");

        let l_ws = group_for(&res.legacy_capture, "ws").expect("legacy ws group");
        let w_ws = group_for(&res.winstate_capture, "ws").expect("winstate ws group");
        assert_eq!(l_ws.edge_eligibility, expected_ws, "{variant}: legacy ws eligibility");
        assert_eq!(w_ws.edge_eligibility, expected_ws, "{variant}: winstate ws eligibility");

        let l_other = group_for(&res.legacy_capture, "ws-other").expect("legacy ws-other group");
        let w_other =
            group_for(&res.winstate_capture, "ws-other").expect("winstate ws-other group");
        assert_eq!(
            l_other.edge_eligibility, expected_other,
            "{variant}: legacy ws-other eligibility"
        );
        assert_eq!(
            w_other.edge_eligibility, expected_other,
            "{variant}: winstate ws-other eligibility"
        );

        if expected_ready {
            let strict = compare_captures(&res.legacy_capture, &res.winstate_capture);
            assert!(
                strict.is_empty(),
                "{variant}: strict compare_captures must be empty on ready frame: {strict:?}"
            );
        }
    }
}

#[test]
fn dual_reader_reconnect_and_winstate_replace_source_recover_cleanly() {
    let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "reconnect"));

    // Epoch 1 -> ready
    for step in [
        TraceStep::epoch(0, 1),
        TraceStep::frame(
            10,
            1,
            "windows",
            json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
        ),
        TraceStep::frame(20, 2, "workspaces", json!([workspace("ws", "OUT")])),
        TraceStep::frame(30, 3, "outputs", json!([output("OUT")])),
    ] {
        let obs = step.to_observation(1).unwrap().unwrap();
        let out = dual.apply(Duration::from_millis(step.at_ms()), obs).unwrap();
        assert!(out.mismatches.is_empty(), "{:?}", out.mismatches);
    }
    assert!(dual.legacy_capture().is_ready());
    assert!(dual.winstate_capture().is_ready());
    assert!(compare_captures(&dual.legacy_capture(), &dual.winstate_capture()).is_empty());

    // Gap -> disconnected & stale
    let gap_obs = TraceStep::gap(100, Some(1), Some("peer closed".into()))
        .to_observation(1)
        .unwrap()
        .unwrap();
    let gap = dual.apply(Duration::from_millis(100), gap_obs).unwrap();
    assert!(gap.mismatches.is_empty(), "{:?}", gap.mismatches);
    assert!(!gap.legacy_capture.is_ready());
    assert!(!gap.winstate_capture.is_ready());
    assert!(!gap.legacy_capture.connected);
    assert!(!gap.winstate_capture.connected);

    // Epoch 2 -> fresh 3-family readiness
    for step in [
        TraceStep::epoch(200, 2),
        TraceStep::frame(
            210,
            1,
            "windows",
            json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
        ),
        TraceStep::frame(220, 2, "workspaces", json!([workspace("ws", "OUT")])),
        TraceStep::frame(230, 3, "outputs", json!([output("OUT")])),
    ] {
        let obs = step.to_observation(2).unwrap().unwrap();
        let out = dual.apply(Duration::from_millis(step.at_ms()), obs).unwrap();
        assert!(out.mismatches.is_empty(), "{:?}", out.mismatches);
    }
    assert!(dual.legacy_capture().is_ready());
    assert!(dual.winstate_capture().is_ready());
    assert_eq!(dual.legacy_capture().scope.epoch, Epoch(2));
    assert_eq!(dual.winstate_capture().scope.epoch, Epoch(2));
    assert!(compare_captures(&dual.legacy_capture(), &dual.winstate_capture()).is_empty());

    // Standalone synchronous WinstateStockReducer::replace_source check (compositor restart).
    let mut ws_only = WinstateStockReducer::new(SourceId::new(Backend::Umbriel, "restart"));
    ws_only
        .apply(
            Duration::from_millis(10),
            frame(1, 1, "windows", json!([window("upper", "ws", 0), window("lower", "ws", 1)])),
        )
        .unwrap();
    ws_only
        .apply(Duration::from_millis(20), frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])))
        .unwrap();
    ws_only
        .apply(Duration::from_millis(30), frame(1, 3, "outputs", json!([output("OUT")])))
        .unwrap();
    assert!(ws_only.capture().is_ready());
    let old_source = ws_only.winstate_source();

    let replaced = ws_only
        .replace_source(Duration::from_millis(100), "compositor restarted")
        .unwrap();
    assert_eq!(
        replaced.continuity,
        Continuity::Discontinuous(LossReason::EpochChanged)
    );
    assert!(!replaced.after.is_ready());
    assert_ne!(ws_only.winstate_source(), old_source);

    ws_only
        .apply(
            Duration::from_millis(110),
            frame(2, 1, "windows", json!([window("upper", "ws", 0), window("lower", "ws", 1)])),
        )
        .unwrap();
    ws_only
        .apply(Duration::from_millis(120), frame(2, 2, "workspaces", json!([workspace("ws", "OUT")])))
        .unwrap();
    ws_only
        .apply(Duration::from_millis(130), frame(2, 3, "outputs", json!([output("OUT")])))
        .unwrap();
    assert!(ws_only.capture().is_ready());
    assert_eq!(ws_only.capture().windows_status.stamp.unwrap().position, 1);
    assert_eq!(ws_only.capture().workspaces_status.stamp.unwrap().position, 2);
    assert_eq!(
        ws_only
            .capture()
            .outputs_status
            .as_ref()
            .unwrap()
            .stamp
            .unwrap()
            .position,
        3
    );
}

#[test]
fn dual_reader_matches_horizontal_axis_and_malformed_family_recovery() {
    let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "horiz"));
    dual.apply(Duration::ZERO, umbriel_client::Observation::Epoch { epoch: 1 })
        .unwrap();
    dual.apply(
        Duration::from_millis(10),
        frame(
            1,
            1,
            "windows",
            json!([
                horizontal_window("left", "ws", 0, true),
                horizontal_window("right", "ws", 1, false),
            ]),
        ),
    )
    .unwrap();
    dual.apply(
        Duration::from_millis(20),
        frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])),
    )
    .unwrap();
    let ready = dual
        .apply(Duration::from_millis(30), frame(1, 3, "outputs", json!([output("OUT")])))
        .unwrap();
    assert!(ready.mismatches.is_empty(), "{:?}", ready.mismatches);
    let g = group_for(&ready.winstate_capture, "ws").unwrap();
    assert_eq!(g.secondary_axis, Some(Axis::Horizontal));
    assert_eq!(g.edge_eligibility, EdgeEligibility::Eligible);

    // Malformed windows payload -> both mark windows InvalidSnapshot & !is_ready().
    let bad = dual
        .apply(
            Duration::from_millis(40),
            umbriel_client::Observation::Frame {
                epoch: 1,
                position: 4,
                bytes: std::sync::Arc::from(b"{\"event\":\"windows\",\"data\":\"not-an-array\"}".as_slice()),
            },
        )
        .unwrap();
    assert!(bad.mismatches.is_empty(), "{:?}", bad.mismatches);
    assert!(!bad.legacy_capture.is_ready());
    assert!(!bad.winstate_capture.is_ready());
    assert_eq!(
        bad.legacy_capture.windows_status.health,
        Health::Stale(LossReason::InvalidSnapshot)
    );
    assert_eq!(
        bad.winstate_capture.windows_status.health,
        Health::Stale(LossReason::InvalidSnapshot)
    );

    // Next valid windows frame recovers to full strict parity!
    let recovered = dual
        .apply(
            Duration::from_millis(50),
            frame(
                1,
                5,
                "windows",
                json!([
                    horizontal_window("left", "ws", 0, false),
                    horizontal_window("right", "ws", 1, true),
                ]),
            ),
        )
        .unwrap();
    assert!(recovered.mismatches.is_empty(), "{:?}", recovered.mismatches);
    assert!(recovered.legacy_capture.is_ready());
    assert!(recovered.winstate_capture.is_ready());
    assert!(compare_captures(&recovered.legacy_capture, &recovered.winstate_capture).is_empty());
}

#[test]
fn compare_captures_ignores_origin_and_version_but_catches_semantic_perturbations() {
    let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "perturb"));
    dual.apply(Duration::ZERO, umbriel_client::Observation::Epoch { epoch: 1 })
        .unwrap();
    dual.apply(
        Duration::from_millis(10),
        frame(1, 1, "windows", json!([window("upper", "ws", 0), window("lower", "ws", 1)])),
    )
    .unwrap();
    dual.apply(
        Duration::from_millis(20),
        frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])),
    )
    .unwrap();
    dual.apply(Duration::from_millis(30), frame(1, 3, "outputs", json!([output("OUT")])))
        .unwrap();

    let legacy = (*dual.legacy_capture()).clone();
    let winstate = (*dual.winstate_capture()).clone();
    assert_ne!(legacy.origin, winstate.origin);
    assert_ne!(legacy.version, winstate.version);
    assert!(compare_captures(&legacy, &winstate).is_empty());

    // Perturb edge_eligibility, secondary_axis, and active_window.
    let mut mutated = winstate.clone();
    let gkey = mutated.groups.keys().next().unwrap().clone();
    mutated.groups.get_mut(&gkey).unwrap().edge_eligibility = EdgeEligibility::AmbiguousAxis;
    mutated.groups.get_mut(&gkey).unwrap().secondary_axis = Some(Axis::Horizontal);
    mutated.active_window = None;

    let diffs = compare_captures(&legacy, &mutated);
    let fields: Vec<&str> = diffs.iter().map(|d| d.field.as_str()).collect();
    assert!(fields.contains(&"active_window"), "missing active_window in {fields:?}");
    assert!(
        fields.iter().any(|f| f.ends_with(".edge_eligibility")),
        "missing edge_eligibility in {fields:?}"
    );
    assert!(
        fields.iter().any(|f| f.ends_with(".secondary_axis")),
        "missing secondary_axis in {fields:?}"
    );
}

#[test]
fn trace_step_serialization_and_bare_wire_event_parsing() {
    let steps = vec![
        TraceStep::epoch(0, 1),
        TraceStep::epoch(5, 1).with_connection(2),
        TraceStep::frame(10, 1, "windows", json!([])),
        TraceStep::raw_frame(20, 2, r#"{"event":"outputs","data":[]}"#).with_connection(2),
        TraceStep::Tick { at_ms: 600 },
        TraceStep::CommandReceipt {
            at_ms: 610,
            outcome: TraceCommandOutcome::Handled,
        },
        TraceStep::CommandReceipt {
            at_ms: 620,
            outcome: TraceCommandOutcome::Superseded,
        },
        TraceStep::gap(700, Some(1), Some("eof".into())).with_connection(2),
    ];
    let mut next_pos = 1u64;
    for step in &steps {
        let line = serde_json::to_string(step).unwrap();
        let parsed = parse_trace_line(&line, 0, &mut next_pos).unwrap();
        assert_eq!(&parsed, step);
    }

    // Bare Umbriel wire line without `type` wrapper.
    let mut pos = 1u64;
    let bare = parse_trace_line(r#"{"event":"windows","data":[]}"#, 42, &mut pos).unwrap();
    assert_eq!(pos, 2);
    assert_eq!(bare.at_ms(), 42);
    assert!(bare.to_observation(1).unwrap().is_some());
}

#[test]
fn dual_reader_new_subscription_restarting_at_wire_epoch_1_has_zero_mismatches_and_preserves_raw_coords() {
    for with_connections in [false, true] {
        let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "wire-epoch-reset"));
        let conn1 = with_connections.then_some(1);
        let conn2 = with_connections.then_some(2);

        // Connection 1: Epoch(1) -> 3 families -> ready at continuity Epoch(1)
        let steps_1 = [
            TraceStep::epoch(0, 1),
            TraceStep::frame(
                10,
                1,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            ),
            TraceStep::frame(20, 2, "workspaces", json!([workspace("ws", "OUT")])),
            TraceStep::frame(30, 3, "outputs", json!([output("OUT")])),
        ];
        for step in steps_1 {
            let obs = step.to_observation(1).unwrap().unwrap();
            let out = dual
                .apply_with_connection(Duration::from_millis(step.at_ms()), conn1, obs)
                .unwrap();
            assert!(
                out.mismatches.is_empty(),
                "with_connections={with_connections}: {:?}",
                out.mismatches
            );
            assert_eq!(out.continuity_epoch, Epoch(1));
            assert_eq!(out.raw_epoch, Some(1));
        }
        assert!(dual.legacy_capture().is_ready());
        assert!(dual.winstate_capture().is_ready());

        // Gap on Epoch(1)
        let gap_obs = TraceStep::gap(100, Some(1), Some("eof".into()))
            .to_observation(1)
            .unwrap()
            .unwrap();
        let gap = dual
            .apply_with_connection(Duration::from_millis(100), conn1, gap_obs)
            .unwrap();
        assert!(gap.mismatches.is_empty(), "{:?}", gap.mismatches);
        assert!(!gap.legacy_capture.is_ready());
        assert!(!gap.winstate_capture.is_ready());

        // New umbriel-client subscription restarts raw wire epoch at 1!
        let steps_2 = [
            TraceStep::epoch(200, 1),
            TraceStep::frame(
                210,
                1,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            ),
            TraceStep::frame(220, 2, "workspaces", json!([workspace("ws", "OUT")])),
            TraceStep::frame(230, 3, "outputs", json!([output("OUT")])),
        ];
        for (idx, step) in steps_2.into_iter().enumerate() {
            let obs = step.to_observation(1).unwrap().unwrap();
            let out = dual
                .apply_with_connection(Duration::from_millis(step.at_ms()), conn2, obs)
                .unwrap();
            assert!(
                out.mismatches.is_empty(),
                "with_connections={with_connections} step={idx}: {:?}",
                out.mismatches
            );
            assert_eq!(out.continuity_epoch, Epoch(2));
            assert_eq!(out.raw_epoch, Some(1), "raw wire epoch must be preserved");
            if idx < 3 {
                assert!(!out.legacy_capture.is_ready(), "must not be ready before all 3 families");
                assert!(!out.winstate_capture.is_ready(), "must not be ready before all 3 families");
            } else {
                assert_eq!(out.raw_position, Some(3));
                assert!(out.legacy_capture.is_ready());
                assert!(out.winstate_capture.is_ready());
            }
        }
        assert_eq!(dual.legacy_capture().scope.epoch, Epoch(2));
        assert_eq!(dual.winstate_capture().scope.epoch, Epoch(2));
        assert!(compare_captures(&dual.legacy_capture(), &dual.winstate_capture()).is_empty());
    }
}

#[test]
fn dual_reader_matches_on_omitted_active_scratchpad_workspace_and_geometry_and_winstate_single_retires_gap_then_replace() {
    let mut dual = DualReader::new(SourceId::new(Backend::Umbriel, "missing-required"));
    dual.apply(Duration::ZERO, umbriel_client::Observation::Epoch { epoch: 1 })
        .unwrap();
    let clean = || json!([window("upper", "ws", 0), window("lower", "ws", 1)]);
    dual.apply(Duration::from_millis(10), frame(1, 1, "windows", clean()))
        .unwrap();
    dual.apply(
        Duration::from_millis(20),
        frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])),
    )
    .unwrap();
    let ready = dual
        .apply(
            Duration::from_millis(30),
            frame(1, 3, "outputs", json!([output("OUT")])),
        )
        .unwrap();
    assert!(ready.mismatches.is_empty(), "{:?}", ready.mismatches);
    assert!(ready.legacy_capture.is_ready() && ready.winstate_capture.is_ready());

    let mut pos = 3u64;
    for omitted in ["active", "scratchpad", "floating", "workspace", "x", "w"] {
        let mut bad = clean();
        bad[1].as_object_mut().unwrap().remove(omitted);
        pos += 1;
        let step = dual
            .apply(Duration::from_millis(pos * 10), frame(1, pos, "windows", bad))
            .unwrap();
        assert!(
            step.mismatches.is_empty(),
            "omitted `{omitted}` produced mismatches: {:?}",
            step.mismatches
        );
        assert!(!step.legacy_capture.is_ready(), "omitted `{omitted}` legacy ready");
        assert!(!step.winstate_capture.is_ready(), "omitted `{omitted}` winstate ready");
        assert_eq!(
            step.winstate_capture.windows_status.health,
            Health::Stale(LossReason::InvalidSnapshot),
            "omitted `{omitted}` winstate health"
        );

        // Recovery frame restores strict parity!
        pos += 1;
        let rec = dual
            .apply(Duration::from_millis(pos * 10), frame(1, pos, "windows", clean()))
            .unwrap();
        assert!(rec.mismatches.is_empty(), "recovery after `{omitted}`: {:?}", rec.mismatches);
        assert!(rec.legacy_capture.is_ready() && rec.winstate_capture.is_ready());
    }

    // WinstateStockReducer single retirement on Gap followed by replace_source (Epoch(1) -> Epoch(2), NOT Epoch(3)).
    let mut ws = WinstateStockReducer::new(SourceId::new(Backend::Umbriel, "ws-single-retire"));
    ws.apply(Duration::from_millis(10), frame(1, 1, "windows", clean()))
        .unwrap();
    ws.apply(
        Duration::from_millis(20),
        frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])),
    )
    .unwrap();
    ws.apply(
        Duration::from_millis(30),
        frame(1, 3, "outputs", json!([output("OUT")])),
    )
    .unwrap();
    assert_eq!(ws.capture().scope.epoch, Epoch(1));
    assert!(ws.capture().is_ready());

    let gap_obs = TraceStep::gap(40, Some(1), Some("eof".into()))
        .to_observation(1)
        .unwrap()
        .unwrap();
    let after_gap = ws.apply(Duration::from_millis(40), gap_obs).unwrap().unwrap();
    assert_eq!(after_gap.after.scope.epoch, Epoch(2));

    let after_replace = ws
        .replace_source(Duration::from_millis(50), "compositor restarted")
        .unwrap();
    assert_eq!(
        after_replace.after.scope.epoch,
        Epoch(2),
        "Gap + replace_source must stay on Epoch(2), not bump to Epoch(3)"
    );

    ws.apply(Duration::from_millis(60), frame(1, 1, "windows", clean()))
        .unwrap();
    ws.apply(
        Duration::from_millis(70),
        frame(1, 2, "workspaces", json!([workspace("ws", "OUT")])),
    )
    .unwrap();
    ws.apply(
        Duration::from_millis(80),
        frame(1, 3, "outputs", json!([output("OUT")])),
    )
    .unwrap();
    assert!(ws.capture().is_ready());
    assert_eq!(ws.capture().scope.epoch, Epoch(2));

    // Mid-stream replace_source while live/ready (no prior Gap) bumps Epoch(2) -> Epoch(3).
    let midstream = ws
        .replace_source(Duration::from_millis(90), "midstream swap")
        .unwrap();
    assert_eq!(midstream.after.scope.epoch, Epoch(3));
}
