use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use futures_util::future::join_all;
use tokio::sync::mpsc;
use zbus::message::Type as MessageType;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

use super::{
    MediaEvent, MediaSource, PlayerSnapshot, browser_snapshot_allowed, is_browser_player,
    is_player_allowed, player_source_id,
};

pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const MAX_IDENTITY_CACHE: usize = 64;

pub struct LinuxWatcher {
    conn: Connection,
    identity_cache: HashMap<String, String>,
}

impl LinuxWatcher {
    pub async fn connect() -> Result<(Self, mpsc::Receiver<MediaEvent>)> {
        let conn = Connection::session()
            .await
            .context("Could not connect to the D-Bus session bus")?;
        let rx = spawn_mpris_watcher(&conn)
            .await
            .context("Could not subscribe to MPRIS D-Bus signals")?;
        Ok((
            Self {
                conn,
                identity_cache: HashMap::new(),
            },
            rx,
        ))
    }

    pub fn handle_event(&mut self, event: MediaEvent) {
        if let MediaEvent::SourceChanged(bus_name) = event
            && let Some(player) = bus_name.strip_prefix(MPRIS_PREFIX)
        {
            self.identity_cache.remove(player);
        }
    }

    pub async fn list_sources(&mut self) -> Vec<MediaSource> {
        let Ok(players) = list_players(&self.conn).await else {
            return Vec::new();
        };
        let mut sources = Vec::new();
        let mut seen = BTreeSet::new();
        for player in players {
            let identity = mpris_identity(&self.conn, &player, Some(&mut self.identity_cache)).await;
            let id = player_source_id(&player, &identity);
            if seen.insert(id.clone()) {
                let display_name = if !identity.is_empty() && identity != id {
                    format!("{identity} ({id})")
                } else {
                    id.clone()
                };
                sources.push(MediaSource {
                    is_browser: is_browser_player(&player, &identity),
                    id,
                    display_name,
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
        let players = list_players(&self.conn).await.ok()?;
        let mut eligible: Vec<(String, String)> = Vec::new();
        for player in players {
            let identity =
                mpris_identity(&self.conn, &player, Some(&mut self.identity_cache)).await;
            if is_player_allowed(&player, &identity, allowed_players) {
                eligible.push((player, identity));
            }
        }
        if eligible.is_empty() {
            return None;
        }

        let conn = &self.conn;
        let snapshots = join_all(eligible.into_iter().map(|(player, identity)| async move {
            let snap = player_snapshot(conn, &player, &identity).await?;
            if is_browser_player(&player, &identity)
                && !browser_snapshot_allowed(&snap, allowed_domains)
            {
                return None;
            }
            Some(snap)
        }))
        .await
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

        snapshots
            .iter()
            .find(|s| s.status == "Playing")
            .or_else(|| snapshots.iter().find(|s| s.status == "Paused"))
            .cloned()
    }
}

async fn list_players(conn: &Connection) -> Result<Vec<String>> {
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        conn.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListNames",
            &(),
        ),
    )
    .await??;
    let names: Vec<String> = reply.body().deserialize()?;
    let players = names
        .into_iter()
        .filter_map(|n| n.strip_prefix(MPRIS_PREFIX).map(str::to_string))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(players)
}

async fn mpris_identity(
    conn: &Connection,
    player: &str,
    cache: Option<&mut HashMap<String, String>>,
) -> String {
    if let Some(ref map) = cache
        && let Some(cached) = map.get(player)
    {
        return cached.clone();
    }
    let dest = format!("{MPRIS_PREFIX}{player}");
    let res = tokio::time::timeout(
        Duration::from_secs(1),
        conn.call_method(
            Some(dest.as_str()),
            MPRIS_OBJECT_PATH,
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(MPRIS_ROOT_IFACE, "Identity"),
        ),
    )
    .await;

    let identity = match res {
        Ok(Ok(msg)) => msg
            .body()
            .deserialize::<OwnedValue>()
            .ok()
            .and_then(|v| value_to_string(&v))
            .unwrap_or_default(),
        _ => String::new(),
    };

    if let Some(map) = cache
        && !identity.is_empty()
    {
        if map.len() > MAX_IDENTITY_CACHE {
            map.clear();
        }
        map.insert(player.to_string(), identity.clone());
    }
    identity
}

async fn player_snapshot(conn: &Connection, player: &str, identity: &str) -> Option<PlayerSnapshot> {
    let dest = format!("{MPRIS_PREFIX}{player}");
    let props_res = tokio::time::timeout(
        Duration::from_millis(1500),
        conn.call_method(
            Some(dest.as_str()),
            MPRIS_OBJECT_PATH,
            Some(DBUS_PROPS_IFACE),
            "GetAll",
            &(MPRIS_PLAYER_IFACE,),
        ),
    )
    .await;

    let (status, metadata, position_ms) = match props_res {
        Ok(Ok(msg)) => {
            let map: HashMap<String, OwnedValue> = msg.body().deserialize().ok()?;
            let status = map
                .get("PlaybackStatus")
                .and_then(|v| value_to_string(v))
                .unwrap_or_default();
            let metadata = map
                .get("Metadata")
                .and_then(|v| extract_metadata_dict(v))
                .unwrap_or_default();
            let position_ms = map.get("Position").and_then(|v| value_to_position_ms(v));
            (status, metadata, position_ms)
        }
        _ => {
            let status = get_player_prop(conn, &dest, "PlaybackStatus")
                .await
                .and_then(|v| value_to_string(&v))?;
            let meta_val = get_player_prop(conn, &dest, "Metadata").await?;
            let metadata = extract_metadata_dict(&meta_val).unwrap_or_default();
            let position_ms = get_player_prop(conn, &dest, "Position")
                .await
                .and_then(|v| value_to_position_ms(&v));
            (status, metadata, position_ms)
        }
    };

    if status.is_empty() {
        return None;
    }

    let title = metadata
        .get("xesam:title")
        .and_then(|v| value_to_string(v))
        .unwrap_or_default();
    let artist = metadata
        .get("xesam:artist")
        .and_then(|v| value_to_string_or_list(v))
        .unwrap_or_default();
    if title.is_empty() || artist.is_empty() {
        return None;
    }

    let album = metadata
        .get("xesam:album")
        .and_then(|v| value_to_string_or_list(v))
        .unwrap_or_default();
    let url = metadata
        .get("xesam:url")
        .and_then(|v| value_to_string(v))
        .unwrap_or_default();
    let duration_ms = metadata
        .get("mpris:length")
        .and_then(|v| value_to_duration_ms(v))
        .unwrap_or(0);

    Some(PlayerSnapshot {
        player: player.to_string(),
        identity: identity.to_string(),
        status,
        title,
        artist,
        album,
        duration_ms,
        position_ms,
        url,
    })
}

async fn get_player_prop(conn: &Connection, dest: &str, prop: &str) -> Option<OwnedValue> {
    let msg = tokio::time::timeout(
        Duration::from_millis(1500),
        conn.call_method(
            Some(dest),
            MPRIS_OBJECT_PATH,
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(MPRIS_PLAYER_IFACE, prop),
        ),
    )
    .await
    .ok()?
    .ok()?;
    msg.body().deserialize::<OwnedValue>().ok()
}

async fn spawn_mpris_watcher(conn: &Connection) -> Result<mpsc::Receiver<MediaEvent>> {
    let proxy = zbus::fdo::DBusProxy::new(conn).await?;

    let name_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns("org.mpris.MediaPlayer2")?
        .build();
    proxy.add_match_rule(name_rule).await?;

    let props_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(DBUS_PROPS_IFACE)?
        .member("PropertiesChanged")?
        .path(MPRIS_OBJECT_PATH)?
        .build();
    proxy.add_match_rule(props_rule).await?;

    let seeked_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(MPRIS_PLAYER_IFACE)?
        .member("Seeked")?
        .path(MPRIS_OBJECT_PATH)?
        .build();
    proxy.add_match_rule(seeked_rule).await?;

    let mut stream = MessageStream::from(conn);
    let (tx, rx) = mpsc::channel(64);

    tokio::spawn(async move {
        while let Some(msg_res) = stream.next().await {
            let Ok(msg) = msg_res else {
                continue;
            };
            let header = msg.header();
            if header.message_type() != MessageType::Signal {
                continue;
            }
            let member = header.member().map(|m| m.as_str());
            let event = match member {
                Some("NameOwnerChanged") => {
                    if let Ok((name, _, _)) = msg.body().deserialize::<(String, String, String)>() {
                        Some(MediaEvent::SourceChanged(name))
                    } else {
                        Some(MediaEvent::Updated)
                    }
                }
                Some("PropertiesChanged") | Some("Seeked") => Some(MediaEvent::Updated),
                _ => None,
            };
            if let Some(ev) = event
                && tx.send(ev).await.is_err()
            {
                break;
            }
        }
    });

    Ok(rx)
}

fn unwrap_variant<'a>(mut val: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = val {
        val = inner.as_ref();
    }
    val
}

fn value_to_string(val: &Value<'_>) -> Option<String> {
    match unwrap_variant(val) {
        Value::Str(s) => Some(s.as_str().trim().to_string()),
        _ => None,
    }
}

fn value_to_string_or_list(val: &Value<'_>) -> Option<String> {
    match unwrap_variant(val) {
        Value::Str(s) => Some(s.as_str().trim().to_string()),
        Value::Array(arr) => {
            let items: Vec<&str> = arr
                .iter()
                .filter_map(|item| match unwrap_variant(item) {
                    Value::Str(s) => {
                        let trimmed = s.as_str().trim();
                        (!trimmed.is_empty()).then_some(trimmed)
                    }
                    _ => None,
                })
                .collect();
            Some(items.join(", "))
        }
        _ => None,
    }
}

fn value_to_duration_ms(val: &Value<'_>) -> Option<i64> {
    let us: i64 = match unwrap_variant(val) {
        Value::I64(n) => *n,
        Value::U64(n) => i64::try_from(*n).ok()?,
        Value::I32(n) => i64::from(*n),
        Value::U32(n) => i64::from(*n),
        Value::F64(n) => *n as i64,
        _ => return None,
    };
    Some((us / 1000).max(0))
}

fn value_to_position_ms(val: &Value<'_>) -> Option<i64> {
    let us: i64 = match unwrap_variant(val) {
        Value::I64(n) => *n,
        Value::U64(n) => i64::try_from(*n).ok()?,
        Value::I32(n) => i64::from(*n),
        Value::U32(n) => i64::from(*n),
        Value::F64(n) => *n as i64,
        _ => return None,
    };
    (us >= 0).then_some(us / 1000)
}

fn extract_metadata_dict(val: &Value<'_>) -> Option<HashMap<String, OwnedValue>> {
    let Value::Dict(dict) = unwrap_variant(val) else {
        return None;
    };
    let mut map = HashMap::new();
    for (k, v) in dict.iter() {
        if let Some(key) = value_to_string(k)
            && let Ok(owned) = v.try_to_owned()
        {
            map.insert(key, owned);
        }
    }
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{Dict, Type};

    #[test]
    fn extracts_mpris_metadata_variants() {
        let mut dict = Dict::new(<&str>::SIGNATURE, Value::SIGNATURE);
        dict.add("xesam:title", Value::from("To All of You")).unwrap();
        dict.add("xesam:artist", Value::from(vec!["Syd Matters", "Guest"]))
            .unwrap();
        dict.add("mpris:length", Value::from(283_266_665_i64))
            .unwrap();

        let wrapped = Value::from(dict);
        let parsed = extract_metadata_dict(&wrapped).unwrap();
        assert_eq!(
            value_to_string(parsed.get("xesam:title").unwrap()).as_deref(),
            Some("To All of You")
        );
        assert_eq!(
            value_to_string_or_list(parsed.get("xesam:artist").unwrap()).as_deref(),
            Some("Syd Matters, Guest")
        );
        assert_eq!(
            value_to_duration_ms(parsed.get("mpris:length").unwrap()),
            Some(283_266)
        );
    }
}
