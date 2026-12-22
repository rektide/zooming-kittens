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
