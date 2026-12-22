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
    let boundary = success(run(&["move", "2", "3", "-n", "-2"], vec![read("A B C D", "A")]).await);
    assert_eq!(boundary["status"], "boundary");
    assert_eq!(boundary["id"], "B");
    let preview = success(run(&["move", "4", "3", "-n", "-2", "--dry-run"], vec![read("A B C D", "A")]).await);
    assert_eq!(
        preview,
        json!({"status":"preview", "moves":[
            {"id":"C", "output":"DP-1", "from":3, "to":1},
            {"id":"D", "output":"DP-1", "from":4, "to":2}
        ]})
    );
}

#[tokio::test]
async fn overshoot_packs_selected_rows_before_the_trailing_empty_and_verifies_only_needed_swaps() {
    let dynamic = |order, focused| {
        let (req, mut reply) = read(order, focused);
        for row in reply.as_mut().unwrap()["ok"].as_array_mut().unwrap() {
            if row["id"] == "E" {
                row["named"] = json!(false);
                row["occupied"] = json!(false);
                row["window_count"] = json!(0);
            }
        }
        (req, reply)
    };
    let initial = || dynamic("A B C D E", "B");
    let script = || vec![initial(), step("workspace-move-down"), dynamic("A C B D E", "B")];
    let expected = json!([{"id":"B", "output":"DP-1", "from":2, "to":3}]);
    let preview = success(run(&["2", "4", "-n", "12", "--dry-run"], vec![initial()]).await);
    assert_eq!(preview, json!({"status":"preview", "moves":expected}));
    let actual = success(run(&["2", "4", "-n", "12"], script()).await);
    assert_eq!(actual, json!({"status":"moved", "moves":expected}));
    let at_bottom = success(run(&["4", "5", "-n", "12"], vec![initial()]).await);
    assert_eq!(at_bottom["status"], "boundary");
    let mixed = success(run(&["2", "5", "-n", "12", "--dry-run"], vec![initial()]).await);
    assert_eq!(mixed["moves"], json!([{"id":"B", "output":"DP-1", "from":2, "to":4}]));
    let fixed = success(run(&["2", "4", "-n", "12", "--dry-run"], vec![read("A B C D", "B")]).await);
    assert_eq!(fixed["moves"], expected);
}

#[tokio::test]
async fn focused_workspace_needs_no_switch_and_selection_steps_from_leading_edge() {
    let output = run(
        &["move", "-n", "-1"],
        vec![read("A B C D", "B"), step("workspace-move-up"), read("B A C D", "B")],
    )
    .await;
    assert_eq!(success(output)["status"], "moved");
    let output = run(
        &["move", "1", "2", "-n", "+2"],
        vec![
            read("B A C D", "B"),
            switch(2),
            read("B A C D", "A"),
            step("workspace-move-down"),
            read("B C A D", "A"),
            step("workspace-move-down"),
            read("B C D A", "A"),
            switch(1),
            read("B C D A", "B"),
            step("workspace-move-down"),
            read("C B D A", "B"),
            step("workspace-move-down"),
            read("C D B A", "B"),
        ],
    )
    .await;
    assert_eq!(
        success(output)["moves"],
        json!([
            {"id":"A", "output":"DP-1", "from":2, "to":4}, {"id":"B", "output":"DP-1", "from":1, "to":3}
        ])
    );
}

#[tokio::test]
async fn topology_or_focus_change_during_switch_prevents_the_move() {
    for (order, focus) in [("A B C D", "A"), ("A B D C", "B")] {
        error(
            run(&["move", "2", "-n", "-1"], vec![read("A B C D", "A"), switch(2), read(order, focus)]).await,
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
        let result = run(&["move", "2", "3", "4", "-n", "-1"], script).await;
        assert!(String::from_utf8_lossy(&result.stderr).contains("1/3 verified swaps"));
        error(result, reason);
    }
}

#[tokio::test]
async fn invalid_selection_and_non_contiguous_order_are_rejected_before_any_action() {
    error(run(&["move", "2", "4"], vec![read("A B C", "B")]).await, "no row 4");
    error(run(&["move", "2", "2"], vec![read("A B C", "B")]).await, "duplicate workspace ID");
    let (request, mut reply) = read("A B C", "B");
    reply.as_mut().unwrap()["ok"][1]["index"] = json!(2);
    error(run(&["move"], vec![(request, reply)]).await, "non-contiguous or duplicate workspace indices");
}

#[tokio::test]
async fn ordinals_and_explicit_ids_resolve_independently_on_the_preferred_output() {
    // A transferred workspace retains its original DP-3 prefix. DP-2 also has
    // suffix 7, but is not preferred. Suffix 8 exists only off this output.
    let native = |focus| {
        let (request, mut reply) = read("DP-1:11 DP-3:7 DP-1:9", focus);
        let rows = reply.as_mut().unwrap()["ok"].as_array_mut().unwrap();
        rows[0]["id"] = json!("DP-2:7");
        rows[0]["focused"] = json!(focus == "DP-2:7");
        let mut other = rows[0].clone();
        other["id"] = json!("DP-2:8");
        other["index"] = json!(2);
        other["active"] = json!(false);
        other["focused"] = json!(false);
        rows.push(other);
        (request, reply)
    };
    let moves = success(run(&["move", "u:7", "u:DP-2:7", "--dry-run"], vec![native("DP-1:11")]).await);
    assert_eq!(
        moves["moves"],
        json!([
            {"id":"DP-2:7", "output":"DP-2", "from":1, "to":2},
            {"id":"DP-3:7", "output":"DP-1", "from":2, "to":3}
        ])
    );
    assert_eq!(success(run(&["2", "u:DP-2:7", "--dry-run"], vec![native("DP-1:11")]).await), moves);
    assert_eq!(success(run(&["1", "--dry-run"], vec![native("DP-2:7")]).await)["moves"][0]["id"], "DP-2:7");
    // On DP-1 there is a native suffix 7, but there is no seventh row.
    error(run(&["7"], vec![native("DP-1:11")]).await, "no row 7");
    assert_eq!(success(run(&["move", "u:DP-2:7", "--dry-run"], vec![native("")]).await)["status"], "preview");
    error(run(&["move", "1"], vec![native("")]).await, "no preferred output");
    error(run(&["move", "u:7"], vec![native("")]).await, "no preferred output");
    error(run(&["move", "u:8"], vec![native("DP-1:11")]).await, "unknown Umbriel workspace ID suffix");
    error(run(&["move", "2", "u:DP-3:7"], vec![native("DP-1:11")]).await, "duplicate workspace ID");
    error(
        run(&["move", "u:7"], vec![read("DP-1:7 DP-3:7 DP-1:9", "DP-1:7")]).await,
        "ambiguous workspace ID suffix",
    );
}

#[tokio::test]
async fn colonless_exact_ids_select_across_outputs_and_refuse_suffix_conflicts() {
    // Current Umbriel generates session-wide `ws-N` IDs without colons.
    let modern = |focus| {
        let (request, mut reply) = read("ws-2 ws-3 ws-4", focus);
        let rows = reply.as_mut().unwrap()["ok"].as_array_mut().unwrap();
        rows[0]["id"] = json!("ws-1");
        rows[0]["focused"] = json!(focus == "ws-1");
        let mut second = rows[0].clone();
        second["id"] = json!("ws-5");
        second["index"] = json!(2);
        second["active"] = json!(false);
        second["focused"] = json!(false);
        rows.push(second);
        (request, reply)
    };
    let expected = json!({"status":"preview", "moves":[{"id":"ws-1", "output":"DP-2", "from":1, "to":2}]});
    // With DP-1 focused, `u:ws-1` and `id:ws-1` both select `ws-1` on DP-2.
    assert_eq!(success(run(&["u:ws-1", "--dry-run"], vec![modern("ws-2")]).await), expected);
    assert_eq!(success(run(&["id:ws-1", "--dry-run"], vec![modern("ws-2")]).await), expected);
    // Even with no preferred output, both exact forms resolve across the catalog.
    assert_eq!(success(run(&["u:ws-1", "--dry-run"], vec![modern("")]).await), expected);
    assert_eq!(success(run(&["id:ws-1", "--dry-run"], vec![modern("")]).await), expected);

    // Conflict: DP-1 (preferred) has `DP-1:ws-1` and DP-2 has exact `ws-1`.
    let conflict = || {
        let (request, mut reply) = read("DP-1:ws-1 DP-1:ws-2", "DP-1:ws-1");
        let rows = reply.as_mut().unwrap()["ok"].as_array_mut().unwrap();
        rows[0]["id"] = json!("ws-1");
        let mut second = rows[0].clone();
        second["id"] = json!("ws-9");
        second["index"] = json!(2);
        second["active"] = json!(false);
        second["focused"] = json!(false);
        rows.push(second);
        (request, reply)
    };
    error(run(&["u:ws-1", "--dry-run"], vec![conflict()]).await, "conflicting workspace selector");
    assert_eq!(
        success(run(&["id:ws-1", "--dry-run"], vec![conflict()]).await),
        json!({"status":"preview", "moves":[{"id":"ws-1", "output":"DP-2", "from":1, "to":2}]})
    );
    assert_eq!(
        success(run(&["id:DP-1:ws-1", "--dry-run"], vec![conflict()]).await),
        json!({"status":"preview", "moves":[{"id":"DP-1:ws-1", "output":"DP-1", "from":1, "to":2}]})
    );
    error(run(&["id:"], vec![]).await, "expected an exact workspace ID");
}

#[tokio::test]
async fn zero_is_invalid_and_focus_loss_mid_distance_stops_after_the_verified_swap() {
    error(run(&["move", "-n", "0"], vec![]).await, "invalid value '0'");
    let result = run(
        &["move", "-n", "-2"],
        vec![read("A B C D", "C"), step("workspace-move-up"), read("A C B D", "A")],
    )
    .await;
    assert!(String::from_utf8_lossy(&result.stderr).contains("1/2 verified swaps"));
    error(result, "focus changed");
}

#[tokio::test]
async fn implicit_move_parses_like_explicit_move_without_touching_bare_invocations() {
    let snapshot = || read("DP-1:11 DP-1:12 DP-1:13 DP-1:14", "DP-1:13");
    for (args, explicit) in [
        (vec!["-n", "-2", "3", "--dry-run"], vec!["move", "-n", "-2", "3", "--dry-run"]),
        (vec!["2", "u:13", "--dry-run"], vec!["move", "2", "u:13", "--dry-run"]),
        (vec!["--dry-run"], vec!["move", "--dry-run"]),
    ] {
        assert_eq!(success(run(&args, vec![snapshot()]).await), success(run(&explicit, vec![snapshot()]).await));
    }
    let result = run(
        &["-n", "-1"],
        vec![snapshot(), step("workspace-move-up"), read("DP-1:11 DP-1:13 DP-1:12 DP-1:14", "DP-1:13")],
    )
    .await;
    assert_eq!(success(result)["status"], "moved");
    error(run(&[], vec![]).await, "required arguments"); // Only --socket was supplied by the fixture.
    error(run(&["-n", "0"], vec![]).await, "invalid value '0'");
    error(run(&["0"], vec![]).await, "positive, one-based integers");
    error(run(&["DP-1:13"], vec![]).await, "prefixed with u:");
    error(run(&["u:"], vec![]).await, "expected an Umbriel ID");
    error(run(&["list", "--dry-run"], vec![]).await, "unexpected argument");
    error(run(&["-n", "2", "list"], vec![]).await, "put move arguments after");
}
