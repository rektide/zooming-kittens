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
        //    source-issued admission token MUST reject with Unsent and ZERO bytes sent!
        let outcome = rt_driver.block_on(actuator.execute(saved_request));
        assert!(
            matches!(outcome, Transmission::Unsent(_)),
            "expected Transmission::Unsent when source advanced/dropped, got {outcome:?}"
        );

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
