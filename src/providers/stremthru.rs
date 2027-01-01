use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::providers::fourkhdhub::{parse_human_size, parse_release_metadata};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::time::Duration;
use tracing::debug;

const STREMTHRU_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct StremioResponse {
    #[serde(default)]
    streams: Vec<StremioStream>,
}

#[derive(Debug, Deserialize)]
struct StremioStream {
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
    behavior_hints: Option<StremioBehaviorHints>,
}

#[derive(Debug, Deserialize)]
struct StremioBehaviorHints {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default, rename = "videoSize")]
    video_size: Option<u64>,
    #[serde(default, rename = "bingeGroup")]
    #[allow(dead_code)]
    binge_group: Option<String>,
}

pub struct StremThruClient {
    client: reqwest::Client,
    base_url: String,
    max_results: usize,
}

impl StremThruClient {
    pub fn new(client: reqwest::Client, base_url: String, max_results: usize) -> Self {
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        Self {
            client,
            base_url,
            max_results,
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
            format!(
                "{}/stream/movie/{}.json",
                self.base_url, meta.imdb_id
            )
        };

        debug!("StremThru query: {url}");

        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .timeout(STREMTHRU_TIMEOUT)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(Vec::new());
        }
        if status != 200 {
            return Err(anyhow!("StremThru HTTP {status}"));
        }

        let body = resp.text().await?;
        let parsed: StremioResponse =
            serde_json::from_str(&body).map_err(|e| anyhow!("StremThru parse error: {e}"))?;

        debug!("StremThru returned {} streams for {}", parsed.streams.len(), meta.imdb_id);

        let mut all_streams = Vec::new();

        for entry in &parsed.streams {
            let stream_url = match entry.url.as_deref() {
                Some(u) if !u.is_empty() && u.starts_with("http") => u.to_string(),
                _ => continue,
            };

            if let Some(resolved) = build_resolved_stream(entry, &stream_url) {
                all_streams.push(resolved);
            }
        }

        // Prefer 1080p, non-Hindi (original language) streams, sorted by file size (best bitrate)
        let mut preferred: Vec<_> = all_streams
            .iter()
            .filter(|s| s.height >= 1000 && s.height <= 1100)
            .filter(|s| !s.is_hindi)
            .cloned()
            .collect();
        preferred.sort_by(|a, b| b.file_size.unwrap_or(0).cmp(&a.file_size.unwrap_or(0)));

        // Fall back to any non-Hindi streams sorted by resolution + size if not enough 1080p
        if preferred.len() < self.max_results {
            let mut fallback: Vec<_> = all_streams
                .iter()
                .filter(|s| !s.is_hindi)
                .filter(|s| !preferred.iter().any(|p| p.url == s.url))
                .cloned()
                .collect();
            fallback.sort_by(|a, b| {
                b.height.cmp(&a.height)
                    .then_with(|| b.file_size.unwrap_or(0).cmp(&a.file_size.unwrap_or(0)))
            });
            preferred.extend(fallback);
        }

        preferred.truncate(self.max_results);
        Ok(preferred)
    }
}

fn build_resolved_stream(entry: &StremioStream, stream_url: &str) -> Option<ResolvedStream> {
    let combined = format!("{} {}", entry.name, entry.title);
    let hints_filename = entry
        .behavior_hints
        .as_ref()
        .and_then(|h| h.filename.clone());
    let hints_size = entry.behavior_hints.as_ref().and_then(|h| h.video_size);

    let size_bytes = hints_size.or_else(|| parse_human_size(&combined));
    let rel = parse_release_metadata(&combined, stream_url, size_bytes);

    let lower_url = stream_url.to_ascii_lowercase();
    let lower_combined = combined.to_ascii_lowercase();
    let is_hls = lower_url.contains(".m3u8");
    let is_mkv = lower_url.contains(".mkv") || lower_combined.contains(".mkv");
    let fmt = if is_hls {
        "HLS".to_string()
    } else if is_mkv {
        "MKV".to_string()
    } else {
        "MP4".to_string()
    };

    let display_name = hints_filename
        .as_deref()
        .or_else(|| entry.title.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or(entry.name.trim())
        .trim()
        .to_string();

    let filename = if display_name.is_empty() {
        None
    } else {
        Some(display_name)
    };

    let pure_hindi = rel.is_hindi && !rel.is_dual_audio && !lower_combined.contains("eng");

    let audio_language = if rel.is_hindi
        && (rel.is_dual_audio
            || lower_combined.contains("english")
            || lower_combined.contains("eng"))
    {
        "English • Dual-Audio".to_string()
    } else if pure_hindi {
        "Hindi".to_string()
    } else {
        rel.audio_language
    };

    Some(ResolvedStream {
        provider: "StremThru".to_string(),
        url: stream_url.to_string(),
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
    })
}
