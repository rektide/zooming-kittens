#![cfg(feature = "umbriel")]

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

#[allow(clippy::too_many_arguments)]
fn win(id: &str, workspace: &str, row: i32, x: i32, y: i32, w: i32, h: i32, active: bool) -> Value {
    json!({
        "id": id,
        "workspace": workspace,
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
        "x": x,
        "y": y,
        "w": w,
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

fn ws(id: &str, focused: bool, focused_window: &str) -> Value {
    json!({
        "id": id,
        "name": id,
        "named": true,
        "index": 1,
        "output": "OUT",
        "active": focused,
        "focused": focused,
        "occupied": true,
        "layout": "scrolling",
        "window_count": 2,
        "focused_window": focused_window,
        "urgent": false,
        "layout_override": false
    })
}

fn output(name: &str) -> Value {
    json!({
        "name": name,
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

fn run_diff_file(trace_lines: &[Value], extra_args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let trace_path = dir.path().join("trace.jsonl");
    let mut body = String::new();
    for line in trace_lines {
        body.push_str(&serde_json::to_string(line).unwrap());
        body.push('\n');
    }
    fs::write(&trace_path, body).unwrap();
    run_diff_path(&trace_path, dir.path(), extra_args)
}

fn run_diff_path(trace_path: &Path, xdg_home: &Path, extra_args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zk"));
    cmd.env_clear()
        .env("XDG_CONFIG_HOME", xdg_home)
        .args(["longcat", "diff"])
        .arg(trace_path)
        .args(extra_args);
    cmd.output().unwrap()
}

fn parse_summary(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    let last = stdout
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .expect("summary JSON line on stdout");
    serde_json::from_str(last).unwrap()
}

#[test]
fn diff_cli_all_six_adverse_census_rows_and_second_workspace_planning() {
    let other_u = |active: bool| win("other-upper", "ws-other", 0, 20, 40, 800, 300, active);
    let other_l = |active: bool| win("other-lower", "ws-other", 1, 20, 360, 800, 300, active);

    let mut bad_float = win("third", "ws", 2, 20, 680, 800, 200, false);
    bad_float["floating"] = json!(true);

    let mut dup_slot = win("third", "ws", 1, 20, 680, 800, 200, false);
    dup_slot["floating"] = json!(true);

    let mut hidden_slot = win("third", "ws", 2, 20, 680, 800, 200, false);
    hidden_slot["tab_hidden"] = json!(true);
    hidden_slot["tabbed"] = json!(true);

    let mut outside = win("third", "ws", -1, 20, 680, 800, 200, false);
    outside["column"] = json!(-1);
    outside["row"] = json!(-1);

    let mut missing_floating = win("upper", "ws", 0, 20, 40, 800, 300, false);
    missing_floating.as_object_mut().unwrap().remove("floating");

    let trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        // 1. Clean baseline with ws + ws-other (focus on ws-other upper)
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,false),
            other_u(true),
            other_l(false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[
            ws("ws",false,"upper"),
            ws("ws-other",true,"other-upper"),
        ]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        json!({"type":"tick","at_ms":600}),
        // 2. Float with slot on `ws`, while focus switches on unaffected `ws-other` -> ws-other plans!
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,false),
            bad_float,
            other_u(false),
            other_l(true),
        ]}),
        // 3. Duplicate slot on `ws`
        json!({"type":"frame","at_ms":700,"position":5,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,false),
            dup_slot,
            other_u(false),
            other_l(true),
        ]}),
        // 4. Hidden with slot on `ws`
        json!({"type":"frame","at_ms":750,"position":6,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,false),
            hidden_slot,
            other_u(false),
            other_l(true),
        ]}),
        // 5. Missing floating -> InvalidSnapshot on both arms
        json!({"type":"frame","at_ms":800,"position":7,"family":"windows","data":[
            missing_floating,
            win("lower","ws",1,20,360,800,300,false),
            other_u(false),
            other_l(true),
        ]}),
        // 6. Explicit outside (-1,-1) -> recovers cleanly & stays Eligible
        json!({"type":"frame","at_ms":850,"position":8,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,false),
            outside,
            other_u(false),
            other_l(true),
        ]}),
        json!({"type":"tick","at_ms":1500}),
    ];

    let out = run_diff_file(&trace, &["--simulate-handled", "--verbose"]);
    assert!(
        out.status.success(),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let summary = parse_summary(&out);
    assert_eq!(summary["mismatches"], json!([]));
    assert!(summary["matched_intents"].as_u64().unwrap() >= 1);
    assert_eq!(summary["steps_processed"], json!(trace.len()));
}

#[test]
fn diff_cli_focus_changes_guidance_and_workspace_return_both_policies() {
    // 1. Quiet acquisition on ws-1 ([300, 300], upper active)
    // 2. Manual user resize on ws-1 ([420, 180]) + quiet debounce -> learns user guidance preference!
    // 3. Switch to ws-2 (blur ws-1)
    // 4. Return to ws-1 (same active window) -> sticky-columns MUST emit zero synthetic action!
    // 5. Row transition within ws-1 (focus lower) -> both policies plan identically using learned prefs!
    let trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,300,true),
            win("lower","ws-1",1,20,360,800,300,false),
            win("side","ws-2",0,20,40,800,600,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[
            ws("ws-1",true,"upper"),
            ws("ws-2",false,"side"),
        ]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        // Quiet acquisition at 600ms -> neutral weights acquired (pref_gen = 1).
        // In follow-focus, this also initiates emphasis on active `upper` toward [420, 180].
        json!({"type":"tick","at_ms":600}),
        // Settle emphasis at [420, 180] (in sticky-columns this is a user resize; in follow-focus it settles the emphasis).
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,420,true),
            win("lower","ws-1",1,20,480,800,180,false),
            win("side","ws-2",0,20,40,800,600,false),
        ]}),
        json!({"type":"tick","at_ms":1250}),
        // User manually drags boundary further to [480, 120] (80% share on active `upper`)!
        json!({"type":"frame","at_ms":1300,"position":5,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,480,true),
            win("lower","ws-1",1,20,540,800,120,false),
            win("side","ws-2",0,20,40,800,600,false),
        ]}),
        // Wait past debounce so guidance is accepted and preference_generation increments on BOTH policies.
        json!({"type":"tick","at_ms":1900}),
        // Switch to ws-2.
        json!({"type":"frame","at_ms":2000,"position":6,"family":"workspaces","data":[
            ws("ws-1",false,"upper"),
            ws("ws-2",true,"side"),
        ]}),
        json!({"type":"frame","at_ms":2010,"position":7,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,480,false),
            win("lower","ws-1",1,20,540,800,120,false),
            win("side","ws-2",0,20,40,800,600,true),
        ]}),
        // Return to ws-1 (focus back on upper).
        json!({"type":"frame","at_ms":2100,"position":8,"family":"workspaces","data":[
            ws("ws-1",true,"upper"),
            ws("ws-2",false,"side"),
        ]}),
        json!({"type":"frame","at_ms":2110,"position":9,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,480,true),
            win("lower","ws-1",1,20,540,800,120,false),
            win("side","ws-2",0,20,40,800,600,false),
        ]}),
        // Switch focus to lower within ws-1 -> drives emphasis!
        json!({"type":"frame","at_ms":2200,"position":10,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,480,false),
            win("lower","ws-1",1,20,540,800,120,true),
            win("side","ws-2",0,20,40,800,600,false),
        ]}),
    ];

    for policy in ["sticky-columns", "follow-focus"] {
        let out = run_diff_file(
            &trace,
            &["--focus-sizing", policy, "--simulate-handled", "--verbose"],
        );
        assert!(
            out.status.success(),
            "{policy}: stderr={}\nstdout={}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let summary = parse_summary(&out);
        assert_eq!(summary["mismatches"], json!([]), "{policy}");
        assert!(
            summary["preference_generation"].as_u64().unwrap() >= 2,
            "{policy}: expected learned preference generation >= 2, got {summary}"
        );
        assert!(
            summary["matched_intents"].as_u64().unwrap() >= 1,
            "{policy}: expected matched compiled intent, got {summary}"
        );

        // In sticky-columns, step 12 (return to ws-1) MUST emit NO intent (Wait NavigationHold).
        if policy == "sticky-columns" {
            let stdout = String::from_utf8(out.stdout).unwrap();
            let return_step: Value = stdout
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .find(|v| v.get("step_index") == Some(&json!(12)))
                .expect("step 12 record");
            assert!(
                return_step.get("intent").is_none(),
                "sticky-columns workspace return must emit zero synthetic intent: {return_step}"
            );
        }
    }
}

#[test]
fn diff_cli_source_reconnect_epoch_transition_and_reacquisition() {
    let trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,true),
            win("lower","ws",1,20,360,800,300,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[ws("ws",true,"upper")]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        json!({"type":"tick","at_ms":600}),
        // Focus switch in Epoch 1
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,true),
        ]}),
        // Disconnect Gap
        json!({"type":"gap","at_ms":700,"epoch":1,"reason":"compositor reconnect"}),
        // Epoch 2 fresh 3-family acquisition
        json!({"type":"epoch","at_ms":800,"epoch":2}),
        json!({"type":"frame","at_ms":810,"position":1,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,true),
        ]}),
        json!({"type":"frame","at_ms":820,"position":2,"family":"workspaces","data":[ws("ws",true,"lower")]}),
        json!({"type":"frame","at_ms":830,"position":3,"family":"outputs","data":[output("OUT")]}),
        // Quiet acquisition in Epoch 2
        json!({"type":"tick","at_ms":1400}),
        // Continued focus emphasis in Epoch 2
        json!({"type":"frame","at_ms":1450,"position":4,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,true),
            win("lower","ws",1,20,360,800,300,false),
        ]}),
    ];

    let out = run_diff_file(&trace, &["--simulate-handled"]);
    assert!(
        out.status.success(),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let summary = parse_summary(&out);
    assert_eq!(summary["mismatches"], json!([]));
    assert!(summary["matched_intents"].as_u64().unwrap() >= 2);
    assert!(summary["preference_generation"].as_u64().unwrap() >= 2);
}

#[test]
fn diff_cli_delayed_client_commits_superseded_replan_and_both_axes() {
    // Part A: Vertical column with Superseded zero-byte receipt -> replanning -> Handled ->
    // delayed client commit (target position moves first, size commits later) -> Settled!
    let vertical_trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,true),
            win("lower","ws",1,20,360,800,300,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[ws("ws",true,"upper")]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        json!({"type":"tick","at_ms":600}),
        // Row transition to lower -> target extents [180, 420] (strip=20, budget=600).
        // First intent compiled at step 5.
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,360,800,300,true),
        ]}),
        // Zero-byte Superseded receipt -> both arms wait for the fresh observation before replanning!
        json!({"type":"command_receipt","at_ms":660,"outcome":{"kind":"superseded"}}),
        // Intervening fresh observation arrives (e.g., title update) -> both arms replan identically!
        json!({"type":"frame","at_ms":665,"position":5,"family":"windows","data":[
            {
                "id":"upper","workspace":"ws","scratchpad":"","active":false,"app_id":"app",
                "title":"upper-updated","xdg_tag":"","content_type":"none","floating":false,
                "focused":false,"urgent":false,"xwayland":false,"pid":-1,"x":20,"y":40,"w":800,"h":300,
                "output":"OUT","parent":"","column":0,"row":0,"tabbed":false,"tab_index":-1,
                "tab_hidden":false,"title_bar":true,"fullscreen":false,"maximized":false,
                "maximized_to_edges":false,"pinned":false,"visible":true,"minimizable":true,
                "minimized":false,"region":null
            },
            win("lower","ws",1,20,360,800,300,true),
        ]}),
        // Second (replanned) command is Handled!
        json!({"type":"command_receipt","at_ms":670,"outcome":{"kind":"handled"}}),
        // Delayed client commit frame 1: target y of `lower` moves to 240 (= 40 + 180 + 20),
        // while client sizes are STILL [300, 300] (not yet committed!).
        json!({"type":"frame","at_ms":690,"position":6,"family":"windows","data":[
            win("upper","ws",0,20,40,800,300,false),
            win("lower","ws",1,20,240,800,300,true),
        ]}),
        // Delayed client commit frame 2: clients commit [180, 420] -> Wait Quiet, then Tick -> Settled!
        json!({"type":"frame","at_ms":720,"position":7,"family":"windows","data":[
            win("upper","ws",0,20,40,800,180,false),
            win("lower","ws",1,20,240,800,420,true),
        ]}),
        json!({"type":"tick","at_ms":1300}),
    ];

    let v_out = run_diff_file(&vertical_trace, &["--verbose"]);
    assert!(
        v_out.status.success(),
        "vertical stderr={}\nstdout={}",
        String::from_utf8_lossy(&v_out.stderr),
        String::from_utf8_lossy(&v_out.stdout)
    );
    let v_stdout = String::from_utf8(v_out.stdout.clone()).unwrap();
    assert!(
        v_stdout.contains("\"Settled\""),
        "expected Settled attempt in vertical delayed commit replay: {v_stdout}"
    );
    let v_summary = parse_summary(&v_out);
    assert_eq!(v_summary["mismatches"], json!([]));
    assert!(v_summary["matched_intents"].as_u64().unwrap() >= 2);
    assert!(v_summary["completed_attempts"].as_u64().unwrap() >= 1);

    // Part B: Horizontal secondary axis with delayed client commit -> Settled!
    let horizontal_trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("left","ws",0,40,20,300,800,true),
            win("right","ws",1,360,20,300,800,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[ws("ws",true,"left")]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        json!({"type":"tick","at_ms":600}),
        // Focus right -> horizontal compiled edge intent!
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("left","ws",0,40,20,300,800,false),
            win("right","ws",1,360,20,300,800,true),
        ]}),
        json!({"type":"command_receipt","at_ms":660,"outcome":{"kind":"handled"}}),
        // Delayed commit: target x of right moves to 240 while widths remain [300, 300]
        json!({"type":"frame","at_ms":680,"position":5,"family":"windows","data":[
            win("left","ws",0,40,20,300,800,false),
            win("right","ws",1,240,20,300,800,true),
        ]}),
        // Final commit: widths [180, 420] -> Wait Quiet, then Tick -> Settled!
        json!({"type":"frame","at_ms":710,"position":6,"family":"windows","data":[
            win("left","ws",0,40,20,180,800,false),
            win("right","ws",1,240,20,420,800,true),
        ]}),
        json!({"type":"tick","at_ms":1300}),
    ];

    let h_out = run_diff_file(&horizontal_trace, &["--verbose"]);
    assert!(
        h_out.status.success(),
        "horizontal stderr={}\nstdout={}",
        String::from_utf8_lossy(&h_out.stderr),
        String::from_utf8_lossy(&h_out.stdout)
    );
    let h_stdout = String::from_utf8(h_out.stdout.clone()).unwrap();
    assert!(
        h_stdout.contains("\"axis\":\"Horizontal\""),
        "expected Horizontal compiled intent in verbose output: {h_stdout}"
    );
    assert!(
        h_stdout.contains("\"Settled\""),
        "expected Settled attempt in horizontal delayed commit replay: {h_stdout}"
    );
    let h_summary = parse_summary(&h_out);
    assert_eq!(h_summary["mismatches"], json!([]));
    assert!(h_summary["matched_intents"].as_u64().unwrap() >= 1);
    assert!(h_summary["completed_attempts"].as_u64().unwrap() >= 1);
}

#[test]
fn diff_cli_exits_nonzero_on_real_divergence_and_invalid_trace() {
    // 1. Float JSON coordinate `40.0` exposes a real parser divergence between
    //    umbriel-protocol (strict i32) and Winstate RawWindowRow (f64):
    //    `zk longcat diff` MUST detect the mismatch, report it, honor --fail-fast, and exit non-zero!
    let mut float_win = win("upper", "ws", 0, 20, 40, 800, 300, true);
    float_win["y"] = json!(40.5);
    let diverging = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            float_win,
            win("lower","ws",1,20,360,800,300,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[ws("ws",true,"upper")]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        json!({"type":"tick","at_ms":600}),
    ];
    let out = run_diff_file(&diverging, &["--fail-fast"]);
    assert!(
        !out.status.success(),
        "diverging trace MUST exit non-zero, stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    let summary = parse_summary(&out);
    assert!(
        !summary["mismatches"].as_array().unwrap().is_empty(),
        "expected structured mismatches in summary: {summary}"
    );
    assert_eq!(summary["stopped_early"], json!(true));
    assert!(
        summary["steps_processed"].as_u64().unwrap() < diverging.len() as u64,
        "fail-fast must stop before the end of the trace: {summary}"
    );

    // 2. Invalid JSONL file exits non-zero.
    let dir = tempfile::tempdir().unwrap();
    let bad_path = dir.path().join("bad.jsonl");
    fs::write(&bad_path, "not valid json\n").unwrap();
    let bad_out = run_diff_path(&bad_path, dir.path(), &[]);
    assert!(!bad_out.status.success());
}

#[test]
fn diff_cli_replays_real_headless_umbriel_wire_trace_from_file_and_stdin() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/real_umbriel_trace.jsonl");
    let dir = tempfile::tempdir().unwrap();

    // 1. Replay from file path with --simulate-handled (sticky-columns + follow-focus).
    for policy in ["sticky-columns", "follow-focus"] {
        let out = run_diff_path(
            &fixture,
            dir.path(),
            &["--focus-sizing", policy, "--simulate-handled"],
        );
        assert!(
            out.status.success(),
            "real trace ({policy}) failed: stderr={}\nstdout={}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let summary = parse_summary(&out);
        assert_eq!(summary["mismatches"], json!([]), "{policy}");
        assert!(summary["ready_steps"].as_u64().unwrap() >= 15);
        assert!(summary["matched_intents"].as_u64().unwrap() >= 1);
    }

    // 2. Replay from stdin (`-`) in --dry-run mode.
    let contents = fs::read(&fixture).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zk"))
        .env_clear()
        .env("XDG_CONFIG_HOME", dir.path())
        .args(["longcat", "diff", "-", "--dry-run"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&contents).unwrap();
    let stdin_out = child.wait_with_output().unwrap();
    assert!(
        stdin_out.status.success(),
        "stdin replay failed: stderr={}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    let summary = parse_summary(&stdin_out);
    assert_eq!(summary["mismatches"], json!([]));
    assert_eq!(summary["steps_processed"], json!(23));
}

#[test]
fn diff_cli_reconnect_restarting_at_wire_epoch_1_has_zero_mismatches_and_no_action_until_ready() {
    // Reproduces the exact Winstate reconnect shape where a fresh umbriel-client
    // subscription restarts raw wire epoch at `1`:
    //   Epoch(1) -> ready -> focus switch -> Gap -> Epoch(1) -> partial frames -> ready -> focus switch
    // Verifies BOTH with explicit `connection` serials and without them.
    for with_connection in [false, true] {
        let mut trace = vec![
            json!({"type":"epoch","at_ms":0,"epoch":1}),
            json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
                win("upper","ws",0,20,40,800,300,true),
                win("lower","ws",1,20,360,800,300,false),
            ]}),
            json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[ws("ws",true,"upper")]}),
            json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
            json!({"type":"tick","at_ms":600}),
            // Focus switch in interval 1 -> compiled intent!
            json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
                win("upper","ws",0,20,40,800,300,false),
                win("lower","ws",1,20,360,800,300,true),
            ]}),
            // Disconnect Gap
            json!({"type":"gap","at_ms":700,"epoch":1,"reason":"new subscription reconnect"}),
            // New subscription starts at raw wire epoch 1 again!
            json!({"type":"epoch","at_ms":800,"epoch":1}),
            // Partial frames before all 3 families arrive: must stay !ready and emit NO intent!
            json!({"type":"frame","at_ms":810,"position":1,"epoch":1,"family":"windows","data":[
                win("upper","ws",0,20,40,800,300,true),
                win("lower","ws",1,20,360,800,300,false),
            ]}),
            json!({"type":"frame","at_ms":820,"position":2,"epoch":1,"family":"workspaces","data":[ws("ws",true,"upper")]}),
            // Third family completes readiness in continuity Epoch(2).
            json!({"type":"frame","at_ms":830,"position":3,"epoch":1,"family":"outputs","data":[output("OUT")]}),
            // Quiet acquisition in continuity Epoch(2).
            json!({"type":"tick","at_ms":1400}),
            // Continued focus emphasis in continuity Epoch(2).
            json!({"type":"frame","at_ms":1450,"position":4,"epoch":1,"family":"windows","data":[
                win("upper","ws",0,20,40,800,300,false),
                win("lower","ws",1,20,360,800,300,true),
            ]}),
        ];

        if with_connection {
            for (i, item) in trace.iter_mut().enumerate() {
                let kind = item["type"].as_str().unwrap();
                if matches!(kind, "epoch" | "frame" | "gap") {
                    item["connection"] = json!(if i <= 6 { 1 } else { 2 });
                }
            }
        }

        let out = run_diff_file(&trace, &["--simulate-handled", "--verbose"]);
        assert!(
            out.status.success(),
            "with_connection={with_connection}: stderr={}\nstdout={}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let stdout = String::from_utf8(out.stdout.clone()).unwrap();
        let rows: Vec<Value> = stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let summary = rows.last().unwrap();
        assert_eq!(
            summary["mismatches"],
            json!([]),
            "with_connection={with_connection}"
        );
        assert!(
            summary["matched_intents"].as_u64().unwrap() >= 2,
            "with_connection={with_connection}: expected intent in both intervals, got {summary}"
        );
        assert!(
            summary["preference_generation"].as_u64().unwrap() >= 2,
            "with_connection={with_connection}: expected reacquisition in second interval, got {summary}"
        );

        // Steps 6 (gap), 7 (epoch 1), 8 (windows only), 9 (workspaces only):
        // both arms MUST be !ready and MUST emit NO intent until outputs arrives at step 10!
        for step_idx in [6usize, 7, 8, 9] {
            let rec = &rows[step_idx];
            assert_eq!(rec["step_index"], json!(step_idx));
            assert_eq!(rec["legacy_ready"], json!(false), "step {step_idx}: {rec}");
            assert_eq!(
                rec["winstate_ready"],
                json!(false),
                "step {step_idx}: {rec}"
            );
            assert!(
                rec.get("intent").is_none(),
                "step {step_idx} must emit no action while !ready: {rec}"
            );
        }
        assert_eq!(rows[10]["legacy_ready"], json!(true));
        assert_eq!(rows[10]["winstate_ready"], json!(true));
    }
}

#[test]
fn diff_cli_trigger_guard_parity_for_ignore_floating_and_ignore_workspace_switch() {
    let mut floater = win("floater", "ws-1", -1, 100, 100, 400, 300, false);
    floater["floating"] = json!(true);
    floater["column"] = json!(-1);
    let mut floater_active = floater.clone();
    floater_active["active"] = json!(true);
    floater_active["focused"] = json!(true);

    let trace = vec![
        json!({"type":"epoch","at_ms":0,"epoch":1}),
        // Step 1-3: initial ready census across ws-1 (focused, upper active) and ws-2.
        json!({"type":"frame","at_ms":10,"position":1,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,300,true),
            win("lower","ws-1",1,20,360,800,300,false),
            floater.clone(),
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        json!({"type":"frame","at_ms":20,"position":2,"family":"workspaces","data":[
            ws("ws-1",true,"upper"),
            ws("ws-2",false,"other-u"),
        ]}),
        json!({"type":"frame","at_ms":30,"position":3,"family":"outputs","data":[output("OUT")]}),
        // Step 4: quiet acquisition at 600ms (follow-focus emphasizes upper; sticky-columns arms).
        json!({"type":"tick","at_ms":600}),
        // Step 5: settle emphasized [420, 180] on ws-1.
        json!({"type":"frame","at_ms":650,"position":4,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,420,true),
            win("lower","ws-1",1,20,480,800,180,false),
            floater.clone(),
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        json!({"type":"tick","at_ms":1250}),
        // Step 7: focus floating window on ws-1.
        // - follow-focus --ignore-floating: NavigationHold (zero intent)
        // - follow-focus --no-ignore-floating: compiles restore intent
        json!({"type":"frame","at_ms":1300,"position":5,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,420,false),
            win("lower","ws-1",1,20,480,800,180,false),
            floater_active,
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        // Step 8: return to ws-1 tiled `lower`.
        json!({"type":"frame","at_ms":1400,"position":6,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,420,false),
            win("lower","ws-1",1,20,480,800,180,true),
            floater.clone(),
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        // Step 9-10: settle `lower` emphasis [180, 420] on ws-1 before switching workspaces.
        json!({"type":"frame","at_ms":1450,"position":7,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,180,false),
            win("lower","ws-1",1,20,240,800,420,true),
            floater.clone(),
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        json!({"type":"tick","at_ms":2100}),
        // Step 11-12: switch ws-1 -> ws-2 (`other-u` focused).
        json!({"type":"frame","at_ms":2200,"position":8,"family":"workspaces","data":[
            ws("ws-1",false,"lower"),
            ws("ws-2",true,"other-u"),
        ]}),
        json!({"type":"frame","at_ms":2210,"position":9,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,180,false),
            win("lower","ws-1",1,20,240,800,420,false),
            floater.clone(),
            win("other-u","ws-2",0,20,40,800,300,true),
            win("other-l","ws-2",1,20,360,800,300,false),
        ]}),
        // Step 13: move within ws-2 (`other-u` -> `other-l`) -> compiles intent on ws-2!
        json!({"type":"frame","at_ms":2300,"position":10,"family":"windows","data":[
            win("upper","ws-1",0,20,40,800,180,false),
            win("lower","ws-1",1,20,240,800,420,false),
            floater,
            win("other-u","ws-2",0,20,40,800,300,false),
            win("other-l","ws-2",1,20,360,800,300,true),
        ]}),
    ];

    let step_record = |out: &Output, idx: usize| -> Value {
        let stdout = String::from_utf8(out.stdout.clone()).unwrap();
        stdout
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v.get("step_index") == Some(&json!(idx)))
            .unwrap_or_else(|| panic!("missing step {idx} in {stdout}"))
    };

    // 1. follow-focus + --ignore-floating (default): step 7 (float focus) MUST emit no intent.
    let guarded = run_diff_file(
        &trace,
        &[
            "--focus-sizing",
            "follow-focus",
            "--ignore-floating",
            "--simulate-handled",
            "--verbose",
        ],
    );
    assert!(
        guarded.status.success(),
        "guarded stderr={}\nstdout={}",
        String::from_utf8_lossy(&guarded.stderr),
        String::from_utf8_lossy(&guarded.stdout)
    );
    let guarded_summary = parse_summary(&guarded);
    assert_eq!(guarded_summary["mismatches"], json!([]));
    assert!(
        step_record(&guarded, 7).get("intent").is_none(),
        "ignore_floating must hold on float step: {}",
        step_record(&guarded, 7)
    );

    // 2. follow-focus + --no-ignore-floating: step 7 (float focus) MUST compile restore intent.
    let unguarded = run_diff_file(
        &trace,
        &[
            "--focus-sizing",
            "follow-focus",
            "--no-ignore-floating",
            "--simulate-handled",
            "--verbose",
        ],
    );
    assert!(
        unguarded.status.success(),
        "unguarded stderr={}\nstdout={}",
        String::from_utf8_lossy(&unguarded.stderr),
        String::from_utf8_lossy(&unguarded.stdout)
    );
    let unguarded_summary = parse_summary(&unguarded);
    assert_eq!(unguarded_summary["mismatches"], json!([]));
    assert!(
        step_record(&unguarded, 7).get("intent").is_some(),
        "no-ignore-floating must emit restore intent on float step: {}",
        step_record(&unguarded, 7)
    );

    // 3. follow-focus + --ignore-workspace-switch: steps 11-12 (ws switch) emit zero intent;
    //    step 13 (within ws-2) compiles intent scoped to ws-2!
    let ws_guarded = run_diff_file(
        &trace,
        &[
            "--focus-sizing",
            "follow-focus",
            "--ignore-workspace-switch",
            "--simulate-handled",
            "--verbose",
        ],
    );
    assert!(
        ws_guarded.status.success(),
        "ws_guarded stderr={}\nstdout={}",
        String::from_utf8_lossy(&ws_guarded.stderr),
        String::from_utf8_lossy(&ws_guarded.stdout)
    );
    let ws_summary = parse_summary(&ws_guarded);
    assert_eq!(ws_summary["mismatches"], json!([]));
    assert!(
        step_record(&ws_guarded, 11).get("intent").is_none()
            && step_record(&ws_guarded, 12).get("intent").is_none(),
        "ignore_workspace_switch must hold across workspace switch steps"
    );
    assert_eq!(
        step_record(&ws_guarded, 13)["intent"]["group"],
        json!("text:ws-2/number:0"),
        "within-workspace move on ws-2 must target ws-2 only: {}",
        step_record(&ws_guarded, 13)
    );

    // 4. sticky-columns + both guards enabled: zero mismatches and step 13 compiles ws-2/0!
    let sticky_both = run_diff_file(
        &trace,
        &[
            "--focus-sizing",
            "sticky-columns",
            "--ignore-floating",
            "--ignore-workspace-switch",
            "--simulate-handled",
            "--verbose",
        ],
    );
    assert!(
        sticky_both.status.success(),
        "sticky_both stderr={}\nstdout={}",
        String::from_utf8_lossy(&sticky_both.stderr),
        String::from_utf8_lossy(&sticky_both.stdout)
    );
    let sticky_summary = parse_summary(&sticky_both);
    assert_eq!(sticky_summary["mismatches"], json!([]));
    assert_eq!(
        step_record(&sticky_both, 13)["intent"]["group"],
        json!("text:ws-2/number:0"),
        "sticky-columns + ignore_workspace_switch must fire on first row move after switch: {}",
        step_record(&sticky_both, 13)
    );
}
