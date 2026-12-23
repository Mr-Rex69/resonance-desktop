use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::api::{ResonanceApi, truncate_chars};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const MAX_ARTWORK_CACHE: usize = 100;
const SEEK_UPDATE_THRESHOLD_MS: i64 = 2_500;
const MIN_SEEK_REFRESH_INTERVAL: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordStatus {
    Disabled,
    Disconnected,
    Connected,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PresenceKey {
    title: String,
    artist: String,
    album: String,
    playing: bool,
}

#[derive(Debug, Serialize)]
struct Handshake<'a> {
    v: u8,
    client_id: &'a str,
}

#[derive(Debug, Serialize)]
struct SetActivityCommand<'a> {
    cmd: &'static str,
    args: SetActivityArgs<'a>,
    nonce: String,
}

#[derive(Debug, Serialize)]
struct SetActivityArgs<'a> {
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<Activity<'a>>,
}

#[derive(Debug, Serialize)]
struct Activity<'a> {
    #[serde(rename = "type")]
    activity_type: u8,
    status_display_type: u8,
    name: &'static str,
    details: &'a str,
    state: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamps: Option<Timestamps>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assets: Option<Assets<'a>>,
    instance: bool,
}

#[derive(Debug, Serialize)]
struct Timestamps {
    start: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<i64>,
}

#[derive(Debug, Serialize)]
struct Assets<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    large_image: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    large_text: Option<&'a str>,
}

#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;

pub struct DiscordPresence {
    app_id: String,
    token: String,
    stream: Option<IpcStream>,
    status: DiscordStatus,
    last_key: Option<PresenceKey>,
    last_start_ms: Option<i64>,
    last_sent_at: Option<Instant>,
    retry_at: Option<Instant>,
    artwork_cache: VecDeque<((String, String, String), Option<String>)>,
}

impl DiscordPresence {
    pub fn new(app_id: String, token: String) -> Self {
        Self {
            app_id,
            token,
            stream: None,
            status: DiscordStatus::Disconnected,
            last_key: None,
            last_start_ms: None,
            last_sent_at: None,
            retry_at: None,
            artwork_cache: VecDeque::with_capacity(MAX_ARTWORK_CACHE),
        }
    }

    pub fn status(&self) -> DiscordStatus {
        self.status.clone()
    }

    pub fn set_app_id(&mut self, app_id: String) {
        if self.app_id != app_id {
            self.app_id = app_id;
            self.stream = None;
            self.last_key = None;
            self.last_start_ms = None;
            self.retry_at = None;
            self.status = DiscordStatus::Disconnected;
        }
    }

    pub fn set_token(&mut self, token: String) {
        if self.token != token {
            self.token = token;
            self.artwork_cache.clear();
        }
    }

    pub fn set_disabled(&mut self) {
        self.status = DiscordStatus::Disabled;
    }

    async fn resolve_artwork(&mut self, api: &ResonanceApi, track: &PresenceTrack) -> Option<String> {
        let key = (
            track.artist.clone(),
            track.title.clone(),
            track.album.clone(),
        );
        if let Some((_, cached)) = self.artwork_cache.iter().find(|(k, _)| k == &key) {
            return cached.clone();
        }
        if self.token.is_empty() {
            return None;
        }
        let fetched = api
            .fetch_artwork(&self.token, &track.artist, &track.title, &track.album)
            .await;
        if self.artwork_cache.len() >= MAX_ARTWORK_CACHE {
            self.artwork_cache.pop_front();
        }
        self.artwork_cache.push_back((key, fetched.clone()));
        fetched
    }

    async fn ensure_connected(&mut self) -> Result<()> {
        if self.stream.is_some() {
            return Ok(());
        }
        if let Some(retry_at) = self.retry_at
            && Instant::now() < retry_at
        {
            bail!("waiting before retrying Discord IPC connection");
        }
        let stream = connect_discord_ipc(&self.app_id).await?;
        self.stream = Some(stream);
        self.retry_at = None;
        self.status = DiscordStatus::Connected;
        log::info!(
            "Connected to Discord Rich Presence (application {})",
            self.app_id
        );
        Ok(())
    }

    pub async fn publish(
        &mut self,
        api: &ResonanceApi,
        track: &PresenceTrack,
        position_ms: i64,
        playing: bool,
        known_artwork_url: Option<&str>,
    ) {
        let key = PresenceKey {
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            playing,
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let expected_start_ms = playing.then_some((now_ms - position_ms.max(0) as f64) as i64);

        let same_key = self.last_key.as_ref() == Some(&key);
        if same_key {
            let seek_jumped = should_refresh_for_seek(
                playing,
                track.duration_ms,
                self.last_start_ms,
                expected_start_ms,
                self.last_sent_at,
                Instant::now(),
            );
            if !seek_jumped {
                return;
            }
        }

        if let Some(retry_at) = self.retry_at
            && Instant::now() < retry_at
            && self.stream.is_none()
        {
            return;
        }

        if let Err(err) = self.ensure_connected().await {
            let msg = err.to_string();
            log::warn!("Discord Rich Presence update failed: {msg}");
            self.stream = None;
            self.status = DiscordStatus::Error(msg);
            self.retry_at = Some(Instant::now() + Duration::from_secs(15));
            return;
        }

        let artwork = match known_artwork_url {
            Some(url) => Some(url.to_string()),
            None => self.resolve_artwork(api, track).await,
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let start_ms = playing.then_some((now_ms - position_ms.max(0) as f64) as i64);
        let payload = build_set_activity_json(
            std::process::id(),
            track,
            artwork.as_deref(),
            playing,
            now_ms,
            position_ms,
        );

        let send_res = async {
            let stream = self.stream.as_mut().context("Discord IPC disconnected")?;
            send_ipc_frame(stream, OP_FRAME, &payload).await?;
            read_ipc_frame(stream).await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;

        match send_res {
            Ok(()) => {
                self.status = DiscordStatus::Connected;
                self.last_key = Some(key);
                self.last_start_ms = start_ms;
                self.last_sent_at = Some(Instant::now());
                log::info!(
                    "Discord Rich Presence updated: {} — {}",
                    track.title,
                    track.artist
                );
            }
            Err(err) => {
                let msg = err.to_string();
                log::warn!("Discord Rich Presence update failed: {msg}");
                self.stream = None;
                self.status = DiscordStatus::Error(msg);
                self.last_start_ms = None;
                self.retry_at = Some(Instant::now() + Duration::from_secs(15));
            }
        }
    }

    pub async fn clear(&mut self, disabled: bool) {
        if let Some(mut stream) = self.stream.take() {
            let payload = build_clear_activity_json(std::process::id());
            if let Err(err) = async {
                send_ipc_frame(&mut stream, OP_FRAME, &payload).await?;
                let _ = read_ipc_frame(&mut stream).await;
                let _ = send_ipc_frame(&mut stream, OP_CLOSE, b"{}").await;
                Ok::<(), anyhow::Error>(())
            }
            .await
            {
                log::warn!("Could not clear Discord Rich Presence: {err}");
            }
        }
        self.status = if disabled {
            DiscordStatus::Disabled
        } else {
            DiscordStatus::Disconnected
        };
        self.last_key = None;
        self.last_start_ms = None;
        self.last_sent_at = None;
    }
}

pub fn should_refresh_for_seek(
    playing: bool,
    duration_ms: i64,
    last_start_ms: Option<i64>,
    expected_start_ms: Option<i64>,
    last_sent_at: Option<Instant>,
    now: Instant,
) -> bool {
    if !playing || duration_ms <= 0 {
        return false;
    }
    let (Some(prev), Some(curr)) = (last_start_ms, expected_start_ms) else {
        return false;
    };
    if (curr - prev).abs() < SEEK_UPDATE_THRESHOLD_MS {
        return false;
    }
    last_sent_at
        .map(|sent| now.saturating_duration_since(sent) >= MIN_SEEK_REFRESH_INTERVAL)
        .unwrap_or(true)
}

pub fn build_set_activity_json(
    pid: u32,
    track: &PresenceTrack,
    artwork_url: Option<&str>,
    playing: bool,
    now_unix_ms: f64,
    position_ms: i64,
) -> Vec<u8> {
    let state_full = if track.album.is_empty() {
        track.artist.clone()
    } else {
        format!("{} · {}", track.artist, track.album)
    };
    let details = truncate_chars(&track.title, 128);
    let state = truncate_chars(&state_full, 128);
    let large_text_raw = if track.album.is_empty() {
        &track.title
    } else {
        &track.album
    };
    let large_text = truncate_chars(large_text_raw, 128);

    let timestamps = if playing {
        let clamped_pos = position_ms.max(0) as f64;
        let start = (now_unix_ms - clamped_pos) as i64;
        let end = (track.duration_ms > 0).then_some(start + track.duration_ms.max(1));
        Some(Timestamps { start, end })
    } else {
        None
    };

    let assets = Some(Assets {
        large_image: artwork_url,
        large_text: (!large_text.is_empty()).then_some(large_text),
    })
    .filter(|a| a.large_image.is_some() || a.large_text.is_some());

    let cmd = SetActivityCommand {
        cmd: "SET_ACTIVITY",
        args: SetActivityArgs {
            pid,
            activity: Some(Activity {
                activity_type: 2,
                status_display_type: 2,
                name: "Resonance",
                details,
                state,
                timestamps,
                assets,
                instance: true,
            }),
        },
        nonce: next_nonce(),
    };
    serde_json::to_vec(&cmd).expect("serializing Discord activity")
}

pub fn build_clear_activity_json(pid: u32) -> Vec<u8> {
    let cmd = SetActivityCommand {
        cmd: "SET_ACTIVITY",
        args: SetActivityArgs {
            pid,
            activity: None,
        },
        nonce: next_nonce(),
    };
    serde_json::to_vec(&cmd).expect("serializing Discord clear")
}

fn next_nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos}")
}

#[cfg(unix)]
fn candidate_ipc_paths() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut dirs = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty()
        {
            dirs.push(PathBuf::from(val));
        }
    }
    let tmp = PathBuf::from("/tmp");
    if !dirs.contains(&tmp) {
        dirs.push(tmp);
    }

    let mut paths = Vec::new();
    for base in dirs {
        for sub in ["", "app/com.discordapp.Discord", "snap.discord"] {
            let dir = if sub.is_empty() {
                base.clone()
            } else {
                base.join(sub)
            };
            for idx in 0..10 {
                paths.push(dir.join(format!("discord-ipc-{idx}")));
            }
        }
    }
    paths
}

#[cfg(unix)]
async fn connect_discord_ipc(app_id: &str) -> Result<IpcStream> {
    for path in candidate_ipc_paths() {
        if !path.exists() {
            continue;
        }
        if let Ok(mut stream) = tokio::net::UnixStream::connect(&path).await {
            let handshake = serde_json::to_vec(&Handshake {
                v: 1,
                client_id: app_id,
            })?;
            send_ipc_frame(&mut stream, OP_HANDSHAKE, &handshake).await?;
            let (op, _) = read_ipc_frame(&mut stream).await?;
            if op == OP_CLOSE {
                continue;
            }
            return Ok(stream);
        }
    }
    bail!("Discord IPC socket not found (is Discord running?)")
}

#[cfg(windows)]
async fn connect_discord_ipc(app_id: &str) -> Result<IpcStream> {
    use tokio::net::windows::named_pipe::ClientOptions;

    for idx in 0..10 {
        let name = format!(r"\\?\pipe\discord-ipc-{idx}");
        if let Ok(mut stream) = ClientOptions::new().open(&name) {
            let handshake = serde_json::to_vec(&Handshake {
                v: 1,
                client_id: app_id,
            })?;
            send_ipc_frame(&mut stream, OP_HANDSHAKE, &handshake).await?;
            let (op, _) = read_ipc_frame(&mut stream).await?;
            if op == OP_CLOSE {
                continue;
            }
            return Ok(stream);
        }
    }
    bail!("Discord IPC pipe not found (is Discord running?)")
}

async fn send_ipc_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    opcode: u32,
    payload: &[u8],
) -> Result<()> {
    let mut header = [0u8; 8];
    header[..4].copy_from_slice(&opcode.to_le_bytes());
    header[4..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    tokio::time::timeout(Duration::from_secs(5), async {
        stream.write_all(&header).await?;
        stream.write_all(payload).await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .context("Discord IPC write timed out")??;
    Ok(())
}

async fn read_ipc_frame<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut header))
        .await
        .context("Discord IPC read timed out")??;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1024 * 1024 {
        bail!("Discord IPC frame unexpectedly large: {len} bytes");
    }
    let mut body = vec![0u8; len];
    if len > 0 {
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut body))
            .await
            .context("Discord IPC body read timed out")??;
    }
    Ok((opcode, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn builds_listening_activity_payload() {
        let track = PresenceTrack {
            title: "To All of You".to_string(),
            artist: "Syd Matters".to_string(),
            album: "Obstacles".to_string(),
            duration_ms: 283_266,
        };
        let bytes = build_set_activity_json(
            42,
            &track,
            Some("https://img.example/cover.jpg"),
            true,
            1_700_000_000_000.0,
            10_000,
        );
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["cmd"], "SET_ACTIVITY");
        assert_eq!(v["args"]["pid"], 42);
        let act = &v["args"]["activity"];
        assert_eq!(act["type"], 2);
        assert_eq!(act["status_display_type"], 2);
        assert_eq!(act["name"], "Resonance");
        assert_eq!(act["details"], "To All of You");
        assert_eq!(act["state"], "Syd Matters · Obstacles");
        assert_eq!(act["assets"]["large_image"], "https://img.example/cover.jpg");
        assert_eq!(act["assets"]["large_text"], "Obstacles");
        assert_eq!(act["timestamps"]["start"], 1_699_999_990_000_i64);
        assert_eq!(act["timestamps"]["end"], 1_700_000_273_266_i64);
    }

    #[test]
    fn paused_and_clear_payloads_omit_timestamps_and_activity() {
        let track = PresenceTrack {
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: "".to_string(),
            duration_ms: 0,
        };
        let paused: Value = serde_json::from_slice(&build_set_activity_json(
            7,
            &track,
            None,
            false,
            1_000_000.0,
            5_000,
        ))
        .unwrap();
        assert!(paused["args"]["activity"].get("timestamps").is_none());
        assert!(paused["args"]["activity"]["assets"].get("large_image").is_none());
        assert_eq!(paused["args"]["activity"]["state"], "Artist");

        let cleared: Value = serde_json::from_slice(&build_clear_activity_json(7)).unwrap();
        assert_eq!(cleared["args"]["pid"], 7);
        assert!(cleared["args"].get("activity").is_none());
    }

    #[test]
    fn detects_seek_beyond_threshold_with_rate_limit() {
        let t0 = Instant::now();
        assert!(!should_refresh_for_seek(
            true,
            180_000,
            Some(1_000_000),
            Some(1_000_500),
            Some(t0),
            t0 + Duration::from_secs(5),
        ));
        assert!(should_refresh_for_seek(
            true,
            180_000,
            Some(1_000_000),
            Some(985_000),
            Some(t0),
            t0 + Duration::from_secs(2),
        ));
        assert!(!should_refresh_for_seek(
            true,
            180_000,
            Some(1_000_000),
            Some(985_000),
            Some(t0),
            t0 + Duration::from_millis(400),
        ));
    }
}
