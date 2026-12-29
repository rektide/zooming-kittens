use std::process::{Command, Output};

fn invoke(args: &[&str]) -> Output {
    let directory = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zk"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("ZK_") {
            command.env_remove(key);
        }
    }
    command
        .env("XDG_CONFIG_HOME", directory.path())
        .env_remove("NIRI_SOCKET")
        .args(args)
        .output()
        .unwrap()
}

fn disabled(args: &[&str], feature: &str) {
    let output = invoke(args);
    assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&format!("feature `{feature}` is disabled")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("--features {feature}")),
        "{stderr}"
    );
    assert!(!stderr.contains("No such file"), "{stderr}");
}

#[test]
fn disabled_commands_explain_the_build_requirement_before_io() {
    if !cfg!(feature = "kitty") {
        for args in [
            vec!["conf-size", "--config", "/does/not/exist"],
            vec!["cleanup"],
            vec!["font", "set", "18"],
        ] {
            disabled(&args, "kitty");
        }
    }
    if !cfg!(feature = "niri") {
        disabled(&["export", "--stream"], "niri");
    }
    if !cfg!(feature = "umbriel") {
        disabled(&["place", "--oneshot", "anchor"], "umbriel");
        disabled(&["oracle"], "umbriel");
        disabled(&["rows", "move", "--socket", "/does/not/exist"], "umbriel");
    }
    if !cfg!(all(feature = "niri", feature = "kitty")) {
        let feature = if cfg!(feature = "niri") {
            "kitty"
        } else {
            "niri"
        };
        disabled(&[], feature);
        disabled(&["zoomer"], feature);
    }
}

#[test]
fn disabled_backends_are_rejected_before_socket_discovery_or_mutation_checks() {
    for (backend, enabled) in [
        ("niri", cfg!(feature = "niri")),
        ("umbriel", cfg!(feature = "umbriel")),
    ] {
        if !enabled {
            disabled(&["zoomer", "--backend", backend], backend);
            disabled(
                &[
                    "longcat",
                    "--backend",
                    backend,
                    "--socket",
                    "/does/not/exist",
                ],
                backend,
            );
            disabled(&["longcat", "--backend", backend, "--dry-run"], backend);
        }
        if enabled && !cfg!(feature = "kitty") {
            disabled(&["zoomer", "--backend", backend], "kitty");
        }
    }
}

#[test]
fn basic_cli_is_available_in_every_build() {
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["longcat", "--help"],
        vec!["zoomer", "--help"],
        vec!["generate-systemd", "--output"],
    ] {
        let output = invoke(&args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn zoomer_backend_cli_is_available_even_without_its_features() {
    let help = invoke(&["zoomer", "--help"]);
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("--backend"), "{text}");
    assert!(text.contains("niri") && text.contains("umbriel"), "{text}");
    assert!(text.contains("--zoom-focus-sizing"), "{text}");
    assert!(text.contains("--zoom-absolute-unselected"), "{text}");
    assert!(text.contains("--zoom-additive-unselected"), "{text}");
    assert!(text.contains("--zoom-multiplicative-unselected"), "{text}");
    assert!(text.contains("--zoom-ignore-floating"), "{text}");
    assert!(text.contains("--zoom-no-ignore-floating"), "{text}");
    assert!(text.contains("--zoom-ignore-workspace-switch"), "{text}");
    assert!(text.contains("--zoom-no-ignore-workspace-switch"), "{text}");
    assert!(
        text.contains("sticky-columns") && text.contains("follow-focus"),
        "{text}"
    );
    let longcat_help = invoke(&["longcat", "--help"]);
    let longcat_text = String::from_utf8(longcat_help.stdout).unwrap();
    assert!(longcat_text.contains("--ignore-floating"), "{longcat_text}");
    assert!(
        longcat_text.contains("--no-ignore-floating"),
        "{longcat_text}"
    );
    assert!(
        longcat_text.contains("--ignore-workspace-switch"),
        "{longcat_text}"
    );
    assert!(
        longcat_text.contains("--no-ignore-workspace-switch"),
        "{longcat_text}"
    );
    let invalid = invoke(&["zoomer", "--backend", "guess"]);
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("invalid value")
    );
    let invalid_policy = invoke(&["zoomer", "--zoom-focus-sizing", "guess"]);
    assert!(!invalid_policy.status.success());
    assert!(
        String::from_utf8(invalid_policy.stderr)
            .unwrap()
            .contains("invalid value")
    );
    let invalid_bool = invoke(&["zoomer", "--ignore-floating=guess"]);
    assert!(!invalid_bool.status.success());
    assert!(
        String::from_utf8(invalid_bool.stderr)
            .unwrap()
            .contains("invalid value")
    );
}

#[cfg(feature = "niri")]
#[test]
fn niri_export_is_available_without_requiring_kitty() {
    let output = invoke(&["export", "--help"]);
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("--stream")
    );
}

#[cfg(feature = "kitty")]
#[test]
fn kitty_commands_are_available_without_requiring_niri() {
    for args in [
        vec!["font", "--help"],
        vec!["conf-size", "--help"],
        vec!["cleanup"],
    ] {
        let output = invoke(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
