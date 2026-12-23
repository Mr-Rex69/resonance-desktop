use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::DEFAULT_BASE_URL;

#[derive(Debug, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub user: LoginUser,
}

#[derive(Debug, Deserialize)]
pub struct LoginUser {
    pub username: String,
}

#[derive(Debug, Serialize)]
pub struct ListenPayload<'a> {
    pub artist: &'a str,
    pub track: &'a str,
    pub listened_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct NowPlayingPayload<'a> {
    pub artist: &'a str,
    pub track: &'a str,
    pub expires_in: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ListenDelivery {
    Delivered,
    PermanentClientError { status: u16, body: String },
    TransientError { message: String },
}

#[derive(Clone)]
pub struct ResonanceApi {
    client: Client,
    base_url: String,
}

impl ResonanceApi {
    pub fn new(base_url: &str) -> Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("resonance-desktop/", env!("CARGO_PKG_VERSION")))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .timeout(Duration::from_secs(15))
            .build()
            .context("failed to build HTTP client")?;
        let trimmed = base_url.trim().trim_end_matches('/');
        let base_url = if trimmed.is_empty() {
            DEFAULT_BASE_URL.to_string()
        } else {
            trimmed.to_string()
        };
        Ok(Self { client, base_url })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<LoginResponse> {
        let response = self
            .client
            .post(format!("{}/api/v1/session/login", self.base_url))
            .timeout(Duration::from_secs(15))
            .json(&serde_json::json!({
                "username": username,
                "password": password,
            }))
            .send()
            .await
            .context("failed to connect to Resonance")?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("detail").and_then(|d| d.as_str()).map(str::to_string))
                .unwrap_or(text);
            let snippet = truncate_chars(&detail, 240);
            bail!("Login failed ({}): {}", status.as_u16(), snippet);
        }

        response
            .json::<LoginResponse>()
            .await
            .context("invalid login response payload from Resonance")
    }

    pub async fn submit_listen(
        &self,
        username: &str,
        token: &str,
        payload: &ListenPayload<'_>,
    ) -> ListenDelivery {
        let url = format!(
            "{}/api/v1/users/{}/listens",
            self.base_url,
            encode_path_segment(username)
        );
        let response = match self
            .client
            .post(url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(15))
            .json(payload)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return ListenDelivery::TransientError {
                    message: err.to_string(),
                };
            }
        };

        let status = response.status();
        if status.is_success() {
            return ListenDelivery::Delivered;
        }
        let code = status.as_u16();
        let body = response.text().await.unwrap_or_default();
        if matches!(code, 400 | 401 | 403 | 422) {
            ListenDelivery::PermanentClientError {
                status: code,
                body: truncate_chars(&body, 180).to_string(),
            }
        } else {
            ListenDelivery::TransientError {
                message: format!("HTTP {code}"),
            }
        }
    }

    pub async fn publish_now_playing(
        &self,
        username: &str,
        token: &str,
        artist: &str,
        title: &str,
        album: &str,
        expires_in: u64,
    ) -> Result<()> {
        let url = format!(
            "{}/api/v1/users/{}/nowplaying",
            self.base_url,
            encode_path_segment(username)
        );
        let payload = NowPlayingPayload {
            artist,
            track: title,
            expires_in: expires_in.clamp(1, 86_400),
            album: (!album.is_empty()).then_some(album),
        };
        let response = self
            .client
            .post(url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(12))
            .json(&payload)
            .send()
            .await?;

        if !response.status().is_success() {
            let code = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            bail!("Now Playing rejected ({code}): {}", truncate_chars(&text, 180));
        }
        Ok(())
    }

    pub async fn fetch_artwork(
        &self,
        token: &str,
        artist: &str,
        title: &str,
        album: &str,
    ) -> Option<String> {
        let response = self
            .client
            .get(format!("{}/api/v1/metadata/artwork", self.base_url))
            .bearer_auth(token)
            .timeout(Duration::from_secs(8))
            .query(&[("artist", artist), ("track", title), ("album", album)])
            .send()
            .await
            .ok()?;

        if !response.status().is_success() {
            return None;
        }
        let payload: Value = response.json().await.ok()?;
        extract_artwork_url(&payload)
    }

    pub async fn fetch_image_bytes(&self, url: &str) -> Option<Vec<u8>> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        // Guard against unexpectedly huge images.
        if response.content_length().is_some_and(|n| n > 5 * 1024 * 1024) {
            return None;
        }
        let bytes = response.bytes().await.ok()?;
        if bytes.len() > 5 * 1024 * 1024 {
            return None;
        }
        Some(bytes.to_vec())
    }
}

pub fn extract_artwork_url(payload: &Value) -> Option<String> {
    fn image_url(value: Option<&Value>) -> Option<String> {
        let value = value?;
        let candidate = match value {
            Value::Object(map) => map.get("url").and_then(|v| v.as_str()),
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }?;
        if candidate.starts_with("https://") || candidate.starts_with("http://") {
            Some(candidate.to_string())
        } else {
            None
        }
    }

    image_url(payload.get("cover"))
        .or_else(|| image_url(payload.get("cover_url")))
        .or_else(|| image_url(payload.get("coverUrl")))
}

pub fn encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

pub fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_username_path_segments() {
        assert_eq!(encode_path_segment("ado"), "ado");
        assert_eq!(encode_path_segment("a/b c@d"), "a%2Fb%20c%40d");
    }

    #[test]
    fn extracts_artwork_across_payload_shapes() {
        assert_eq!(
            extract_artwork_url(&json!({"cover": "https://img.example/a.jpg"})).as_deref(),
            Some("https://img.example/a.jpg")
        );
        assert_eq!(
            extract_artwork_url(&json!({"cover_url": {"url": "http://img.example/b.png"}}))
                .as_deref(),
            Some("http://img.example/b.png")
        );
        assert_eq!(
            extract_artwork_url(&json!({"coverUrl": "ftp://bad.example/c.png"})),
            None
        );
    }

    #[test]
    fn truncates_utf8_on_char_boundaries() {
        assert_eq!(truncate_chars("abc—def", 4), "abc—");
        assert_eq!(truncate_chars("short", 10), "short");
    }
}
