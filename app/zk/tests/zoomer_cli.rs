#![cfg(all(feature = "umbriel", feature = "kitty"))]

use std::{
    fs,
    process::{Command, Output},
};

fn invoke_zoomer(
    config: &str,
    zoom_env: Option<&str>,
    longcat_env: Option<&str>,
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
    command
        .env("XDG_CONFIG_HOME", directory.path())
        .env("UMBRIEL_SOCKET", directory.path().join("missing.sock"));
    if let Some(value) = zoom_env {
        command.env("ZK_ZOOM__FOCUS_SIZING", value);
    }
    if let Some(value) = longcat_env {
        command.env("ZK_LONGCAT__FOCUS_SIZING", value);
    }
    command.args(["zoomer", "--backend", "umbriel", "-vvvv"]);
    command.args(args).output().unwrap()
}

#[test]
fn zoom_focus_sizing_precedence_is_independent_of_longcat() {
    for (file, zoom_env, longcat_env, args, expected) in [
        // Defaults: Longcat defaults to sticky-columns, Zoomer defaults to follow-focus.
        ("", None, None, &[][..], "Focus sizing: follow-focus"),
        // Longcat env/config does not change Zoomer.
        (
            "[longcat]\nfocus_sizing = 'sticky-columns'\n",
            None,
            Some("sticky-columns"),
            &[][..],
            "Focus sizing: follow-focus",
        ),
        // File [zoom] enables sticky-columns even when [longcat] is follow-focus.
        (
            "[longcat]\nfocus_sizing = 'follow-focus'\n[zoom]\nfocus_sizing = 'sticky-columns'\n",
            None,
            Some("follow-focus"),
            &[][..],
            "Focus sizing: sticky-columns",
        ),
        // ZK_ZOOM__FOCUS_SIZING overrides file.
        (
            "[zoom]\nfocus_sizing = 'sticky-columns'\n",
            Some("follow-focus"),
            None,
            &[][..],
            "Focus sizing: follow-focus",
        ),
        // Explicit CLI overrides env and file.
        (
            "[zoom]\nfocus_sizing = 'follow-focus'\n",
            Some("follow-focus"),
            None,
            &["--zoom-focus-sizing", "sticky-columns"][..],
            "Focus sizing: sticky-columns",
        ),
        // --focus-sizing alias on `zk zoomer` overrides env and file.
        (
            "[zoom]\nfocus_sizing = 'follow-focus'\n",
            Some("follow-focus"),
            None,
            &["--focus-sizing", "sticky-columns"][..],
            "Focus sizing: sticky-columns",
        ),
    ] {
        let output = invoke_zoomer(file, zoom_env, longcat_env, args);
        assert!(!output.status.success(), "missing socket must fail");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(expected),
            "expected `{expected}` in stderr, got:\n{stderr}"
        );
    }
}

#[test]
fn invalid_zoom_focus_sizing_in_config_or_env_is_rejected() {
    let from_file = invoke_zoomer("[zoom]\nfocus_sizing = 'bogus'\n", None, None, &[]);
    assert!(!from_file.status.success());
    let stderr = String::from_utf8(from_file.stderr).unwrap();
    assert!(
        stderr.contains("InvalidInput") || stderr.contains("unknown variant"),
        "{stderr}"
    );
    assert!(!stderr.contains("Starting zoomer"), "{stderr}");

    let from_env = invoke_zoomer("", Some("bogus"), None, &[]);
    assert!(!from_env.status.success());
    let stderr = String::from_utf8(from_env.stderr).unwrap();
    assert!(
        stderr.contains("InvalidInput") || stderr.contains("unknown variant"),
        "{stderr}"
    );
    assert!(!stderr.contains("Starting zoomer"), "{stderr}");
}

fn invoke_zoomer_raw(
    config: &str,
    envs: &[(&str, &str)],
    pre_args: &[&str],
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
    command
        .env("XDG_CONFIG_HOME", directory.path())
        .env("UMBRIEL_SOCKET", directory.path().join("missing.sock"));
    for &(key, value) in envs {
        command.env(key, value);
    }
    command.args(pre_args);
    command.args(["zoomer", "--backend", "umbriel", "-vvvv"]);
    command.args(args).output().unwrap()
}

#[test]
fn zoom_trigger_guard_precedence_is_independent_of_longcat() {
    for (file, envs, pre_args, args, exp_float, exp_ws) in [
        // Zoomer defaults: both true out of the box.
        ("", &[][..], &[][..], &[][..], true, true),
        // Longcat opt-outs do not bleed into Zoomer.
        (
            "[longcat]\nignore_floating = false\nignore_workspace_switch = false\n",
            &[
                ("ZK_LONGCAT__IGNORE_FLOATING", "false"),
                ("ZK_LONGCAT__IGNORE_WORKSPACE_SWITCH", "false"),
            ][..],
            &[][..],
            &[][..],
            true,
            true,
        ),
        // Omitting guards in a partial [zoom] table preserves both `true` defaults.
        (
            "[zoom]\nadditive = 3.0\n",
            &[][..],
            &[][..],
            &[][..],
            true,
            true,
        ),
        // TOML [zoom] opts out of both guards.
        (
            "[zoom]\nignore_floating = false\nignore_workspace_switch = false\n",
            &[][..],
            &[][..],
            &[][..],
            false,
            false,
        ),
        // Env overrides TOML.
        (
            "[zoom]\nignore_floating = true\nignore_workspace_switch = false\n",
            &[
                ("ZK_ZOOM__IGNORE_FLOATING", "false"),
                ("ZK_ZOOM__IGNORE_WORKSPACE_SWITCH", "true"),
            ][..],
            &[][..],
            &[][..],
            false,
            true,
        ),
        // Subcommand CLI aliases override env and TOML.
        (
            "[zoom]\nignore_floating = false\nignore_workspace_switch = true\n",
            &[
                ("ZK_ZOOM__IGNORE_FLOATING", "false"),
                ("ZK_ZOOM__IGNORE_WORKSPACE_SWITCH", "true"),
            ][..],
            &[][..],
            &["--ignore-floating", "--no-ignore-workspace-switch"][..],
            true,
            false,
        ),
        // Explicit `=false` / `=true` CLI flags override env.
        (
            "",
            &[
                ("ZK_ZOOM__IGNORE_FLOATING", "true"),
                ("ZK_ZOOM__IGNORE_WORKSPACE_SWITCH", "false"),
            ][..],
            &[][..],
            &[
                "--zoom-ignore-floating=false",
                "--zoom-ignore-workspace-switch=true",
            ][..],
            false,
            true,
        ),
        // Top-level negation flags merge before `zoomer` without swallowing the subcommand name.
        (
            "",
            &[][..],
            &[
                "--zoom-no-ignore-floating",
                "--zoom-no-ignore-workspace-switch",
            ][..],
            &[][..],
            false,
            false,
        ),
        // Subcommand explicit enable overrides top-level negation.
        (
            "",
            &[][..],
            &[
                "--zoom-no-ignore-floating",
                "--zoom-no-ignore-workspace-switch",
            ][..],
            &["--ignore-floating"][..],
            true,
            false,
        ),
        // Subcommand negation overrides top-level flag.
        (
            "",
            &[][..],
            &["--zoom-ignore-floating", "--zoom-ignore-workspace-switch"][..],
            &["--no-ignore-floating"][..],
            false,
            true,
        ),
    ] {
        let output = invoke_zoomer_raw(file, envs, pre_args, args);
        assert!(!output.status.success(), "missing socket must fail");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let expected_float = format!("Ignore floating: {exp_float}");
        let expected_ws = format!("Ignore workspace switch: {exp_ws}");
        assert!(
            stderr.contains(&expected_float),
            "expected `{expected_float}` in stderr, got:\n{stderr}"
        );
        assert!(
            stderr.contains(&expected_ws),
            "expected `{expected_ws}` in stderr, got:\n{stderr}"
        );
    }

    // Invalid boolean in env is rejected before starting zoomer.
    let invalid = invoke_zoomer_raw("", &[("ZK_ZOOM__IGNORE_FLOATING", "bogus")], &[], &[]);
    assert!(!invalid.status.success());
    let stderr = String::from_utf8(invalid.stderr).unwrap();
    assert!(stderr.contains("InvalidInput"), "{stderr}");
    assert!(!stderr.contains("Starting zoomer"), "{stderr}");
}

#[test]
fn unselected_zoom_cli_env_toml_and_conflict_handling() {
    // Bare negative flag without `=` works cleanly on `zk zoomer` (and omitted selected never panics).
    let cli_neg = invoke_zoomer_raw("", &[], &[], &["--zoom-additive-unselected", "-2"]);
    assert!(!cli_neg.status.success());
    let stderr = String::from_utf8(cli_neg.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Additive (selected: 0, unselected: -2)"),
        "{stderr}"
    );

    // Top-level flag merges cleanly before `zoomer` subcommand.
    let top_merge = invoke_zoomer_raw(
        "",
        &[],
        &["--zoom-additive", "0", "--zoom-additive-unselected", "-2.5"],
        &[],
    );
    assert!(!top_merge.status.success());
    let stderr = String::from_utf8(top_merge.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Additive (selected: 0, unselected: -2.5)"),
        "{stderr}"
    );

    // Env variable ZK_ZOOM__ADDITIVE_UNSELECTED=-2 works with omitted selected.
    let from_env = invoke_zoomer_raw("", &[("ZK_ZOOM__ADDITIVE_UNSELECTED", "-2")], &[], &[]);
    assert!(!from_env.status.success());
    let stderr = String::from_utf8(from_env.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Additive (selected: 0, unselected: -2)"),
        "{stderr}"
    );

    // TOML [zoom] additive_unselected = -2.0 with omitted selected logs cleanly without panicking.
    let from_toml = invoke_zoomer_raw("[zoom]\nadditive_unselected = -2.0\n", &[], &[], &[]);
    assert!(!from_toml.status.success());
    let stderr = String::from_utf8(from_toml.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Additive (selected: 0, unselected: -2)"),
        "{stderr}"
    );

    // Unselected-only multiplicative and absolute configs log baseline/1 without panicking.
    let mult_only = invoke_zoomer_raw("", &[], &[], &["--zoom-multiplicative-unselected", "0.85"]);
    assert!(!mult_only.status.success());
    let stderr = String::from_utf8(mult_only.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Multiplicative (selected: 1, unselected: 0.85)"),
        "{stderr}"
    );

    let abs_only = invoke_zoomer_raw("", &[], &[], &["--zoom-absolute-unselected", "10"]);
    assert!(!abs_only.status.success());
    let stderr = String::from_utf8(abs_only.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Absolute (selected: baseline, unselected: 10)"),
        "{stderr}"
    );

    // `--zoom-additive-unselected 0` overrides TOML `-2` while preserving TOML `additive = 2.0`.
    let override_neutral = invoke_zoomer_raw(
        "[zoom]\nadditive = 2.0\nadditive_unselected = -2.0\n",
        &[],
        &[],
        &["--zoom-additive-unselected", "0"],
    );
    assert!(!override_neutral.status.success());
    let stderr = String::from_utf8(override_neutral.stderr).unwrap();
    assert!(
        stderr.contains("Zoom type: Additive (selected: 2, unselected: 0)"),
        "{stderr}"
    );

    // Cross-mode CLI conflicts are rejected before starting zoomer.
    for (pre, post) in [
        (
            &[][..],
            &[
                "--zoom-additive",
                "2",
                "--zoom-multiplicative-unselected",
                "0.8",
            ][..],
        ),
        (
            &["--zoom-additive", "2"][..],
            &["--zoom-absolute-unselected", "10"][..],
        ),
    ] {
        let conflict = invoke_zoomer_raw("", &[], pre, post);
        assert!(!conflict.status.success());
        let stderr = String::from_utf8(conflict.stderr).unwrap();
        assert!(stderr.contains("Multiple zoom types"), "{stderr}");
        assert!(!stderr.contains("Starting zoomer"), "{stderr}");
    }
}

#[cfg(feature = "niri")]
#[test]
fn bare_zk_preserves_toml_and_env_step_size() {
    let run_bare = |config: &str, envs: &[(&str, &str)]| {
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
        command
            .env("XDG_CONFIG_HOME", directory.path())
            .env("NIRI_SOCKET", directory.path().join("missing-niri.sock"));
        for &(key, value) in envs {
            command.env(key, value);
        }
        command.arg("-vvvv").output().unwrap()
    };

    let from_toml = run_bare("[zoom]\nadditive_unselected = -2.0\nstep_size = 2.5\n", &[]);
    assert!(!from_toml.status.success());
    let stderr = String::from_utf8(from_toml.stderr).unwrap();
    assert!(stderr.contains("Step size: 2.5"), "{stderr}");
    assert!(
        stderr.contains("Zoom type: Additive (selected: 0, unselected: -2)"),
        "{stderr}"
    );

    let from_env = run_bare(
        "[zoom]\nadditive_unselected = -2.0\nstep_size = 2.5\n",
        &[("ZK_ZOOM__STEP_SIZE", "3.5")],
    );
    assert!(!from_env.status.success());
    let stderr = String::from_utf8(from_env.stderr).unwrap();
    assert!(stderr.contains("Step size: 3.5"), "{stderr}");
}
