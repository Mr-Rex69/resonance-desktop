use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};

use super::{MediaEvent, MediaSource, PlayerSnapshot, is_browser_player, is_player_allowed};

pub struct WindowsWatcher;

impl WindowsWatcher {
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
        tokio::task::spawn_blocking(list_smtc_sources)
            .await
            .unwrap_or_default()
    }

    pub async fn current_snapshot(
        &mut self,
        allowed_players: &[String],
        _allowed_domains: &[String],
    ) -> Option<PlayerSnapshot> {
        let allowed = allowed_players.to_vec();
        tokio::task::spawn_blocking(move || read_smtc_snapshot(&allowed))
            .await
            .ok()
            .flatten()
    }
}

fn friendly_app_name(app_id: &str) -> String {
    let trimmed = app_id.trim();
    if let Some(exe) = trimmed.rsplit(['\\', '/']).next() {
        let stripped = exe.strip_suffix(".exe").unwrap_or(exe);
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    trimmed.to_string()
}

fn list_smtc_sources() -> Vec<MediaSource> {
    let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return Vec::new();
    };
    let Ok(manager) = op.get() else {
        return Vec::new();
    };
    let Ok(sessions) = manager.GetSessions() else {
        return Vec::new();
    };

    let mut seen = BTreeSet::new();
    let mut sources = Vec::new();
    for i in 0..sessions.Size().unwrap_or(0) {
        let Ok(session) = sessions.GetAt(i) else {
            continue;
        };
        let Ok(raw_id) = session.SourceAppUserModelId() else {
            continue;
        };
        let id = raw_id.to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let display_name = friendly_app_name(&id);
        sources.push(MediaSource {
            is_browser: is_browser_player(&id, &display_name),
            id,
            display_name,
        });
    }
    sources
}

fn read_smtc_snapshot(allowed_players: &[String]) -> Option<PlayerSnapshot> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .ok()?
        .get()
        .ok()?;
    let sessions = manager.GetSessions().ok()?;

    let mut snapshots = Vec::new();
    for i in 0..sessions.Size().unwrap_or(0) {
        let Ok(session) = sessions.GetAt(i) else {
            continue;
        };
        let Ok(raw_id) = session.SourceAppUserModelId() else {
            continue;
        };
        let app_id = raw_id.to_string();
        let identity = friendly_app_name(&app_id);
        if !is_player_allowed(&app_id, &identity, allowed_players) {
            continue;
        }

        let Ok(playback_info) = session.GetPlaybackInfo() else {
            continue;
        };
        let Ok(pb_status) = playback_info.PlaybackStatus() else {
            continue;
        };
        let status = match pb_status {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "Playing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "Paused",
            _ => continue,
        };

        let Ok(props_op) = session.TryGetMediaPropertiesAsync() else {
            continue;
        };
        let Ok(props) = props_op.get() else {
            continue;
        };
        let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
        let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
        if title.trim().is_empty() || artist.trim().is_empty() {
            continue;
        }
        let album = props
            .AlbumTitle()
            .map(|s| s.to_string())
            .unwrap_or_default();

        let (duration_ms, position_ms) = session
            .GetTimelineProperties()
            .ok()
            .map(|tl| {
                let start = tl.StartTime().map(|d| d.Duration).unwrap_or(0);
                let end = tl.EndTime().map(|d| d.Duration).unwrap_or(0);
                let pos = tl.Position().map(|d| d.Duration).unwrap_or(0);
                // WinRT TimeSpan uses 100-nanosecond ticks.
                let dur_ms = ((end - start) / 10_000).max(0);
                let pos_ms = ((pos - start) / 10_000).max(0);
                (dur_ms, Some(pos_ms))
            })
            .unwrap_or((0, None));

        snapshots.push(PlayerSnapshot {
            player: app_id,
            identity,
            status: status.to_string(),
            title: title.trim().to_string(),
            artist: artist.trim().to_string(),
            album: album.trim().to_string(),
            duration_ms,
            position_ms,
            // SMTC does not expose browser tab URLs.
            url: String::new(),
        });
    }

    snapshots
        .iter()
        .find(|s| s.status == "Playing")
        .or_else(|| snapshots.iter().find(|s| s.status == "Paused"))
        .cloned()
}
