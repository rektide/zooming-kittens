#![cfg(feature = "umbriel")]

use std::{
    fs,
    process::{Command, Output},
};

fn invoke(config: &str, environment_minimum: Option<&str>, args: &[&str]) -> Output {
    invoke_env(config, environment_minimum, None, args)
}

fn invoke_env(
    config: &str,
    environment_minimum: Option<&str>,
    width: Option<&str>,
    args: &[&str],
) -> Output {
    invoke_config(config, environment_minimum, width, None, args)
}

fn invoke_config(
    config: &str,
    environment_minimum: Option<&str>,
    width: Option<&str>,
    focus_sizing: Option<&str>,
    args: &[&str],
) -> Output {
    let directory = tempfile::tempdir().unwrap();
    let config_directory = directory.path().join("kitty-focus-tracker");
    fs::create_dir(&config_directory).unwrap();
    fs::write(config_directory.join("config.toml"), config).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zk"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ZK_") {
            command.env_remove(key);
        }
    }
    command.env("XDG_CONFIG_HOME", directory.path());
    if let Some(value) = environment_minimum {
        command.env("ZK_LONGCAT__MINIMUM_HEIGHT", value);
    }
    if let Some(value) = width {
        command.env("ZK_LONGCAT__MINIMUM_WIDTH", value);
    }
    if let Some(value) = focus_sizing {
        command.env("ZK_LONGCAT__FOCUS_SIZING", value);
    }
    command.args(["longcat", "--backend", "umbriel"]);
    if !args.contains(&"--socket") {
        command
            .arg("--socket")
            .arg(directory.path().join("missing.sock"));
    }
    command.args(args).output().unwrap()
}

fn error(output: Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn file_environment_and_optional_cli_overrides_have_deliberate_precedence() {
    let config = "[longcat]\nminimum_height = -1\nactive_height_proportion = 3.0\nother_height_proportion = 2.0\n";
    assert!(error(invoke(config, None, &[])).contains("minimum-height must be positive"));
    // A valid override reaches the explicit isolated socket probe.
    assert!(error(invoke(config, Some("120"), &[])).contains("Connect("));
    assert!(
        error(invoke("[longcat]\nminimum_height = 90\n", Some("-1"), &[]))
            .contains("minimum-height must be positive")
    );
    assert!(error(invoke(config, Some("-1"), &["--minimum-height", "121"])).contains("Connect("));
}

#[test]
fn invalid_configuration_is_not_silently_replaced_by_defaults() {
    let message = error(invoke("this is not toml", None, &[]));
    assert!(!message.contains("Umbriel mutation unsupported"));
    assert!(message.contains("InvalidInput"));
}

#[test]
fn minimum_width_uses_file_environment_cli_precedence_without_redefining_height() {
    let config = "[longcat]\nminimum_width = -1\nminimum_height = 91\n";
    assert!(error(invoke_env(config, None, None, &[])).contains("minimum-width must be positive"));
    assert!(error(invoke_env(config, None, Some("83"), &[])).contains("Connect("));
    assert!(
        error(invoke_env(
            config,
            None,
            Some("-2"),
            &["--minimum-width", "84"]
        ))
        .contains("Connect(")
    );
}

#[test]
fn unsupported_umbriel_mutation_is_concrete_and_performs_no_focus_workaround() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old-server.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"cmd":"layout-state"})
        );
        stream
            .write_all(b"{\"err\":\"unknown command: layout-state\"}\n")
            .unwrap();
    });
    let message = error(invoke(
        "",
        None,
        &[
            "--umbriel-control",
            "conditional",
            "--socket",
            path.to_str().unwrap(),
        ],
    ));
    peer.join().unwrap();
    assert!(message.contains("requires layout-state/layout-allocate"));
    assert!(message.contains("no focus workaround"));
}

#[test]
fn ordinary_umbriel_uses_stock_without_probing_bespoke_extension() {
    for (file, env, cli, expected) in [
        ("", None, None, "sticky-columns"),
        (
            "[longcat]\nfocus_sizing = 'follow-focus'",
            None,
            None,
            "follow-focus",
        ),
        (
            "[longcat]\nfocus_sizing = 'follow-focus'",
            Some("sticky-columns"),
            None,
            "sticky-columns",
        ),
        (
            "",
            Some("sticky-columns"),
            Some("follow-focus"),
            "follow-focus",
        ),
    ] {
        check_stock_dry_run(file, env, cli, expected);
    }
}

fn check_stock_dry_run(file: &str, env: Option<&str>, cli: Option<&str>, expected: &str) {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stock.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"cmd":"subscribe","events":["windows","workspaces","outputs"]})
        );
        stream.write_all(b"{\"event\":\"windows\",\"data\":[]}\n{\"event\":\"workspaces\",\"data\":[]}\n{\"event\":\"outputs\",\"data\":[]}\n").unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "dry-run sent a native request");
    });
    let mut args = vec![
        "--dry-run",
        "--limit",
        "1",
        "--socket",
        path.to_str().unwrap(),
    ];
    if let Some(cli) = cli {
        args.extend(["--focus-sizing", cli]);
    }
    let output = invoke_config(file, None, None, env, &args);
    peer.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let record = stdout
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|row| row["type"] == "longcat-feedback" && row["ready"] == true)
        .unwrap();
    assert_eq!(record["focus_sizing"], expected);
}

#[test]
fn longcat_trigger_guards_respect_toml_env_and_cli_precedence() {
    for (file, envs, cli, exp_float, exp_ws) in [
        // Defaults: ignore_floating = true, ignore_workspace_switch = true.
        ("", &[][..], &[][..], true, true),
        // [zoom] opt-outs do not bleed into [longcat].
        (
            "[zoom]\nignore_floating = false\nignore_workspace_switch = false\n",
            &[
                ("ZK_ZOOM__IGNORE_FLOATING", "false"),
                ("ZK_ZOOM__IGNORE_WORKSPACE_SWITCH", "false"),
            ][..],
            &[][..],
            true,
            true,
        ),
        // Partial [longcat] table omitting guards preserves both `true` defaults.
        (
            "[longcat]\nminimum_height = 80\n",
            &[][..],
            &[][..],
            true,
            true,
        ),
        // TOML [longcat] opts out independently.
        (
            "[longcat]\nignore_floating = false\nignore_workspace_switch = false\n",
            &[][..],
            &[][..],
            false,
            false,
        ),
        // Env overrides TOML.
        (
            "[longcat]\nignore_floating = false\nignore_workspace_switch = false\n",
            &[
                ("ZK_LONGCAT__IGNORE_FLOATING", "true"),
                ("ZK_LONGCAT__IGNORE_WORKSPACE_SWITCH", "true"),
            ][..],
            &[][..],
            true,
            true,
        ),
        // CLI overrides env and TOML (`--no-ignore-floating`, `--no-ignore-workspace-switch`).
        (
            "[longcat]\nignore_floating = true\nignore_workspace_switch = true\n",
            &[
                ("ZK_LONGCAT__IGNORE_FLOATING", "true"),
                ("ZK_LONGCAT__IGNORE_WORKSPACE_SWITCH", "true"),
            ][..],
            &["--no-ignore-floating", "--no-ignore-workspace-switch"][..],
            false,
            false,
        ),
        // Explicit `=true` / `=false` CLI overrides env.
        (
            "",
            &[
                ("ZK_LONGCAT__IGNORE_FLOATING", "false"),
                ("ZK_LONGCAT__IGNORE_WORKSPACE_SWITCH", "true"),
            ][..],
            &["--ignore-floating=true", "--ignore-workspace-switch=false"][..],
            true,
            false,
        ),
    ] {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            os::unix::net::UnixListener,
        };
        let directory = tempfile::tempdir().unwrap();
        let config_directory = directory.path().join("kitty-focus-tracker");
        fs::create_dir(&config_directory).unwrap();
        fs::write(config_directory.join("config.toml"), file).unwrap();
        let path = directory.path().join("stock.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"{\"event\":\"windows\",\"data\":[]}\n{\"event\":\"workspaces\",\"data\":[]}\n{\"event\":\"outputs\",\"data\":[]}\n").unwrap();
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
            assert!(rest.is_empty(), "dry-run sent a native request");
        });
        let mut command = Command::new(env!("CARGO_BIN_EXE_zk"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("ZK_") {
                command.env_remove(key);
            }
        }
        command.env("XDG_CONFIG_HOME", directory.path());
        for &(key, value) in envs {
            command.env(key, value);
        }
        command.args([
            "longcat",
            "--backend",
            "umbriel",
            "--dry-run",
            "--limit",
            "1",
            "--socket",
            path.to_str().unwrap(),
        ]);
        command.args(cli);
        let output = command.output().unwrap();
        peer.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let record = stdout
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|row| row["type"] == "longcat-feedback" && row["ready"] == true)
            .unwrap();
        assert_eq!(record["ignore_floating"], exp_float, "{record}");
        assert_eq!(record["ignore_workspace_switch"], exp_ws, "{record}");
    }
}

#[cfg(feature = "umbriel")]
#[test]
fn umbriel_backend_supports_winstate_stock_and_direct_conditional_dry_run() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
    };

    // 1. Stock mode on promoted --backend umbriel (Winstate M3).
    let dir = tempfile::tempdir().unwrap();
    let stock_sock = dir.path().join("ws-stock.sock");
    let listener = UnixListener::bind(&stock_sock).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"cmd":"subscribe","events":["windows","workspaces","outputs"]})
        );
        stream.write_all(b"{\"event\":\"windows\",\"data\":[]}\n{\"event\":\"workspaces\",\"data\":[]}\n{\"event\":\"outputs\",\"data\":[]}\n").unwrap();
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest);
        assert!(rest.is_empty(), "stock dry-run sent a native request");
    });
    let output = Command::new(env!("CARGO_BIN_EXE_zk"))
        .env_clear()
        .env("XDG_CONFIG_HOME", dir.path())
        .args([
            "longcat",
            "--backend",
            "umbriel",
            "--dry-run",
            "--limit",
            "1",
            "--socket",
            stock_sock.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    peer.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.lines().any(|line| {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        row["type"] == "longcat-feedback" && row["ready"] == true
    }));

    // 2. Conditional mode on promoted --backend umbriel (direct Winstate M3 runner).
    let cond_sock = dir.path().join("ws-cond.sock");
    let listener = UnixListener::bind(&cond_sock).unwrap();
    let peer = std::thread::spawn(move || {
        // Conn 1: availability probe `layout-state`
        let (mut probe, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(probe.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"cmd":"layout-state"})
        );
        let state = serde_json::json!({
            "version": 1,
            "instance": "inst",
            "active": null,
            "columns": [],
            "unsupported_workspaces": []
        });
        writeln!(probe, "{}", serde_json::json!({"ok": state})).unwrap();
        drop(probe);

        // Conn 2: subscribe `["layout-state"]`
        let (mut stream, _) = listener.accept().unwrap();
        line.clear();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"cmd":"subscribe","events":["layout-state"]})
        );
        writeln!(
            stream,
            "{}",
            serde_json::json!({"event": "layout-state", "data": state})
        )
        .unwrap();
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest);
        assert!(rest.is_empty(), "conditional dry-run sent a native request");
    });
    let output = Command::new(env!("CARGO_BIN_EXE_zk"))
        .env_clear()
        .env("XDG_CONFIG_HOME", dir.path())
        .args([
            "longcat",
            "--backend",
            "umbriel",
            "--umbriel-control",
            "conditional",
            "--dry-run",
            "--limit",
            "1",
            "--socket",
            cond_sock.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    peer.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.lines().any(|line| {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        row["type"] == "longcat"
            && row["engine"] == "winstate-umbriel-conditional"
            && row["ready"] == true
    }));
}

#[test]
fn retired_winstate_umbriel_backend_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["longcat", "--backend", "winstate-umbriel"],
        vec![
            "generate-systemd",
            "--output",
            "longcat",
            "--backend",
            "winstate-umbriel",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_zk"))
            .env_clear()
            .env("XDG_CONFIG_HOME", dir.path())
            .args(&args)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "retired --backend winstate-umbriel unexpectedly succeeded for {args:?}"
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("invalid value 'winstate-umbriel'"),
            "{args:?}: {stderr}"
        );
    }
}
