pub mod api;
pub mod autostart;
pub mod config;
pub mod discord;
pub mod engine;
pub mod keyring_store;
pub mod logging;
pub mod media;
pub mod queue;
pub mod updater;

pub use api::{ListenDelivery, ListenPayload, LoginResponse, ResonanceApi};
pub use config::{Config, DEFAULT_BASE_URL, DEFAULT_DOMAINS, DISCORD_APP_ID, SERVICE_NAME};
pub use discord::{DiscordStatus, PresenceTrack};
pub use engine::{
    EngineCommand, EngineHandle, EngineSnapshot, TrackSnapshot, TrackState,
    scrobble_threshold_secs, spawn_engine,
};
pub use logging::{LogBuffer, init_logging};
pub use media::{MediaSource, PlayerSnapshot, platform_supports_domain_filtering};
pub use queue::{QueuedListen, ScrobbleQueue};
pub use updater::{InstallKind, UpdateInfo, UpdateState, current_version, open_url};
