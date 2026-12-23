use anyhow::Result;
use url::Url;

const BROWSER_MARKERS: &[&str] = &[
    "firefox",
    "chrom",
    "brave",
    "vivaldi",
    "opera",
    "edge",
    "safari",
    "arc",
    "helium",
    "zen",
    "librewolf",
    "floorp",
    "waterfox",
    "thorium",
    "mullvad",
    "yandex",
    "mercury",
    "ladybird",
    "epiphany",
    "falkon",
    "qutebrowser",
    "gnome web",
    "midori",
    "browser",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSnapshot {
    pub player: String,
    pub identity: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    pub position_ms: Option<i64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaSource {
    pub id: String,
    pub display_name: String,
    pub is_browser: bool,
}

#[derive(Debug, Clone)]
pub enum MediaEvent {
    SourceChanged(String),
    Updated,
}

pub fn platform_supports_domain_filtering() -> bool {
    !cfg!(target_os = "windows")
}

pub fn player_source_id(player: &str, identity: &str) -> String {
    if player.contains(".instance") && !identity.is_empty() {
        identity.to_string()
    } else {
        player.to_string()
    }
}

pub fn is_player_allowed(player: &str, identity: &str, allowed_players: &[String]) -> bool {
    if allowed_players.iter().any(|p| p == "*" || p == player) {
        return true;
    }
    if identity.is_empty() {
        return false;
    }
    if allowed_players.iter().any(|p| p == identity) {
        return true;
    }
    let lowered_identity = identity.to_ascii_lowercase();
    allowed_players.iter().any(|allowed| {
        !allowed.is_empty()
            && contains_bounded_token(&lowered_identity, &allowed.to_ascii_lowercase())
    })
}

fn contains_bounded_token(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let mut search_from = 0;
    while let Some(rel_idx) = haystack_lower[search_from..].find(needle_lower) {
        let start = search_from + rel_idx;
        let end = start + needle_lower.len();

        let left_ok = if start == 0 {
            true
        } else {
            let prev = haystack_lower[..start].chars().next_back().unwrap_or(' ');
            !(prev.is_ascii_lowercase() || prev.is_ascii_digit())
        };
        let right_ok = if end >= bytes.len() {
            true
        } else {
            let next = haystack_lower[end..].chars().next().unwrap_or(' ');
            !(next.is_ascii_lowercase() || next.is_ascii_digit())
        };
        if left_ok && right_ok {
            return true;
        }
        if let Some(ch) = haystack_lower[start..].chars().next() {
            search_from = start + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

pub fn is_browser_player(player: &str, identity: &str) -> bool {
    let name = if !identity.is_empty() {
        identity
    } else {
        player
    }
    .to_ascii_lowercase();
    BROWSER_MARKERS.iter().any(|marker| name.contains(marker))
}

pub fn domain_allowed(raw_url: &str, allowed_domains: &[String]) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return false;
    }
    if allowed_domains.iter().any(|d| d == "*") {
        return true;
    }
    allowed_domains.iter().any(|domain| {
        let d = domain.as_str();
        host == d
            || (host.len() > d.len()
                && host.ends_with(d)
                && host.as_bytes()[host.len() - d.len() - 1] == b'.')
    })
}

/// Checks whether a browser player's snapshot should be allowed to scrobble.
/// - If the browser exposes `url` (e.g. Firefox, Safari, macOS AppleScript), enforce
///   strict `allowed_domains` matching.
/// - If the browser omits `url` (Chromium/Helium limitation over MPRIS):
///   - Allow if `allowed_domains` contains `"*"`.
///   - Block if `allowed_domains` is empty.
///   - Otherwise allow only when `album` metadata is non-empty (web music apps like
///     YouTube Music, Spotify Web, Tidal Web, and Apple Music Web populate `album`,
///     while regular video sites like `youtube.com` leave it empty).
pub fn browser_snapshot_allowed(snap: &PlayerSnapshot, allowed_domains: &[String]) -> bool {
    if allowed_domains.is_empty() {
        return false;
    }
    if allowed_domains.iter().any(|d| d == "*") {
        return true;
    }
    if !snap.url.is_empty() {
        return domain_allowed(&snap.url, allowed_domains);
    }
    !snap.album.trim().is_empty()
}

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

pub enum PlatformWatcher {
    #[cfg(target_os = "linux")]
    Linux(linux::LinuxWatcher),
    #[cfg(target_os = "macos")]
    Macos(macos::MacosWatcher),
    #[cfg(target_os = "windows")]
    Windows(windows::WindowsWatcher),
}

impl PlatformWatcher {
    pub async fn connect() -> Result<(Self, tokio::sync::mpsc::Receiver<MediaEvent>)> {
        #[cfg(target_os = "linux")]
        {
            let (w, rx) = linux::LinuxWatcher::connect().await?;
            Ok((Self::Linux(w), rx))
        }
        #[cfg(target_os = "macos")]
        {
            let (w, rx) = macos::MacosWatcher::connect().await?;
            Ok((Self::Macos(w), rx))
        }
        #[cfg(target_os = "windows")]
        {
            let (w, rx) = windows::WindowsWatcher::connect().await?;
            Ok((Self::Windows(w), rx))
        }
    }

    pub async fn list_sources(&mut self) -> Vec<MediaSource> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Linux(w) => w.list_sources().await,
            #[cfg(target_os = "macos")]
            Self::Macos(w) => w.list_sources().await,
            #[cfg(target_os = "windows")]
            Self::Windows(w) => w.list_sources().await,
        }
    }

    pub async fn current_snapshot(
        &mut self,
        allowed_players: &[String],
        allowed_domains: &[String],
    ) -> Option<PlayerSnapshot> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Linux(w) => w.current_snapshot(allowed_players, allowed_domains).await,
            #[cfg(target_os = "macos")]
            Self::Macos(w) => w.current_snapshot(allowed_players, allowed_domains).await,
            #[cfg(target_os = "windows")]
            Self::Windows(w) => w.current_snapshot(allowed_players, allowed_domains).await,
        }
    }

    pub fn handle_event(&mut self, event: MediaEvent) {
        match self {
            #[cfg(target_os = "linux")]
            Self::Linux(w) => w.handle_event(event),
            #[cfg(target_os = "macos")]
            Self::Macos(_) => {
                let _ = event;
            }
            #[cfg(target_os = "windows")]
            Self::Windows(_) => {
                let _ = event;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_id_prefers_identity_for_instance_players() {
        assert_eq!(
            player_source_id("chromium.instance692538", "@bitchord/desktop"),
            "@bitchord/desktop"
        );
        assert_eq!(player_source_id("spotify", "Spotify"), "spotify");
        assert_eq!(
            player_source_id("chromium.instance123", ""),
            "chromium.instance123"
        );
    }

    #[test]
    fn player_allow_matching_handles_exact_and_token_boundaries() {
        let allowed = vec!["spotify".to_string(), "@bitchord/desktop".to_string()];
        assert!(is_player_allowed("spotify", "Spotify", &allowed));
        assert!(is_player_allowed(
            "chromium.instance692538",
            "@bitchord/desktop",
            &allowed
        ));
        assert!(is_player_allowed(
            "chromium.instance12",
            "Spotify Desktop",
            &allowed
        ));
        assert!(is_player_allowed("vlc", "VLC media player", &["*".to_string()]));
        assert!(!is_player_allowed(
            "chromium.instance12",
            "MySpotifyClone",
            &allowed
        ));
        assert!(!is_player_allowed("vlc", "", &allowed));
    }

    #[test]
    fn browser_detection_prefers_identity_over_bus_name() {
        assert!(!is_browser_player(
            "chromium.instance692538",
            "@bitchord/desktop"
        ));
        assert!(is_browser_player("chromium.instance123", "Chromium"));
        assert!(is_browser_player("chromium.instance2081", "Helium"));
        assert!(is_browser_player("playerctld", "helium"));
        assert!(is_browser_player("firefox.instance99", ""));
        assert!(is_browser_player("Safari", "Safari"));
        assert!(is_browser_player("zen.instance1", "Zen Browser"));
        assert!(is_browser_player("librewolf.instance2", "LibreWolf"));
    }

    #[test]
    fn domain_allowlist_matches_exact_and_subdomains_only() {
        let domains = vec![
            "music.youtube.com".to_string(),
            "open.spotify.com".to_string(),
        ];
        assert!(domain_allowed(
            "https://music.youtube.com/watch?v=123",
            &domains
        ));
        assert!(domain_allowed(
            "https://sub.music.youtube.com./track",
            &domains
        ));
        assert!(!domain_allowed("https://youtube.com/watch?v=123", &domains));
        assert!(!domain_allowed("https://evilmusic.youtube.com/", &domains));
        assert!(domain_allowed(
            "https://soundcloud.com/artist/track",
            &["*".to_string()]
        ));
        assert!(!domain_allowed("", &domains));
    }

    #[test]
    fn browser_fallback_allows_music_with_album_when_url_missing() {
        let domains = vec!["music.youtube.com".to_string()];
        let yt_video = PlayerSnapshot {
            player: "chromium.instance2081".into(),
            identity: "Helium".into(),
            status: "Playing".into(),
            title: "Ultimate Beginners Linux Ricing Guide".into(),
            artist: "Xigo".into(),
            album: "".into(),
            duration_ms: 1_000_981,
            position_ms: Some(0),
            url: "".into(),
        };
        let yt_music = PlayerSnapshot {
            title: "STRANGER THAN HEAVEN".into(),
            artist: "Snoop Dogg, Tori Kelly, Satoshi Fujihara and Ado".into(),
            album: "STRANGER THAN HEAVEN".into(),
            ..yt_video.clone()
        };
        // Regular YouTube video (no album, no URL) is blocked.
        assert!(!browser_snapshot_allowed(&yt_video, &domains));
        // YouTube Music (non-empty album, no URL from Helium) is allowed.
        assert!(browser_snapshot_allowed(&yt_music, &domains));
        // Empty allowed_domains blocks even with album metadata.
        assert!(!browser_snapshot_allowed(&yt_music, &[]));
        // When URL IS exposed, strict domain matching always wins even with album.
        let bad_url = PlayerSnapshot {
            url: "https://youtube.com/watch?v=abc".into(),
            ..yt_music
        };
        assert!(!browser_snapshot_allowed(&bad_url, &domains));
    }
}
