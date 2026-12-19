use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Whether version `latest` is newer than `current`: `1.10.0` > `1.9.2`, `1.0.1` > `1.0`, and a
/// release is newer than its pre-releases. Versions that don't start with a number can't be
/// ordered, so any difference counts as newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    use std::cmp::Ordering;
    fn parts(v: &str) -> Vec<&str> {
        v.trim().trim_start_matches('v').split(['.', '-', '+']).collect()
    }
    let (a, b) = (parts(latest), parts(current));
    let numeric = |p: &[&str]| p.first().is_some_and(|x| x.parse::<u64>().is_ok());
    if !numeric(&a) || !numeric(&b) {
        return latest.trim() != current.trim();
    }
    for (x, y) in a.iter().zip(&b) {
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Greater,
            (Err(_), Ok(_)) => Ordering::Less,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord == Ordering::Greater;
        }
    }
    // One is the other plus more parts: a number (`1.0.1` vs `1.0`) makes it newer, a
    // pre-release tag (`1.0.0-beta` vs `1.0.0`) older.
    match (a.get(b.len()), b.get(a.len())) {
        (Some(extra), None) => extra.parse::<u64>().is_ok(),
        (None, Some(extra)) => extra.parse::<u64>().is_err(),
        _ => false,
    }
}

pub const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum UpdateSource {
    #[default]
    Github,
    Cnb,
}

impl UpdateSource {
    pub fn resolve(preference: &str, locale: &str, system_locale: &str) -> Self {
        match preference {
            "github" => return Self::Github,
            "cnb" => return Self::Cnb,
            _ => {}
        }
        let locale = locale.trim();
        let locale = if matches!(locale, "" | "auto" | "system") { system_locale } else { locale };
        if locale.split(['-', '_']).next().is_some_and(|base| base.eq_ignore_ascii_case("zh")) {
            Self::Cnb
        } else {
            Self::Github
        }
    }
}

/// System Settings › Updates › Update channel: which release line updates come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateChannel {
    /// `releases/latest`, never a prerelease, mirrored on CNB.
    Stable,
    /// The rolling `nightly` release (nightly.yml), on GitHub only.
    Nightly,
}

impl UpdateChannel {
    /// The channel a build of `version` updates from unless the setting says otherwise.
    pub fn of_version(version: &str) -> Self {
        if version.contains("-nightly.") { Self::Nightly } else { Self::Stable }
    }

    /// The `general.updateChannel` setting; anything else follows this build.
    pub fn resolve(preference: &str) -> Self {
        match preference {
            "stable" => Self::Stable,
            "nightly" => Self::Nightly,
            _ => Self::of_version(env!("CARGO_PKG_VERSION")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    pub enabled: bool,
    pub update: Option<UpdateInfo>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// Unix milliseconds of the last successful check in this process.
    pub last_checked: Option<f64>,
    pub checking: bool,
}

/// One schedule and announcement history for the desktop process, independent of its windows.
#[derive(Default)]
pub struct UpdatePolicy {
    attempted: Option<Instant>,
    pub status: UpdateStatus,
    announced: HashSet<String>,
}

impl UpdatePolicy {
    pub fn due_in(&self, now: Instant) -> Duration {
        self.attempted.map_or(Duration::ZERO, |at| CHECK_INTERVAL.saturating_sub(now.saturating_duration_since(at)))
    }

    pub fn begin(&mut self, now: Instant) {
        self.attempted = Some(now);
        self.status.checking = true;
    }

    pub fn finish(&mut self, checked_at: Option<f64>) {
        self.status.checking = false;
        if let Some(at) = checked_at {
            self.status.last_checked = Some(at);
        }
    }

    pub fn announced(&self, version: &str) -> bool {
        self.announced.contains(version)
    }

    /// Manual checks always show their result, but also count as an announcement.
    pub fn announce(&mut self, version: &str) -> bool {
        self.announced.insert(version.to_owned())
    }
}

