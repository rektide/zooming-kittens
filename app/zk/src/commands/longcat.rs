use crate::config::{Config, FocusSizing, LongcatConfig};
use clap::{Args, Subcommand, ValueEnum};
use std::{io, path::PathBuf};

#[derive(Debug, Clone, Subcommand)]
pub enum LongcatSubcommand {
    /// Replay a recorded JSONL trace through both legacy and Winstate M3 stock readers and compare decisions.
    Diff(LongcatDiffArgs),
}

#[derive(Debug, Clone, Args)]
pub struct LongcatDiffArgs {
    /// Path to JSONL trace file, or `-` to read from stdin.
    pub trace: PathBuf,
    /// Stock Umbriel sizing policy (default from config: sticky-columns).
    #[arg(long, value_enum)]
    pub focus_sizing: Option<FocusSizing>,
    /// Pause automatic sizing while a floating or scratchpad window is focused (default from config: true).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "no_ignore_floating"
    )]
    pub ignore_floating: Option<bool>,
    /// Disable the floating-window sizing guard.
    #[arg(
        long = "no-ignore-floating",
        action = clap::ArgAction::SetTrue,
        overrides_with = "ignore_floating"
    )]
    pub no_ignore_floating: bool,
    /// Hold sizing across workspace switches until focus moves within the destination workspace (default from config: false).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "no_ignore_workspace_switch"
    )]
    pub ignore_workspace_switch: Option<bool>,
    /// Disable the workspace-switch sizing guard.
    #[arg(
        long = "no-ignore-workspace-switch",
        action = clap::ArgAction::SetTrue,
        overrides_with = "ignore_workspace_switch"
    )]
    pub no_ignore_workspace_switch: bool,
    /// Minimum height for any window in pixels.
    #[arg(long)]
    pub minimum_height: Option<i32>,
    /// Minimum width for horizontal secondary sizing in pixels.
    #[arg(long)]
    pub minimum_width: Option<i32>,
    /// Relative active weight; normalized against the other weight.
    #[arg(long)]
    pub active_height_proportion: Option<f64>,
    /// Relative other weight; normalized against the active weight.
    #[arg(long)]
    pub other_height_proportion: Option<f64>,
    /// Quiet interval before stock acquisition or resize guidance.
    #[arg(long)]
    pub resize_debounce_ms: Option<u64>,
    /// Deadline for execution and observed convergence, independent of resize debounce.
    #[arg(long, default_value = "1500", value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub convergence_timeout_ms: u64,
    /// Observe and compare decisions without compiling edge intents.
    #[arg(long)]
    pub dry_run: bool,
    /// Immediately deliver simulated `Handled` receipts for compiled edges when traces omit explicit `command_receipt` steps.
    #[arg(long)]
    pub simulate_handled: bool,
    /// Stop replaying at the first mismatch.
    #[arg(long)]
    pub fail_fast: bool,
    /// Print per-step JSONL records in addition to the compact summary JSON.
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Backend {
    Niri,
    Umbriel,
}

impl Backend {
    pub fn require(self) -> io::Result<()> {
        match self {
            Self::Niri => crate::require_feature(cfg!(feature = "niri"), "niri"),
            Self::Umbriel => crate::require_feature(cfg!(feature = "umbriel"), "umbriel"),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum UmbrielControl {
    /// Stock snapshots and verified, qualified internal-edge feedback.
    #[default]
    Stock,
    /// Explicit bespoke layout-state/layout-allocate conditional control.
    Conditional,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum ShadowDiffMode {
    /// Live passive capture parity comparison (single socket, single writer, zero shadow commands).
    Observe,
}

#[derive(Debug, Clone, Args)]
#[command(args_conflicts_with_subcommands = false)]
pub struct LongcatCommand {
    #[command(subcommand)]
    pub subcommand: Option<LongcatSubcommand>,
    #[arg(long, value_enum, default_value = "niri")]
    pub backend: Backend,
    #[arg(long, value_enum, default_value = "stock")]
    pub umbriel_control: UmbrielControl,
    /// Observe and preview decisions without sending native commands.
    #[arg(long)]
    pub dry_run: bool,
    /// Native Unix socket; otherwise use the backend's environment discovery.
    #[arg(long)]
    pub socket: Option<PathBuf>,
    /// Stop after this many ready capture/decision records (startup waits do not count).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub limit: Option<u64>,
    /// Relative active weight; normalized against the other weight.
    #[arg(long)]
    pub active_height_proportion: Option<f64>,
    #[arg(long)]
    pub other_height_proportion: Option<f64>,
    #[arg(long)]
    pub minimum_height: Option<i32>,
    #[arg(long)]
    pub minimum_width: Option<i32>,
    /// Stock Umbriel sizing policy (default: sticky-columns).
    #[arg(long, value_enum)]
    pub focus_sizing: Option<FocusSizing>,
    /// Pause automatic sizing while a floating or scratchpad window is focused (default: true).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "no_ignore_floating"
    )]
    pub ignore_floating: Option<bool>,
    /// Disable the floating-window sizing guard.
    #[arg(
        long = "no-ignore-floating",
        action = clap::ArgAction::SetTrue,
        overrides_with = "ignore_floating"
    )]
    pub no_ignore_floating: bool,
    /// Hold sizing across workspace switches until focus moves within the destination workspace (default: false).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        overrides_with = "no_ignore_workspace_switch"
    )]
    pub ignore_workspace_switch: Option<bool>,
    /// Disable the workspace-switch sizing guard.
    #[arg(
        long = "no-ignore-workspace-switch",
        action = clap::ArgAction::SetTrue,
        overrides_with = "ignore_workspace_switch"
    )]
    pub no_ignore_workspace_switch: bool,
    /// Quiet interval before stock acquisition or resize guidance.
    #[arg(long)]
    pub resize_debounce_ms: Option<u64>,
    /// Deadline for execution and observed convergence, independent of resize debounce.
    #[arg(long, default_value = "1500", value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub convergence_timeout_ms: u64,
    /// Conditional restoration and command-evidence drain budget at shutdown.
    #[arg(long, default_value = "2500", value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub shutdown_timeout_ms: u64,
    /// Opt-in live passive shadow comparator on stock Umbriel (`observe` only).
    #[arg(long, value_enum)]
    pub shadow_diff: Option<ShadowDiffMode>,
    /// File path for shadow JSONL output (`longcat-shadow-mismatch`, `longcat-shadow-status`, `longcat-shadow-summary`; defaults to stderr when `--shadow-diff` is set).
    #[arg(long)]
    pub shadow_log: Option<PathBuf>,
    /// Explicit opt-in bounded non-blocking wire trace recorder (JSONL replayable via `zk longcat diff`).
    #[arg(long)]
    pub record_trace: Option<PathBuf>,
    /// Suppress diagnostic output (errors are still returned).
    #[arg(short, long)]
    pub quiet: bool,
    #[arg(short, long = "verbose", action = clap::ArgAction::Count)]
    pub verbose_count: u8,
}

fn resolve_bool_flag(flag: Option<bool>, negated: bool) -> Option<bool> {
    if negated { Some(false) } else { flag }
}

impl LongcatDiffArgs {
    pub fn resolved_ignore_floating(&self) -> Option<bool> {
        resolve_bool_flag(self.ignore_floating, self.no_ignore_floating)
    }

    pub fn resolved_ignore_workspace_switch(&self) -> Option<bool> {
        resolve_bool_flag(
            self.ignore_workspace_switch,
            self.no_ignore_workspace_switch,
        )
    }
}

impl LongcatCommand {
    pub fn resolved_ignore_floating(&self) -> Option<bool> {
        resolve_bool_flag(self.ignore_floating, self.no_ignore_floating)
    }

    pub fn resolved_ignore_workspace_switch(&self) -> Option<bool> {
        resolve_bool_flag(
            self.ignore_workspace_switch,
            self.no_ignore_workspace_switch,
        )
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.shadow_log.is_some() && self.shadow_diff.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--shadow-log requires --shadow-diff",
            ));
        }
        if self.shadow_diff.is_some() || self.record_trace.is_some() {
            if self.backend == Backend::Niri {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--shadow-diff and --record-trace are only supported on stock Umbriel backends (not --backend niri)",
                ));
            }
            if self.umbriel_control == UmbrielControl::Conditional {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--shadow-diff and --record-trace are not supported with --umbriel-control conditional",
                ));
            }
        }
        Ok(())
    }

    pub fn compose(&self, config: LongcatConfig) -> io::Result<LongcatConfig> {
        compose_longcat_config(
            config,
            self.focus_sizing,
            self.resolved_ignore_floating(),
            self.resolved_ignore_workspace_switch(),
            self.active_height_proportion,
            self.other_height_proportion,
            self.minimum_height,
            self.minimum_width,
            self.resize_debounce_ms,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn compose_longcat_config(
    mut config: LongcatConfig,
    focus_sizing: Option<FocusSizing>,
    ignore_floating: Option<bool>,
    ignore_workspace_switch: Option<bool>,
    active_height_proportion: Option<f64>,
    other_height_proportion: Option<f64>,
    minimum_height: Option<i32>,
    minimum_width: Option<i32>,
    resize_debounce_ms: Option<u64>,
) -> io::Result<LongcatConfig> {
    if let Some(value) = focus_sizing {
        config.focus_sizing = value;
    }
    if let Some(value) = ignore_floating {
        config.ignore_floating = value;
    }
    if let Some(value) = ignore_workspace_switch {
        config.ignore_workspace_switch = value;
    }
    if let Some(value) = active_height_proportion {
        config.active_height_proportion = value;
    }
    if let Some(value) = other_height_proportion {
        config.other_height_proportion = value;
    }
    if let Some(value) = minimum_height {
        config.minimum_height = value;
    }
    if let Some(value) = minimum_width {
        config.minimum_width = value;
    }
    if let Some(value) = resize_debounce_ms {
        config.resize_debounce_ms = value;
    }
    let a = config.active_height_proportion;
    let b = config.other_height_proportion;
    if !a.is_finite()
        || !b.is_finite()
        || a <= 0.0
        || b <= 0.0
        || !(a + b).is_finite()
        || config.minimum_height <= 0
        || config.minimum_width <= 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Longcat weights must be positive finite values with a finite sum; minimum-height must be positive; minimum-width must be positive",
        ));
    }
    let share = a / (a + b);
    if share <= 0.0 || share >= 1.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "normalized active share is not representable strictly between zero and one",
        ));
    }
    Ok(config)
}

pub async fn run_longcat(command: LongcatCommand) -> io::Result<()> {
    if let Some(LongcatSubcommand::Diff(ref diff_args)) = command.subcommand {
        crate::require_feature(cfg!(feature = "umbriel"), "umbriel")?;
        let loaded = Config::load(None, None)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        let config = compose_longcat_config(
            loaded.longcat,
            diff_args.focus_sizing.or(command.focus_sizing),
            diff_args
                .resolved_ignore_floating()
                .or(command.resolved_ignore_floating()),
            diff_args
                .resolved_ignore_workspace_switch()
                .or(command.resolved_ignore_workspace_switch()),
            diff_args
                .active_height_proportion
                .or(command.active_height_proportion),
            diff_args
                .other_height_proportion
                .or(command.other_height_proportion),
            diff_args.minimum_height.or(command.minimum_height),
            diff_args.minimum_width.or(command.minimum_width),
            diff_args.resize_debounce_ms.or(command.resize_debounce_ms),
        )?;
        #[cfg(feature = "umbriel")]
        {
            let options = crate::runner::diff::DiffOptions {
                config,
                convergence_timeout_ms: diff_args.convergence_timeout_ms,
                dry_run: diff_args.dry_run || command.dry_run,
                simulate_handled: diff_args.simulate_handled,
                fail_fast: diff_args.fail_fast,
                verbose: diff_args.verbose || command.verbose_count > 0,
            };
            return crate::runner::diff::run_cli(&diff_args.trace, options);
        }
        #[cfg(not(feature = "umbriel"))]
        {
            let _ = config;
            unreachable!("umbriel feature required above");
        }
    }
    command.backend.require()?;
    command.validate()?;
    // No global CLI defaults are merged: Longcat overrides only explicitly supplied values.
    let loaded = Config::load(None, None)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let config = command.compose(loaded.longcat)?;
    #[cfg(any(feature = "niri", feature = "umbriel"))]
    {
        crate::runner::run(command, config).await
    }
    #[cfg(not(any(feature = "niri", feature = "umbriel")))]
    {
        let _ = config;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Longcat requires feature `niri` or `umbriel`",
        ))
    }
}
