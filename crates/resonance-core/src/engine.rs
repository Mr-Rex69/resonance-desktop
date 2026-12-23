use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};

use crate::api::{ListenDelivery, ListenPayload, ResonanceApi};
use crate::config::{Config, config_path, read_config, write_config};
use crate::discord::{DiscordPresence, DiscordStatus, PresenceTrack};
use crate::keyring_store;
use crate::media::{MediaEvent, MediaSource, PlatformWatcher, PlayerSnapshot};
use crate::queue::{QueuedListen, ScrobbleQueue, now_unix_secs};
use crate::updater::{self, UpdateState};

const IDLE_RESYNC_SECS: u64 = 15;
const ACTIVE_POSITION_SYNC_SECS: u64 = 4;
const NOW_PLAYING_REFRESH_SECS: u64 = 60;
const NOW_PLAYING_EXPIRY_SECS: u64 = 180;
const SIGNAL_COALESCE_MS: u64 = 15;
const MAX_ARTWORK_BYTES_CACHE: usize = 16;
const DIAG_INTERVAL_SECS: u64 = 5;
const FIRST_UPDATE_CHECK_SECS: u64 = 10;
const UPDATE_CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;

#[derive(Debug, Clone)]
pub struct TrackState {
    pub player: String,
    pub identity: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: i64,
    pub position_ms: Option<i64>,
    pub listened_at: String,
    pub elapsed_secs: f64,
    pub last_tick: Option<Instant>,
    pub submitted: bool,
}

impl TrackState {
    pub fn from_snapshot(snap: &PlayerSnapshot, now: Instant) -> Self {
        let playing = snap.status == "Playing";
        Self {
            player: snap.player.clone(),
            identity: snap.identity.clone(),
            artist: snap.artist.clone(),
            title: snap.title.clone(),
            album: snap.album.clone(),
            duration_ms: snap.duration_ms,
            position_ms: snap.position_ms,
            listened_at: Utc::now().to_rfc3339(),
            elapsed_secs: 0.0,
            last_tick: playing.then_some(now),
            submitted: false,
        }
    }

    pub fn matches_snapshot(&self, snap: &PlayerSnapshot) -> bool {
        self.player == snap.player && self.artist == snap.artist && self.title == snap.title
    }

    pub fn threshold_secs(&self) -> f64 {
        scrobble_threshold_secs(self.duration_ms)
    }

    pub fn accumulate(&mut self, now: Instant, playing: bool) {
        if let Some(prev) = self.last_tick {
            let delta = now.saturating_duration_since(prev);
            self.elapsed_secs += delta.as_secs_f64();
            if let Some(ref mut pos) = self.position_ms {
                *pos += delta.as_millis() as i64;
            }
        }
        self.last_tick = playing.then_some(now);
    }

    pub fn sync_position(&mut self, snap_pos_ms: Option<i64>) {
        if let Some(pos) = snap_pos_ms {
            self.position_ms = Some(pos.max(0));
        }
    }

    pub fn effective_position_ms(&self) -> i64 {
        self.position_ms
            .unwrap_or_else(|| (self.elapsed_secs * 1000.0) as i64)
            .max(0)
    }

    pub fn remaining_until_scrobble(&self) -> Option<Duration> {
        if self.submitted || self.last_tick.is_none() {
            return None;
        }
        let remaining = (self.threshold_secs() - self.elapsed_secs).max(0.0);
        Some(Duration::from_secs_f64(remaining + 0.01))
    }

    pub fn to_presence_track(&self) -> PresenceTrack {
        PresenceTrack {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            duration_ms: self.duration_ms,
        }
    }

    pub fn to_snapshot(&self, captured_at: Instant) -> TrackSnapshot {
        TrackSnapshot {
            player: self.player.clone(),
            identity: self.identity.clone(),
            artist: self.artist.clone(),
            title: self.title.clone(),
            album: self.album.clone(),
            duration_ms: self.duration_ms,
            position_ms: self.effective_position_ms(),
            playing: self.last_tick.is_some(),
            elapsed_secs: self.elapsed_secs,
            threshold_secs: self.threshold_secs(),
            submitted: self.submitted,
            captured_at,
        }
    }
}

pub fn scrobble_threshold_secs(duration_ms: i64) -> f64 {
    if duration_ms > 0 {
        (duration_ms as f64 / 2000.0).min(240.0)
    } else {
        240.0
    }
}

#[derive(Debug, Clone)]
pub struct TrackSnapshot {
    pub player: String,
    pub identity: String,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: i64,
    pub position_ms: i64,
    pub playing: bool,
    pub elapsed_secs: f64,
    pub threshold_secs: f64,
    pub submitted: bool,
    pub captured_at: Instant,
}

impl TrackSnapshot {
    pub fn interpolated_position_ms(&self) -> i64 {
        let base = if self.playing {
            self.position_ms + self.captured_at.elapsed().as_millis() as i64
        } else {
            self.position_ms
        };
        if self.duration_ms > 0 {
            base.clamp(0, self.duration_ms)
        } else {
            base.max(0)
        }
    }

    pub fn interpolated_elapsed_secs(&self) -> f64 {
        if self.playing {
            self.elapsed_secs + self.captured_at.elapsed().as_secs_f64()
        } else {
            self.elapsed_secs
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineSnapshot {
    pub config: Config,
    pub logged_in: bool,
    pub current_track: Option<TrackSnapshot>,
    pub artwork_key: Option<(String, String, String)>,
    pub artwork_bytes: Option<Arc<Vec<u8>>>,
    pub discord_status: DiscordStatus,
    pub now_playing_active: bool,
    pub media_error: Option<String>,
    pub last_auth_error: Option<String>,
    pub auth_busy: bool,
    pub queued_count: usize,
    pub queued_items: Vec<QueuedListen>,
    pub available_sources: Vec<MediaSource>,
    pub update_state: UpdateState,
    pub memory_bytes: u64,
    pub private_memory_bytes: u64,
    pub cpu_percent: f32,
    pub uptime_secs: u64,
}

impl Default for EngineSnapshot {
    fn default() -> Self {
        Self {
            config: Config::default(),
            logged_in: false,
            current_track: None,
            artwork_key: None,
            artwork_bytes: None,
            discord_status: DiscordStatus::Disconnected,
            now_playing_active: false,
            media_error: None,
            last_auth_error: None,
            auth_busy: false,
            queued_count: 0,
            queued_items: Vec::new(),
            available_sources: Vec::new(),
            update_state: UpdateState::Idle,
            memory_bytes: 0,
            private_memory_bytes: 0,
            cpu_percent: 0.0,
            uptime_secs: 0,
        }
    }
}

#[derive(Debug)]
pub enum EngineCommand {
    Login {
        base_url: String,
        username: String,
        password: String,
    },
    Logout,
    UpdateConfig(Config),
    RefreshSources,
    RetryQueueNow,
    SetDiagnosticsActive(bool),
    CheckForUpdates,
    DownloadUpdate,
    InstallUpdate(oneshot::Sender<Result<bool>>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct EngineHandle {
    tx: mpsc::Sender<EngineCommand>,
}

impl EngineHandle {
    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.tx.try_send(cmd);
    }

    pub async fn install_update(&self) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(EngineCommand::InstallUpdate(tx))
            .await
            .map_err(|_| anyhow::anyhow!("engine stopped"))?;
        rx.await.map_err(|_| anyhow::anyhow!("update aborted"))?
    }

    pub async fn shutdown(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self.tx.send(EngineCommand::Shutdown(ack_tx)).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(4), ack_rx).await;
        }
    }
}

#[derive(Debug, Clone)]
enum PresenceCommand {
    Update {
        track: PresenceTrack,
        position_ms: i64,
        playing: bool,
        share_now_playing: bool,
        discord_enabled: bool,
        discord_app_id: String,
        username: Option<String>,
        token: Option<String>,
        base_url: String,
    },
    Clear {
        discord_enabled: bool,
        username: Option<String>,
        token: Option<String>,
        base_url: String,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
struct PresenceFeedback {
    discord_status: DiscordStatus,
    now_playing_active: bool,
    artwork_key: Option<(String, String, String)>,
    artwork_bytes: Option<Arc<Vec<u8>>>,
}

#[derive(Clone)]
struct AuthState {
    username: String,
    token: String,
    base_url: String,
}

pub fn spawn_engine(
    rt: &tokio::runtime::Handle,
    on_update: impl Fn() + Send + Sync + 'static,
) -> (EngineHandle, watch::Receiver<EngineSnapshot>) {
    let initial_cfg = read_config().unwrap_or_default();
    let initial_snap = EngineSnapshot {
        config: initial_cfg.clone(),
        discord_status: if initial_cfg.discord_enabled {
            DiscordStatus::Disconnected
        } else {
            DiscordStatus::Disabled
        },
        ..Default::default()
    };

    let (cmd_tx, cmd_rx) = mpsc::channel(32);
    let (snap_tx, snap_rx) = watch::channel(initial_snap);
    let notify_ui = Arc::new(on_update);

    rt.spawn(async move {
        if let Err(err) = run_engine(cmd_rx, snap_tx, notify_ui).await {
            log::error!("Engine exited with error: {err}");
        }
    });

    (EngineHandle { tx: cmd_tx }, snap_rx)
}

async fn run_engine(
    mut cmd_rx: mpsc::Receiver<EngineCommand>,
    snap_tx: watch::Sender<EngineSnapshot>,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
) -> Result<()> {
    let started_at = Instant::now();
    updater::clear_updates_dir();

    let mut cfg = read_config().unwrap_or_default();
    let mut auth = load_auth_from_keyring(&cfg);
    let mut api = ResonanceApi::new(cfg.effective_base_url())?;

    let queue = Arc::new(Mutex::new(ScrobbleQueue::open_default()?));
    let queue_notify = Arc::new(Notify::new());
    let auth_slot: Arc<Mutex<Option<AuthState>>> = Arc::new(Mutex::new(auth.clone()));
    let delivery_changed = Arc::new(Notify::new());

    if queue.lock().await.has_pending() && auth.is_some() {
        queue_notify.notify_one();
    }

    spawn_delivery_worker(
        Arc::clone(&queue),
        Arc::clone(&auth_slot),
        Arc::clone(&queue_notify),
        Arc::clone(&delivery_changed),
    );

    let (presence_tx, mut feedback_rx, ack_rx_holder) = spawn_presence_worker();
    let (update_tx, mut update_rx) = mpsc::channel::<UpdateState>(16);

    // Schedule initial and periodic GitHub update checks.
    {
        let tx = update_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(FIRST_UPDATE_CHECK_SECS)).await;
            loop {
                spawn_update_check(tx.clone());
                tokio::time::sleep(Duration::from_secs(UPDATE_CHECK_INTERVAL_SECS)).await;
            }
        });
    }

    let (mut watcher, mut media_rx, mut media_error) = match PlatformWatcher::connect().await {
        Ok((w, rx)) => (Some(w), Some(rx), None),
        Err(err) => {
            log::error!("Media watcher unavailable: {err}");
            (None, None, Some(err.to_string()))
        }
    };

    let available_sources = if let Some(ref mut w) = watcher {
        w.list_sources().await
    } else {
        Vec::new()
    };

    let mut diag = DiagnosticsSampler::new();
    let mut diagnostics_active = false;

    let mut state = EngineSnapshot {
        config: cfg.clone(),
        logged_in: auth.is_some(),
        discord_status: if cfg.discord_enabled {
            DiscordStatus::Disconnected
        } else {
            DiscordStatus::Disabled
        },
        media_error: media_error.take(),
        available_sources,
        uptime_secs: 0,
        ..Default::default()
    };
    refresh_queue_state(&queue, &mut state).await;
    push_snapshot(&snap_tx, &notify_ui, &state);

    let mut active: Option<TrackState> = None;
    let mut last_presence_refresh: Option<Instant> = None;
    let mut should_poll_media = watcher.is_some();
    let mut last_diag = Instant::now();
    let mut pending_shutdown_ack: Option<oneshot::Sender<()>> = None;

    loop {
        if should_poll_media {
            should_poll_media = false;
            let now = Instant::now();
            let snap = if let Some(ref mut w) = watcher {
                w.current_snapshot(&cfg.allowed_players, &cfg.allowed_domains)
                    .await
            } else {
                None
            };

            match snap {
                Some(snap) => {
                    let is_new = active
                        .as_ref()
                        .map(|t| !t.matches_snapshot(&snap))
                        .unwrap_or(true);
                    if is_new {
                        let t = TrackState::from_snapshot(&snap, now);
                        log::info!("Now playing: {} — {}", t.title, t.artist);
                        active = Some(t);
                    }
                    let playing = snap.status == "Playing";
                    if let Some(ref mut track) = active {
                        let was_playing = track.last_tick.is_some();
                        track.accumulate(now, playing);
                        if !is_new {
                            track.sync_position(snap.position_ms);
                        }
                        if auth.is_some() {
                            maybe_enqueue_scrobble(
                                track,
                                playing || was_playing,
                                &queue,
                                &queue_notify,
                            )
                            .await;
                        }
                        send_presence_update(&presence_tx, track, playing, &cfg, auth.as_ref());
                        if cfg.share_now_playing && playing && auth.is_some() {
                            last_presence_refresh.get_or_insert(now);
                        } else {
                            last_presence_refresh = None;
                        }
                        state.current_track = Some(track.to_snapshot(now));
                    }
                }
                None => {
                    if active.is_some() {
                        send_presence_clear(&presence_tx, &cfg, auth.as_ref());
                    }
                    active = None;
                    state.current_track = None;
                    state.artwork_key = None;
                    state.artwork_bytes = None;
                    last_presence_refresh = None;
                }
            }
            refresh_queue_state(&queue, &mut state).await;
            push_snapshot(&snap_tx, &notify_ui, &state);
        } else if let Some(ref mut track) = active {
            let now = Instant::now();
            let playing = track.last_tick.is_some();
            track.accumulate(now, playing);
            if auth.is_some() {
                maybe_enqueue_scrobble(track, playing, &queue, &queue_notify).await;
            }
            if cfg.share_now_playing
                && auth.is_some()
                && playing
                && last_presence_refresh
                    .map(|t| {
                        now.saturating_duration_since(t)
                            >= Duration::from_secs(NOW_PLAYING_REFRESH_SECS)
                    })
                    .unwrap_or(true)
            {
                send_presence_update(&presence_tx, track, true, &cfg, auth.as_ref());
                last_presence_refresh = Some(now);
            }
            state.current_track = Some(track.to_snapshot(now));
            refresh_queue_state(&queue, &mut state).await;
            push_snapshot(&snap_tx, &notify_ui, &state);
        }

        if diagnostics_active && last_diag.elapsed() >= Duration::from_secs(DIAG_INTERVAL_SECS) {
            last_diag = Instant::now();
            diag.refresh(started_at, &mut state);
            push_snapshot(&snap_tx, &notify_ui, &state);
        }

        let scrobble_sleep = active
            .as_ref()
            .and_then(|t| t.remaining_until_scrobble())
            .unwrap_or_else(|| Duration::from_secs(86_400));

        let is_playing = active.as_ref().and_then(|t| t.last_tick).is_some();
        let resync_sleep = if watcher.is_some() {
            if is_playing {
                Duration::from_secs(ACTIVE_POSITION_SYNC_SECS)
            } else {
                Duration::from_secs(IDLE_RESYNC_SECS)
            }
        } else {
            Duration::from_secs(30)
        };

        let np_sleep = if cfg.share_now_playing && auth.is_some() && is_playing {
            match last_presence_refresh {
                Some(t) => Duration::from_secs(NOW_PLAYING_REFRESH_SECS)
                    .saturating_sub(t.elapsed())
                    .max(Duration::from_millis(100)),
                None => Duration::from_secs(NOW_PLAYING_REFRESH_SECS),
            }
        } else {
            Duration::from_secs(86_400)
        };

        let diag_sleep = if diagnostics_active {
            Duration::from_secs(DIAG_INTERVAL_SECS)
                .saturating_sub(last_diag.elapsed())
                .max(Duration::from_millis(100))
        } else {
            Duration::from_secs(86_400)
        };

        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                match cmd {
                    EngineCommand::Login { base_url, username, password } => {
                        state.auth_busy = true;
                        state.last_auth_error = None;
                        push_snapshot(&snap_tx, &notify_ui, &state);

                        let login_res = async {
                            let new_api = ResonanceApi::new(&base_url)?;
                            let resp = new_api.login(&username, &password).await?;
                            Ok::<_, anyhow::Error>((new_api, resp))
                        }.await;

                        state.auth_busy = false;
                        match login_res {
                            Ok((new_api, resp)) => {
                                if let Err(err) = keyring_store::set_token(&resp.user.username, &resp.token) {
                                    state.last_auth_error = Some(err.to_string());
                                    log::error!("Keyring write failed: {err}");
                                } else {
                                    cfg.username = Some(resp.user.username.clone());
                                    cfg.base_url = new_api.base_url().to_string();
                                    let _ = write_config(&cfg);
                                    api = new_api;
                                    let new_auth = AuthState {
                                        username: resp.user.username.clone(),
                                        token: resp.token,
                                        base_url: cfg.base_url.clone(),
                                    };
                                    auth = Some(new_auth.clone());
                                    *auth_slot.lock().await = Some(new_auth);
                                    state.config = cfg.clone();
                                    state.logged_in = true;
                                    state.last_auth_error = None;
                                    log::info!("Signed in as {}", resp.user.username);
                                    if queue.lock().await.has_pending() {
                                        queue_notify.notify_one();
                                    }
                                    should_poll_media = watcher.is_some();
                                }
                            }
                            Err(err) => {
                                state.last_auth_error = Some(err.to_string());
                                log::warn!("Sign in failed: {err}");
                            }
                        }
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                    EngineCommand::Logout => {
                        if let Some(ref prev_auth) = auth {
                            let _ = keyring_store::delete_token(&prev_auth.username);
                        }
                        send_presence_clear(&presence_tx, &cfg, auth.as_ref());
                        auth = None;
                        *auth_slot.lock().await = None;
                        cfg.username = None;
                        let _ = write_config(&cfg);
                        state.config = cfg.clone();
                        state.logged_in = false;
                        state.now_playing_active = false;
                        state.last_auth_error = None;
                        last_presence_refresh = None;
                        log::info!("Signed out");
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                    EngineCommand::UpdateConfig(next_cfg) => {
                        let base_changed = next_cfg.effective_base_url() != cfg.effective_base_url();
                        let discord_changed = next_cfg.discord_enabled != cfg.discord_enabled
                            || next_cfg.effective_discord_app_id() != cfg.effective_discord_app_id();
                        let np_changed = next_cfg.share_now_playing != cfg.share_now_playing;
                        let filters_changed = next_cfg.allowed_players != cfg.allowed_players
                            || next_cfg.allowed_domains != cfg.allowed_domains;

                        cfg = next_cfg;
                        if let Err(err) = write_config(&cfg) {
                            log::error!("Failed to save config at {}: {err}", config_path().display());
                        }
                        if base_changed && let Ok(new_api) = ResonanceApi::new(cfg.effective_base_url()) {
                            api = new_api;
                            if let Some(ref mut a) = auth {
                                a.base_url = api.base_url().to_string();
                                *auth_slot.lock().await = Some(a.clone());
                            }
                        }
                        if !cfg.discord_enabled {
                            state.discord_status = DiscordStatus::Disabled;
                        } else if discord_changed {
                            state.discord_status = DiscordStatus::Disconnected;
                        }
                        state.config = cfg.clone();
                        if filters_changed {
                            should_poll_media = watcher.is_some();
                        } else if discord_changed || np_changed {
                            if let Some(ref track) = active {
                                let playing = track.last_tick.is_some();
                                send_presence_update(&presence_tx, track, playing, &cfg, auth.as_ref());
                                if cfg.share_now_playing && playing && auth.is_some() {
                                    last_presence_refresh = Some(Instant::now());
                                } else {
                                    last_presence_refresh = None;
                                }
                            } else {
                                send_presence_clear(&presence_tx, &cfg, auth.as_ref());
                            }
                        }
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                    EngineCommand::RefreshSources => {
                        if let Some(ref mut w) = watcher {
                            state.available_sources = w.list_sources().await;
                        } else {
                            match PlatformWatcher::connect().await {
                                Ok((mut w, rx)) => {
                                    state.available_sources = w.list_sources().await;
                                    watcher = Some(w);
                                    media_rx = Some(rx);
                                    state.media_error = None;
                                    should_poll_media = true;
                                }
                                Err(err) => {
                                    state.media_error = Some(err.to_string());
                                }
                            }
                        }
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                    EngineCommand::RetryQueueNow => {
                        let mut q = queue.lock().await;
                        if let Err(err) = q.retry_all_now() {
                            log::error!("Failed to reset queue retry times: {err}");
                        } else {
                            log::info!("Retrying queued scrobbles now");
                        }
                        drop(q);
                        queue_notify.notify_one();
                        refresh_queue_state(&queue, &mut state).await;
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                    EngineCommand::SetDiagnosticsActive(active_flag) => {
                        diagnostics_active = active_flag;
                        if active_flag {
                            last_diag = Instant::now();
                            diag.refresh(started_at, &mut state);
                            push_snapshot(&snap_tx, &notify_ui, &state);
                        }
                    }
                    EngineCommand::CheckForUpdates => {
                        if !matches!(state.update_state, UpdateState::Checking | UpdateState::Downloading { .. }) {
                            state.update_state = UpdateState::Checking;
                            push_snapshot(&snap_tx, &notify_ui, &state);
                            spawn_update_check(update_tx.clone());
                        }
                    }
                    EngineCommand::DownloadUpdate => {
                        if let UpdateState::Available(ref info) = state.update_state
                            && let Some(ref asset) = info.asset
                        {
                            let version = info.version.clone();
                            let asset = asset.clone();
                            state.update_state = UpdateState::Downloading {
                                version: version.clone(),
                                fraction: 0.0,
                            };
                            push_snapshot(&snap_tx, &notify_ui, &state);
                            let tx = update_tx.clone();
                            tokio::spawn(async move {
                                let tx_prog = tx.clone();
                                let ver_prog = version.clone();
                                match updater::download_update(&asset, move |frac| {
                                    let _ = tx_prog.try_send(UpdateState::Downloading {
                                        version: ver_prog.clone(),
                                        fraction: frac,
                                    });
                                })
                                .await
                                {
                                    Ok(path) => {
                                        log::info!("Update {version} downloaded to {}", path.display());
                                        let _ = tx
                                            .send(UpdateState::Ready { version, path })
                                            .await;
                                    }
                                    Err(err) => {
                                        log::warn!("Update download failed: {err}");
                                        let _ = tx.send(UpdateState::Failed(err.to_string())).await;
                                    }
                                }
                            });
                        }
                    }
                    EngineCommand::InstallUpdate(ack) => {
                        let result = match &state.update_state {
                            UpdateState::Ready { path, .. } => updater::apply_update(path),
                            _ => Err(anyhow::anyhow!("No downloaded update ready")),
                        };
                        if let Err(ref err) = result {
                            state.update_state = UpdateState::Failed(err.to_string());
                            push_snapshot(&snap_tx, &notify_ui, &state);
                        }
                        let _ = ack.send(result);
                    }
                    EngineCommand::Shutdown(ack) => {
                        pending_shutdown_ack = Some(ack);
                        break;
                    }
                }
            }
            maybe_ev = recv_media(&mut media_rx) => {
                match maybe_ev {
                    Some(ev) => {
                        if let Some(ref mut w) = watcher {
                            w.handle_event(ev);
                        }
                        tokio::time::sleep(Duration::from_millis(SIGNAL_COALESCE_MS)).await;
                        if let Some(ref mut rx) = media_rx {
                            while let Ok(extra) = rx.try_recv() {
                                if let Some(ref mut w) = watcher {
                                    w.handle_event(extra);
                                }
                            }
                        }
                        should_poll_media = true;
                    }
                    None => {
                        media_rx = None;
                        watcher = None;
                        state.media_error = Some("Media watcher stream closed".to_string());
                        push_snapshot(&snap_tx, &notify_ui, &state);
                    }
                }
            }
            Some(fb) = feedback_rx.recv() => {
                state.discord_status = if cfg.discord_enabled {
                    fb.discord_status
                } else {
                    DiscordStatus::Disabled
                };
                state.now_playing_active = fb.now_playing_active;
                if let (Some(fb_key), Some(cur)) = (&fb.artwork_key, &state.current_track) {
                    let cur_key = (cur.artist.clone(), cur.title.clone(), cur.album.clone());
                    if &cur_key == fb_key {
                        state.artwork_key = Some(fb_key.clone());
                        state.artwork_bytes = fb.artwork_bytes;
                    }
                }
                push_snapshot(&snap_tx, &notify_ui, &state);
            }
            Some(next_upd) = update_rx.recv() => {
                state.update_state = next_upd;
                push_snapshot(&snap_tx, &notify_ui, &state);
            }
            _ = delivery_changed.notified() => {
                refresh_queue_state(&queue, &mut state).await;
                push_snapshot(&snap_tx, &notify_ui, &state);
            }
            _ = tokio::time::sleep(scrobble_sleep) => {
                should_poll_media = watcher.is_some();
            }
            _ = tokio::time::sleep(np_sleep) => {}
            _ = tokio::time::sleep(resync_sleep) => {
                should_poll_media = watcher.is_some();
            }
            _ = tokio::time::sleep(diag_sleep) => {}
        }
        let _ = &api;
    }

    let _ = presence_tx.send(PresenceCommand::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), ack_rx_holder).await;
    if let Some(ack) = pending_shutdown_ack {
        let _ = ack.send(());
    }
    Ok(())
}

async fn recv_media(rx: &mut Option<mpsc::Receiver<MediaEvent>>) -> Option<MediaEvent> {
    match rx {
        Some(inner) => inner.recv().await,
        None => std::future::pending().await,
    }
}

fn load_auth_from_keyring(cfg: &Config) -> Option<AuthState> {
    let username = cfg.username.as_deref()?.trim();
    if username.is_empty() {
        return None;
    }
    match keyring_store::get_token(username) {
        Ok(Some(token)) => Some(AuthState {
            username: username.to_string(),
            token,
            base_url: cfg.effective_base_url().to_string(),
        }),
        Ok(None) => None,
        Err(err) => {
            log::warn!("Could not read saved session from keyring: {err}");
            None
        }
    }
}

fn send_presence_update(
    tx: &mpsc::Sender<PresenceCommand>,
    track: &TrackState,
    playing: bool,
    cfg: &Config,
    auth: Option<&AuthState>,
) {
    let _ = tx.try_send(PresenceCommand::Update {
        track: track.to_presence_track(),
        position_ms: track.effective_position_ms(),
        playing,
        share_now_playing: cfg.share_now_playing,
        discord_enabled: cfg.discord_enabled,
        discord_app_id: cfg.effective_discord_app_id().to_string(),
        username: auth.map(|a| a.username.clone()),
        token: auth.map(|a| a.token.clone()),
        base_url: cfg.effective_base_url().to_string(),
    });
}

fn send_presence_clear(
    tx: &mpsc::Sender<PresenceCommand>,
    cfg: &Config,
    auth: Option<&AuthState>,
) {
    let _ = tx.try_send(PresenceCommand::Clear {
        discord_enabled: cfg.discord_enabled,
        username: auth.map(|a| a.username.clone()),
        token: auth.map(|a| a.token.clone()),
        base_url: cfg.effective_base_url().to_string(),
    });
}

fn spawn_presence_worker() -> (
    mpsc::Sender<PresenceCommand>,
    mpsc::Receiver<PresenceFeedback>,
    oneshot::Receiver<()>,
) {
    let (tx, mut rx) = mpsc::channel::<PresenceCommand>(24);
    let (fb_tx, fb_rx) = mpsc::channel::<PresenceFeedback>(24);
    let (done_tx, done_rx) = oneshot::channel();

    tokio::spawn(async move {
        let mut api: Option<ResonanceApi> = None;
        let mut api_base = String::new();
        let mut discord = DiscordPresence::new(String::new(), String::new());
        let mut remote_active = false;
        let mut last_remote_auth: Option<(String, String, String)> = None;
        let mut last_active_track: Option<PresenceTrack> = None;
        let mut last_remote_key: Option<(String, String, String)> = None;
        let mut last_remote_at: Option<Instant> = None;
        let mut art_bytes_cache: VecDeque<((String, String, String), Option<Arc<Vec<u8>>>)> =
            VecDeque::with_capacity(MAX_ARTWORK_BYTES_CACHE);

        while let Some(mut cmd) = rx.recv().await {
            if !matches!(cmd, PresenceCommand::Shutdown) {
                while let Ok(next) = rx.try_recv() {
                    let is_shutdown = matches!(next, PresenceCommand::Shutdown);
                    cmd = next;
                    if is_shutdown {
                        break;
                    }
                }
            }

            match cmd {
                PresenceCommand::Shutdown => {
                    if remote_active
                        && let (Some(prev), Some((u, t, base))) =
                            (&last_active_track, &last_remote_auth)
                    {
                        if let Ok(client) = ResonanceApi::new(base) {
                            let _ = client
                                .publish_now_playing(u, t, &prev.artist, &prev.title, &prev.album, 1)
                                .await;
                        }
                    }
                    discord.clear(false).await;
                    let _ = done_tx.send(());
                    break;
                }
                PresenceCommand::Update {
                    track,
                    position_ms,
                    playing,
                    share_now_playing,
                    discord_enabled,
                    discord_app_id,
                    username,
                    token,
                    base_url,
                } => {
                    if api.is_none() || api_base != base_url {
                        api = ResonanceApi::new(&base_url).ok();
                        api_base = base_url.clone();
                    }

                    let art_key = (
                        track.artist.clone(),
                        track.title.clone(),
                        track.album.clone(),
                    );
                    let mut art_url: Option<String> = None;
                    let mut art_bytes: Option<Arc<Vec<u8>>> = None;

                    if let Some((_, cached)) = art_bytes_cache.iter().find(|(k, _)| k == &art_key) {
                        art_bytes = cached.clone();
                    } else if let (Some(client), Some(tok)) = (&api, &token) {
                        art_url = client
                            .fetch_artwork(tok, &track.artist, &track.title, &track.album)
                            .await;
                        if let Some(ref url) = art_url {
                            art_bytes = client.fetch_image_bytes(url).await.map(Arc::new);
                        }
                        if art_bytes_cache.len() >= MAX_ARTWORK_BYTES_CACHE {
                            art_bytes_cache.pop_front();
                        }
                        art_bytes_cache.push_back((art_key.clone(), art_bytes.clone()));
                    }

                    if discord_enabled {
                        discord.set_app_id(discord_app_id);
                        discord.set_token(token.clone().unwrap_or_default());
                        if let Some(ref client) = api {
                            discord
                                .publish(client, &track, position_ms, playing, art_url.as_deref())
                                .await;
                        }
                    } else {
                        discord.clear(true).await;
                    }

                    if let (Some(client), Some(u), Some(t)) = (&api, &username, &token) {
                        if share_now_playing && playing {
                            let needs_refresh = last_remote_key.as_ref() != Some(&art_key)
                                || last_remote_at
                                    .map(|ts| {
                                        ts.elapsed() >= Duration::from_secs(NOW_PLAYING_REFRESH_SECS)
                                    })
                                    .unwrap_or(true);
                            if needs_refresh {
                                match client
                                    .publish_now_playing(
                                        u,
                                        t,
                                        &track.artist,
                                        &track.title,
                                        &track.album,
                                        NOW_PLAYING_EXPIRY_SECS,
                                    )
                                    .await
                                {
                                    Ok(()) => {
                                        remote_active = true;
                                        last_remote_auth =
                                            Some((u.clone(), t.clone(), base_url.clone()));
                                        last_remote_key = Some(art_key.clone());
                                        last_remote_at = Some(Instant::now());
                                        log::info!(
                                            "Published Now Playing: {} — {}",
                                            track.title,
                                            track.artist
                                        );
                                    }
                                    Err(err) => {
                                        log::warn!("Could not publish Now Playing: {err}");
                                    }
                                }
                            }
                        } else if remote_active {
                            let _ = client
                                .publish_now_playing(
                                    u,
                                    t,
                                    &track.artist,
                                    &track.title,
                                    &track.album,
                                    1,
                                )
                                .await;
                            remote_active = false;
                            last_remote_key = None;
                            last_remote_at = None;
                        }
                    } else if remote_active {
                        if let (Some(prev), Some((u, t, base))) =
                            (&last_active_track, &last_remote_auth)
                            && let Ok(client) = ResonanceApi::new(base)
                        {
                            let _ = client
                                .publish_now_playing(u, t, &prev.artist, &prev.title, &prev.album, 1)
                                .await;
                        }
                        remote_active = false;
                        last_remote_key = None;
                        last_remote_at = None;
                    }

                    last_active_track = Some(track);
                    let _ = fb_tx.try_send(PresenceFeedback {
                        discord_status: discord.status(),
                        now_playing_active: remote_active,
                        artwork_key: Some(art_key),
                        artwork_bytes: art_bytes,
                    });
                }
                PresenceCommand::Clear {
                    discord_enabled,
                    username,
                    token,
                    base_url,
                } => {
                    discord.clear(!discord_enabled).await;
                    if remote_active && let Some(ref prev) = last_active_track {
                        let creds = match (username, token) {
                            (Some(u), Some(t)) => Some((u, t, base_url)),
                            _ => last_remote_auth.clone(),
                        };
                        if let Some((u, t, base)) = creds
                            && let Ok(client) = ResonanceApi::new(&base)
                        {
                            let _ = client
                                .publish_now_playing(&u, &t, &prev.artist, &prev.title, &prev.album, 1)
                                .await;
                        }
                    }
                    remote_active = false;
                    last_remote_key = None;
                    last_remote_at = None;
                    last_active_track = None;
                    let _ = fb_tx.try_send(PresenceFeedback {
                        discord_status: discord.status(),
                        now_playing_active: false,
                        artwork_key: None,
                        artwork_bytes: None,
                    });
                }
            }
        }
    });

    (tx, fb_rx, done_rx)
}

fn spawn_delivery_worker(
    queue: Arc<Mutex<ScrobbleQueue>>,
    auth_slot: Arc<Mutex<Option<AuthState>>>,
    notify: Arc<Notify>,
    delivery_changed: Arc<Notify>,
) {
    tokio::spawn(async move {
        let mut cached_api: Option<(String, ResonanceApi)> = None;
        loop {
            let auth = auth_slot.lock().await.clone();
            let Some(auth) = auth else {
                notify.notified().await;
                continue;
            };

            let api = match &cached_api {
                Some((base, client)) if base == &auth.base_url => client.clone(),
                _ => match ResonanceApi::new(&auth.base_url) {
                    Ok(client) => {
                        cached_api = Some((auth.base_url.clone(), client.clone()));
                        client
                    }
                    Err(err) => {
                        log::error!("Failed to initialize API client: {err}");
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        continue;
                    }
                },
            };

            let sleep_dur = {
                let mut q = queue.lock().await;
                let now = now_unix_secs();
                match q.due_batch(now, 10) {
                    Ok(batch) if !batch.is_empty() => {
                        drop(q);
                        for item in batch {
                            let payload = ListenPayload {
                                artist: &item.artist,
                                track: &item.title,
                                listened_at: &item.listened_at,
                                album: item.album.as_deref(),
                                duration_ms: item.duration_ms,
                            };
                            match api
                                .submit_listen(&auth.username, &auth.token, &payload)
                                .await
                            {
                                ListenDelivery::Delivered => {
                                    let mut q = queue.lock().await;
                                    if let Err(err) = q.mark_delivered(item.id) {
                                        log::error!("Failed to delete delivered scrobble: {err}");
                                    } else {
                                        log::info!("Scrobbled {} — {}", item.title, item.artist);
                                        delivery_changed.notify_one();
                                    }
                                }
                                ListenDelivery::PermanentClientError { status, body } => {
                                    log::error!(
                                        "Scrobble rejected ({status}); keeping it queued: {body}"
                                    );
                                    let mut q = queue.lock().await;
                                    let _ = q.mark_failed(
                                        item.id,
                                        item.attempts,
                                        now_unix_secs(),
                                        true,
                                    );
                                    delivery_changed.notify_one();
                                }
                                ListenDelivery::TransientError { message } => {
                                    log::warn!(
                                        "Scrobble delivery failed; retrying later: {message}"
                                    );
                                    let mut q = queue.lock().await;
                                    let _ = q.mark_failed(
                                        item.id,
                                        item.attempts,
                                        now_unix_secs(),
                                        false,
                                    );
                                    delivery_changed.notify_one();
                                }
                            }
                        }
                        continue;
                    }
                    Ok(_) => match q.next_retry_after() {
                        Ok(Some(retry_at)) => {
                            Some(Duration::from_secs_f64((retry_at - now).max(0.5)))
                        }
                        _ => None,
                    },
                    Err(err) => {
                        log::error!("Queue read error: {err}");
                        Some(Duration::from_secs(15))
                    }
                }
            };

            match sleep_dur {
                Some(dur) => {
                    tokio::select! {
                        _ = tokio::time::sleep(dur) => {}
                        _ = notify.notified() => {}
                    }
                }
                None => {
                    notify.notified().await;
                }
            }
        }
    });
}

async fn maybe_enqueue_scrobble(
    track: &mut TrackState,
    allow_submit: bool,
    queue: &Mutex<ScrobbleQueue>,
    queue_notify: &Notify,
) {
    if allow_submit && !track.submitted && track.elapsed_secs >= track.threshold_secs() {
        let mut q = queue.lock().await;
        if let Err(err) = q.add(
            &track.artist,
            &track.title,
            &track.album,
            &track.listened_at,
            track.duration_ms,
        ) {
            log::error!("Failed to queue scrobble: {err}");
        } else {
            track.submitted = true;
            log::info!("Queued scrobble: {} — {}", track.title, track.artist);
            queue_notify.notify_one();
        }
    }
}

async fn refresh_queue_state(queue: &Mutex<ScrobbleQueue>, state: &mut EngineSnapshot) {
    let q = queue.lock().await;
    state.queued_count = q.pending_count().unwrap_or(0).max(0) as usize;
    state.queued_items = q.list_pending(50).unwrap_or_default();
}

fn spawn_update_check(tx: mpsc::Sender<UpdateState>) {
    tokio::spawn(async move {
        match updater::check_for_update().await {
            Ok(Some(info)) => {
                log::info!("Update available: v{}", info.version);
                let _ = tx.send(UpdateState::Available(info)).await;
            }
            Ok(None) => {
                let _ = tx.send(UpdateState::UpToDate).await;
            }
            Err(err) => {
                log::debug!("Update check failed: {err}");
                let _ = tx.send(UpdateState::Failed(err.to_string())).await;
            }
        }
    });
}

#[cfg(target_os = "linux")]
struct DiagnosticsSampler {
    last_cpu_secs: f64,
    last_wall: Instant,
}

#[cfg(target_os = "linux")]
impl DiagnosticsSampler {
    fn new() -> Self {
        Self {
            last_cpu_secs: read_proc_cpu_secs(),
            last_wall: Instant::now(),
        }
    }

    fn refresh(&mut self, started_at: Instant, state: &mut EngineSnapshot) {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let mut rss_kb: u64 = 0;
            let mut anon_kb: u64 = 0;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    rss_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("RssAnon:") {
                    anon_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                }
            }
            state.memory_bytes = rss_kb * 1024;
            state.private_memory_bytes = anon_kb * 1024;
        }
        let now_cpu = read_proc_cpu_secs();
        let now_wall = Instant::now();
        let wall_delta = now_wall.saturating_duration_since(self.last_wall).as_secs_f64();
        if wall_delta > 0.05 {
            state.cpu_percent = (((now_cpu - self.last_cpu_secs).max(0.0) / wall_delta) * 100.0) as f32;
            self.last_cpu_secs = now_cpu;
            self.last_wall = now_wall;
        }
        state.uptime_secs = started_at.elapsed().as_secs();
    }
}

#[cfg(target_os = "linux")]
fn read_proc_cpu_secs() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some(after_comm) = stat.rfind(')') else {
        return 0.0;
    };
    let fields: Vec<&str> = stat[after_comm + 1..].split_whitespace().collect();
    // After ')': index 11 = utime, 12 = stime (in clock ticks).
    let utime: f64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let stime: f64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    (utime + stime) / 100.0
}

#[cfg(not(target_os = "linux"))]
struct DiagnosticsSampler {
    sys: Option<sysinfo::System>,
    pid: sysinfo::Pid,
}

#[cfg(not(target_os = "linux"))]
impl DiagnosticsSampler {
    fn new() -> Self {
        Self {
            sys: None,
            pid: sysinfo::Pid::from_u32(std::process::id()),
        }
    }

    fn refresh(&mut self, started_at: Instant, state: &mut EngineSnapshot) {
        let sys = self.sys.get_or_insert_with(sysinfo::System::new);
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[self.pid]),
            true,
            sysinfo::ProcessRefreshKind::nothing().with_memory().with_cpu(),
        );
        if let Some(proc_) = sys.process(self.pid) {
            state.memory_bytes = proc_.memory();
            state.private_memory_bytes = 0;
            state.cpu_percent = proc_.cpu_usage();
        }
        state.uptime_secs = started_at.elapsed().as_secs();
    }
}

fn push_snapshot(
    snap_tx: &watch::Sender<EngineSnapshot>,
    notify_ui: &Arc<dyn Fn() + Send + Sync>,
    state: &EngineSnapshot,
) {
    let _ = snap_tx.send(state.clone());
    notify_ui();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrobble_threshold_matches_spec() {
        assert_eq!(scrobble_threshold_secs(180_000), 90.0);
        assert_eq!(scrobble_threshold_secs(600_000), 240.0);
        assert_eq!(scrobble_threshold_secs(0), 240.0);
        assert_eq!(scrobble_threshold_secs(-500), 240.0);
    }

    #[test]
    fn track_state_accumulates_playing_time_only() {
        let snap = PlayerSnapshot {
            player: "spotify".into(),
            identity: "Spotify".into(),
            status: "Playing".into(),
            title: "Track".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 200_000,
            position_ms: Some(0),
            url: String::new(),
        };
        let t0 = Instant::now();
        let mut state = TrackState::from_snapshot(&snap, t0);
        assert_eq!(state.threshold_secs(), 100.0);

        state.accumulate(t0 + Duration::from_secs(40), true);
        assert!((state.elapsed_secs - 40.0).abs() < 1e-6);
        assert_eq!(state.effective_position_ms(), 40_000);
        assert_eq!(
            state.remaining_until_scrobble().unwrap().as_secs_f64().round(),
            60.0
        );

        state.sync_position(Some(150_000));
        assert_eq!(state.effective_position_ms(), 150_000);
        assert!((state.elapsed_secs - 40.0).abs() < 1e-6);

        state.accumulate(t0 + Duration::from_secs(41), false);
        assert!(state.remaining_until_scrobble().is_none());
        state.accumulate(t0 + Duration::from_secs(161), true);
        assert!((state.elapsed_secs - 41.0).abs() < 1e-6);

        state.accumulate(t0 + Duration::from_secs(221), true);
        assert!(state.elapsed_secs >= state.threshold_secs());
    }
}
