use clap::{Parser, Subcommand};
#[cfg(feature = "niri")]
use commands::ExportCommand;
use commands::backend::Backend;
#[cfg(feature = "kitty")]
use commands::conf_size::handle_conf_size_command;
#[cfg(feature = "niri")]
use commands::export::run_export;
#[cfg(feature = "kitty")]
use commands::fonts::handle_font_command;
use commands::longcat::run_longcat;
use commands::systemd::{GenerateSystemdCommand, generate_systemd_service};
#[cfg(all(any(feature = "niri", feature = "umbriel"), feature = "kitty"))]
use commands::zoomer::run_zoomer;
#[cfg(feature = "kitty")]
use commands::{ConfSizeCommand, FontCommand};
use config::{CliArgs, CliZoomArgs, Config, FocusSizing, Verbosity};
#[cfg(feature = "kitty")]
use kitty::KittyRegistry;

mod commands;
mod config;
#[cfg(feature = "umbriel")]
mod placement;
mod trigger;
#[cfg(feature = "umbriel")]
use placement::{OracleCommand, PlaceCommand};
#[cfg(not(feature = "umbriel"))]
type PlaceCommand = DisabledCommand;
#[cfg(not(feature = "umbriel"))]
type OracleCommand = DisabledCommand;
#[cfg(feature = "umbriel")]
mod rows;
#[cfg(feature = "umbriel")]
use rows::RowsCommand;
#[cfg(not(feature = "umbriel"))]
type RowsCommand = DisabledCommand;
#[cfg(feature = "umbriel")]
mod umbriel_ipc;
#[cfg(feature = "kitty")]
use zk_kitty as kitty;
#[cfg(any(feature = "niri", feature = "umbriel"))]
mod runner;

// Retain disabled command names so invocation explains the required build feature.
#[derive(clap::Args, Debug)]
#[command(
    after_help = "This command is disabled in this build. Invoke it to see the required Cargo feature."
)]
struct DisabledCommand {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    _args: Vec<String>,
}
#[cfg(not(feature = "kitty"))]
type ConfSizeCommand = DisabledCommand;
#[cfg(not(feature = "kitty"))]
type FontCommand = DisabledCommand;
#[cfg(not(feature = "niri"))]
type ExportCommand = DisabledCommand;

fn require_feature(enabled: bool, feature: &str) -> std::io::Result<()> {
    if enabled {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "feature `{feature}` is disabled in this build; rebuild with --features {feature}"
            ),
        ))
    }
}

#[derive(Subcommand, Debug)]
enum CliSubcommand {
    /// Place the active Umbriel window in the anchor window's column.
    Place(PlaceCommand),
    /// Serve read-only placement lookups from a live Umbriel layout.
    Oracle(OracleCommand),
    /// List or move whole workspaces in the Umbriel row stack (no daemon).
    Rows(RowsCommand),
    #[command(
        name = "conf-size",
        about = "Get the configured font size from kitty.conf"
    )]
    ConfSize(ConfSizeCommand),
    #[command(
        name = "generate-systemd",
        about = "Generate a systemd service file for auto-startup"
    )]
    GenerateSystemd(GenerateSystemdCommand),
    #[command(
        name = "cleanup",
        about = "Clean up dead connections in connection pool"
    )]
    Cleanup,
    #[command(
        name = "export",
        about = "Export raw niri state records as JSON or JSONL"
    )]
    Export(ExportCommand),
    #[command(
        name = "zoomer",
        about = "Run focus tracking for a specific app with configurable font adjustments"
    )]
    Zoomer {
        /// Native focus source (default mode remains niri).
        #[arg(long, value_enum, default_value = "niri")]
        backend: Backend,

        #[arg(
            short,
            long,
            default_value = "kitty",
            help = "Application ID to track (e.g., 'kitty')"
        )]
        app_id: String,

        #[arg(short, long = "verbose", action = clap::ArgAction::Count, help = "Increase verbosity level (use -v, -vv, -vvv, -vvvv)")]
        verbose_count: u8,

        #[arg(long, value_name = "SIZE", help = "Absolute font size to set on focus")]
        zoom_absolute: Option<f64>,

        #[arg(
            long,
            value_name = "AMOUNT",
            help = "Additive zoom amount (e.g., 6 for +6 on focus, -6 on blur)"
        )]
        zoom_additive: Option<f64>,

        #[arg(
            long,
            value_name = "FACTOR",
            help = "Multiplicative zoom factor (e.g., 1.5 for *1.5 on focus, /1.5 on blur)"
        )]
        zoom_multiplicative: Option<f64>,

        #[arg(
            long,
            value_name = "N",
            help = "Step size for zoom operations (default: 1)"
        )]
        zoom_step_size: Option<f64>,

        #[arg(
            long,
            visible_alias = "focus-sizing",
            value_enum,
            help = "Focus-triggered zoom policy (default: follow-focus; sticky-columns only adjusts on row moves within a column)"
        )]
        zoom_focus_sizing: Option<FocusSizing>,

        #[arg(
            long,
            visible_alias = "ignore-floating",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_name = "BOOL",
            overrides_with = "zoom_no_ignore_floating",
            help = "Hold font sizes while a floating or scratchpad window is focused (default: false)"
        )]
        zoom_ignore_floating: Option<bool>,

        #[arg(
            long = "zoom-no-ignore-floating",
            visible_alias = "no-ignore-floating",
            action = clap::ArgAction::SetTrue,
            overrides_with = "zoom_ignore_floating",
            help = "Disable the floating-window zoom guard"
        )]
        zoom_no_ignore_floating: bool,

        #[arg(
            long,
            visible_alias = "ignore-workspace-switch",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_name = "BOOL",
            overrides_with = "zoom_no_ignore_workspace_switch",
            help = "Hold font sizes across workspace switches until focus moves within the destination workspace (default: false)"
        )]
        zoom_ignore_workspace_switch: Option<bool>,

        #[arg(
            long = "zoom-no-ignore-workspace-switch",
            visible_alias = "no-ignore-workspace-switch",
            action = clap::ArgAction::SetTrue,
            overrides_with = "zoom_ignore_workspace_switch",
            help = "Disable the workspace-switch zoom guard"
        )]
        zoom_no_ignore_workspace_switch: bool,
    },
    #[cfg_attr(feature = "kitty", command(subcommand))]
    #[command(about = "Manually control kitty font sizes")]
    Font(FontCommand),
    #[command(
        name = "longcat",
        about = "Manage focus-emphasized window heights using native desktop observations"
    )]
    Longcat(commands::longcat::LongcatCommand),
}

#[derive(Parser, Debug)]
#[command(author, version, about = "Track desktop window focus and adjust kitty terminal font sizes", long_about = None)]
struct Args {
    #[arg(
        short,
        long,
        default_value = "kitty",
        help = "Application ID to track when running in default mode"
    )]
    app_id: String,

    #[arg(short, long = "verbose", action = clap::ArgAction::Count, help = "Increase verbosity level (use -v, -vv, -vvv, -vvvv)")]
    verbose_count: u8,

    #[arg(long, default_value = "5", help = "Socket timeout in seconds")]
    socket_timeout: u64,

    #[arg(long, default_value = "3", help = "Maximum connection retry attempts")]
    max_retries: u32,

    #[arg(
        long,
        default_value = "30",
        help = "Maximum number of concurrent connections"
    )]
    max_connections: usize,

    #[arg(
        long,
        default_value = "1800",
        help = "Idle connection timeout in seconds"
    )]
    idle_timeout: u64,

    #[arg(
        long,
        default_value = "300",
        help = "Connection pool reaping interval in seconds"
    )]
    reap_interval: u64,

    #[arg(long, value_name = "SIZE", help = "Absolute font size to set on focus")]
    zoom_absolute: Option<f64>,

    #[arg(
        long,
        value_name = "AMOUNT",
        help = "Additive zoom amount (e.g., 6 for +6 on focus, -6 on blur)"
    )]
    zoom_additive: Option<f64>,

    #[arg(
        long,
        value_name = "FACTOR",
        help = "Multiplicative zoom factor (e.g., 1.5 for *1.5 on focus, /1.5 on blur)"
    )]
    zoom_multiplicative: Option<f64>,

    #[arg(
        long,
        value_name = "N",
        default_value = "1",
        help = "Step size for zoom operations (default: 1)"
    )]
    zoom_step_size: f64,

    #[arg(
        long,
        value_enum,
        help = "Focus-triggered zoom policy (default: follow-focus; sticky-columns only adjusts on row moves within a column)"
    )]
    zoom_focus_sizing: Option<FocusSizing>,

    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "zoom_no_ignore_floating",
        help = "Hold font sizes while a floating or scratchpad window is focused (default: false)"
    )]
    zoom_ignore_floating: Option<bool>,

    #[arg(
        long = "zoom-no-ignore-floating",
        action = clap::ArgAction::SetTrue,
        overrides_with = "zoom_ignore_floating",
        help = "Disable the floating-window zoom guard"
    )]
    zoom_no_ignore_floating: bool,

    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "zoom_no_ignore_workspace_switch",
        help = "Hold font sizes across workspace switches until focus moves within the destination workspace (default: false)"
    )]
    zoom_ignore_workspace_switch: Option<bool>,

    #[arg(
        long = "zoom-no-ignore-workspace-switch",
        action = clap::ArgAction::SetTrue,
        overrides_with = "zoom_ignore_workspace_switch",
        help = "Disable the workspace-switch zoom guard"
    )]
    zoom_no_ignore_workspace_switch: bool,

    #[command(subcommand)]
    command: Option<CliSubcommand>,
}

fn resolve_bool_flag(flag: Option<bool>, negated: bool) -> Option<bool> {
    if negated { Some(false) } else { flag }
}

impl Args {
    fn resolved_zoom_ignore_floating(&self) -> Option<bool> {
        resolve_bool_flag(self.zoom_ignore_floating, self.zoom_no_ignore_floating)
    }

    fn resolved_zoom_ignore_workspace_switch(&self) -> Option<bool> {
        resolve_bool_flag(
            self.zoom_ignore_workspace_switch,
            self.zoom_no_ignore_workspace_switch,
        )
    }

    /// Convert to CliArgs for config loading
    fn to_cli_args(&self) -> CliArgs {
        CliArgs {
            app_id: self.app_id.clone(),
            verbosity: Verbosity::from_count(self.verbose_count),
            socket_timeout: self.socket_timeout,
            max_retries: self.max_retries,
            max_connections: self.max_connections,
            idle_timeout: self.idle_timeout,
            reap_interval: self.reap_interval,
        }
    }

    /// Convert to CliZoomArgs for config loading
    fn to_zoom_args(&self) -> CliZoomArgs {
        CliZoomArgs {
            focus_sizing: self.zoom_focus_sizing,
            ignore_floating: self.resolved_zoom_ignore_floating(),
            ignore_workspace_switch: self.resolved_zoom_ignore_workspace_switch(),
            absolute: self.zoom_absolute,
            additive: self.zoom_additive,
            multiplicative: self.zoom_multiplicative,
            step_size: Some(self.zoom_step_size),
        }
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args = Args::parse();
    match &args.command {
        Some(CliSubcommand::Place(_) | CliSubcommand::Oracle(_) | CliSubcommand::Rows(_)) => {
            require_feature(cfg!(feature = "umbriel"), "umbriel")?
        }
        Some(CliSubcommand::ConfSize(_) | CliSubcommand::Cleanup | CliSubcommand::Font(_)) => {
            require_feature(cfg!(feature = "kitty"), "kitty")?
        }
        Some(CliSubcommand::Export(_)) => require_feature(cfg!(feature = "niri"), "niri")?,
        Some(CliSubcommand::Zoomer { backend, .. }) => {
            backend.require()?;
            require_feature(cfg!(feature = "kitty"), "kitty")?;
        }
        None => {
            Backend::Niri.require()?;
            require_feature(cfg!(feature = "kitty"), "kitty")?;
        }
        _ => {}
    }
    let cli_args = args.to_cli_args();

    #[cfg(feature = "umbriel")]
    match args.command {
        Some(CliSubcommand::Place(command)) => return placement::place(command).await,
        Some(CliSubcommand::Oracle(command)) => return placement::serve(command).await,
        Some(CliSubcommand::Rows(command)) => return rows::run(command).await,
        _ => {}
    }

    // Handle subcommands
    #[cfg(feature = "kitty")]
    if let Some(CliSubcommand::ConfSize(cmd)) = args.command {
        handle_conf_size_command(cmd)?;
        return Ok(());
    }

    if let Some(CliSubcommand::GenerateSystemd(command)) = args.command {
        generate_systemd_service(command)?;
        return Ok(());
    }

    #[cfg(feature = "kitty")]
    if let Some(CliSubcommand::Cleanup) = args.command {
        let config = Config::load(None, None).unwrap_or_default();
        let registry = KittyRegistry::new(config.to_registry_config());
        registry.cleanup_dead_connections().await;
        eprintln!("Cleanup complete");
        return Ok(());
    }

    #[cfg(feature = "niri")]
    if let Some(CliSubcommand::Export(export_cmd)) = args.command {
        run_export(export_cmd)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        return Ok(());
    }

    let top_zoom_ignore_floating = args.resolved_zoom_ignore_floating();
    let top_zoom_ignore_workspace_switch = args.resolved_zoom_ignore_workspace_switch();

    if let Some(CliSubcommand::Zoomer {
        backend,
        app_id: zoomer_app_id,
        verbose_count,
        zoom_absolute,
        zoom_additive,
        zoom_multiplicative,
        zoom_step_size,
        zoom_focus_sizing,
        zoom_ignore_floating,
        zoom_no_ignore_floating,
        zoom_ignore_workspace_switch,
        zoom_no_ignore_workspace_switch,
    }) = args.command
    {
        let zoom_args = CliZoomArgs {
            focus_sizing: zoom_focus_sizing.or(args.zoom_focus_sizing),
            ignore_floating: resolve_bool_flag(zoom_ignore_floating, zoom_no_ignore_floating)
                .or(top_zoom_ignore_floating),
            ignore_workspace_switch: resolve_bool_flag(
                zoom_ignore_workspace_switch,
                zoom_no_ignore_workspace_switch,
            )
            .or(top_zoom_ignore_workspace_switch),
            absolute: zoom_absolute,
            additive: zoom_additive,
            multiplicative: zoom_multiplicative,
            step_size: zoom_step_size,
        };
        let config = Config::load(Some(&cli_args), Some(&zoom_args)).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string())
        })?;
        let verbosity = Verbosity::from_count(args.verbose_count + verbose_count);
        run_zoomer(backend, zoomer_app_id, verbosity, config)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        return Ok(());
    }

    #[cfg(feature = "kitty")]
    if let Some(CliSubcommand::Font(font_cmd)) = args.command {
        handle_font_command(font_cmd)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        return Ok(());
    }

    if let Some(CliSubcommand::Longcat(command)) = args.command {
        run_longcat(command).await?;
        return Ok(());
    }

    // Load config from file, env, and CLI args
    let zoom_args = args.to_zoom_args();
    let config = Config::load(Some(&cli_args), Some(&zoom_args)).unwrap_or_else(|e| {
        eprintln!("Config error: {}, using defaults", e);
        Config::default()
    });

    let app_id = config.app_id.clone();
    let verbosity = config.verbosity;

    #[cfg(all(feature = "niri", feature = "kitty"))]
    if verbosity.log_window_events() {
        eprintln!("Starting event stream for window focus changes...");
        eprintln!("Tracking app_id: {}", app_id);
    }

    run_zoomer(Backend::Niri, app_id, verbosity, config)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok(())
}

#[cfg(not(all(any(feature = "niri", feature = "umbriel"), feature = "kitty")))]
async fn run_zoomer(backend: Backend, _: String, _: Verbosity, _: Config) -> std::io::Result<()> {
    backend.require()?;
    require_feature(cfg!(feature = "kitty"), "kitty")
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn zoomer_preserves_niri_default_and_explicit_umbriel_zoom_options() {
        let default = Args::try_parse_from(["zk", "zoomer"]).unwrap();
        assert!(matches!(
            default.command,
            Some(CliSubcommand::Zoomer {
                backend: Backend::Niri,
                zoom_focus_sizing: None,
                ..
            })
        ));
        let explicit = Args::try_parse_from([
            "zk",
            "zoomer",
            "--backend",
            "umbriel",
            "--zoom-additive",
            "3",
            "--zoom-step-size",
            "3",
            "--zoom-focus-sizing",
            "sticky-columns",
        ])
        .unwrap();
        assert!(matches!(
            explicit.command,
            Some(CliSubcommand::Zoomer {
                backend: Backend::Umbriel,
                zoom_additive: Some(3.0),
                zoom_step_size: Some(3.0),
                zoom_focus_sizing: Some(FocusSizing::StickyColumns),
                ..
            })
        ));
        let alias =
            Args::try_parse_from(["zk", "zoomer", "--focus-sizing", "sticky-columns"]).unwrap();
        assert!(matches!(
            alias.command,
            Some(CliSubcommand::Zoomer {
                zoom_focus_sizing: Some(FocusSizing::StickyColumns),
                ..
            })
        ));
        let top_level =
            Args::try_parse_from(["zk", "--zoom-focus-sizing", "sticky-columns"]).unwrap();
        assert_eq!(
            top_level.zoom_focus_sizing,
            Some(FocusSizing::StickyColumns)
        );
        assert!(Args::try_parse_from(["zk", "zoomer", "--zoom-focus-sizing", "nope"]).is_err());
    }

    #[test]
    fn clap_definition_passes_debug_assert_and_parses_trigger_guard_flags() {
        use clap::CommandFactory;
        Args::command().debug_assert();

        // Top-level flag MUST NOT swallow the `zoomer` subcommand name.
        let top_with_sub = Args::try_parse_from([
            "zk",
            "--zoom-ignore-floating",
            "--zoom-ignore-workspace-switch",
            "zoomer",
        ])
        .unwrap();
        assert_eq!(top_with_sub.resolved_zoom_ignore_floating(), Some(true));
        assert_eq!(
            top_with_sub.resolved_zoom_ignore_workspace_switch(),
            Some(true)
        );
        assert!(matches!(
            top_with_sub.command,
            Some(CliSubcommand::Zoomer {
                zoom_ignore_floating: None,
                zoom_no_ignore_floating: false,
                zoom_ignore_workspace_switch: None,
                zoom_no_ignore_workspace_switch: false,
                ..
            })
        ));

        // Subcommand aliases and negated forms override top-level and each other.
        let aliases = Args::try_parse_from([
            "zk",
            "zoomer",
            "--ignore-floating=false",
            "--ignore-workspace-switch",
        ])
        .unwrap();
        let Some(CliSubcommand::Zoomer {
            zoom_ignore_floating,
            zoom_no_ignore_floating,
            zoom_ignore_workspace_switch,
            zoom_no_ignore_workspace_switch,
            ..
        }) = aliases.command
        else {
            panic!("expected zoomer subcommand");
        };
        assert_eq!(
            resolve_bool_flag(zoom_ignore_floating, zoom_no_ignore_floating),
            Some(false)
        );
        assert_eq!(
            resolve_bool_flag(
                zoom_ignore_workspace_switch,
                zoom_no_ignore_workspace_switch
            ),
            Some(true)
        );

        let negated = Args::try_parse_from([
            "zk",
            "zoomer",
            "--ignore-floating",
            "--no-ignore-floating",
            "--zoom-ignore-workspace-switch=true",
            "--no-ignore-workspace-switch",
        ])
        .unwrap();
        let Some(CliSubcommand::Zoomer {
            zoom_ignore_floating,
            zoom_no_ignore_floating,
            zoom_ignore_workspace_switch,
            zoom_no_ignore_workspace_switch,
            ..
        }) = negated.command
        else {
            panic!("expected zoomer subcommand");
        };
        assert_eq!(
            resolve_bool_flag(zoom_ignore_floating, zoom_no_ignore_floating),
            Some(false)
        );
        assert_eq!(
            resolve_bool_flag(
                zoom_ignore_workspace_switch,
                zoom_no_ignore_workspace_switch
            ),
            Some(false)
        );

        // Positional trace in `zk longcat diff` MUST NOT be swallowed.
        let diff = Args::try_parse_from([
            "zk",
            "longcat",
            "diff",
            "--ignore-floating",
            "--ignore-workspace-switch",
            "trace.jsonl",
        ])
        .unwrap();
        let Some(CliSubcommand::Longcat(longcat)) = diff.command else {
            panic!("expected longcat subcommand");
        };
        let Some(commands::longcat::LongcatSubcommand::Diff(diff_args)) = longcat.subcommand else {
            panic!("expected longcat diff subcommand");
        };
        assert_eq!(diff_args.trace, std::path::PathBuf::from("trace.jsonl"));
        assert_eq!(diff_args.resolved_ignore_floating(), Some(true));
        assert_eq!(diff_args.resolved_ignore_workspace_switch(), Some(true));

        // Invalid bool value is rejected.
        assert!(Args::try_parse_from(["zk", "zoomer", "--ignore-floating=bogus"]).is_err());
        assert!(Args::try_parse_from(["zk", "longcat", "--ignore-floating=bogus"]).is_err());
    }
}
