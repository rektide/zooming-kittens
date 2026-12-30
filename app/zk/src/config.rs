use figment2::{
    Figment,
    providers::{Env, Format, Toml},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[cfg(feature = "kitty")]
use std::time::Duration;
#[cfg(feature = "kitty")]
pub use zk_kitty::RegistryConfig;
#[cfg(all(feature = "kitty", any(test, feature = "niri", feature = "umbriel")))]
pub use zk_zoomer::ZoomType;
#[cfg(feature = "kitty")]
pub use zk_zoomer::{ZoomConfig, ZoomFocusSizing};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Verbosity {
    #[default]
    Quiet = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl Verbosity {
    pub fn from_count(count: u8) -> Self {
        match count {
            0 => Self::Quiet,
            1 => Self::Error,
            2 => Self::Warn,
            3 => Self::Info,
            4 => Self::Debug,
            5 => Self::Trace,
            _ => Self::Trace,
        }
    }

    #[cfg(all(any(feature = "niri", feature = "umbriel"), feature = "kitty"))]
    pub fn log_window_events(&self) -> bool {
        *self >= Self::Debug
    }
}

/// CLI arguments subset that can override config
#[derive(Debug, Clone)]
pub struct CliArgs {
    pub app_id: String,
    pub verbosity: Verbosity,
    pub socket_timeout: u64,
    pub max_retries: u32,
    pub max_connections: usize,
    pub idle_timeout: u64,
    pub reap_interval: u64,
}

fn default_app_id() -> String {
    String::from("kitty")
}

fn default_verbose() -> bool {
    false
}

fn default_socket_timeout() -> u64 {
    5
}

fn default_max_retries() -> u32 {
    3
}

fn default_max_connections() -> usize {
    30
}

fn default_idle_timeout() -> u64 {
    1800 // 30 minutes
}

fn default_reap_interval() -> u64 {
    300 // 5 minutes
}

pub use crate::trigger::FocusSizing;
#[cfg(any(
    feature = "umbriel",
    all(feature = "kitty", any(test, feature = "niri"))
))]
use crate::trigger::TriggerPolicy;

#[cfg(feature = "kitty")]
impl From<FocusSizing> for ZoomFocusSizing {
    fn from(value: FocusSizing) -> Self {
        match value {
            FocusSizing::StickyColumns => Self::StickyColumns,
            FocusSizing::FollowFocus => Self::FollowFocus,
        }
    }
}

#[cfg(feature = "kitty")]
impl From<ZoomFocusSizing> for FocusSizing {
    fn from(value: ZoomFocusSizing) -> Self {
        match value {
            ZoomFocusSizing::StickyColumns => Self::StickyColumns,
            ZoomFocusSizing::FollowFocus => Self::FollowFocus,
        }
    }
}

/// Longcat configuration for managing window sizes in columns.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LongcatConfig {
    /// Focus-triggered sizing policy for stock Umbriel.
    pub focus_sizing: FocusSizing,

    /// Pause automatic sizing while a floating or scratchpad window is focused (default: true).
    #[serde(default = "default_true")]
    pub ignore_floating: bool,

    /// Hold sizing across workspace switches until focus moves within the destination workspace (default: true).
    #[serde(default = "default_true")]
    pub ignore_workspace_switch: bool,

    /// Height proportion for active window (default: 0.5)
    #[serde(default = "default_active_height_proportion")]
    pub active_height_proportion: f64,

    /// Height proportion for other windows in the column (default: 0.5)
    #[serde(default = "default_other_height_proportion")]
    pub other_height_proportion: f64,

    /// Minimum height for any window in pixels (default: 60)
    #[serde(default = "default_minimum_height")]
    pub minimum_height: i32,

    /// Minimum width for horizontal secondary sizing (default: 60).
    pub minimum_width: i32,

    /// Debounce time in ms before detecting manual resize (default: 500)
    #[serde(default = "default_resize_debounce_ms")]
    pub resize_debounce_ms: u64,
}

impl Default for LongcatConfig {
    fn default() -> Self {
        Self {
            focus_sizing: FocusSizing::default(),
            ignore_floating: default_true(),
            ignore_workspace_switch: default_true(),
            active_height_proportion: default_active_height_proportion(),
            other_height_proportion: default_other_height_proportion(),
            minimum_height: default_minimum_height(),
            minimum_width: default_minimum_height(),
            resize_debounce_ms: default_resize_debounce_ms(),
        }
    }
}

#[cfg(any(feature = "umbriel", all(test, feature = "kitty")))]
impl LongcatConfig {
    pub fn trigger_policy(&self) -> TriggerPolicy {
        TriggerPolicy {
            focus_sizing: self.focus_sizing,
            ignore_floating: self.ignore_floating,
            ignore_workspace_switch: self.ignore_workspace_switch,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_active_height_proportion() -> f64 {
    0.7
}

fn default_other_height_proportion() -> f64 {
    0.3
}

fn default_minimum_height() -> i32 {
    60
}

fn default_resize_debounce_ms() -> u64 {
    500
}

/// CLI arguments subset for zoom configuration
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(feature = "kitty"), allow(dead_code))]
pub struct CliZoomArgs {
    pub focus_sizing: Option<FocusSizing>,
    pub ignore_floating: Option<bool>,
    pub ignore_workspace_switch: Option<bool>,
    pub absolute: Option<f64>,
    pub absolute_unselected: Option<f64>,
    pub additive: Option<f64>,
    pub additive_unselected: Option<f64>,
    pub multiplicative: Option<f64>,
    pub multiplicative_unselected: Option<f64>,
    pub step_size: Option<f64>,
}

#[cfg(feature = "kitty")]
pub(crate) fn apply_cli_zoom_args(
    target: &mut ZoomConfig,
    cli: &CliZoomArgs,
) -> Result<(), String> {
    let has_absolute = cli.absolute.is_some() || cli.absolute_unselected.is_some();
    let has_additive = cli.additive.is_some() || cli.additive_unselected.is_some();
    let has_multiplicative =
        cli.multiplicative.is_some() || cli.multiplicative_unselected.is_some();

    let mut cli_modes = Vec::new();
    if has_absolute {
        cli_modes.push("absolute");
    }
    if has_additive {
        cli_modes.push("additive");
    }
    if has_multiplicative {
        cli_modes.push("multiplicative");
    }
    if cli_modes.len() > 1 {
        return Err(format!(
            "Multiple zoom types specified on CLI: {}. Only one zoom type may be set.",
            cli_modes.join(", ")
        ));
    }

    if let Some(focus_sizing) = cli.focus_sizing {
        target.focus_sizing = focus_sizing.into();
    }
    if let Some(ignore_floating) = cli.ignore_floating {
        target.ignore_floating = ignore_floating;
    }
    if let Some(ignore_workspace_switch) = cli.ignore_workspace_switch {
        target.ignore_workspace_switch = ignore_workspace_switch;
    }
    if has_absolute {
        target.additive = None;
        target.additive_unselected = None;
        target.multiplicative = None;
        target.multiplicative_unselected = None;
        if let Some(v) = cli.absolute {
            target.absolute = Some(v);
        }
        if let Some(v) = cli.absolute_unselected {
            target.absolute_unselected = Some(v);
        }
    } else if has_additive {
        target.absolute = None;
        target.absolute_unselected = None;
        target.multiplicative = None;
        target.multiplicative_unselected = None;
        if let Some(v) = cli.additive {
            target.additive = Some(v);
        }
        if let Some(v) = cli.additive_unselected {
            target.additive_unselected = Some(v);
        }
    } else if has_multiplicative {
        target.absolute = None;
        target.absolute_unselected = None;
        target.additive = None;
        target.additive_unselected = None;
        if let Some(v) = cli.multiplicative {
            target.multiplicative = Some(v);
        }
        if let Some(v) = cli.multiplicative_unselected {
            target.multiplicative_unselected = Some(v);
        }
    }
    if let Some(step_size) = cli.step_size {
        target.step_size = step_size;
    }

    target.validate()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Application ID to track (e.g., "kitty")
    #[serde(default = "default_app_id")]
    pub app_id: String,

    /// Enable verbose logging
    #[serde(default = "default_verbose")]
    pub verbose: bool,

    /// Verbosity level (0-5, higher = more verbose)
    #[serde(skip)]
    pub verbosity: Verbosity,

    /// Socket timeout in seconds
    #[serde(default = "default_socket_timeout")]
    pub socket_timeout_secs: u64,

    /// Maximum connection retry attempts
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,

    /// Maximum number of concurrent connections
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,

    /// Idle timeout for connections in seconds
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,

    /// Interval between reaping idle connections in seconds
    #[serde(default = "default_reap_interval")]
    pub reap_interval_secs: u64,

    /// Zoom configuration
    #[cfg(feature = "kitty")]
    pub zoom: ZoomConfig,

    /// Longcat configuration for window height management
    pub longcat: LongcatConfig,

    #[cfg(feature = "umbriel")]
    pub place: crate::placement::PlaceConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app_id: default_app_id(),
            verbose: default_verbose(),
            verbosity: Verbosity::Info,
            socket_timeout_secs: default_socket_timeout(),
            max_retries: default_max_retries(),
            max_connections: default_max_connections(),
            idle_timeout_secs: default_idle_timeout(),
            reap_interval_secs: default_reap_interval(),
            #[cfg(feature = "kitty")]
            zoom: ZoomConfig::default(),
            longcat: LongcatConfig::default(),
            #[cfg(feature = "umbriel")]
            place: Default::default(),
        }
    }
}

impl Config {
    /// Load configuration from multiple sources in order:
    /// 1. Default values
    /// 2. Config file at $XDG_CONFIG_HOME/kitty-focus-tracker/config.toml
    /// 3. Environment variables (ZK_* prefix)
    /// 4. CLI args (if provided)
    pub fn load(
        args: Option<&CliArgs>,
        zoom_args: Option<&CliZoomArgs>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut figment = Figment::new();

        // Add config file if it exists
        if let Some(config_path) = Self::config_path()
            && config_path.exists()
            && let Some(path_str) = config_path.to_str()
        {
            figment = figment.merge(Toml::file(path_str));
        }

        // Add environment variables with ZK_ prefix
        figment = figment.merge(Env::prefixed("ZK_").split("__"));

        // Add CLI args if provided
        if let Some(args) = args {
            if !args.app_id.is_empty() {
                figment = figment.merge(("app_id", &args.app_id));
            }
            if args.verbosity != Verbosity::default() {
                figment = figment.merge(("verbose", true));
            }
            figment = figment.merge(("socket_timeout_secs", args.socket_timeout));
            figment = figment.merge(("max_retries", args.max_retries));
            figment = figment.merge(("max_connections", args.max_connections));
            figment = figment.merge(("idle_timeout_secs", args.idle_timeout));
            figment = figment.merge(("reap_interval_secs", args.reap_interval));
        }

        // Extract base config
        let mut config: Config = figment.extract()?;
        if let Some(args) = args {
            config.verbosity = args.verbosity;
        }
        #[cfg(not(feature = "kitty"))]
        let _ = zoom_args;

        // Validate zoom config from file and environment
        #[cfg(feature = "kitty")]
        config
            .zoom
            .validate()
            .map_err(|e| format!("Invalid zoom configuration: {}", e))?;

        // Apply CLI zoom args if provided (overrides config file and environment)
        #[cfg(feature = "kitty")]
        if let Some(zoom) = zoom_args {
            apply_cli_zoom_args(&mut config.zoom, zoom)
                .map_err(|e| format!("Invalid zoom configuration: {}", e))?;
        }

        Ok(config)
    }

    /// Get path to config file
    fn config_path() -> Option<PathBuf> {
        dirs::config_dir().map(|dir| dir.join("kitty-focus-tracker").join("config.toml"))
    }

    /// Convert to RegistryConfig for KittyRegistry
    #[cfg(feature = "kitty")]
    pub fn to_registry_config(&self) -> RegistryConfig {
        RegistryConfig {
            socket_timeout: Duration::from_secs(self.socket_timeout_secs),
            max_retries: self.max_retries,
            max_connections: self.max_connections,
            idle_timeout: Duration::from_secs(self.idle_timeout_secs),
            reap_interval: Duration::from_secs(self.reap_interval_secs),
            verbose: self.verbose || self.verbosity >= Verbosity::Debug,
        }
    }

    /// Build the shared [`TriggerPolicy`] for Zoomer from `[zoom]` settings.
    #[cfg(all(feature = "kitty", any(test, feature = "niri", feature = "umbriel")))]
    pub fn zoom_trigger_policy(&self) -> TriggerPolicy {
        TriggerPolicy {
            focus_sizing: self.zoom.focus_sizing.into(),
            ignore_floating: self.zoom.ignore_floating,
            ignore_workspace_switch: self.zoom.ignore_workspace_switch,
        }
    }
}

#[cfg(all(test, feature = "kitty"))]
mod tests {
    use super::*;

    #[test]
    fn test_zoom_config_validate_single_type() {
        let config = ZoomConfig {
            additive: Some(6.0),
            ..ZoomConfig::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(config.active_type(), Some(ZoomType::Additive));
        assert_eq!(config.value(), Some(6.0));
    }

    #[test]
    fn test_zoom_config_validate_multiple_types_error() {
        let config = ZoomConfig {
            additive: Some(6.0),
            multiplicative: Some(1.5),
            ..ZoomConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_zoom_config_validate_absolute() {
        let config = ZoomConfig {
            absolute: Some(18.0),
            ..ZoomConfig::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(config.active_type(), Some(ZoomType::Absolute));
        assert_eq!(config.value(), Some(18.0));
    }

    #[test]
    fn test_zoom_config_validate_multiplicative() {
        let config = ZoomConfig {
            multiplicative: Some(1.5),
            ..ZoomConfig::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(config.active_type(), Some(ZoomType::Multiplicative));
        assert_eq!(config.value(), Some(1.5));
    }

    #[test]
    fn test_zoom_config_no_type() {
        let config = ZoomConfig::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.active_type(), None);
        assert_eq!(config.value(), None);
        assert_eq!(config.focus_sizing, ZoomFocusSizing::FollowFocus);
    }

    #[test]
    fn zoom_and_longcat_focus_sizing_are_independently_configurable() {
        let default = Config::default();
        assert_eq!(default.longcat.focus_sizing, FocusSizing::StickyColumns);
        assert_eq!(default.zoom.focus_sizing, ZoomFocusSizing::FollowFocus);

        let figment = Figment::new()
            .merge(Toml::string(
                "[longcat]\nfocus_sizing = \"follow-focus\"\n[zoom]\nfocus_sizing = \"sticky-columns\"\nadditive = 3.0\n",
            ));
        let loaded: Config = figment.extract().unwrap();
        assert_eq!(loaded.longcat.focus_sizing, FocusSizing::FollowFocus);
        assert_eq!(loaded.zoom.focus_sizing, ZoomFocusSizing::StickyColumns);

        let opposite: Config = Figment::new()
            .merge(Toml::string(
                "[longcat]\nfocus_sizing = \"sticky-columns\"\n[zoom]\nfocus_sizing = \"follow-focus\"\n",
            ))
            .extract()
            .unwrap();
        assert_eq!(opposite.longcat.focus_sizing, FocusSizing::StickyColumns);
        assert_eq!(opposite.zoom.focus_sizing, ZoomFocusSizing::FollowFocus);
    }

    #[test]
    fn zoom_focus_sizing_cli_override_only_applies_when_explicit() {
        let mut config: Config = Figment::new()
            .merge(Toml::string(
                "[zoom]\nfocus_sizing = \"sticky-columns\"\nignore_floating = false\nignore_workspace_switch = false\n",
            ))
            .extract()
            .unwrap();
        let omitted = CliZoomArgs::default();
        apply_cli_zoom_args(&mut config.zoom, &omitted).unwrap();
        assert_eq!(config.zoom.focus_sizing, ZoomFocusSizing::StickyColumns);
        assert!(!config.zoom.ignore_floating);
        assert!(!config.zoom.ignore_workspace_switch);

        let explicit_true = CliZoomArgs {
            focus_sizing: Some(FocusSizing::FollowFocus),
            ignore_floating: Some(true),
            ignore_workspace_switch: Some(true),
            ..CliZoomArgs::default()
        };
        apply_cli_zoom_args(&mut config.zoom, &explicit_true).unwrap();
        assert_eq!(config.zoom.focus_sizing, ZoomFocusSizing::FollowFocus);
        assert!(config.zoom.ignore_floating);
        assert!(config.zoom.ignore_workspace_switch);

        let explicit_false = CliZoomArgs {
            ignore_floating: Some(false),
            ignore_workspace_switch: Some(false),
            ..CliZoomArgs::default()
        };
        apply_cli_zoom_args(&mut config.zoom, &explicit_false).unwrap();
        assert!(!config.zoom.ignore_floating);
        assert!(!config.zoom.ignore_workspace_switch);
    }

    #[test]
    fn trigger_policy_defaults_and_independent_filter_overrides() {
        let default = Config::default();
        assert_eq!(
            default.longcat.trigger_policy(),
            TriggerPolicy::longcat_default()
        );
        assert_eq!(
            default.zoom_trigger_policy(),
            TriggerPolicy::zoomer_default()
        );
        assert!(default.longcat.ignore_floating);
        assert!(default.longcat.ignore_workspace_switch);
        assert!(default.zoom.ignore_floating);
        assert!(default.zoom.ignore_workspace_switch);

        // Serde check: omitting ignore_floating / ignore_workspace_switch in TOML (or JSON)
        // MUST deserialize them as `true`, while explicit `false` deserializes as `false`.
        let partial_toml: Config = Figment::new()
            .merge(Toml::string(
                "[longcat]\nminimum_height = 80\n[zoom]\nadditive = 3.0\n",
            ))
            .extract()
            .unwrap();
        assert_eq!(
            partial_toml.longcat.trigger_policy(),
            TriggerPolicy::longcat_default()
        );
        assert_eq!(
            partial_toml.zoom_trigger_policy(),
            TriggerPolicy::zoomer_default()
        );
        let partial_zoom: ZoomConfig = Figment::new()
            .merge(Toml::string("additive = 3.0\n"))
            .extract()
            .unwrap();
        assert!(partial_zoom.ignore_floating);
        assert!(partial_zoom.ignore_workspace_switch);
        let opt_out_zoom: ZoomConfig = Figment::new()
            .merge(Toml::string(
                "ignore_floating = false\nignore_workspace_switch = false\n",
            ))
            .extract()
            .unwrap();
        assert!(!opt_out_zoom.ignore_floating);
        assert!(!opt_out_zoom.ignore_workspace_switch);

        #[cfg(any(feature = "niri", feature = "umbriel"))]
        {
            let partial_zoom_json: ZoomConfig =
                serde_json::from_str(r#"{"additive": 3.0}"#).unwrap();
            assert!(partial_zoom_json.ignore_floating);
            assert!(partial_zoom_json.ignore_workspace_switch);
            let opt_out_zoom_json: ZoomConfig = serde_json::from_str(
                r#"{"ignore_floating": false, "ignore_workspace_switch": false}"#,
            )
            .unwrap();
            assert!(!opt_out_zoom_json.ignore_floating);
            assert!(!opt_out_zoom_json.ignore_workspace_switch);
        }

        // Independent opt-outs via TOML.
        let loaded: Config = Figment::new()
            .merge(Toml::string(
                "[longcat]\nignore_floating = false\nignore_workspace_switch = true\n\
                 [zoom]\nignore_floating = true\nignore_workspace_switch = false\n",
            ))
            .extract()
            .unwrap();
        assert_eq!(
            loaded.longcat.trigger_policy(),
            TriggerPolicy {
                focus_sizing: FocusSizing::StickyColumns,
                ignore_floating: false,
                ignore_workspace_switch: true,
            }
        );
        assert_eq!(
            loaded.zoom_trigger_policy(),
            TriggerPolicy {
                focus_sizing: FocusSizing::FollowFocus,
                ignore_floating: true,
                ignore_workspace_switch: false,
            }
        );

        // Layered Figment2 overrides (matching Env split("__") keys) and CLI overrides opt out
        // independently without affecting omitted sibling fields.
        let mut layered: Config = Figment::new()
            .merge(Toml::string("[zoom]\nadditive = 3.0\n"))
            .merge(("longcat.ignore_floating", false))
            .merge(("longcat.ignore_workspace_switch", false))
            .merge(("zoom.ignore_workspace_switch", false))
            .extract()
            .unwrap();
        assert!(!layered.longcat.ignore_floating);
        assert!(!layered.longcat.ignore_workspace_switch);
        assert!(layered.zoom.ignore_floating);
        assert!(!layered.zoom.ignore_workspace_switch);

        apply_cli_zoom_args(
            &mut layered.zoom,
            &CliZoomArgs {
                ignore_floating: Some(false),
                ignore_workspace_switch: Some(true),
                ..CliZoomArgs::default()
            },
        )
        .unwrap();
        assert!(!layered.zoom.ignore_floating);
        assert!(layered.zoom.ignore_workspace_switch);
    }

    #[test]
    fn cli_zoom_overrides_preserve_same_mode_sibling_clear_other_modes_and_reject_mixing() {
        // Switching modes via CLI clears BOTH selected and unselected fields of other modes.
        let mut config: Config = Figment::new()
            .merge(Toml::string(
                "[zoom]\nadditive = 2.0\nadditive_unselected = -2.0\nstep_size = 2.5\n",
            ))
            .extract()
            .unwrap();
        apply_cli_zoom_args(
            &mut config.zoom,
            &CliZoomArgs {
                multiplicative_unselected: Some(0.8),
                ..CliZoomArgs::default()
            },
        )
        .unwrap();
        assert_eq!(config.zoom.additive, None);
        assert_eq!(config.zoom.additive_unselected, None);
        assert_eq!(config.zoom.multiplicative, None);
        assert_eq!(config.zoom.multiplicative_unselected, Some(0.8));
        assert_eq!(config.zoom.step_size, 2.5);

        // Overriding one side of the active mode preserves the sibling side from TOML/env.
        let mut same_mode: Config = Figment::new()
            .merge(Toml::string(
                "[zoom]\nadditive = 2.0\nadditive_unselected = -2.0\n",
            ))
            .extract()
            .unwrap();
        apply_cli_zoom_args(
            &mut same_mode.zoom,
            &CliZoomArgs {
                additive_unselected: Some(0.0),
                ..CliZoomArgs::default()
            },
        )
        .unwrap();
        assert_eq!(same_mode.zoom.additive, Some(2.0));
        assert_eq!(same_mode.zoom.additive_unselected, Some(0.0));
        assert!(!same_mode.zoom.has_non_neutral_unselected());

        // Mixing modes on the CLI itself is rejected instead of silently overwriting.
        let mut mixed = ZoomConfig::default();
        let err = apply_cli_zoom_args(
            &mut mixed,
            &CliZoomArgs {
                additive: Some(2.0),
                multiplicative_unselected: Some(0.8),
                ..CliZoomArgs::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("Multiple zoom types"), "{err}");

        let err2 = apply_cli_zoom_args(
            &mut ZoomConfig::default(),
            &CliZoomArgs {
                absolute_unselected: Some(10.0),
                additive_unselected: Some(-2.0),
                ..CliZoomArgs::default()
            },
        )
        .unwrap_err();
        assert!(err2.contains("Multiple zoom types"), "{err2}");
    }
}
