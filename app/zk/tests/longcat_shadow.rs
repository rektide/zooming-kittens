#![cfg(feature = "umbriel")]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn win(id: &str, row: i32, y: i32, h: i32, active: bool) -> Value {
    json!({
        "id": id,
        "workspace": "ws",
        "scratchpad": "",
        "active": active,
        "app_id": "app",
        "title": id,
        "xdg_tag": "",
        "content_type": "none",
        "floating": false,
        "focused": active,
        "urgent": false,
        "xwayland": false,
        "pid": -1,
        "x": 20,
        "y": y,
        "w": 800,
        "h": h,
        "output": "OUT",
        "parent": "",
        "column": 0,
        "row": row,
        "tabbed": false,
        "tab_index": -1,
        "tab_hidden": false,
        "title_bar": true,
        "fullscreen": false,
        "maximized": false,
        "maximized_to_edges": false,
        "pinned": false,
        "visible": true,
        "minimizable": true,
        "minimized": false,
        "region": null
    })
}

fn ws(focused_window: &str) -> Value {
    json!({
        "id": "ws",
        "name": "ws",
        "named": true,
        "index": 1,
        "output": "OUT",
        "active": true,
        "focused": true,
        "occupied": true,
        "layout": "scrolling",
        "window_count": 2,
        "focused_window": focused_window,
        "urgent": false,
        "layout_override": false
    })
}

fn output_row() -> Value {
    json!({
        "name": "OUT",
        "enabled": true,
        "powered": true,
        "focused": true,
        "active_workspace": "ws",
        "position": { "x": 0, "y": 0 },
        "logical_size": { "width": 1920, "height": 1080 },
        "usable_area": { "x": 0, "y": 30, "width": 1920, "height": 1050 },
        "scale": 1.0,
        "transform": "normal"
    })
}

fn parse_jsonl(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect()
}

fn run_zk(xdg_home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zk"))
        .env_clear()
        .env("XDG_CONFIG_HOME", xdg_home)
        .args(args)
        .output()
        .unwrap()
}

/// Spawns a scripted Umbriel peer that:
/// 1. Accepts initial subscription -> sends 3 stock families (`upper` active),
///    waits briefly past debounce, switches focus to `lower`, handles capability
///    probes + one resize command,
/// 2. Cleanly drops the subscription socket to force a real reconnect!
/// 3. Accepts the second subscription -> sends fresh 3 stock families,
///    handles post-reconnect probes + focus switch, then closes cleanly once
///    `zk --limit` exits.
fn spawn_reconnecting_peer(
    socket_path: &Path,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> (
    std::thread::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let listener = UnixListener::bind(socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let sub_count = Arc::new(AtomicUsize::new(0));
    let resize_count = Arc::new(AtomicUsize::new(0));
    let sub_count_c = Arc::clone(&sub_count);
    let resize_count_c = Arc::clone(&resize_count);

    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut worker_threads = Vec::new();
        while !stop.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let sub_count_c = Arc::clone(&sub_count_c);
                    let resize_count_c = Arc::clone(&resize_count_c);
                    let stop_c = Arc::clone(&stop);
                    worker_threads.push(std::thread::spawn(move || {
                        let mut line = String::new();
                        let Ok(n) =
                            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line)
                        else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let Ok(req) = serde_json::from_str::<Value>(&line) else {
                            return;
                        };
                        match req["cmd"].as_str() {
                            Some("subscribe") => {
                                let conn_no = sub_count_c.fetch_add(1, Ordering::SeqCst) + 1;
                                let send_event = |s: &mut std::os::unix::net::UnixStream,
                                                  ev: &str,
                                                  data: Value|
                                 -> bool {
                                    writeln!(s, "{}", json!({"event": ev, "data": data})).is_ok()
                                        && s.flush().is_ok()
                                };
                                if conn_no == 1 {
                                    let _ = send_event(
                                        &mut stream,
                                        "windows",
                                        json!([
                                            win("upper", 0, 40, 300, true),
                                            win("lower", 1, 360, 300, false),
                                        ]),
                                    );
                                    let _ =
                                        send_event(&mut stream, "workspaces", json!([ws("upper")]));
                                    let _ =
                                        send_event(&mut stream, "outputs", json!([output_row()]));
                                    // Wait briefly past debounce (30ms) so neutral prefs acquire, then switch focus.
                                    std::thread::sleep(Duration::from_millis(90));
                                    let _ = send_event(
                                        &mut stream,
                                        "windows",
                                        json!([
                                            win("upper", 0, 40, 300, false),
                                            win("lower", 1, 360, 300, true),
                                        ]),
                                    );
                                    // Wait until at least one real edge action lands (up to 4s), then drop socket to force reconnect!
                                    let wait_deadline =
                                        std::time::Instant::now() + Duration::from_secs(4);
                                    while resize_count_c.load(Ordering::SeqCst) == 0
                                        && !stop_c.load(Ordering::Acquire)
                                        && std::time::Instant::now() < wait_deadline
                                    {
                                        std::thread::sleep(Duration::from_millis(10));
                                    }
                                    let _ = stream.shutdown(std::net::Shutdown::Both);
                                } else {
                                    // Second subscription (post-reconnect)!
                                    let _ = send_event(
                                        &mut stream,
                                        "windows",
                                        json!([
                                            win("upper", 0, 40, 300, false),
                                            win("lower", 1, 360, 300, true),
                                        ]),
                                    );
                                    let _ =
                                        send_event(&mut stream, "workspaces", json!([ws("lower")]));
                                    let _ =
                                        send_event(&mut stream, "outputs", json!([output_row()]));
                                    std::thread::sleep(Duration::from_millis(90));
                                    // Emit a few benign updates until zk hits --limit and closes cleanly.
                                    for step in 0..8 {
                                        if stop_c.load(Ordering::Acquire) {
                                            break;
                                        }
                                        let ok = send_event(
                                            &mut stream,
                                            "windows",
                                            json!([
                                                win("upper", 0, 40, 300, step % 2 == 0),
                                                win("lower", 1, 360, 300, step % 2 == 1),
                                            ]),
                                        );
                                        if !ok {
                                            break;
                                        }
                                        std::thread::sleep(Duration::from_millis(40));
                                    }
                                    while !stop_c.load(Ordering::Acquire)
                                        && std::time::Instant::now() < deadline
                                    {
                                        std::thread::sleep(Duration::from_millis(15));
                                    }
                                }
                            }
                            Some("action") => {
                                let window = req["window"].as_str().unwrap_or("");
                                if window.contains('\0') {
                                    // Capability probe impossible ID -> qualified rejection.
                                    let _ = writeln!(
                                        stream,
                                        "{}",
                                        json!({"err": format!("unknown window: {window}")})
                                    );
                                } else {
                                    resize_count_c.fetch_add(1, Ordering::SeqCst);
                                    let _ = writeln!(stream, "{}", json!({"ok": null}));
                                }
                                let _ = stream.flush();
                            }
                            _ => {
                                let _ = writeln!(stream, "{}", json!({"err": "unexpected"}));
                            }
                        }
                    }));
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        for t in worker_threads {
            let _ = t.join();
        }
    });

    (handle, sub_count, resize_count)
}

#[test]
fn live_shadow_umbriel_winstate_to_legacy_with_reconnect_and_trace_round_trip() {
    let backend = "umbriel";
    let expected_dir = "winstate->umbriel";
    {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join(format!("{backend}.sock"));
        let shadow_log = dir.path().join(format!("{backend}.shadow.jsonl"));
        let trace_file = dir.path().join(format!("{backend}.trace.jsonl"));

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (peer, subs, resizes) = spawn_reconnecting_peer(&sock, Arc::clone(&stop));

        let out = run_zk(
            dir.path(),
            &[
                "longcat",
                "--backend",
                backend,
                "--socket",
                sock.to_str().unwrap(),
                "--resize-debounce-ms",
                "30",
                "--convergence-timeout-ms",
                "300",
                "--shutdown-timeout-ms",
                "400",
                "--limit",
                "10",
                "--shadow-diff",
                "observe",
                "--shadow-log",
                shadow_log.to_str().unwrap(),
                "--record-trace",
                trace_file.to_str().unwrap(),
            ],
        );
        stop.store(true, Ordering::Release);
        peer.join().unwrap();

        assert!(
            out.status.success(),
            "{backend}: exit={:?}\nstderr={}\nstdout={}",
            out.status,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout),
        );
        assert!(
            subs.load(Ordering::SeqCst) >= 2,
            "{backend}: expected real reconnect (>=2 subscriptions), got {}",
            subs.load(Ordering::SeqCst)
        );
        assert!(
            resizes.load(Ordering::SeqCst) >= 1,
            "{backend}: expected real edge send during live shadowed run"
        );

        // Verify shadow log JSONL summary!
        let shadow_rows = parse_jsonl(&fs::read_to_string(&shadow_log).unwrap());
        assert!(
            !shadow_rows
                .iter()
                .any(|r| r["type"] == "longcat-shadow-mismatch"),
            "{backend}: unexpected shadow mismatch: {shadow_rows:?}"
        );
        let summary = shadow_rows
            .iter()
            .find(|r| r["type"] == "longcat-shadow-summary")
            .unwrap_or_else(|| panic!("{backend}: missing summary in {shadow_rows:?}"));
        assert_eq!(summary["direction"], json!(expected_dir));
        assert_eq!(summary["mismatches"], json!(0), "{backend}: {summary}");
        assert_eq!(summary["dropped_events"], json!(0), "{backend}: {summary}");
        assert_eq!(summary["dropped_bytes"], json!(0), "{backend}: {summary}");
        assert_eq!(
            summary["inconclusive"],
            json!(false),
            "{backend}: {summary}"
        );
        assert!(
            summary["compared_frames"].as_u64().unwrap() >= 6,
            "{backend}: expected >= 6 compared frames: {summary}"
        );
        assert!(
            summary["eligible_frames"].as_u64().unwrap() >= 2,
            "{backend}: expected >= 2 eligible frames: {summary}"
        );
        assert!(
            summary["evaluations"].as_u64().unwrap() >= 4,
            "{backend}: expected writer evaluations telemetry: {summary}"
        );
        assert!(
            summary["actual_sends"].as_u64().unwrap() >= 1,
            "{backend}: expected actual_sends >= 1: {summary}"
        );

        // Verify recorded trace structure (header + connection-stamped steps + end complete=true)!
        let trace_text = fs::read_to_string(&trace_file).unwrap();
        let trace_rows = parse_jsonl(&trace_text);
        assert_eq!(trace_rows.first().unwrap()["type"], json!("header"));
        assert_eq!(trace_rows.first().unwrap()["version"], json!(1));
        assert_eq!(trace_rows.first().unwrap()["backend"], json!(backend));
        assert_eq!(
            trace_rows.first().unwrap()["config"]["ignore_floating"],
            json!(true)
        );
        assert_eq!(
            trace_rows.first().unwrap()["config"]["ignore_workspace_switch"],
            json!(false)
        );
        assert_eq!(trace_rows.last().unwrap()["type"], json!("end"));
        assert_eq!(trace_rows.last().unwrap()["complete"], json!(true));
        assert!(
            trace_rows.iter().any(|r| r["connection"] == json!(1))
                && trace_rows.iter().any(|r| r["connection"] == json!(2)),
            "{backend}: expected connection 1 and 2 in trace: {trace_rows:?}"
        );

        // Round-trip replay the recorded trace through `zk longcat diff`!
        let diff_out = run_zk(
            dir.path(),
            &[
                "longcat",
                "diff",
                trace_file.to_str().unwrap(),
                "--simulate-handled",
            ],
        );
        assert!(
            diff_out.status.success(),
            "{backend} trace replay failed:\nstderr={}\nstdout={}",
            String::from_utf8_lossy(&diff_out.stderr),
            String::from_utf8_lossy(&diff_out.stdout)
        );
        let diff_summary: Value =
            serde_json::from_str(String::from_utf8(diff_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(diff_summary["mismatches"], json!([]));
        assert_eq!(diff_summary["inconclusive"], json!(false));
        assert_eq!(diff_summary["has_header"], json!(true));
        assert_eq!(diff_summary["has_end"], json!(true));
        assert_eq!(diff_summary["missing_ranges"], json!(0));
        assert!(diff_summary["ready_steps"].as_u64().unwrap() >= 2);

        // Truncated trace (drop final `end` line) -> MUST report inconclusive: true and exit non-zero!
        let truncated_path = dir.path().join(format!("{backend}.truncated.jsonl"));
        let lines: Vec<&str> = trace_text.lines().collect();
        fs::write(&truncated_path, lines[..lines.len() - 1].join("\n") + "\n").unwrap();
        let trunc_out = run_zk(
            dir.path(),
            &["longcat", "diff", truncated_path.to_str().unwrap()],
        );
        assert!(
            !trunc_out.status.success(),
            "{backend}: truncated trace must exit non-zero"
        );
        let trunc_summary: Value =
            serde_json::from_str(String::from_utf8(trunc_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(trunc_summary["inconclusive"], json!(true));
        assert_eq!(trunc_summary["has_header"], json!(true));
        assert_eq!(trunc_summary["has_end"], json!(false));

        // Inject `missing_range` mid-trace -> MUST report inconclusive: true, missing_ranges == 1,
        // and stop claiming parity across the missing range!
        let missing_path = dir.path().join(format!("{backend}.missing.jsonl"));
        let mut with_missing = Vec::new();
        with_missing.push(lines[0].to_string());
        with_missing.push(
            json!({
                "type": "missing_range",
                "at_ms": 5,
                "dropped_events": 4,
                "dropped_bytes": 2048
            })
            .to_string(),
        );
        for line in &lines[1..] {
            with_missing.push((*line).to_string());
        }
        fs::write(&missing_path, with_missing.join("\n") + "\n").unwrap();
        let miss_out = run_zk(
            dir.path(),
            &["longcat", "diff", missing_path.to_str().unwrap()],
        );
        assert!(
            !miss_out.status.success(),
            "{backend}: trace with missing_range must exit non-zero"
        );
        let miss_summary: Value =
            serde_json::from_str(String::from_utf8(miss_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(miss_summary["inconclusive"], json!(true));
        assert_eq!(miss_summary["missing_ranges"], json!(1));
        assert_eq!(
            miss_summary["ready_steps"],
            json!(0),
            "diff must stop claiming parity after missing_range: {miss_summary}"
        );
    }
}

#[test]
fn shadow_defaults_to_stderr_and_unwritable_paths_never_abort_primary() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("stderr-test.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let peer = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            writeln!(
                stream,
                "{}",
                json!({"event": "windows", "data": [
                    win("upper", 0, 40, 300, true),
                    win("lower", 1, 360, 300, false),
                ]})
            )
            .unwrap();
            writeln!(
                stream,
                "{}",
                json!({"event": "workspaces", "data": [ws("upper")]})
            )
            .unwrap();
            writeln!(
                stream,
                "{}",
                json!({"event": "outputs", "data": [output_row()]})
            )
            .unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(150));
        }
    });

    // 1. Default stderr shadow output (no --shadow-log).
    let out1 = run_zk(
        dir.path(),
        &[
            "longcat",
            "--backend",
            "umbriel",
            "--socket",
            sock.to_str().unwrap(),
            "--dry-run",
            "--limit",
            "1",
            "--shadow-diff",
            "observe",
        ],
    );
    assert!(
        out1.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stderr_rows = parse_jsonl(&String::from_utf8(out1.stderr).unwrap());
    let summary = stderr_rows
        .iter()
        .find(|r| r["type"] == "longcat-shadow-summary")
        .expect("summary on stderr");
    assert_eq!(summary["direction"], json!("winstate->umbriel"));
    assert_eq!(summary["mismatches"], json!(0));
    assert_eq!(summary["inconclusive"], json!(false));

    // 2. Unwritable --shadow-log and --record-trace paths NEVER abort primary!
    let missing_dir = dir.path().join("does-not-exist-dir");
    let out2 = run_zk(
        dir.path(),
        &[
            "longcat",
            "--backend",
            "umbriel",
            "--socket",
            sock.to_str().unwrap(),
            "--dry-run",
            "--limit",
            "1",
            "--shadow-diff",
            "observe",
            "--shadow-log",
            missing_dir.join("shadow.jsonl").to_str().unwrap(),
            "--record-trace",
            missing_dir.join("trace.jsonl").to_str().unwrap(),
        ],
    );
    peer.join().unwrap();
    assert!(
        out2.status.success(),
        "unwritable shadow/trace paths must never abort primary: stderr={}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn cli_and_systemd_reject_invalid_shadow_and_trace_combinations() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("missing.sock");

    // 1. --shadow-diff observe rejected with --backend niri.
    #[cfg(feature = "niri")]
    {
        let out = run_zk(
            dir.path(),
            &[
                "longcat",
                "--backend",
                "niri",
                "--socket",
                sock.to_str().unwrap(),
                "--shadow-diff",
                "observe",
            ],
        );
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.contains("InvalidInput") || err.contains("not --backend niri"),
            "{err}"
        );

        let sys_out = run_zk(
            dir.path(),
            &[
                "generate-systemd",
                "--output",
                "longcat",
                "--backend",
                "niri",
                "--shadow-diff",
                "observe",
            ],
        );
        assert!(!sys_out.status.success());
    }

    // 2. --shadow-diff observe rejected with --umbriel-control conditional.
    let cond_out = run_zk(
        dir.path(),
        &[
            "longcat",
            "--backend",
            "umbriel",
            "--umbriel-control",
            "conditional",
            "--socket",
            sock.to_str().unwrap(),
            "--shadow-diff",
            "observe",
        ],
    );
    assert!(!cond_out.status.success());
    let cond_err = String::from_utf8(cond_out.stderr).unwrap();
    assert!(cond_err.contains("conditional"), "{cond_err}");

    let cond_sys = run_zk(
        dir.path(),
        &[
            "generate-systemd",
            "--output",
            "longcat",
            "--backend",
            "umbriel",
            "--umbriel-control",
            "conditional",
            "--shadow-diff",
            "observe",
        ],
    );
    assert!(!cond_sys.status.success());

    // 3. --shadow-log without --shadow-diff rejected.
    let log_only = run_zk(
        dir.path(),
        &[
            "longcat",
            "--backend",
            "umbriel",
            "--socket",
            sock.to_str().unwrap(),
            "--shadow-log",
            dir.path().join("s.jsonl").to_str().unwrap(),
        ],
    );
    assert!(!log_only.status.success());
    assert!(
        String::from_utf8(log_only.stderr)
            .unwrap()
            .contains("--shadow-log requires --shadow-diff")
    );

    // 4. Valid generate-systemd preserves --shadow-diff, --shadow-log, --record-trace.
    let ok_sys = run_zk(
        dir.path(),
        &[
            "generate-systemd",
            "--output",
            "longcat",
            "--backend",
            "umbriel",
            "--shadow-diff",
            "observe",
            "--shadow-log",
            "/var/tmp/shadow.jsonl",
            "--record-trace",
            "/var/tmp/trace.jsonl",
        ],
    );
    assert!(
        ok_sys.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_sys.stderr)
    );
    let unit = String::from_utf8(ok_sys.stdout).unwrap();
    assert!(unit.contains("\"--shadow-diff\" \"observe\""), "{unit}");
    assert!(
        unit.contains("\"--shadow-log\" \"/var/tmp/shadow.jsonl\""),
        "{unit}"
    );
    assert!(
        unit.contains("\"--record-trace\" \"/var/tmp/trace.jsonl\""),
        "{unit}"
    );
}
