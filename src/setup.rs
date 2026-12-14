//! Optional, user-confirmed setup sources. No credential or extension-store writes.
use crate::{Result, model::BrowserKind};

#[derive(Clone, Copy, Debug)]
pub enum SetupAction {
    Tampermonkey,
    MasterSuite,
    SponsorBlock,
    ManageExtensions,
}

impl SetupAction {
    pub fn url(self, kind: BrowserKind) -> Result<&'static str> {
        Ok(match self {
            Self::Tampermonkey => match kind {
                BrowserKind::Firefox | BrowserKind::Zen => {
                    "https://addons.mozilla.org/en-US/firefox/addon/tampermonkey/"
                }
                BrowserKind::Chrome | BrowserKind::Brave | BrowserKind::Vivaldi => {
                    "https://chromewebstore.google.com/detail/tampermonkey/dhdgffkkebhmkfjojejmpbldmpobfkfo"
                }
                BrowserKind::Edge => {
                    "https://microsoftedge.microsoft.com/addons/detail/iikmkjmpaadaobahmlepeloendndfphd"
                }
                BrowserKind::Opera | BrowserKind::OperaGx => {
                    "https://addons.opera.com/en/extensions/details/tampermonkey-beta/"
                }
            },
            Self::MasterSuite => {
                "https://github.com/cantwalkwontrun/youtube-master-suite/releases/latest/download/youtube-master-suite.user.js"
            }
            Self::SponsorBlock => match kind {
                BrowserKind::Firefox | BrowserKind::Zen => {
                    "https://addons.mozilla.org/en-GB/firefox/addon/sponsorblock/"
                }
                BrowserKind::Chrome
                | BrowserKind::Brave
                | BrowserKind::Vivaldi
                | BrowserKind::Opera
                | BrowserKind::OperaGx => {
                    "https://chromewebstore.google.com/detail/sponsorblock-for-youtube/mnjggcdmjocbbbhaepdhchncahnbgone"
                }
                BrowserKind::Edge => {
                    "https://microsoftedge.microsoft.com/addons/detail/sponsorblock-for-youtube-/mbmgnelfcpoecdepckhlhegpcehmpmji"
                }
            },
            Self::ManageExtensions => match kind {
                BrowserKind::Firefox | BrowserKind::Zen => "about:addons",
                BrowserKind::Edge => "edge://extensions/",
                BrowserKind::Vivaldi => "vivaldi://extensions/",
                BrowserKind::Opera | BrowserKind::OperaGx => "opera://extensions/",
                _ => "chrome://extensions/",
            },
        })
    }
    pub fn confirmation(self, kind: BrowserKind) -> Result<String> {
        let functionality = match self {
            Self::Tampermonkey => {
                "Tampermonkey (optional)\n\nRuns userscripts such as YouTube Master Suite in this profile. Tampermonkey requests broad website permissions; review the browser's permission prompt."
            }
            Self::MasterSuite => {
                "YouTube Master Suite (optional)\n\nAdds YouTube layout/comment improvements, a scrolling miniplayer, mirror-video control and suite settings. It requires Tampermonkey. The released script is downloaded from the public GitHub repository; no GitHub sign-in is needed. Updates are manual in the current suite build."
            }
            Self::SponsorBlock => {
                "SponsorBlock (optional)\n\nUses community-submitted segment timings to skip sponsors and other selected sections of YouTube videos. It works independently of Tampermonkey and Master Suite. Review the store listing, privacy information and browser permission prompt before installing. Importing the suggested settings is a separate, optional action."
            }
            Self::ManageExtensions => "Manage extensions in this profile.",
        };
        Ok(format!(
            "{functionality}\n\nSource: {}\n\nStart this installation in the saved {} profile?\n\nYes starts the browser-owned installation flow; it does not bypass permission approval or confirm installation. No skips it. Normal YouTube and account sign-in work without these optional extras.",
            self.url(kind)?,
            kind.name()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installation_sources_are_browser_specific_and_contain_no_credentials() {
        assert_eq!(
            SetupAction::Tampermonkey.url(BrowserKind::Firefox).unwrap(),
            SetupAction::Tampermonkey.url(BrowserKind::Zen).unwrap()
        );
        assert!(
            SetupAction::Tampermonkey
                .url(BrowserKind::Edge)
                .unwrap()
                .starts_with("https://microsoftedge.microsoft.com/")
        );
        assert!(
            SetupAction::Tampermonkey
                .url(BrowserKind::Chrome)
                .unwrap()
                .starts_with("https://chromewebstore.google.com/")
        );
        for kind in BrowserKind::ALL {
            let url = SetupAction::MasterSuite.url(kind).unwrap();
            assert_eq!(
                url,
                "https://github.com/cantwalkwontrun/youtube-master-suite/releases/latest/download/youtube-master-suite.user.js"
            );
            assert!(!url.contains('?'));
            assert!(!url.contains('@'));
            let message = SetupAction::MasterSuite.confirmation(kind).unwrap();
            assert!(message.contains("No skips"));
            assert!(message.contains("does not bypass"));
        }
        for kind in [BrowserKind::Opera, BrowserKind::OperaGx] {
            assert!(
                SetupAction::Tampermonkey
                    .url(kind)
                    .unwrap()
                    .starts_with("https://addons.opera.com/")
            );
            assert_eq!(
                SetupAction::ManageExtensions.url(kind).unwrap(),
                "opera://extensions/"
            );
        }
        assert_eq!(
            SetupAction::ManageExtensions
                .url(BrowserKind::Vivaldi)
                .unwrap(),
            "vivaldi://extensions/"
        );
    }

    #[test]
    fn sponsorblock_uses_only_the_official_browser_stores() {
        for kind in BrowserKind::ALL {
            let source = SetupAction::SponsorBlock.url(kind);
            let source = source.unwrap();
            let expected = match kind {
                BrowserKind::Firefox | BrowserKind::Zen => {
                    "https://addons.mozilla.org/en-GB/firefox/addon/sponsorblock/"
                }
                BrowserKind::Chrome
                | BrowserKind::Brave
                | BrowserKind::Vivaldi
                | BrowserKind::Opera
                | BrowserKind::OperaGx => {
                    "https://chromewebstore.google.com/detail/sponsorblock-for-youtube/mnjggcdmjocbbbhaepdhchncahnbgone"
                }
                BrowserKind::Edge => {
                    "https://microsoftedge.microsoft.com/addons/detail/sponsorblock-for-youtube-/mbmgnelfcpoecdepckhlhegpcehmpmji"
                }
            };
            assert_eq!(source, expected);
            assert!(!source.contains('?'));
            assert!(!source.contains('@'));
            let message = SetupAction::SponsorBlock.confirmation(kind).unwrap();
            assert!(message.contains("independently"));
            assert!(message.contains("does not bypass"));
        }
    }
}
