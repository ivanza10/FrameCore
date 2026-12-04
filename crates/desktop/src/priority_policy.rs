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
