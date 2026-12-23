//! Native acceptance covers successful moves. These scripted peers control
//! the cases a real desktop can't reliably stage: stale focus, a lost reply,
//! a rejected family and terminal loss while an oracle still has readers.
#![cfg(feature = "umbriel")]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

fn workspace() -> Value {
    // Includes every layout fact, but deliberately no `previous` history.
    json!([{"id":"ws", "name":"", "named":false, "index":1, "output":"DP", "active":true,"focused":true,"occupied":true,"layout":"scrolling","window_count":2,"focused_window":"source","urgent":false,"layout_override":false}])
}

fn window(id: &str, column: usize, active: bool) -> Value {
    json!({"id":id, "workspace":"ws", "scratchpad":"", "active":active, "app_id":"editor", "title":id,
        "xdg_tag":"", "content_type":"none", "floating":false, "focused":active,"urgent":false,"xwayland":false,"pid":20,
        "x":800*column,"y":0,"w":800,"h":600,"output":"DP","parent":"", "column":column,"row":0,"tabbed":false,
        "tab_index":-1,"tab_hidden":false,"title_bar":false,"fullscreen":false,"maximized":false,"maximized_to_edges":false,
        "pinned":false,"visible":true,"minimizable":false,"minimized":false,"region":null,
        "border_effect":{"name":"","pool":"","source":"default","suppressed":false,"overlay":""},
        "window_effect":{"name":"","pool":"","source":"default","suppressed":false}})
}

fn cmd(dir: &Path, verb: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zk"));
    cmd.env_clear()
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_RUNTIME_DIR", dir)
        .arg(verb)
        .arg("--socket")
        .arg(dir.join("native"));
    cmd
}

fn request(peer: &UnixListener, expected: Value) -> UnixStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match peer.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5))
            }
            err => panic!("expected {expected}: {err:?}"),
        }
    };
    let mut line = String::new();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), expected);
    stream
}

fn listener(dir: &Path) -> UnixListener {
    let sock = UnixListener::bind(dir.join("native")).unwrap();
    sock.set_nonblocking(true).unwrap();
    sock
}

fn error(out: Output) -> String {
    assert!(
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8(out.stderr).unwrap()
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn no_effect_on_focus_change_and_no_replay_after_lost_ack() {
    for lose_ack in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let source = window("source", 1, true);
        let anchor = window("anchor", 0, false);
        let windows = json!([source, anchor]);
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", windows.clone()),
            ("windows", windows),
            ("focused-window", if lose_ack { source } else { anchor }),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        if lose_ack {
            drop(request(
                &sock,
                json!({"cmd":"action", "action":"window-consume-left"}),
            ));
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains(if lose_ack {
                "no successful native acknowledgement"
            } else {
                "native action target changed"
            }),
            "{message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

fn until(mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < deadline, "condition did not become true");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn changed_native_strip_is_not_reported_as_already_placed() {
    let dir = tempfile::tempdir().unwrap();
    let sock = listener(dir.path());
    let mut client = ChildGuard(
        cmd(dir.path(), "place")
            .args(["--oneshot", "anchor"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut source = window("source", 0, true);
    source["row"] = json!(1);
    source["y"] = json!(300);
    let anchor = window("anchor", 0, false);
    for (q, data) in [
        ("workspaces", workspace()),
        ("windows", json!([source, anchor])),
        ("windows", json!([window("source", 1, true), anchor])),
    ] {
        writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":data})).unwrap();
    }
    assert!(!client.0.wait().unwrap().success());
    assert!(
        std::io::read_to_string(client.0.stderr.take().unwrap())
            .unwrap()
            .contains("strip changed")
    );
    assert_eq!(
        sock.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn one_subscription_serves_multiple_queries_and_never_serves_last_good_as_current() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock = listener(dir.path());
    let _daemon = ChildGuard(cmd(dir.path(), "oracle").spawn().unwrap());
    let mut watch = request(
        &sock,
        json!({"cmd":"subscribe", "events":["windows","workspaces"]}),
    );
    let query = |args: &[&str]| {
        cmd(dir.path(), "place")
            .arg("--dry-run")
            .args(args)
            .output()
            .unwrap()
    };
    until(|| dir.path().join("zk-oracle.sock").exists());
    assert!(error(query(&["anchor"])).contains("layout unavailable"));
    let rows = json!([window("source", 1, true), window("anchor", 0, false)]);
    for (family, data) in [("windows", rows.clone()), ("workspaces", workspace())] {
        writeln!(watch, "{}", json!({"event":family,"data":data})).unwrap();
    }
    until(|| query(&["anchor"]).status.success());
    let answer = query(&[
        "--title",
        "anchor",
        "--app-id",
        "editor",
        "--direction",
        "above",
    ]);
    let row: Value = serde_json::from_slice(&answer.stdout).unwrap();
    assert_eq!(row["status"], "preview");
    assert_eq!(row["actions"], 0);
    assert_eq!(row["direction"], "above");
    assert!(row["source"]["first_seen"].is_number());
    assert!(error(query(&["source"])).contains("anchor is the active window"));
    assert!(error(query(&["unknown"])).contains("not found"));
    let mut duplicate = rows.clone();
    duplicate[0]["title"] = json!("anchor");
    writeln!(watch, "{}", json!({"event":"windows","data":duplicate})).unwrap();
    until(|| {
        let r = query(&["--title", "anchor"]);
        !r.status.success() && error(r).contains("ambiguous")
    });
    writeln!(watch, "{}", json!({"event":"windows","data":[{}]})).unwrap();
    until(|| {
        let r = query(&["anchor"]);
        !r.status.success() && error(r).contains("layout unavailable")
    });
    writeln!(watch, "{}", json!({"event":"windows","data":rows})).unwrap();
    until(|| query(&["anchor"]).status.success());
    drop(watch);
    until(|| {
        let r = query(&["anchor"]);
        !r.status.success() && error(r).contains("layout unavailable")
    });
    assert_eq!(
        sock.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn post_ack_unlocated_tiled_member_fails_verification_without_second_action_in_both_modes() {
    let source = window("source", 1, true);
    let anchor = window("anchor", 0, false);
    let mut source_after = window("source", 0, true);
    source_after["row"] = json!(1);
    source_after["y"] = json!(300);
    let mut unlocated = window("unlocated", 0, false);
    unlocated["column"] = json!(-1);
    unlocated["row"] = json!(-1);

    let before = json!([source, anchor]);
    let after_with_unlocated = json!([anchor, source_after, unlocated]);

    // 1. `--oneshot` mode: ack once, fail verification, send no second action.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", before.clone()),
            ("windows", before.clone()),
            ("focused-window", source.clone()),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        writeln!(
            request(&sock, json!({"cmd":"action", "action":"window-consume-left"})),
            "{}",
            json!({"ok":null})
        )
        .unwrap();
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", after_with_unlocated.clone()),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("acknowledged but not verified"),
            "expected verification failure, got: {message}"
        );
        assert!(
            message.contains("incomplete destination strip"),
            "expected incomplete strip reason, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // 2. Resident `oracle` mode (also exercising quiet Windows-first baseline startup):
    //    ack once, fail verification, send no second action.
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = listener(dir.path());
        let _daemon = ChildGuard(cmd(dir.path(), "oracle").spawn().unwrap());
        let mut watch = request(
            &sock,
            json!({"cmd":"subscribe", "events":["windows","workspaces"]}),
        );
        until(|| dir.path().join("zk-oracle.sock").exists());
        for (family, data) in [("windows", before.clone()), ("workspaces", workspace())] {
            writeln!(watch, "{}", json!({"event":family,"data":data})).unwrap();
        }
        until(|| {
            cmd(dir.path(), "place")
                .args(["--dry-run", "anchor"])
                .output()
                .unwrap()
                .status
                .success()
        });

        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        for (q, value) in [
            ("windows", before.clone()),
            ("focused-window", source.clone()),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        writeln!(
            request(&sock, json!({"cmd":"action", "action":"window-consume-left"})),
            "{}",
            json!({"ok":null})
        )
        .unwrap();
        writeln!(
            watch,
            "{}",
            json!({"event":"windows","data":after_with_unlocated})
        )
        .unwrap();

        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("acknowledged but not verified"),
            "expected verification failure, got: {message}"
        );
        assert!(
            message.contains("incomplete destination strip"),
            "expected incomplete strip reason, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn omitted_layout_contradicted_float_and_tab_hidden_are_refused_before_any_action() {
    let source = window("source", 1, true);
    let anchor = window("anchor", 0, false);

    // 1. Omitted `layout` field on workspace -> refused before any precheck or action.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut ws_no_layout = workspace();
        ws_no_layout[0].as_object_mut().unwrap().remove("layout");
        for (q, value) in [
            ("workspaces", ws_no_layout),
            ("windows", json!([source, anchor])),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("layout mode is unreported"),
            "expected missing layout mode refusal, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // 2. Floating source reporting positive slot `(0, 0)` -> refused in preview / before any action.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "--dry-run", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut bad_float = window("source", 0, true);
        bad_float["floating"] = json!(true);
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", json!([bad_float, anchor])),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("floating window also reported slot"),
            "expected contradicted float slot refusal, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // 3. Tab-hidden extra member on destination workspace -> refused in preview / before any action.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "--dry-run", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut hidden = window("hidden", 0, false);
        hidden["tabbed"] = json!(true);
        hidden["tab_hidden"] = json!(true);
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", json!([source, anchor, hidden])),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("tab-hidden"),
            "expected tab-hidden refusal, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // 4. Legitimate unrelated float (`column = -1, row = -1`) stays allowed in preview.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "--dry-run", "anchor"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut good_float = window("float_ok", 0, false);
        good_float["floating"] = json!(true);
        good_float["column"] = json!(-1);
        good_float["row"] = json!(-1);
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", json!([source, anchor, good_float])),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        let status = client.0.wait().unwrap();
        let stdout = std::io::read_to_string(client.0.stdout.take().unwrap()).unwrap();
        let stderr = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(status.success(), "unrelated float should be allowed: {stderr}");
        let preview: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(preview["status"], "preview");
        assert_eq!(preview["next"], "consume_left");
    }
}

#[test]
fn resident_oracle_rejects_destination_workspace_retirement_and_reappearance_across_step() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let sock = listener(dir.path());
    let _daemon = ChildGuard(cmd(dir.path(), "oracle").spawn().unwrap());
    let mut watch = request(
        &sock,
        json!({"cmd":"subscribe", "events":["windows","workspaces"]}),
    );
    until(|| dir.path().join("zk-oracle.sock").exists());

    let source = window("source", 1, true);
    let anchor = window("anchor", 0, false);
    let mut source_after = window("source", 0, true);
    source_after["row"] = json!(1);
    source_after["y"] = json!(300);

    // Quiet Windows-first baseline startup.
    let before = json!([source, anchor]);
    for (family, data) in [("windows", before.clone()), ("workspaces", workspace())] {
        writeln!(watch, "{}", json!({"event":family,"data":data})).unwrap();
    }
    let dry_run = || {
        let out = cmd(dir.path(), "place")
            .args(["--dry-run", "anchor"])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| serde_json::from_slice::<Value>(&out.stdout).unwrap())
    };
    let mut initial_ws_first_seen = None;
    until(|| {
        if let Some(v) = dry_run() {
            initial_ws_first_seen = v["anchor"]["workspace_first_seen"].as_u64();
            true
        } else {
            false
        }
    });
    let initial_ws_first_seen = initial_ws_first_seen.expect("resident oracle reports workspace_first_seen");

    let mut client = ChildGuard(
        cmd(dir.path(), "place")
            .args(["anchor"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    for (q, value) in [
        ("windows", before),
        ("focused-window", source),
    ] {
        writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
    }
    let mut action_stream = request(&sock, json!({"cmd":"action", "action":"window-consume-left"}));

    // Destination workspace retires and reappears with the SAME id `"ws"`, then windows updates
    // to the expected target layout. Wait until the oracle has processed all three frames before
    // acknowledging the action so verification deterministically sees the reincarnated workspace.
    writeln!(watch, "{}", json!({"event":"workspaces","data":[]})).unwrap();
    writeln!(watch, "{}", json!({"event":"workspaces","data":workspace()})).unwrap();
    writeln!(
        watch,
        "{}",
        json!({"event":"windows","data":[anchor, source_after]})
    )
    .unwrap();
    until(|| {
        dry_run().is_some_and(|v| {
            v["anchor"]["workspace_first_seen"]
                .as_u64()
                .is_some_and(|seen| seen > initial_ws_first_seen)
                && v["next"].is_null()
        })
    });
    writeln!(action_stream, "{}", json!({"ok":null})).unwrap();

    assert!(!client.0.wait().unwrap().success());
    let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
    assert!(
        message.contains("acknowledged but not verified"),
        "expected verification failure, got: {message}"
    );
    assert!(
        message.contains("changed unexpectedly"),
        "expected lifetime change rejection, got: {message}"
    );
    assert_eq!(
        sock.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn omitted_slot_float_source_preview_and_post_ack_extra_float_are_refused() {
    let source = window("source", 1, true);
    let anchor = window("anchor", 0, false);
    let mut source_after = window("source", 0, true);
    source_after["row"] = json!(1);
    source_after["y"] = json!(300);

    // 1. Floating source omitting both `column` and `row`: refused in `--oneshot --dry-run`
    //    preview (must NOT offer `tile`), zero actions sent.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "--dry-run", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut omitted_float = window("source", 0, true);
        omitted_float["floating"] = json!(true);
        omitted_float.as_object_mut().unwrap().remove("column");
        omitted_float.as_object_mut().unwrap().remove("row");
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", json!([omitted_float, anchor])),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("omitted slot coordinates"),
            "expected omitted float slot refusal in preview, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    let mut omitted_extra_float = window("extra_float", 0, false);
    omitted_extra_float["floating"] = json!(true);
    omitted_extra_float.as_object_mut().unwrap().remove("column");
    omitted_extra_float.as_object_mut().unwrap().remove("row");

    let before = json!([source, anchor]);
    let after_with_omitted_float = json!([anchor, source_after, omitted_extra_float]);

    // 2. Post-ack extra float omitting both `column` and `row` on destination workspace
    //    fails verification in `--oneshot` mode (never yields `placed`), zero second actions.
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = listener(dir.path());
        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["--oneshot", "anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", before.clone()),
            ("windows", before.clone()),
            ("focused-window", source.clone()),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        writeln!(
            request(&sock, json!({"cmd":"action", "action":"window-consume-left"})),
            "{}",
            json!({"ok":null})
        )
        .unwrap();
        for (q, value) in [
            ("workspaces", workspace()),
            ("windows", after_with_omitted_float.clone()),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("acknowledged but not verified"),
            "expected post-ack verification failure, got: {message}"
        );
        assert!(
            message.contains("omitted slot coordinates"),
            "expected omitted float slot reason, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    // 3. Post-ack extra float omitting both `column` and `row` on destination workspace
    //    also fails verification in resident `oracle` mode, zero second actions.
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock = listener(dir.path());
        let _daemon = ChildGuard(cmd(dir.path(), "oracle").spawn().unwrap());
        let mut watch = request(
            &sock,
            json!({"cmd":"subscribe", "events":["windows","workspaces"]}),
        );
        until(|| dir.path().join("zk-oracle.sock").exists());
        for (family, data) in [("windows", before.clone()), ("workspaces", workspace())] {
            writeln!(watch, "{}", json!({"event":family,"data":data})).unwrap();
        }
        until(|| {
            cmd(dir.path(), "place")
                .args(["--dry-run", "anchor"])
                .output()
                .unwrap()
                .status
                .success()
        });

        let mut client = ChildGuard(
            cmd(dir.path(), "place")
                .args(["anchor"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        for (q, value) in [
            ("windows", before),
            ("focused-window", source),
        ] {
            writeln!(request(&sock, json!({"cmd":q})), "{}", json!({"ok":value})).unwrap();
        }
        writeln!(
            request(&sock, json!({"cmd":"action", "action":"window-consume-left"})),
            "{}",
            json!({"ok":null})
        )
        .unwrap();
        writeln!(
            watch,
            "{}",
            json!({"event":"windows","data":after_with_omitted_float})
        )
        .unwrap();

        assert!(!client.0.wait().unwrap().success());
        let message = std::io::read_to_string(client.0.stderr.take().unwrap()).unwrap();
        assert!(
            message.contains("acknowledged but not verified"),
            "expected post-ack verification failure in oracle mode, got: {message}"
        );
        assert!(
            message.contains("omitted slot coordinates"),
            "expected omitted float slot reason in oracle mode, got: {message}"
        );
        assert_eq!(
            sock.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
