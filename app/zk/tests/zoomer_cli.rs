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
