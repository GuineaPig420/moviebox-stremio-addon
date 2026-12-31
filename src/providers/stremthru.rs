use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::providers::fourkhdhub::{parse_human_size, parse_release_metadata};
use anyhow::{anyhow, Result};
use base64::Engine;
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;
use tracing::debug;
use url::Url;

const STREMTHRU_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Deserialize)]
struct StremioStreamResponse {
    #[serde(default)]
    streams: Vec<StremioStreamEntry>,
}

#[derive(Debug, Deserialize)]
struct StremioStreamEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, rename = "infoHash")]
    #[allow(dead_code)]
    info_hash: Option<String>,
    #[serde(default, rename = "behaviorHints")]
    behavior_hints: Option<BehaviorHints>,
}

#[derive(Debug, Deserialize)]
struct BehaviorHints {
    #[serde(default, rename = "bingeGroup")]
    #[allow(dead_code)]
    binge_group: Option<String>,
    #[serde(default, rename = "filename")]
    filename: Option<String>,
    #[serde(default, rename = "videoSize")]
    video_size: Option<u64>,
}

pub struct StremThruClient {
    client: reqwest::Client,
    base_url: String,
    auth: Option<String>,
}

impl StremThruClient {
    pub fn new(client: reqwest::Client, base_url: String, auth: Option<String>) -> Self {
        Self {
            client,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            auth,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.base_url.is_empty()
    }

    pub async fn fetch_streams(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Vec<ResolvedStream>> {
        if !self.is_configured() || !meta.imdb_id.starts_with("tt") {
            return Ok(Vec::new());
        }

        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        let url = if is_tv {
            format!(
                "{}/stream/series/{}:{}:{}.json",
                self.base_url,
                meta.imdb_id,
                season.unwrap_or(1),
                episode.unwrap_or(1),
            )
        } else {
            format!("{}/stream/movie/{}.json", self.base_url, meta.imdb_id)
        };

        debug!("StremThru request: {url}");

        let mut req = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .timeout(STREMTHRU_TIMEOUT);

        if let Some(ref auth) = self.auth {
            let encoded = base64::engine::general_purpose::STANDARD.encode(auth.as_bytes());
            req = req.header("Authorization", format!("Basic {encoded}"));
        }

        let resp = req.send().await?;
        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(Vec::new());
        }
        if status == 401 || status == 403 {
            return Err(anyhow!("StremThru auth failed (HTTP {status})"));
        }
        if status != 200 {
            return Err(anyhow!("StremThru HTTP {status}"));
        }

        let body = resp.text().await?;
        parse_stremthru_streams(&body)
    }
}

fn parse_stremthru_streams(body: &str) -> Result<Vec<ResolvedStream>> {
    let parsed: StremioStreamResponse =
        serde_json::from_str(body).map_err(|e| anyhow!("StremThru JSON parse error: {e}"))?;

    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for entry in parsed.streams {
        let raw_url = match entry.url.as_deref() {
            Some(u) if !u.trim().is_empty() => u.trim().to_string(),
            _ => continue,
        };

        if !seen.insert(raw_url.clone()) {
            continue;
        }

        let url_ok = Url::parse(&raw_url)
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false);
        if !url_ok {
            continue;
        }

        let combined = format!("{} {}", entry.name, entry.title);
        let hints_filename = entry
            .behavior_hints
            .as_ref()
            .and_then(|h| h.filename.clone());
        let hints_size = entry.behavior_hints.as_ref().and_then(|h| h.video_size);

        let size_bytes = hints_size.or_else(|| parse_human_size(&combined));
        let rel = parse_release_metadata(&combined, &raw_url, size_bytes);

        let is_hls = raw_url.to_ascii_lowercase().contains(".m3u8");
        let is_mkv = raw_url.to_ascii_lowercase().contains(".mkv")
            || combined.to_ascii_lowercase().contains(".mkv");
        let fmt = if is_hls {
            "HLS".to_string()
        } else if is_mkv {
            "MKV".to_string()
        } else {
            rel.container
        };

        let display_name = hints_filename
            .as_deref()
            .unwrap_or_else(|| {
                entry
                    .title
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(entry.name.trim())
            })
            .trim()
            .to_string();

        let filename = if display_name.is_empty() {
            None
        } else {
            Some(display_name)
        };

        let pure_hindi =
            rel.is_hindi && !rel.is_dual_audio && !combined.to_ascii_lowercase().contains("eng");

        let audio_language = if rel.is_hindi
            && (rel.is_dual_audio
                || combined.to_ascii_lowercase().contains("english")
                || combined.to_ascii_lowercase().contains("eng"))
        {
            "English • Dual-Audio".to_string()
        } else if pure_hindi {
            "Hindi".to_string()
        } else {
            rel.audio_language
        };

        out.push(ResolvedStream {
            provider: "StremThru".to_string(),
            url: raw_url,
            format: fmt,
            codec: rel.video_codec,
            audio_codec: rel.audio_codec,
            audio_language,
            is_hindi: pure_hindi,
            is_dual_audio: rel.is_dual_audio,
            height: rel.height,
            file_size: rel.size_bytes,
            filename,
            referer: None,
            origin: None,
            user_agent: None,
            cookie: None,
            resource_id: None,
            is_dash: false,
            is_hls,
            cdn_rank: 95,
            known_size: rel.size_bytes,
        });
    }

    out.sort_by(|a, b| {
        a.is_hindi
            .cmp(&b.is_hindi)
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| {
                a.file_size
                    .unwrap_or(u64::MAX)
                    .cmp(&b.file_size.unwrap_or(u64::MAX))
            })
    });

    Ok(out)
}
