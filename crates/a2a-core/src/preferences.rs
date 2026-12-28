//! Application preferences with a named consumer for every field.
//!
//! These are the settings the desktop app actually acts on, kept apart from the
//! workspace configuration in `config.yaml`: the appearance the theme provider
//! applies, the defaults the New Flow wizard seeds, and the notification
//! categories the Settings surface filters on. A setting with no consumer is not
//! modeled here; it is shown read-only by the UI instead of persisted with no
//! effect. The type is pure domain data with no I/O; the daemon store owns
//! persistence.

use serde::{Deserialize, Serialize};

use crate::flow_launch::{Decomposition, ReviewMode};

/// The appearance the theme provider applies at startup.
///
/// `System` follows the operating-system preference; `Light` and `Dark` pin the
/// mode regardless of the system setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    System,
    Light,
    Dark,
}

/// Which attention categories the Settings notification surface shows.
///
/// A category set to `false` hides its items; it does not stop the underlying
/// condition from existing, only its surfacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferences {
    /// Surface flows that have stopped.
    pub stopped_flow: bool,
    /// Surface flows whose review cycle is requesting changes.
    pub review_requested: bool,
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            stopped_flow: true,
            review_requested: true,
        }
    }
}

/// The effective application preferences.
///
/// Each field has a single named consumer: `appearance` drives the theme
/// provider, `default_review_mode` and `default_decomposition` seed the New Flow
/// wizard, and `notifications` filters the attention surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    pub appearance: Appearance,
    pub default_review_mode: ReviewMode,
    pub default_decomposition: Decomposition,
    pub notifications: NotificationPreferences,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            appearance: Appearance::System,
            default_review_mode: ReviewMode::Single,
            default_decomposition: Decomposition::Us,
            notifications: NotificationPreferences::default(),
        }
    }
}

/// A partial update to the preferences. An omitted field is left unchanged; the
/// notification block, when present, replaces both categories at once.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PreferencesPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Appearance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_review_mode: Option<ReviewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_decomposition: Option<Decomposition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notifications: Option<NotificationPreferences>,
}

impl Preferences {
    /// Apply a partial update, keeping every field the patch leaves out.
    pub fn apply_patch(&mut self, patch: PreferencesPatch) {
        if let Some(appearance) = patch.appearance {
            self.appearance = appearance;
        }
        if let Some(mode) = patch.default_review_mode {
            self.default_review_mode = mode;
        }
        if let Some(decomposition) = patch.default_decomposition {
            self.default_decomposition = decomposition;
        }
        if let Some(notifications) = patch.notifications {
            self.notifications = notifications;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_follow_the_system_and_seed_single_us() {
        let prefs = Preferences::default();
        assert_eq!(prefs.appearance, Appearance::System);
        assert_eq!(prefs.default_review_mode, ReviewMode::Single);
        assert_eq!(prefs.default_decomposition, Decomposition::Us);
        assert!(prefs.notifications.stopped_flow);
        assert!(prefs.notifications.review_requested);
    }

    #[test]
    fn a_patch_changes_only_the_named_fields() {
        let mut prefs = Preferences::default();
        prefs.apply_patch(PreferencesPatch {
            appearance: Some(Appearance::Dark),
            ..PreferencesPatch::default()
        });
        assert_eq!(prefs.appearance, Appearance::Dark);
        // Untouched fields keep their previous values.
        assert_eq!(prefs.default_review_mode, ReviewMode::Single);
        assert_eq!(prefs.default_decomposition, Decomposition::Us);
        assert!(prefs.notifications.review_requested);
    }

    #[test]
    fn a_notification_patch_replaces_both_categories() {
        let mut prefs = Preferences::default();
        prefs.apply_patch(PreferencesPatch {
            notifications: Some(NotificationPreferences {
                stopped_flow: false,
                review_requested: true,
            }),
            ..PreferencesPatch::default()
        });
        assert!(!prefs.notifications.stopped_flow);
        assert!(prefs.notifications.review_requested);
    }

    #[test]
    fn appearance_serializes_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&Appearance::System).unwrap(),
            "\"system\""
        );
        assert_eq!(
            serde_json::to_string(&Appearance::Dark).unwrap(),
            "\"dark\""
        );
    }

    #[test]
    fn preferences_round_trip_through_json() {
        let prefs = Preferences {
            appearance: Appearance::Light,
            default_review_mode: ReviewMode::Multi,
            default_decomposition: Decomposition::Tickets,
            notifications: NotificationPreferences {
                stopped_flow: false,
                review_requested: false,
            },
        };
        let text = serde_json::to_string(&prefs).unwrap();
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(prefs, back);
    }
}
