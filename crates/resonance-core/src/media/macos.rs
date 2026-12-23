use std::time::Duration;

use anyhow::Result;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{MediaEvent, MediaSource, PlayerSnapshot, domain_allowed, is_browser_player, is_player_allowed};

pub struct MacosWatcher;

impl MacosWatcher {
    pub async fn connect() -> Result<(Self, mpsc::Receiver<MediaEvent>)> {
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            loop {
                interval.tick().await;
                if tx.send(MediaEvent::Updated).await.is_err() {
                    break;
                }
            }
        });
        Ok((Self, rx))
    }

    pub async fn list_sources(&mut self) -> Vec<MediaSource> {
        let candidates = [
            ("Music", "Apple Music"),
            ("Spotify", "Spotify"),
            ("Safari", "Safari"),
            ("Google Chrome", "Google Chrome"),
            ("Brave Browser", "Brave Browser"),
            ("Arc", "Arc"),
            ("Microsoft Edge", "Microsoft Edge"),
            ("Vivaldi", "Vivaldi"),
        ];
        let running = running_app_names().await;
        let mut sources = Vec::new();
        for (id, label) in candidates {
            if running.iter().any(|r| r.eq_ignore_ascii_case(id)) {
                sources.push(MediaSource {
                    is_browser: is_browser_player(id, label),
                    id: id.to_string(),
                    display_name: label.to_string(),
                });
            }
        }
        sources
    }

    pub async fn current_snapshot(
        &mut self,
        allowed_players: &[String],
        allowed_domains: &[String],
    ) -> Option<PlayerSnapshot> {
        let running = running_app_names().await;
        let mut snapshots = Vec::new();

        for (app, is_spotify) in [("Music", false), ("Spotify", true)] {
            if running.iter().any(|r| r.eq_ignore_ascii_case(app))
                && is_player_allowed(app, app, allowed_players)
                && let Some(snap) = query_native_player(app, is_spotify).await
            {
                snapshots.push(snap);
            }
        }

        // Check active browser tab URL + title for supported browsers (allows domain filtering).
        for browser in [
            "Safari",
            "Google Chrome",
            "Brave Browser",
            "Arc",
            "Microsoft Edge",
            "Vivaldi",
        ] {
            if running.iter().any(|r| r.eq_ignore_ascii_case(browser))
                && is_player_allowed(browser, browser, allowed_players)
                && let Some(snap) = query_browser_tab(browser).await
                && domain_allowed(&snap.url, allowed_domains)
            {
                snapshots.push(snap);
            }
        }

        snapshots
            .iter()
            .find(|s| s.status == "Playing")
            .or_else(|| snapshots.iter().find(|s| s.status == "Paused"))
            .cloned()
    }
}

async fn run_osascript(script: &str) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("osascript").arg("-e").arg(script).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

async fn running_app_names() -> Vec<String> {
    let script = r#"tell application "System Events" to get name of every application process whose background only is false"#;
    let Some(out) = run_osascript(script).await else {
        return Vec::new();
    };
    out.split(',').map(|s| s.trim().to_string()).collect()
}

async fn query_native_player(app: &str, is_spotify: bool) -> Option<PlayerSnapshot> {
    let dur_expr = if is_spotify {
        "(duration of current track) as integer"
    } else {
        "((duration of current track) * 1000) as integer"
    };
    let script = format!(
        r#"tell application "{app}"
    set st to player state as string
    if st is not "playing" and st is not "paused" then return ""
    set tr to name of current track
    set ar to artist of current track
    set al to album of current track
    set pos to ((player position) * 1000) as integer
    set dur to {dur_expr}
    return st & "\t" & tr & "\t" & ar & "\t" & al & "\t" & pos & "\t" & dur
end tell"#
    );
    let out = run_osascript(&script).await?;
    let mut parts = out.split('\t');
    let state_raw = parts.next()?.trim().to_ascii_lowercase();
    let status = match state_raw.as_str() {
        "playing" => "Playing",
        "paused" => "Paused",
        _ => return None,
    };
    let title = parts.next()?.trim().to_string();
    let artist = parts.next()?.trim().to_string();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let album = parts.next().unwrap_or("").trim().to_string();
    let position_ms = parts.next().and_then(|s| s.trim().parse::<i64>().ok()).map(|v| v.max(0));
    let duration_ms = parts.next().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0).max(0);

    Some(PlayerSnapshot {
        player: app.to_string(),
        identity: app.to_string(),
        status: status.to_string(),
        title,
        artist,
        album,
        duration_ms,
        position_ms,
        url: String::new(),
    })
}

async fn query_browser_tab(browser: &str) -> Option<PlayerSnapshot> {
    let script = if browser == "Safari" {
        r#"tell application "Safari"
    if (count of windows) is 0 then return ""
    set tabUrl to URL of current tab of front window
    set tabTitle to name of current tab of front window
    return tabUrl & "\t" & tabTitle
end tell"#
            .to_string()
    } else {
        format!(
            r#"tell application "{browser}"
    if (count of windows) is 0 then return ""
    set tabUrl to URL of active tab of front window
    set tabTitle to title of active tab of front window
    return tabUrl & "\t" & tabTitle
end tell"#
        )
    };
    let out = run_osascript(&script).await?;
    let mut parts = out.splitn(2, '\t');
    let url = parts.next()?.trim().to_string();
    let raw_title = parts.next()?.trim().to_string();
    if url.is_empty() || raw_title.is_empty() {
        return None;
    }

    // Best-effort split for common "Title - Artist" / "Title · Artist" web players.
    let (title, artist) = split_web_title(&raw_title)?;
    Some(PlayerSnapshot {
        player: browser.to_string(),
        identity: browser.to_string(),
        status: "Playing".to_string(),
        title,
        artist,
        album: String::new(),
        duration_ms: 0,
        position_ms: None,
        url,
    })
}

fn split_web_title(raw: &str) -> Option<(String, String)> {
    let cleaned = raw
        .trim_end_matches(" - YouTube Music")
        .trim_end_matches(" | Spotify")
        .trim_end_matches(" - Apple Music")
        .trim_end_matches(" on TIDAL")
        .trim();
    for sep in [" - ", " — ", " · "] {
        if let Some((a, b)) = cleaned.split_once(sep) {
            let a = a.trim();
            let b = b.trim();
            if !a.is_empty() && !b.is_empty() {
                return Some((a.to_string(), b.to_string()));
            }
        }
    }
    None
}
