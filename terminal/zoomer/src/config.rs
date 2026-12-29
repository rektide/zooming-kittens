use serde::{Deserialize, Serialize};

use crate::plan::{FACTOR_EPSILON, LINEAR_EPSILON};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomType {
    Absolute,
    Additive,
    Multiplicative,
}

/// Focus-triggered policy for terminal font adjustments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZoomFocusSizing {
    /// Adjust font size whenever focus moves to or from a matching window.
    #[default]
    FollowFocus,
    /// Only adjust font size when focus moves between rows in the same column,
    /// leaving each column's achieved font sizes intact across column switches,
    /// workspace changes, and floating or unfocused windows.
    StickyColumns,
}

impl ZoomFocusSizing {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FollowFocus => "follow-focus",
            Self::StickyColumns => "sticky-columns",
        }
    }
}

/// Plain policy values. Loading files, environment and CLI overrides belongs to
/// the application, not this library.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoomConfig {
    pub focus_sizing: ZoomFocusSizing,
    pub ignore_floating: bool,
    pub ignore_workspace_switch: bool,
    pub absolute: Option<f64>,
    pub absolute_unselected: Option<f64>,
    pub additive: Option<f64>,
    pub additive_unselected: Option<f64>,
    pub multiplicative: Option<f64>,
    pub multiplicative_unselected: Option<f64>,
    pub step_size: f64,
}

impl Default for ZoomConfig {
    fn default() -> Self {
        Self {
            focus_sizing: ZoomFocusSizing::default(),
            ignore_floating: false,
            ignore_workspace_switch: false,
            absolute: None,
            absolute_unselected: None,
            additive: None,
            additive_unselected: None,
            multiplicative: None,
            multiplicative_unselected: None,
            step_size: 1.0,
        }
    }
}

impl ZoomConfig {
    pub fn validate(&self) -> Result<(), String> {
        let has_absolute = self.absolute.is_some() || self.absolute_unselected.is_some();
        let has_additive = self.additive.is_some() || self.additive_unselected.is_some();
        let has_multiplicative =
            self.multiplicative.is_some() || self.multiplicative_unselected.is_some();

        let mut types = Vec::new();
        if has_absolute {
            types.push("absolute");
        }
        if has_additive {
            types.push("additive");
        }
        if has_multiplicative {
            types.push("multiplicative");
        }
        if types.len() > 1 {
            return Err(format!(
                "Multiple zoom types configured: {}. Only one zoom type may be set.",
                types.join(", ")
            ));
        }

        // Amounts are validated before any command is planned: kitty applies
        // `old <op> size` with a positive float size, so nonfinite or
        // non-positive values have no meaningful remote interpretation.
        if !self.step_size.is_finite() || self.step_size <= 0.0 {
            return Err(format!(
                "step_size must be a finite positive number, got {}",
                self.step_size
            ));
        }
        if let Some(absolute) = self.absolute
            && (!absolute.is_finite() || absolute <= 0.0)
        {
            return Err(format!(
                "absolute zoom target must be a finite positive font size, got {absolute}"
            ));
        }
        if let Some(absolute_unselected) = self.absolute_unselected
            && (!absolute_unselected.is_finite() || absolute_unselected <= 0.0)
        {
            return Err(format!(
                "absolute_unselected zoom target must be a finite positive font size, got {absolute_unselected}"
            ));
        }
        if let Some(additive) = self.additive
            && !additive.is_finite()
        {
            return Err(format!(
                "additive zoom amount must be finite, got {additive}"
            ));
        }
        if let Some(additive_unselected) = self.additive_unselected
            && !additive_unselected.is_finite()
        {
            return Err(format!(
                "additive_unselected zoom amount must be finite, got {additive_unselected}"
            ));
        }
        if let Some(multiplicative) = self.multiplicative
            && (!multiplicative.is_finite() || multiplicative <= 0.0)
        {
            return Err(format!(
                "multiplicative zoom factor must be finite and positive, got {multiplicative}"
            ));
        }
        if let Some(multiplicative_unselected) = self.multiplicative_unselected
            && (!multiplicative_unselected.is_finite() || multiplicative_unselected <= 0.0)
        {
            return Err(format!(
                "multiplicative_unselected zoom factor must be finite and positive, got {multiplicative_unselected}"
            ));
        }
        Ok(())
    }

    pub fn active_type(&self) -> Option<ZoomType> {
        if self.absolute.is_some() || self.absolute_unselected.is_some() {
            Some(ZoomType::Absolute)
        } else if self.additive.is_some() || self.additive_unselected.is_some() {
            Some(ZoomType::Additive)
        } else if self.multiplicative.is_some() || self.multiplicative_unselected.is_some() {
            Some(ZoomType::Multiplicative)
        } else {
            None
        }
    }

    pub fn value(&self) -> Option<f64> {
        match self.active_type() {
            Some(ZoomType::Absolute) => self.absolute,
            Some(ZoomType::Additive) => self.additive,
            Some(ZoomType::Multiplicative) => self.multiplicative,
            None => None,
        }
    }

    pub fn unselected_value(&self) -> Option<f64> {
        match self.active_type() {
            Some(ZoomType::Absolute) => self.absolute_unselected,
            Some(ZoomType::Additive) => self.additive_unselected,
            Some(ZoomType::Multiplicative) => self.multiplicative_unselected,
            None => None,
        }
    }

    pub fn has_non_neutral_unselected(&self) -> bool {
        match self.active_type() {
            Some(ZoomType::Additive) => self
                .additive_unselected
                .is_some_and(|v| v.abs() > LINEAR_EPSILON),
            Some(ZoomType::Multiplicative) => self
                .multiplicative_unselected
                .is_some_and(|v| (v - 1.0).abs() > FACTOR_EPSILON),
            Some(ZoomType::Absolute) => self.absolute_unselected.is_some(),
            None => false,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.active_type().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_sizing_defaults_to_follow_focus_and_formats_kebab_case() {
        let default = ZoomConfig::default();
        assert_eq!(default.focus_sizing, ZoomFocusSizing::FollowFocus);
        assert!(!default.ignore_floating);
        assert!(!default.ignore_workspace_switch);
        assert_eq!(ZoomFocusSizing::FollowFocus.as_str(), "follow-focus");
        assert_eq!(ZoomFocusSizing::StickyColumns.as_str(), "sticky-columns");
        assert!(!default.has_non_neutral_unselected());
        assert_eq!(default.unselected_value(), None);
    }

    #[test]
    fn unselected_only_and_zero_selected_configs_are_active_and_valid() {
        let unselected_only = ZoomConfig {
            additive_unselected: Some(-2.0),
            ..ZoomConfig::default()
        };
        assert!(unselected_only.validate().is_ok());
        assert_eq!(unselected_only.active_type(), Some(ZoomType::Additive));
        assert!(unselected_only.is_configured());
        assert_eq!(unselected_only.value(), None);
        assert_eq!(unselected_only.unselected_value(), Some(-2.0));
        assert!(unselected_only.has_non_neutral_unselected());

        let zero_selected = ZoomConfig {
            additive: Some(0.0),
            additive_unselected: Some(-2.0),
            ..ZoomConfig::default()
        };
        assert!(zero_selected.validate().is_ok());
        assert_eq!(zero_selected.active_type(), Some(ZoomType::Additive));
        assert!(zero_selected.is_configured());
        assert_eq!(zero_selected.value(), Some(0.0));
        assert_eq!(zero_selected.unselected_value(), Some(-2.0));
        assert!(zero_selected.has_non_neutral_unselected());

        let mult_unselected = ZoomConfig {
            multiplicative_unselected: Some(0.8),
            ..ZoomConfig::default()
        };
        assert!(mult_unselected.validate().is_ok());
        assert_eq!(
            mult_unselected.active_type(),
            Some(ZoomType::Multiplicative)
        );
        assert_eq!(mult_unselected.value(), None);
        assert_eq!(mult_unselected.unselected_value(), Some(0.8));
        assert!(mult_unselected.has_non_neutral_unselected());

        let abs_unselected = ZoomConfig {
            absolute_unselected: Some(10.0),
            ..ZoomConfig::default()
        };
        assert!(abs_unselected.validate().is_ok());
        assert_eq!(abs_unselected.active_type(), Some(ZoomType::Absolute));
        assert_eq!(abs_unselected.value(), None);
        assert_eq!(abs_unselected.unselected_value(), Some(10.0));
        assert!(abs_unselected.has_non_neutral_unselected());
    }

    #[test]
    fn neutral_unselected_values_do_not_enable_unselected_sweeps() {
        let additive_zero = ZoomConfig {
            additive: Some(2.0),
            additive_unselected: Some(0.0),
            ..ZoomConfig::default()
        };
        assert!(additive_zero.validate().is_ok());
        assert!(!additive_zero.has_non_neutral_unselected());

        let multiplicative_one = ZoomConfig {
            multiplicative: Some(1.2),
            multiplicative_unselected: Some(1.0),
            ..ZoomConfig::default()
        };
        assert!(multiplicative_one.validate().is_ok());
        assert!(!multiplicative_one.has_non_neutral_unselected());

        let multiplicative_within_eps = ZoomConfig {
            multiplicative_unselected: Some(1.0005),
            ..ZoomConfig::default()
        };
        assert!(multiplicative_within_eps.validate().is_ok());
        assert!(!multiplicative_within_eps.has_non_neutral_unselected());
    }

    #[test]
    fn cross_mode_mixing_and_invalid_unselected_bounds_are_rejected() {
        for invalid in [
            ZoomConfig {
                additive: Some(2.0),
                multiplicative_unselected: Some(0.8),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                absolute: Some(14.0),
                additive_unselected: Some(-2.0),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                absolute_unselected: Some(10.0),
                multiplicative_unselected: Some(0.8),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                absolute_unselected: Some(0.0),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                absolute_unselected: Some(-10.0),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                absolute_unselected: Some(f64::NAN),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                additive_unselected: Some(f64::INFINITY),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                additive_unselected: Some(f64::NEG_INFINITY),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                multiplicative_unselected: Some(0.0),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                multiplicative_unselected: Some(-0.5),
                ..ZoomConfig::default()
            },
            ZoomConfig {
                multiplicative_unselected: Some(f64::NAN),
                ..ZoomConfig::default()
            },
        ] {
            assert!(
                invalid.validate().is_err(),
                "expected error for {invalid:?}"
            );
        }
    }
}
