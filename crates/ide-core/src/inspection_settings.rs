//! Settings › Editor › Inspections: inspection profiles. `Default` and the
//! user's IDE-level copies live in the IDE (global) settings, `Project Default`
//! and project-level copies in the project's; the project picks which one is in
//! effect. The UI applies the profile to diagnostics. Also Editor › Natural
//! Languages › Spelling (the Typo inspection's dictionaries).

use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct InspectionSettings {
    /// Profile in effect for the project: `default`, `project`, or a copy
    /// as `ide:<key>` / `project:<key>`.
    pub profile: String,
    /// The `Default` profile (IDE level): inspection id → override.
    pub default: BTreeMap<String, InspectionOverride>,
    /// The `Project Default` profile (stored with the project).
    pub project: BTreeMap<String, InspectionOverride>,
    /// Profiles copied at IDE level (global settings), by key.
    pub ide_profiles: BTreeMap<String, CustomInspectionProfile>,
    /// Profiles copied at project level (project settings), by key.
    pub project_profiles: BTreeMap<String, CustomInspectionProfile>,
}

impl Default for InspectionSettings {
    fn default() -> Self {
        Self {
            profile: "default".into(),
            default: BTreeMap::new(),
            project: BTreeMap::new(),
            ide_profiles: BTreeMap::new(),
            project_profiles: BTreeMap::new(),
        }
    }
}

impl InspectionSettings {
    /// Overrides of the profile in effect; `Default`'s when `profile` names none that exists.
    pub fn active(&self) -> &BTreeMap<String, InspectionOverride> {
        let custom = |level: &str, key: &str| match level {
            "ide" => self.ide_profiles.get(key),
            "project" => self.project_profiles.get(key),
            _ => None,
        };
        match self.profile.as_str() {
            "project" => &self.project,
            id => {
                id.split_once(':').and_then(|(level, key)| custom(level, key)).map_or(&self.default, |p| &p.overrides)
            }
        }
    }
}

/// A named profile made with Copy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct CustomInspectionProfile {
    pub name: String,
    pub overrides: BTreeMap<String, InspectionOverride>,
}

/// Editor › Natural Languages › Spelling.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SpellingSettings {
    /// Application-level dictionary: accepted words (IDE settings).
    pub ide_words: Vec<String>,
    /// Project-level dictionary: accepted words (project settings).
    pub project_words: Vec<String>,
    /// Custom dictionaries: plain word lists or Hunspell `.dic` files.
    pub custom_dictionaries: Vec<String>,
    /// Where "Save '…' to dictionary" writes: `project`, `application`, or a
    /// `spelling.customDictionaries` entry verbatim; empty (the default) is
    /// project when one is open, application otherwise.
    #[specta(optional)]
    pub default_dictionary: Option<String>,
}

/// Changes to one inspection; absent fields keep the inspection's defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct InspectionOverride {
    #[specta(optional)]
    pub enabled: Option<bool>,
    #[specta(optional)]
    pub severity: Option<InspectionLevel>,
    /// The inspection's own options (Typo: `processCode`, `processLiterals`,
    /// `processComments`); absent ones keep their defaults.
    #[specta(optional)]
    pub options: Option<BTreeMap<String, bool>>,
}

/// IDEA's highlighting levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum InspectionLevel {
    Error,
    Warning,
    WeakWarning,
    ServerProblem,
    Typo,
    /// Reported (Problems, Inspect Code) but not highlighted in the editor.
    None,
}

