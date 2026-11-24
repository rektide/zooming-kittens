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
