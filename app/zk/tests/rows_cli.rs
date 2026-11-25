#![cfg(feature = "umbriel")]

use std::process::{Command, Output};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    net::UnixListener,
    time::{Duration, timeout},
};

fn catalog(order: &str, focused: &str) -> Value {
    let row = |id: &str, index, output, active| {
        json!({"id":id, "name":id, "named":true, "index":index, "output":output,
            "active":active, "focused":focused == id, "occupied":true, "layout":"scrolling",
            "window_count":1, "focused_window":"", "urgent":false, "layout_override":false})
    };
    // Wire order is deliberately different from display order; no history key.
    let mut entries: Vec<_> = order
        .split_whitespace()
        .enumerate()
        .map(|(i, id)| row(id, i + 1, "DP-1", focused == id))
        .collect();
    entries.push(row("Z", 1, "DP-2", true));
    entries.reverse();
    json!(entries)
}

type Exchange = (Value, Option<Value>);

fn read(order: &str, focused: &str) -> Exchange {
    (json!({"cmd":"workspaces"}), Some(json!({"ok":catalog(order, focused)})))
}

fn switch(index: usize) -> Exchange {
    (
        json!({"cmd":"action", "action":"workspace-switch", "workspace":index, "output":"DP-1"}),
        Some(json!({"ok":null})),
    )
}

fn step(action: &str) -> Exchange {
    (json!({"cmd":"action", "action":action}), Some(json!({"ok":null})))
}

async fn run(args: &[&str], script: Vec<Exchange>) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("native");
    let peer = UnixListener::bind(&socket).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zk"));
    cmd.env_clear().arg("rows").arg("--socket").arg(socket).args(args);
    let mut result = tokio::task::spawn_blocking(move || cmd.output().unwrap());
    for (expected, reply) in script {
        let (mut conn, _) = tokio::select! {
            received = timeout(Duration::from_secs(5), peer.accept()) => received.unwrap().unwrap(),
            output = &mut result => panic!("expected {expected}, got {:?}", output.unwrap()),
        };
        let mut line = String::new();
        timeout(Duration::from_secs(2), tokio::io::BufReader::new(&mut conn).read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), expected);
        if let Some(reply) = reply {
            conn.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    }
    tokio::select! {
        // A queued extra request is a failure, even if the process already exited.
        biased;
        _ = peer.accept() => panic!("the client sent a request after the script ended"),
        output = timeout(Duration::from_secs(5), result) => output.unwrap().unwrap(),
    }
}

fn success(output: Output) -> Value {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn error(output: Output, reason: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}

#[tokio::test]
async fn list_sort_boundary_and_preview_are_workspace_only_reads() {
    let list = success(run(&["list"], vec![read("A B C D", "A")]).await);
    let ids: Vec<_> = list.as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["A", "B", "C", "D", "Z"]);
    let boundary = success(run(&["down", "B", "Z"], vec![read("A B C D", "A")]).await);
    assert_eq!(boundary["status"], "boundary");
    assert_eq!(boundary["id"], "Z");
    let preview = success(run(&["up", "C", "B", "--dry-run"], vec![read("A B C D", "A")]).await);
    assert_eq!(
        preview,
        json!({"status":"preview", "moves":[
            {"id":"B", "output":"DP-1", "from":2, "to":1},
            {"id":"C", "output":"DP-1", "from":3, "to":2}
        ]})
    );
}

#[tokio::test]
async fn focused_workspace_needs_no_switch_and_selection_steps_from_leading_edge() {
    let output = run(&["up"], vec![read("A B C D", "B"), step("workspace-move-up"), read("B A C D", "B")]).await;
    assert_eq!(success(output)["status"], "moved");
    let output = run(
        &["down", "B", "A"],
        vec![
            read("B A C D", "B"),
            switch(2),
            read("B A C D", "A"),
            step("workspace-move-down"),
            read("B C A D", "A"),
            switch(1),
            read("B C A D", "B"),
            step("workspace-move-down"),
            read("C B A D", "B"),
        ],
    )
    .await;
    assert_eq!(
        success(output)["moves"],
        json!([
            {"id":"A", "output":"DP-1", "from":2, "to":3}, {"id":"B", "output":"DP-1", "from":1, "to":2}
        ])
    );
}

#[tokio::test]
async fn topology_or_focus_change_during_switch_prevents_the_move() {
    for (order, focus) in [("A B C D", "A"), ("A B D C", "B")] {
        error(
            run(&["up", "B"], vec![read("A B C D", "A"), switch(2), read(order, focus)]).await,
            "switch did not leave the expected order and focus",
        );
    }
}

#[tokio::test]
async fn uncertainty_noop_and_unexpected_order_abort_the_tail() {
    let action = step("workspace-move-up");
    for (reply, after, reason) in [
        (None, None, "no successful native acknowledgement"),
        (action.1.clone(), Some(("B A C D", "C")), "did not move the row"),
        (action.1.clone(), Some(("B D C A", "C")), "observed order differs"),
    ] {
        let mut script = vec![
            read("A B C D", "B"),
            action.clone(),
            read("B A C D", "B"),
            switch(3),
            read("B A C D", "C"),
            (action.0.clone(), reply),
        ];
        script.extend(after.map(|(order, focus)| read(order, focus)));
        let result = run(&["up", "B", "C", "D"], script).await;
        assert!(String::from_utf8_lossy(&result.stderr).contains("1/3 verified swaps"));
        error(result, reason);
    }
}

#[tokio::test]
async fn invalid_selection_and_non_contiguous_order_are_rejected_before_any_action() {
    error(run(&["up", "B", "missing"], vec![read("A B C", "B")]).await, "unknown workspace ID");
    error(run(&["up", "B", "B"], vec![read("A B C", "B")]).await, "duplicate workspace ID");
    let (request, mut reply) = read("A B C", "B");
    reply.as_mut().unwrap()["ok"][1]["index"] = json!(2);
    error(run(&["up"], vec![(request, reply)]).await, "non-contiguous or duplicate workspace indices");
}
