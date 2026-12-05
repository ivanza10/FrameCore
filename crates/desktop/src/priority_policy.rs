use std::{
    ffi::OsStr,
    path::{Component, Path},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[cfg_attr(windows, derive(serde::Deserialize, serde::Serialize))]
pub enum SyncApp {
    OneDrive,
    Dropbox,
    GoogleDrive,
}

impl SyncApp {
    pub const ALL: [Self; 3] = [Self::OneDrive, Self::Dropbox, Self::GoogleDrive];

    #[cfg(windows)]
    pub fn label(self) -> &'static str {
        match self {
            Self::OneDrive => "OneDrive",
            Self::Dropbox => "Dropbox",
            Self::GoogleDrive => "Google Drive",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::OneDrive => "OneDrive.exe",
            Self::Dropbox => "Dropbox.exe",
            Self::GoogleDrive => "GoogleDriveFS.exe",
        }
    }

    pub fn matches_installation(self, relative: &Path) -> bool {
        let parts: Vec<_> = relative.components().collect();
        let matches = |part, name| matches!(part, Component::Normal(value) if value.eq_ignore_ascii_case(name));
        match (self, parts.as_slice()) {
            (Self::OneDrive, &[vendor, app, exe]) => {
                matches(vendor, "Microsoft")
                    && matches(app, "OneDrive")
                    && matches(exe, self.filename())
            }
            (Self::Dropbox, &[app, client, exe]) => {
                matches(app, "Dropbox")
                    && matches(client, "Client")
                    && matches(exe, self.filename())
            }
            (Self::GoogleDrive, &[vendor, app, Component::Normal(version), exe]) => {
                matches(vendor, "Google")
                    && matches(app, "Drive File Stream")
                    && version.to_str().is_some_and(|version| {
                        version.contains('.')
                            && version.split('.').all(|part| {
                                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                            })
                    })
                    && matches(exe, self.filename())
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[cfg_attr(windows, derive(serde::Deserialize, serde::Serialize))]
pub enum Browser {
    Chrome,
    Yandex,
    Edge,
    Firefox,
    Brave,
}

impl Browser {
    pub const ALL: [Self; 5] = [
        Self::Chrome,
        Self::Yandex,
        Self::Edge,
        Self::Firefox,
        Self::Brave,
    ];

    #[cfg(windows)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Yandex => "Яндекс Браузер",
            Self::Edge => "Edge",
            Self::Firefox => "Firefox",
            Self::Brave => "Brave",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Chrome => "chrome.exe",
            Self::Yandex => "browser.exe",
            Self::Edge => "msedge.exe",
            Self::Firefox => "firefox.exe",
            Self::Brave => "brave.exe",
        }
    }

    pub fn matches_installation(self, relative: &Path) -> bool {
        let folder = match self {
            Self::Chrome => ["Google", "Chrome", "Application"].as_slice(),
            Self::Yandex => ["Yandex", "YandexBrowser", "Application"].as_slice(),
            Self::Edge => ["Microsoft", "Edge", "Application"].as_slice(),
            Self::Firefox => ["Mozilla Firefox"].as_slice(),
            Self::Brave => ["BraveSoftware", "Brave-Browser", "Application"].as_slice(),
        };
        relative
            .components()
            .map(|part| match part {
                Component::Normal(value) => Some(value),
                _ => None,
            })
            .zip(folder.iter().copied().chain([self.filename()]))
            .filter(|(part, expected)| {
                part.is_some_and(|value| value.eq_ignore_ascii_case(expected))
            })
            .count()
            == folder.len() + 1
            && relative.components().count() == folder.len() + 1
    }
}

pub fn protected_name(name: &OsStr) -> bool {
    [
        "framecore.exe",
        "chrome.exe",
        "chromium.exe",
        "msedge.exe",
        "msedgewebview2.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "opera_gx.exe",
        "vivaldi.exe",
        "browser.exe",
        "iexplore.exe",
        "zen.exe",
        "waterfox.exe",
        "librewolf.exe",
        "floorp.exe",
        "arc.exe",
        "duckduckgo.exe",
        "safari.exe",
        "palemoon.exe",
        "tor.exe",
        "dragon.exe",
        "avastbrowser.exe",
        "discord.exe",
        "discordptb.exe",
        "discordcanary.exe",
        "teamspeak.exe",
        "ts3client_win64.exe",
        "obs64.exe",
        "streamlabs desktop.exe",
        "steam.exe",
        "steamwebhelper.exe",
        "epicgameslauncher.exe",
        "epicwebhelper.exe",
        "bsglauncher.exe",
        "riotclientservices.exe",
        "battle.net.exe",
        "agent.exe",
        "easyanticheat.exe",
        "easyanticheat_eos.exe",
        "beservice.exe",
        "vgc.exe",
        "explorer.exe",
        "svchost.exe",
        "dwm.exe",
    ]
    .iter()
    .any(|protected| name.eq_ignore_ascii_case(protected))
}

pub fn restore_priority(current: u32, applied: u32, original: u32) -> Option<u32> {
    (current == applied).then_some(original)
}

#[derive(Clone, Copy)]
pub struct CpuSample {
    pub created: u64,
    pub cpu_ticks: u64,
    pub busy_intervals: u8,
    pub quiet_intervals: u8,
}

impl CpuSample {
    pub fn update(
        previous: Option<Self>,
        created: u64,
        cpu_ticks: u64,
        wall_ticks: u128,
    ) -> (Self, u64) {
        let mut sample = Self {
            created,
            cpu_ticks,
            busy_intervals: 0,
            quiet_intervals: 0,
        };
        if let Some(previous) = previous.filter(|previous| previous.created == created)
            && let Some(delta) = cpu_ticks.checked_sub(previous.cpu_ticks)
            && wall_ticks != 0
        {
            if u128::from(delta) * 4 >= wall_ticks {
                sample.busy_intervals = previous.busy_intervals.saturating_add(1);
            } else if u128::from(delta) * 10 < wall_ticks {
                sample.quiet_intervals = previous.quiet_intervals.saturating_add(1);
            }
            return (sample, delta);
        }
        (sample, 0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EfficiencyTransition {
    Apply,
    Restore,
}

pub fn efficiency_transition(control: u32, state: u32, speed: u32) -> Option<EfficiencyTransition> {
    match (control, state) {
        (0, 0) => Some(EfficiencyTransition::Apply),
        (control, state) if control == speed && state == speed => {
            Some(EfficiencyTransition::Restore)
        }
        _ => None,
    }
}

pub fn reaches_shell(
    mut parent: u32,
    mut child_time: u64,
    shell: u32,
    mut lookup: impl FnMut(u32) -> Option<(u32, u64, bool)>,
) -> bool {
    for _ in 0..32 {
        let Some((next, created, protected)) = lookup(parent) else {
            return false;
        };
        if created > child_time || (parent != shell && protected) {
            return false;
        }
        if parent == shell {
            return true;
        }
        child_time = created;
        parent = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_samples_require_sustained_cpu_load_from_the_same_process() {
        let (initial, _) = CpuSample::update(None, 20, 1_000, 400);
        let (spike, _) = CpuSample::update(Some(initial), 20, 1_100, 400);
        assert_eq!(spike.busy_intervals, 1);
        let (sustained, delta) = CpuSample::update(Some(spike), 20, 1_300, 400);
        assert_eq!((sustained.busy_intervals, delta), (2, 200));
        let (quiet, _) = CpuSample::update(Some(sustained), 20, 1_399, 400);
        let (reused, _) = CpuSample::update(Some(sustained), 22, 2_000, 400);
        let (reset_counter, _) = CpuSample::update(Some(sustained), 20, 100, 400);
        assert_eq!(quiet.busy_intervals, 0);
        assert_eq!(reused.busy_intervals, 0);
        assert_eq!(reset_counter.busy_intervals, 0);
    }

    #[test]
    fn efficiency_respects_explicit_and_concurrent_settings() {
        assert_eq!(
            efficiency_transition(0, 0, 1),
            Some(EfficiencyTransition::Apply)
        );
        assert_eq!(
            efficiency_transition(1, 1, 1),
            Some(EfficiencyTransition::Restore)
        );
        for (control, state) in [(1, 0), (4, 4), (5, 5), (5, 1)] {
            assert_eq!(efficiency_transition(control, state, 1), None);
        }
    }

    #[test]
    fn browser_rules_identify_installations_and_skip_other_copies() {
        for (app, path) in Browser::ALL.into_iter().zip([
            "google/Chrome/Application/chrome.EXE",
            "Yandex/YandexBrowser/Application/browser.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "Mozilla Firefox/firefox.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ]) {
            assert!(app.matches_installation(Path::new(path)));
            assert!(protected_name(OsStr::new(app.filename())));
            assert!(!app.matches_installation(Path::new(app.filename())));
            assert!(!app.matches_installation(&Path::new(path).join("extension")));
        }
    }

    #[test]
    fn sync_rules_require_exact_installation_layout() {
        for (app, path) in [
            (SyncApp::OneDrive, "microsoft/OneDrive/ONEDRIVE.EXE"),
            (SyncApp::Dropbox, "Dropbox/Client/Dropbox.exe"),
            (
                SyncApp::GoogleDrive,
                "Google/Drive File Stream/111.0.2.0/GoogleDriveFS.exe",
            ),
        ] {
            assert!(app.matches_installation(Path::new(path)));
            assert!(!app.matches_installation(Path::new(app.filename())));
            assert!(
                SyncApp::ALL
                    .into_iter()
                    .filter(|candidate| candidate.matches_installation(Path::new(path)))
                    .eq([app])
            );
        }
        assert!(
            !SyncApp::OneDrive
                .matches_installation(Path::new("Microsoft/OneDrive/old/OneDrive.exe"))
        );
        assert!(!SyncApp::GoogleDrive.matches_installation(Path::new(
            "Google/Drive File Stream/backup/GoogleDriveFS.exe"
        )));
    }

    #[test]
    fn protects_browsers_and_launchers_case_insensitively() {
        for name in [
            "CHROME.EXE",
            "msedgewebview2.exe",
            "Firefox.exe",
            "Discord.exe",
            "steam.exe",
        ] {
            assert!(protected_name(OsStr::new(name)));
        }
        assert!(!protected_name(OsStr::new("OneDrive.exe")));
    }

    #[test]
    fn restoration_respects_an_external_priority_change() {
        assert_eq!(restore_priority(3, 3, 2), Some(2));
        assert_eq!(restore_priority(4, 3, 2), None);
    }

    #[test]
    fn skips_browser_descendants_and_unverified_ancestry() {
        let ancestry = |pid| match pid {
            1 => Some((0, 100, true)),
            2 => Some((1, 200, true)),
            3 => Some((2, 300, false)),
            4 => Some((1, 400, false)),
            _ => None,
        };
        assert!(reaches_shell(4, 500, 1, ancestry));
        assert!(!reaches_shell(3, 500, 1, ancestry));
        assert!(!reaches_shell(4, 350, 1, ancestry));
        assert!(!reaches_shell(5, 500, 1, ancestry));
    }
}
