mod common;
use common::*;
use serde_json::json;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
};
use zk_desktop::*;

#[tokio::test]
async fn winstate_stock_matches_legacy_reducer_and_supports_ordered_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("legacy.sock");
    let winstate_path = dir.path().join("winstate.sock");
    let legacy_listener = UnixListener::bind(&legacy_path).unwrap();
    let winstate_listener = UnixListener::bind(&winstate_path).unwrap();

    let windows_data = json!([window("upper", "ws", 0), window("lower", "ws", 1)]);
    let workspaces_data = json!([workspace("ws", "OUT")]);
    let outputs_data = json!([output("OUT")]);

    let serve_init = |listener: UnixListener,
                      w: serde_json::Value,
                      ws: serde_json::Value,
                      o: serde_json::Value,
                      handle_refresh: bool| {
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            for (family, data) in [("windows", w), ("workspaces", ws), ("outputs", o)] {
                socket
                    .get_mut()
                    .write_all(format!("{}\n", json!({"event": family, "data": data})).as_bytes())
                    .await
                    .unwrap();
            }
            if handle_refresh {
                line.clear();
                socket.read_line(&mut line).await.unwrap();
                assert!(line.contains("\"windows\""));
                let mut upper = window("upper", "ws", 0);
                upper["title"] = json!("refreshed-title");
                let reply = json!({"ok": [upper, window("lower", "ws", 1)]});
                socket
                    .get_mut()
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            line.clear();
            let _ = socket.read_line(&mut line).await;
        })
    };

    let p1 = serve_init(
        legacy_listener,
        windows_data.clone(),
        workspaces_data.clone(),
        outputs_data.clone(),
        false,
    );
    let p2 = serve_init(
        winstate_listener,
        windows_data,
        workspaces_data,
        outputs_data,
        true,
    );

    let (legacy_owner, mut legacy_obs) = zk_umbriel::subscribe(
        zk_umbriel::Endpoint::new(legacy_path),
        SourceId::new(Backend::Umbriel, "parity"),
        zk_umbriel::Options::default(),
    )
    .await
    .unwrap();
    let (ws_owner, mut ws_obs) = zk_umbriel::subscribe_winstate_stock(
        zk_umbriel::Endpoint::new(winstate_path),
        SourceId::new(Backend::Umbriel, "parity"),
        zk_umbriel::Options::default(),
    )
    .await
    .unwrap();

    while !legacy_obs.current().is_ready() {
        legacy_obs.recv().await.unwrap();
    }
    while !ws_obs.current().is_ready() {
        ws_obs.recv().await.unwrap();
    }

    let legacy = legacy_obs.current();
    let winstate = ws_obs.current();

    assert_eq!(winstate.scope, legacy.scope);
    assert_eq!(winstate.active_window, legacy.active_window);
    assert_eq!(winstate.windows, legacy.windows);
    assert_eq!(winstate.workspaces, legacy.workspaces);
    assert_eq!(winstate.outputs, legacy.outputs);
    assert_eq!(winstate.groups, legacy.groups);
    assert_eq!(winstate.capabilities, legacy.capabilities);
    assert_eq!(winstate.groups.len(), 1);
    assert_eq!(
        winstate.groups.values().next().unwrap().edge_eligibility,
        EdgeEligibility::Eligible
    );

    // Exercise bounded same-stream WindowsRefresh backed by UmbrielRefreshHandle.
    let refresh = ws_owner.windows_refresh().unwrap();
    let scope = winstate.scope.clone();
    let h = refresh.clone();
    let req_scope = scope.clone();
    let pending = tokio::spawn(async move { h.refresh(&req_scope, Duration::from_secs(2)).await });
    tokio::task::yield_now().await;
    let busy = refresh.refresh(&scope, Duration::from_secs(1)).await;
    assert!(
        busy.as_ref().is_err_and(|e| e.contains("busy")),
        "expected busy, got {busy:?}"
    );
    let refreshed = pending.await.unwrap().unwrap();
    assert!(
        refreshed
            .windows
            .values()
            .any(|w| w.title.as_deref() == Some("refreshed-title"))
    );
    assert_eq!(refreshed.windows_status.stamp.unwrap().position, 4);
    assert_eq!(refreshed.workspaces_status.stamp.unwrap().position, 2);
    assert_eq!(
        refreshed
            .outputs_status
            .as_ref()
            .unwrap()
            .stamp
            .unwrap()
            .position,
        3
    );

    legacy_owner.shutdown().await.unwrap();
    ws_owner.shutdown().await.unwrap();
    assert!(refresh.refresh(&scope, Duration::from_millis(20)).await.is_err());
    p1.await.unwrap();
    p2.await.unwrap();
}

async fn read_json_line(listener: &UnixListener) -> (tokio::net::UnixStream, serde_json::Value) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    (reader.into_inner(), serde_json::from_str(&line).unwrap())
}

async fn write_event(socket: &mut tokio::net::UnixStream, family: &str, data: serde_json::Value) {
    socket
        .write_all(format!("{}\n", json!({"event": family, "data": data})).as_bytes())
        .await
        .unwrap();
    socket.flush().await.unwrap();
}

async fn serve_probes(listener: &UnixListener) {
    for direction in ["height-down", "width-right"] {
        let (mut sock, req) = read_json_line(listener).await;
        assert_eq!(
            req,
            json!({
                "cmd": "action",
                "action": format!("window-modify-{direction}"),
                "delta": 0.001,
                "window": "zk-qualified-edge-check\0"
            })
        );
        sock.write_all(
            format!("{}\n", json!({"err": "unknown window: zk-qualified-edge-check\0"})).as_bytes(),
        )
        .await
        .unwrap();
        sock.shutdown().await.unwrap();
    }
}

async fn step_observed(driver: &mut winstate_umbriel::reactive::UmbrielReactiveDriver) {
    for _ in 0..8 {
        match driver.step().await.unwrap() {
            winstate_umbriel::reactive::StepOutcome::Observed { .. } => return,
            winstate_umbriel::reactive::StepOutcome::Ignored => continue,
            other => panic!("expected Observed, got {other:?}"),
        }
    }
    panic!("too many Ignored steps");
}

#[tokio::test]
async fn s2_warm_late_attach_is_immediately_ready_preserves_watermarks_survives_replace_and_triggers_no_baseline_action() {
    use winstate_umbriel::{
        model::Selection,
        reactive::{StepOutcome, UmbrielReactiveDriver, UmbrielReactiveOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("warm-attach.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let sock_for_srv = sock_path.clone();
    let peer = tokio::spawn(async move {
        // First compositor instance.
        let (mut stream, _) = read_json_line(&listener).await;
        write_event(
            &mut stream,
            "windows",
            json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
        )
        .await;
        write_event(&mut stream, "workspaces", json!([workspace("ws", "OUT")])).await;
        write_event(&mut stream, "outputs", json!([output("OUT")])).await;

        // Wait for single Windows-only update (position 4).
        if let Some(next_windows) = cmd_rx.recv().await {
            write_event(&mut stream, "windows", next_windows).await;
        }
        // Trigger compositor restart: drop stream, unlink & rebind socket -> new inode -> ReplaceSource!
        let _ = cmd_rx.recv().await;
        drop(stream);
        drop(listener);
        let _ = std::fs::remove_file(&sock_for_srv);
        let listener2 = UnixListener::bind(&sock_for_srv).unwrap();
        let (mut stream2, _) = read_json_line(&listener2).await;
        write_event(
            &mut stream2,
            "windows",
            json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
        )
        .await;
        write_event(&mut stream2, "workspaces", json!([workspace("ws", "OUT")])).await;
        write_event(&mut stream2, "outputs", json!([output("OUT")])).await;

        // Keep open until client closes.
        let _ = cmd_rx.recv().await;
    });

    let mut driver = UmbrielReactiveDriver::open(
        &sock_path,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Advance driver through all 3 initial families BEFORE attaching any stock reader.
    for _ in 0..3 {
        step_observed(&mut driver).await;
    }

    // 1. Quiet warm/late attach at the ready 3-family cut: immediately ready with exact pinned watermarks!
    let (warm_source, mut warm_obs) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "warm"),
        zk_umbriel::Options::default(),
    )
    .unwrap();

    let baseline = warm_obs.current();
    assert!(baseline.is_ready(), "warm late attach must be ready immediately while quiet");
    assert_eq!(baseline.windows_status.stamp.unwrap().position, 1);
    assert_eq!(baseline.workspaces_status.stamp.unwrap().position, 2);
    assert_eq!(
        baseline.outputs_status.as_ref().unwrap().stamp.unwrap().position,
        3
    );

    // 4. Warm late attach emits Continuity::Initial from Epoch(0), triggering no synthetic sticky-column action!
    let init_update = warm_obs.try_recv().unwrap().expect("initial baseline update");
    assert_eq!(init_update.continuity, Continuity::Initial);
    assert_eq!(init_update.before.scope.epoch, Epoch(0));
    assert_eq!(init_update.after.version, baseline.version);
    assert!(warm_obs.try_recv().unwrap().is_none(), "quiet source emits no extra updates");

    // Verify Feedback policy at warm baseline holds (no synthetic sticky-column drive).
    let mut fb = zk_longcat::feedback::Feedback::new(zk_longcat::feedback::FeedbackPolicy::default())
        .unwrap();
    let g = baseline.groups.values().next().unwrap();
    let members: Vec<_> = g
        .members
        .iter()
        .map(|id| {
            let w = &baseline.windows[id];
            zk_longcat::feedback::FeedbackMember {
                id: format!("text:{}", match &w.key.native { NativeId::Text(s) => s.as_str(), _ => "" }),
                start: w.geometry.target_position.unwrap().y,
                extent: w.geometry.content_size.unwrap().height,
                minimum_extent: 80,
                maximum_extent: None,
            }
        })
        .collect();
    let live_members: Vec<_> = members
        .iter()
        .map(|m| zk_longcat::feedback::LiveMember {
            id: m.id.clone(),
            workspace: "text:ws".into(),
            context: "baseline".into(),
        })
        .collect();
    let fb_group = zk_longcat::feedback::FeedbackGroup {
        key: zk_longcat::GroupKey {
            source: zk_longcat::Source {
                id: "Umbriel:warm".into(),
                epoch: baseline.scope.epoch.0,
            },
            workspace: "text:ws".into(),
            topology: "number:0".into(),
            axis: zk_longcat::Axis::Vertical,
        },
        context: "baseline".into(),
        unavailable: None,
        content_budget: members.iter().map(|m| m.extent).sum(),
        members,
        target_extents: None,
        coherent: true,
        motion: zk_longcat::feedback::Motion::Unclassified,
    };
    let decision = fb
        .observe_with_sizing(
            zk_longcat::feedback::FeedbackInput {
                source: zk_longcat::Source {
                    id: "Umbriel:warm".into(),
                    epoch: baseline.scope.epoch.0,
                },
                version: baseline.version.0,
                live_members,
                focus: zk_longcat::Focus::Window(zk_longcat::WindowKey {
                    source: zk_longcat::Source {
                        id: "Umbriel:warm".into(),
                        epoch: baseline.scope.epoch.0,
                    },
                    workspace: "text:ws".into(),
                    id: "text:upper".into(),
                }),
                groups: vec![fb_group],
            },
            zk_longcat::feedback::SizingPermission::Hold,
            0,
        )
        .unwrap();
    assert!(
        !matches!(decision, zk_longcat::feedback::FeedbackDecision::Drive(_)),
        "warm baseline must never produce a synthetic sticky-column Drive action, got {decision:?}"
    );

    // 2. Single-family Windows change (pos 4) preserves pinned Workspaces (2) & Outputs (3) watermarks!
    let mut upper_moved = window("upper", "ws", 0);
    upper_moved["title"] = json!("after-warm");
    cmd_tx
        .send(json!([upper_moved, window("lower", "ws", 1)]))
        .unwrap();
    step_observed(&mut driver).await;

    let next_update = tokio::time::timeout(Duration::from_secs(2), warm_obs.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next_update.continuity, Continuity::Continuous);
    assert!(next_update.after.is_ready());
    assert_eq!(next_update.after.windows_status.stamp.unwrap().position, 4);
    assert_eq!(next_update.after.workspaces_status.stamp.unwrap().position, 2);
    assert_eq!(
        next_update
            .after
            .outputs_status
            .as_ref()
            .unwrap()
            .stamp
            .unwrap()
            .position,
        3
    );

    // 3. Reattach after ReplaceSource (compositor restart -> fresh SourceId(2))!
    cmd_tx.send(json!("restart")).unwrap();
    let gap = driver.step().await.unwrap();
    assert!(matches!(gap, StepOutcome::Gap(_)));
    // Wait briefly until peer rebinds the new socket inode, then reconnect -> ReplaceSource.
    let replaced = loop {
        match driver.reconnect().await {
            Ok(outcome) => break outcome,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    assert!(matches!(replaced, StepOutcome::ReplacedSource(_)));
    for _ in 0..3 {
        step_observed(&mut driver).await;
    }

    let (reattached_source, reattached_obs) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "reattached"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let reattached = reattached_obs.current();
    assert!(
        reattached.is_ready(),
        "warm reattach after ReplaceSource must be ready immediately"
    );
    assert_eq!(reattached.windows_status.stamp.unwrap().position, 1);
    assert_eq!(reattached.workspaces_status.stamp.unwrap().position, 2);
    assert_eq!(
        reattached
            .outputs_status
            .as_ref()
            .unwrap()
            .stamp
            .unwrap()
            .position,
        3
    );

    warm_source.shutdown().await.unwrap();
    reattached_source.shutdown().await.unwrap();
    let _ = cmd_tx.send(json!("done"));
    driver.close().await.unwrap();
    peer.await.unwrap();
}

/// Exact S1 Astra counterexample + driver-drop test with separately driven
/// current-thread Tokio runtimes so the stock projector is genuinely stalled
/// while Winstate advances or drops.
#[test]
fn s1_exact_astra_counterexample_and_driver_drop_send_zero_bytes_when_projector_stalls() {
    use winstate_umbriel::{
        model::Selection,
        reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
    };
    use zk_umbriel::edge::Transmission;

    for drop_driver_instead_of_removing_lower in [false, true] {
        let rt_driver = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let rt_proj = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("s1-counterexample.sock");
        let (peer_done_tx, peer_done_rx) = std::sync::mpsc::channel::<()>();
        let (send_remove_tx, mut send_remove_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let sock_srv = sock_path.clone();

        // Run scripted peer on its own background thread so neither test runtime blocks it.
        let peer_thread = std::thread::spawn(move || {
            let rt_peer = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt_peer.block_on(async move {
                let listener = UnixListener::bind(&sock_srv).unwrap();
                let (mut sub_sock, _) = read_json_line(&listener).await;
                write_event(
                    &mut sub_sock,
                    "windows",
                    json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
                )
                .await;
                write_event(&mut sub_sock, "workspaces", json!([workspace("ws", "OUT")])).await;
                write_event(&mut sub_sock, "outputs", json!([output("OUT")])).await;

                // Complete BOTH real qualification probes.
                serve_probes(&listener).await;

                if !drop_driver_instead_of_removing_lower {
                    // Wait until test requests removing `lower`.
                    let _ = send_remove_rx.recv().await;
                    write_event(&mut sub_sock, "windows", json!([window("upper", "ws", 0)])).await;
                }

                // Peer MUST receive ZERO action connections/bytes!
                let unexpected = tokio::time::timeout(
                    Duration::from_millis(120),
                    listener.accept(),
                )
                .await;
                assert!(
                    unexpected.is_err(),
                    "peer received an unexpected connection/action after source advanced or dropped!"
                );
                let _ = peer_done_rx.recv();
                drop(sub_sock);
            });
        });

        // Wait until peer socket is bound.
        while !sock_path.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }

        // 1. Connect driver on rt_driver and install all 3 families.
        let mut driver = rt_driver.block_on(async {
            let mut d = UmbrielReactiveDriver::open(
                &sock_path,
                UmbrielReactiveOptions {
                    selection: Selection::desktop(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            for _ in 0..3 {
                step_observed(&mut d).await;
            }
            d
        });

        // 2. Attach stock projector on rt_proj, let it catch up, save request(&capture, -0.1),
        //    and complete BOTH real qualification probes!
        let (stock_source, observer, saved_request, actuator) = rt_proj.block_on(async {
            let (src, obs) = zk_umbriel::attach_winstate_stock(
                driver.session(),
                SourceId::new(Backend::Umbriel, "s1"),
                zk_umbriel::Options::default(),
            )
            .unwrap();
            let cap = obs.current();
            assert!(cap.is_ready());
            assert_eq!(cap.windows.len(), 2);
            let req = request(&cap, -0.1);
            let act = src.edge_actuator().await.unwrap();
            (src, obs, req, act)
        });

        // 3. STOP polling rt_proj completely! Projector stays frozen on [upper, lower].
        if drop_driver_instead_of_removing_lower {
            drop(driver);
        } else {
            send_remove_tx.send(()).unwrap();
            rt_driver.block_on(async {
                step_observed(&mut driver).await;
            });
            assert_eq!(driver.cut().view(driver.source_id()).windows().count(), 1);
        }

        // Confirm projector watch is STILL stale at 2 windows!
        assert_eq!(observer.current().windows.len(), 2);

        // 4. Call the verified actuator with the saved request (without waking rt_proj):
        //    source-issued admission token MUST reject with ZERO bytes sent!
        let outcome = rt_driver.block_on(actuator.execute(saved_request));
        if drop_driver_instead_of_removing_lower {
            assert!(
                matches!(outcome, Transmission::Unsent(_)),
                "expected Transmission::Unsent when driver dropped, got {outcome:?}"
            );
        } else {
            assert!(
                matches!(outcome, Transmission::Superseded(_)),
                "expected Transmission::Superseded when live source advanced, got {outcome:?}"
            );
        }

        let _ = peer_done_tx.send(());
        peer_thread.join().unwrap();
        rt_proj.block_on(async {
            stock_source.shutdown().await.unwrap();
        });
    }
}

#[tokio::test]
async fn c3_subscribe_layout_rejects_automatic_reconnect_option() {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = zk_umbriel::Options::default();
    opts.native.reconnect = zk_umbriel::Reconnect::Retry {
        delay: Duration::from_millis(10),
        max_attempts: 1,
    };
    let res = zk_umbriel::subscribe_layout(
        zk_umbriel::Endpoint::new(dir.path().join("unused.sock")),
        SourceId::new(Backend::Umbriel, "cond"),
        opts,
    )
    .await;
    assert!(
        matches!(res, Err(umbriel_client::Error::InvalidOptions(_))),
        "expected InvalidOptions for unsupported reconnect policy"
    );
}

#[tokio::test]
async fn winstate_stock_matches_legacy_eligibility_and_readiness_across_all_adverse_variants_with_zero_refused_wire_bytes() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use winstate_umbriel::{
        model::Selection,
        reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
    };
    use zk_umbriel::geometry::FrozenGeometry;

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("stock-parity.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let wire_actions = Arc::new(AtomicUsize::new(0));
    let wire_actions_srv = Arc::clone(&wire_actions);

    let base_pair = || json!([window("upper", "ws", 0), window("lower", "ws", 1)]);
    let initial_windows = base_pair();

    let peer = tokio::spawn(async move {
        let (mut sub_stream, first) = read_json_line(&listener).await;
        assert_eq!(first["cmd"], "subscribe");
        write_event(&mut sub_stream, "windows", initial_windows).await;
        write_event(
            &mut sub_stream,
            "workspaces",
            json!([workspace("ws", "OUT"), workspace("ws-other", "OUT")]),
        )
        .await;
        write_event(&mut sub_stream, "outputs", json!([output("OUT")])).await;

        loop {
            tokio::select! {
                Some(data) = frame_rx.recv() => {
                    write_event(&mut sub_stream, "windows", data).await;
                }
                (mut client, q) = read_json_line(&listener) => {
                    if q["window"] == "zk-qualified-edge-check\0" {
                        client
                            .write_all(format!("{}\n", json!({"err":"unknown window: zk-qualified-edge-check\0"})).as_bytes())
                            .await
                            .unwrap();
                    } else {
                        wire_actions_srv.fetch_add(1, Ordering::SeqCst);
                        client
                            .write_all(format!("{}\n", json!({"ok":null})).as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
        }
    });

    let mut driver = UmbrielReactiveDriver::open(
        &sock_path,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..3 {
        step_observed(&mut driver).await;
    }

    let (owner, mut obs) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "parity-variants"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let _initial = obs.recv().await.unwrap();
    let actuator = owner.edge_actuator().await.unwrap();

    let group_for = |c: &DesktopCapture, ws_name: &str| {
        c.groups
            .values()
            .find(|g| g.key.workspace.native == NativeId::Text(ws_name.into()))
            .cloned()
    };

    let cases: [(&str, EdgeEligibility, bool, bool); 6] = [
        ("clean", EdgeEligibility::Eligible, true, true),
        ("missing floating", EdgeEligibility::FamilyUnavailable, false, false),
        ("duplicate slot", EdgeEligibility::InconsistentMembership, true, false),
        ("float with slot", EdgeEligibility::UnsupportedPresentation, true, false),
        ("hidden with slot", EdgeEligibility::UnsupportedPresentation, true, false),
        ("outside", EdgeEligibility::Eligible, true, true),
    ];

    for (variant, expected_elig, expected_ready, expect_wire) in cases {
        let mut rows = base_pair();
        let mut extra = window("third", "ws", 2);
        match variant {
            "float with slot" => extra["floating"] = json!(true),
            "duplicate slot" => {
                extra["floating"] = json!(true);
                extra["row"] = json!(1);
            }
            "hidden with slot" => {
                extra["tab_hidden"] = json!(true);
                extra["tabbed"] = json!(true);
            }
            "missing floating" => {
                rows[0].as_object_mut().unwrap().remove("floating");
            }
            "outside" => {
                extra["column"] = json!(-1);
                extra["row"] = json!(-1);
            }
            "clean" => {}
            _ => unreachable!(),
        }
        if !matches!(variant, "missing floating" | "clean") {
            rows.as_array_mut().unwrap().push(extra);
        }

        // Legacy reader on exact same frame.
        let legacy = Harness::ready().send("windows", rows.clone()).after;

        // Winstate stock reader on exact same frame.
        frame_tx.send(rows).unwrap();
        step_observed(&mut driver).await;
        let ws_cap = obs.recv().await.unwrap().after.clone();

        let legacy_g = group_for(&legacy, "ws").expect("legacy group");
        let ws_g = group_for(&ws_cap, "ws").expect("winstate group");

        assert_eq!(legacy.is_ready(), expected_ready, "{variant}: legacy ready");
        assert_eq!(ws_cap.is_ready(), legacy.is_ready(), "{variant}: ready parity");
        assert_eq!(
            legacy_g.edge_eligibility, expected_elig,
            "{variant}: legacy eligibility"
        );
        assert_eq!(
            ws_g.edge_eligibility, legacy_g.edge_eligibility,
            "{variant}: eligibility parity"
        );
        assert_eq!(
            ws_g.membership, legacy_g.membership,
            "{variant}: membership parity"
        );

        let before_wire = wire_actions.load(Ordering::SeqCst);
        let frozen_res = FrozenGeometry::acquire(&ws_cap, &ws_g.key, 2)
            .and_then(|m| m.compile(&ws_cap, 0, 12.0));
        if expect_wire {
            let edge = frozen_res.unwrap_or_else(|e| panic!("{variant}: expected compiled edge, got {e}"));
            let tx = actuator.execute_frozen(edge).await;
            assert!(
                matches!(tx, zk_umbriel::edge::Transmission::Handled),
                "{variant}: expected Handled, got {tx:?}"
            );
            assert_eq!(wire_actions.load(Ordering::SeqCst), before_wire + 1, "{variant}: wire count");
        } else {
            assert!(
                frozen_res.is_err(),
                "{variant}: refused variant must not compile a frozen edge"
            );
            assert_eq!(
                wire_actions.load(Ordering::SeqCst),
                before_wire,
                "{variant}: refused variant must send ZERO wire bytes"
            );
        }
    }

    // Per-workspace isolation: a float/tab contradiction on `ws` leaves `ws-other` Eligible!
    let mut other_u = window("other-upper", "ws-other", 0);
    other_u["active"] = json!(false);
    let mut other_l = window("other-lower", "ws-other", 1);
    other_l["active"] = json!(false);
    let mut bad_float = window("bad-float", "ws", 1);
    bad_float["floating"] = json!(true);
    let isolated_rows = json!([
        window("upper", "ws", 0),
        window("lower", "ws", 1),
        bad_float,
        other_u,
        other_l,
    ]);
    frame_tx.send(isolated_rows).unwrap();
    step_observed(&mut driver).await;
    let isolated_cap = obs.recv().await.unwrap().after.clone();
    assert!(isolated_cap.is_ready());
    assert_eq!(
        group_for(&isolated_cap, "ws").unwrap().edge_eligibility,
        EdgeEligibility::InconsistentMembership
    );
    assert_eq!(
        group_for(&isolated_cap, "ws-other").unwrap().edge_eligibility,
        EdgeEligibility::Eligible
    );

    owner.shutdown().await.unwrap();
    driver.close().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn warm_reattach_on_same_driver_rejects_old_plain_and_frozen_requests_with_zero_wire_bytes() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use winstate_umbriel::{
        model::Selection,
        reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
    };
    use zk_umbriel::{edge::Transmission, geometry::FrozenGeometry};

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("warm-reattach-origin.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let wire_actions = Arc::new(AtomicUsize::new(0));
    let wire_actions_srv = Arc::clone(&wire_actions);

    let pair = || json!([window("upper", "ws", 0), window("lower", "ws", 1)]);
    let initial_windows = pair();

    let peer = tokio::spawn(async move {
        let (mut sub_stream, first) = read_json_line(&listener).await;
        assert_eq!(first["cmd"], "subscribe");
        write_event(&mut sub_stream, "windows", initial_windows).await;
        write_event(&mut sub_stream, "workspaces", json!([workspace("ws", "OUT")])).await;
        write_event(&mut sub_stream, "outputs", json!([output("OUT")])).await;

        loop {
            tokio::select! {
                Some(data) = frame_rx.recv() => {
                    write_event(&mut sub_stream, "windows", data).await;
                }
                (mut client, q) = read_json_line(&listener) => {
                    if q["window"] == "zk-qualified-edge-check\0" {
                        client
                            .write_all(format!("{}\n", json!({"err":"unknown window: zk-qualified-edge-check\0"})).as_bytes())
                            .await
                            .unwrap();
                    } else {
                        wire_actions_srv.fetch_add(1, Ordering::SeqCst);
                        client
                            .write_all(format!("{}\n", json!({"ok":null})).as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
        }
    });

    let mut driver = UmbrielReactiveDriver::open(
        &sock_path,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..3 {
        step_observed(&mut driver).await;
    }

    // Attachment 1 at cut 4: save both frozen CompiledEdge and plain RelativeEdgeRequest.
    let (owner1, obs1) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "longcat"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let old = obs1.current();
    assert_eq!(old.version, ObservationVersion(1));
    let old_model = FrozenGeometry::acquire(&old, old.groups.keys().next().unwrap(), 2).unwrap();
    let saved = old_model.compile(&old, 0, 12.0).unwrap();
    let plain = request(&old, -0.1);
    owner1.shutdown().await.unwrap();

    // Advance driver across remove + restore of `lower` to cut 6.
    for data in [json!([window("upper", "ws", 0)]), pair()] {
        frame_tx.send(data).unwrap();
        step_observed(&mut driver).await;
    }

    // Attachment 2 at cut 6 under the exact same caller-chosen SourceId.
    let (owner2, obs2) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "longcat"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let new = obs2.current();
    assert_eq!(new.scope, old.scope);
    assert_eq!(new.version, ObservationVersion(1));
    assert_ne!(new.origin, old.origin);

    // Old FrozenGeometry cannot even compile against the new attachment's capture.
    assert!(old_model.compile(&new, 0, 12.0).is_err());

    let act = owner2.edge_actuator().await.unwrap();
    assert_eq!(wire_actions.load(Ordering::SeqCst), 0);

    // Old frozen plan -> Unsent, ZERO wire bytes.
    let frozen_out = act.execute_frozen(saved.clone()).await;
    assert!(
        matches!(frozen_out, Transmission::Unsent(_)),
        "expected Unsent for old frozen edge, got {frozen_out:?}"
    );
    assert_eq!(wire_actions.load(Ordering::SeqCst), 0);

    // Even overwriting request.origin on a saved CompiledEdge cannot bypass FrozenAuthority.
    let mut tampered = saved;
    tampered.request.origin = new.origin;
    let tampered_out = act.execute_frozen(tampered).await;
    assert!(
        matches!(tampered_out, Transmission::Unsent(_)),
        "expected Unsent for tampered frozen edge, got {tampered_out:?}"
    );
    assert_eq!(wire_actions.load(Ordering::SeqCst), 0);

    // Old plain request -> Unsent, ZERO wire bytes.
    let plain_out = act.execute(plain).await;
    assert!(
        matches!(plain_out, Transmission::Unsent(_)),
        "expected Unsent for old plain request, got {plain_out:?}"
    );
    assert_eq!(wire_actions.load(Ordering::SeqCst), 0);

    // Fresh control request from Attachment 2 -> Handled, 1 real wire action.
    let fresh_out = act.execute(request(&new, -0.1)).await;
    assert_eq!(fresh_out, Transmission::Handled);
    assert_eq!(wire_actions.load(Ordering::SeqCst), 1);

    owner2.shutdown().await.unwrap();
    driver.close().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn different_driver_sessions_at_identical_cut_reject_foreign_plain_and_frozen_requests() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use winstate_umbriel::{
        model::Selection,
        reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
    };
    use zk_umbriel::{edge::Transmission, geometry::FrozenGeometry};

    let dir = tempfile::tempdir().unwrap();
    let spawn_session = |name: &str| {
        let sock_path = dir.path().join(format!("{name}.sock"));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let wire_actions = Arc::new(AtomicUsize::new(0));
        let wire_actions_srv = Arc::clone(&wire_actions);
        let peer = tokio::spawn(async move {
            let (mut sub_stream, first) = read_json_line(&listener).await;
            assert_eq!(first["cmd"], "subscribe");
            write_event(
                &mut sub_stream,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            )
            .await;
            write_event(&mut sub_stream, "workspaces", json!([workspace("ws", "OUT")])).await;
            write_event(&mut sub_stream, "outputs", json!([output("OUT")])).await;

            loop {
                let (mut client, q) = read_json_line(&listener).await;
                if q["window"] == "zk-qualified-edge-check\0" {
                    client
                        .write_all(
                            format!(
                                "{}\n",
                                json!({"err":"unknown window: zk-qualified-edge-check\0"})
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                } else {
                    wire_actions_srv.fetch_add(1, Ordering::SeqCst);
                    client
                        .write_all(format!("{}\n", json!({"ok":null})).as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        (sock_path, wire_actions, peer)
    };

    let (sock_a, wire_a, peer_a) = spawn_session("session-a");
    let (sock_b, wire_b, peer_b) = spawn_session("session-b");

    let mut driver_a = UmbrielReactiveDriver::open(
        &sock_a,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut driver_b = UmbrielReactiveDriver::open(
        &sock_b,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..3 {
        step_observed(&mut driver_a).await;
        step_observed(&mut driver_b).await;
    }

    // Identical cut sequence, SourceId, Epoch, ObservationVersion, and window/workspace/output data.
    assert_eq!(driver_a.cut().seq(), driver_b.cut().seq());

    let (owner_a, obs_a) = zk_umbriel::attach_winstate_stock(
        driver_a.session(),
        SourceId::new(Backend::Umbriel, "longcat"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let (owner_b, obs_b) = zk_umbriel::attach_winstate_stock(
        driver_b.session(),
        SourceId::new(Backend::Umbriel, "longcat"),
        zk_umbriel::Options::default(),
    )
    .unwrap();

    let cap_a = obs_a.current();
    let cap_b = obs_b.current();
    assert_eq!(cap_a.scope, cap_b.scope);
    assert_eq!(cap_a.version, cap_b.version);
    assert_eq!(cap_a.windows, cap_b.windows);
    assert_eq!(cap_a.workspaces, cap_b.workspaces);
    assert_eq!(cap_a.outputs, cap_b.outputs);
    assert_ne!(cap_a.origin, cap_b.origin);

    let model_a = FrozenGeometry::acquire(&cap_a, cap_a.groups.keys().next().unwrap(), 2).unwrap();
    let saved_a = model_a.compile(&cap_a, 0, 12.0).unwrap();
    let plain_a = request(&cap_a, -0.1);

    let act_b = owner_b.edge_actuator().await.unwrap();

    // Foreign frozen & plain requests from Session A are refused on Session B with ZERO wire bytes.
    let frozen_out = act_b.execute_frozen(saved_a).await;
    assert!(
        matches!(frozen_out, Transmission::Unsent(_)),
        "expected Unsent for foreign frozen request, got {frozen_out:?}"
    );
    let plain_out = act_b.execute(plain_a).await;
    assert!(
        matches!(plain_out, Transmission::Unsent(_)),
        "expected Unsent for foreign plain request, got {plain_out:?}"
    );
    assert_eq!(wire_a.load(Ordering::SeqCst), 0);
    assert_eq!(wire_b.load(Ordering::SeqCst), 0);

    // Fresh request from Session B executes normally (1 wire action on Session B, 0 on Session A).
    let fresh_b = act_b.execute(request(&cap_b, -0.1)).await;
    assert_eq!(fresh_b, Transmission::Handled);
    assert_eq!(wire_a.load(Ordering::SeqCst), 0);
    assert_eq!(wire_b.load(Ordering::SeqCst), 1);

    owner_a.shutdown().await.unwrap();
    owner_b.shutdown().await.unwrap();
    driver_a.close().await.unwrap();
    driver_b.close().await.unwrap();
    peer_a.abort();
    peer_b.abort();
}

#[tokio::test]
async fn winstate_stock_refuses_omitted_active_scratchpad_workspace_and_geometry_with_zero_wire_bytes_and_recovers() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use winstate_umbriel::{
        model::Selection,
        reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
    };
    use zk_umbriel::{edge::Transmission, geometry::FrozenGeometry};

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("required-fields-refusal.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let wire_actions = Arc::new(AtomicUsize::new(0));
    let wire_actions_srv = Arc::clone(&wire_actions);

    let clean_pair = || {
        let mut upper = window("upper", "ws", 0);
        upper["active"] = json!(true);
        let mut lower = window("lower", "ws", 1);
        lower["active"] = json!(false);
        json!([upper, lower])
    };
    let initial_windows = clean_pair();

    let peer = tokio::spawn(async move {
        let (mut sub_stream, first) = read_json_line(&listener).await;
        assert_eq!(first["cmd"], "subscribe");
        write_event(&mut sub_stream, "windows", initial_windows).await;
        write_event(&mut sub_stream, "workspaces", json!([workspace("ws", "OUT")])).await;
        write_event(&mut sub_stream, "outputs", json!([output("OUT")])).await;

        loop {
            tokio::select! {
                Some(data) = frame_rx.recv() => {
                    write_event(&mut sub_stream, "windows", data).await;
                }
                (mut client, q) = read_json_line(&listener) => {
                    if q["window"] == "zk-qualified-edge-check\0" {
                        client
                            .write_all(format!("{}\n", json!({"err":"unknown window: zk-qualified-edge-check\0"})).as_bytes())
                            .await
                            .unwrap();
                    } else {
                        wire_actions_srv.fetch_add(1, Ordering::SeqCst);
                        client
                            .write_all(format!("{}\n", json!({"ok":null})).as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
        }
    });

    let mut driver = UmbrielReactiveDriver::open(
        &sock_path,
        UmbrielReactiveOptions {
            selection: Selection::desktop(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..3 {
        step_observed(&mut driver).await;
    }

    let (owner, mut obs) = zk_umbriel::attach_winstate_stock(
        driver.session(),
        SourceId::new(Backend::Umbriel, "required-fields"),
        zk_umbriel::Options::default(),
    )
    .unwrap();
    let initial_cap = obs.recv().await.unwrap().after.clone();
    let template_req = request(&initial_cap, -0.1);
    let actuator = owner.edge_actuator().await.unwrap();

    // Test omitting each stock-control-required field from the NON-ACTIVE row (`lower`),
    // verifying refusal (is_ready == false, InvalidSnapshot, FamilyUnavailable, zero wire bytes
    // even when attempting execution through the real actuator) followed by clean recovery.
    for omitted_field in ["active", "scratchpad", "floating", "workspace", "w"] {
        let mut malformed = clean_pair();
        malformed[1].as_object_mut().unwrap().remove(omitted_field);

        let before_wire = wire_actions.load(Ordering::SeqCst);
        frame_tx.send(malformed).unwrap();
        step_observed(&mut driver).await;
        let bad_update = obs.recv().await.unwrap();
        let bad_cap = &bad_update.after;

        assert!(
            !bad_cap.is_ready(),
            "omitting `{omitted_field}` on non-active row must withhold readiness"
        );
        assert_eq!(
            bad_cap.windows_status.health,
            Health::Stale(LossReason::InvalidSnapshot),
            "omitting `{omitted_field}` must mark windows InvalidSnapshot"
        );
        assert!(
            !bad_cap.capabilities.relative_edge_by_id,
            "omitting `{omitted_field}` must clear relative_edge_by_id"
        );
        assert!(
            bad_cap
                .groups
                .values()
                .all(|g| g.edge_eligibility == EdgeEligibility::FamilyUnavailable),
            "omitting `{omitted_field}` must mark every group FamilyUnavailable"
        );

        let gkey = bad_cap.groups.keys().next().unwrap();
        assert!(
            FrozenGeometry::acquire(bad_cap, gkey, 2).is_err(),
            "omitting `{omitted_field}` must refuse FrozenGeometry acquisition"
        );
        let attempted_req = RelativeEdgeRequest {
            basis: bad_cap.version,
            ..template_req.clone()
        };
        let direct_tx = actuator.execute(attempted_req).await;
        assert!(
            matches!(direct_tx, Transmission::Unsent(_) | Transmission::Superseded(_)),
            "omitting `{omitted_field}` must refuse real actuator execution, got {direct_tx:?}"
        );
        assert_eq!(
            wire_actions.load(Ordering::SeqCst),
            before_wire,
            "omitting `{omitted_field}` must send ZERO action bytes on the peer socket"
        );

        // Next complete valid Windows frame recovers readiness, eligibility, and real actuator sends!
        frame_tx.send(clean_pair()).unwrap();
        step_observed(&mut driver).await;
        let recovered = obs.recv().await.unwrap().after.clone();
        assert!(
            recovered.is_ready(),
            "valid Windows frame after `{omitted_field}` omission must recover readiness"
        );
        let rec_gkey = recovered.groups.keys().next().unwrap();
        assert_eq!(
            recovered.groups[rec_gkey].edge_eligibility,
            EdgeEligibility::Eligible
        );
        let edge = FrozenGeometry::acquire(&recovered, rec_gkey, 2)
            .unwrap()
            .compile(&recovered, 0, 12.0)
            .unwrap();
        assert_eq!(
            actuator.execute_frozen(edge).await,
            Transmission::Handled,
            "real actuator must succeed after `{omitted_field}` recovery"
        );
        assert_eq!(
            wire_actions.load(Ordering::SeqCst),
            before_wire + 1,
            "expected exactly 1 wire action on recovery after `{omitted_field}`"
        );
    }

    owner.shutdown().await.unwrap();
    driver.close().await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn attach_stock_retires_epoch_once_on_gap_then_replace_source_and_once_on_midstream_replace_source() {
    use winstate_umbriel::{
        model::Selection,
        reactive::{StepOutcome, UmbrielReactiveDriver, UmbrielReactiveOptions},
    };

    // Part 1: Live Gap followed by ReplaceSource (compositor restart via socket unlink + rebind)
    // advances zk_desktop::Epoch exactly ONCE (Epoch(1) -> Epoch(2), NOT Epoch(3))!
    {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("gap-then-replace.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let sock_for_srv = sock_path.clone();

        let peer = tokio::spawn(async move {
            let (mut stream, _) = read_json_line(&listener).await;
            write_event(
                &mut stream,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            )
            .await;
            write_event(&mut stream, "workspaces", json!([workspace("ws", "OUT")])).await;
            write_event(&mut stream, "outputs", json!([output("OUT")])).await;

            // Wait for restart signal, drop socket + unlink + rebind -> new inode -> ReplaceSource.
            let _ = ctrl_rx.recv().await;
            drop(stream);
            drop(listener);
            let _ = std::fs::remove_file(&sock_for_srv);
            let listener2 = UnixListener::bind(&sock_for_srv).unwrap();
            let (mut stream2, _) = read_json_line(&listener2).await;
            write_event(
                &mut stream2,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            )
            .await;
            write_event(&mut stream2, "workspaces", json!([workspace("ws", "OUT")])).await;
            write_event(&mut stream2, "outputs", json!([output("OUT")])).await;
            let _ = ctrl_rx.recv().await;
        });

        let mut driver = UmbrielReactiveDriver::open(
            &sock_path,
            UmbrielReactiveOptions {
                selection: Selection::desktop(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..3 {
            step_observed(&mut driver).await;
        }

        let (owner, mut obs) = zk_umbriel::attach_winstate_stock(
            driver.session(),
            SourceId::new(Backend::Umbriel, "single-retire"),
            zk_umbriel::Options::default(),
        )
        .unwrap();
        let init = obs.recv().await.unwrap();
        assert!(init.after.is_ready());
        assert_eq!(init.after.scope.epoch, Epoch(1));

        // Drop connection -> Gap retires Epoch(1) -> Epoch(2).
        ctrl_tx.send(()).unwrap();
        assert!(matches!(driver.step().await.unwrap(), StepOutcome::Gap(_)));
        let gap_upd = obs.recv().await.unwrap();
        assert!(!gap_upd.after.is_ready());
        assert!(!gap_upd.after.connected);
        assert_eq!(gap_upd.after.scope.epoch, Epoch(2));
        assert_eq!(
            gap_upd.continuity,
            Continuity::Discontinuous(LossReason::Disconnected)
        );

        // Reconnect against new socket inode -> ReplaceSource MUST NOT bump Epoch to 3 or emit a second retirement!
        let replaced = loop {
            match driver.reconnect().await {
                Ok(out) => break out,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        assert!(matches!(replaced, StepOutcome::ReplacedSource(_)));
        tokio::task::yield_now().await;
        assert!(
            obs.try_recv().unwrap().is_none(),
            "ReplaceSource while already retired after Gap must not emit a second retirement"
        );
        assert_eq!(obs.current().scope.epoch, Epoch(2));

        // Fresh 3 families arrive on the replacement source -> ready at Epoch(2)!
        for _ in 0..3 {
            step_observed(&mut driver).await;
        }
        let mut ready = obs.current();
        while !ready.is_ready() {
            ready = obs.recv().await.unwrap().after.clone();
        }
        assert_eq!(
            ready.scope.epoch,
            Epoch(2),
            "Gap + ReplaceSource must land on Epoch(2), never Epoch(3)"
        );

        owner.shutdown().await.unwrap();
        let _ = ctrl_tx.send(());
        driver.close().await.unwrap();
        peer.await.unwrap();
    }

    // Part 2: Mid-stream ReplaceSource WITHOUT prior Gap (live instance token change)
    // still retires the old epoch and advances Epoch once (Epoch(1) -> Epoch(2))!
    {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("midstream-replace.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

        let layout_state = |instance: &str| {
            json!({
                "version": 1,
                "instance": instance,
                "active": "upper",
                "columns": [],
                "unsupported_workspaces": []
            })
        };

        let peer = tokio::spawn(async move {
            let (mut stream, _) = read_json_line(&listener).await;
            write_event(
                &mut stream,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            )
            .await;
            write_event(&mut stream, "workspaces", json!([workspace("ws", "OUT")])).await;
            write_event(&mut stream, "outputs", json!([output("OUT")])).await;
            write_event(&mut stream, "layout-state", layout_state("inst-a")).await;

            // Trigger mid-stream instance swap WITHOUT closing the socket!
            let _ = ctrl_rx.recv().await;
            write_event(&mut stream, "layout-state", layout_state("inst-b")).await;
            write_event(
                &mut stream,
                "windows",
                json!([window("upper", "ws", 0), window("lower", "ws", 1)]),
            )
            .await;
            write_event(&mut stream, "workspaces", json!([workspace("ws", "OUT")])).await;
            write_event(&mut stream, "outputs", json!([output("OUT")])).await;
            let _ = ctrl_rx.recv().await;
        });

        let mut driver = UmbrielReactiveDriver::open(
            &sock_path,
            UmbrielReactiveOptions {
                selection: Selection::desktop().with_layout_state(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..4 {
            step_observed(&mut driver).await;
        }

        let (owner, mut obs) = zk_umbriel::attach_winstate_stock(
            driver.session(),
            SourceId::new(Backend::Umbriel, "midstream-replace"),
            zk_umbriel::Options::default(),
        )
        .unwrap();
        let init = obs.recv().await.unwrap();
        assert!(init.after.is_ready());
        assert_eq!(init.after.scope.epoch, Epoch(1));

        // Mid-stream instance swap while live/connected -> ReplacedSource retires Epoch(1) -> Epoch(2)!
        ctrl_tx.send(()).unwrap();
        let replaced = driver.step().await.unwrap();
        assert!(matches!(replaced, StepOutcome::ReplacedSource(_)));

        let disc = obs.recv().await.unwrap();
        assert!(!disc.after.is_ready());
        assert_eq!(disc.after.scope.epoch, Epoch(2));
        assert_eq!(
            disc.continuity,
            Continuity::Discontinuous(LossReason::EpochChanged)
        );

        for _ in 0..3 {
            step_observed(&mut driver).await;
        }
        let mut ready = obs.current();
        while !ready.is_ready() {
            ready = obs.recv().await.unwrap().after.clone();
        }
        assert_eq!(ready.scope.epoch, Epoch(2));

        owner.shutdown().await.unwrap();
        let _ = ctrl_tx.send(());
        driver.close().await.unwrap();
        peer.await.unwrap();
    }
}
