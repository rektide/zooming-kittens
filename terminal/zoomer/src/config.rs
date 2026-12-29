use serde::{Deserialize, Serialize};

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
    pub additive: Option<f64>,
    pub multiplicative: Option<f64>,
    pub step_size: f64,
}

impl Default for ZoomConfig {
    fn default() -> Self {
        Self {
            focus_sizing: ZoomFocusSizing::default(),
            ignore_floating: false,
            ignore_workspace_switch: false,
            absolute: None,
            additive: None,
            multiplicative: None,
            step_size: 1.0,
        }
    }
}

impl ZoomConfig {
    pub fn validate(&self) -> Result<(), String> {
        let mut types = Vec::new();
        if self.absolute.is_some() {
            types.push("absolute");
        }
        if self.additive.is_some() {
            types.push("additive");
        }
        if self.multiplicative.is_some() {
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
        if let Some(additive) = self.additive
            && !additive.is_finite()
        {
            return Err(format!(
                "additive zoom amount must be finite, got {additive}"
            ));
        }
        if let Some(multiplicative) = self.multiplicative
            && (!multiplicative.is_finite() || multiplicative <= 0.0)
        {
            return Err(format!(
                "multiplicative zoom factor must be finite and positive, got {multiplicative}"
            ));
        }
        Ok(())
    }

    pub fn active_type(&self) -> Option<ZoomType> {
        if self.absolute.is_some() {
            Some(ZoomType::Absolute)
        } else if self.additive.is_some() {
            Some(ZoomType::Additive)
        } else if self.multiplicative.is_some() {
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
    }
}
