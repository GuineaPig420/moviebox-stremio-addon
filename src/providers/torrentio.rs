use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::providers::fourkhdhub::{parse_human_size, parse_release_metadata};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::time::Duration;
use tracing::debug;

const TORRENTIO_TIMEOUT: Duration = Duration::from_secs(8);
const DEFAULT_TORRENTIO_BASE: &str = "https://torrentio.strem.fun";

#[derive(Debug, Deserialize)]
struct TorrentioResponse {
    #[serde(default)]
    streams: Vec<TorrentioStream>,
}

#[derive(Debug, Deserialize)]
struct TorrentioStream {
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "infoHash")]
    #[allow(dead_code)]
    info_hash: Option<String>,
    #[serde(default, rename = "fileIdx")]
    #[allow(dead_code)]
    file_idx: Option<i64>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, rename = "behaviorHints")]
    behavior_hints: Option<TorrentioBehaviorHints>,
}

#[derive(Debug, Deserialize)]
struct TorrentioBehaviorHints {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default, rename = "videoSize")]
    video_size: Option<u64>,
    #[serde(default, rename = "bingeGroup")]
    #[allow(dead_code)]
    binge_group: Option<String>,
}

pub struct TorrentioClient {
    client: reqwest::Client,
    torrentio_base: String,
    max_results: usize,
    quality_filter: String,
}

impl TorrentioClient {
    pub fn new(
        client: reqwest::Client,
        torrentio_base: String,
        max_results: usize,
        quality_filter: String,
    ) -> Self {
        let torrentio_base = if torrentio_base.is_empty() {
            DEFAULT_TORRENTIO_BASE.to_string()
        } else {
            torrentio_base.trim().trim_end_matches('/').to_string()
        };
        Self {
            client,
            torrentio_base,
            max_results,
            quality_filter,
        }
    }

    pub async fn fetch_streams(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Vec<ResolvedStream>> {
        if !meta.imdb_id.starts_with("tt") {
            return Ok(Vec::new());
        }

        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();

        // If the base URL already has config (contains providers=, debrid, torbox=, etc.)
        // use it as-is. Otherwise prepend a default sort config.
        let base = if self.torrentio_base.contains("/providers=")
            || self.torrentio_base.contains("/torbox=")
            || self.torrentio_base.contains("/realdebrid=")
            || self.torrentio_base.contains("/debridoptions=")
            || self.torrentio_base.contains("/sort=")
        {
            self.torrentio_base.clone()
        } else if self.quality_filter.is_empty() {
            format!("{}/sort=qualitysize", self.torrentio_base)
        } else {
            format!("{}/sort=qualitysize|{}", self.torrentio_base, self.quality_filter)
        };

        let url = if is_tv {
            format!(
                "{}/stream/series/{}:{}:{}.json",
                base,
                meta.imdb_id,
                season.unwrap_or(1),
                episode.unwrap_or(1),
            )
        } else {
            format!(
                "{}/stream/movie/{}.json",
                base, meta.imdb_id
            )
        };

        debug!("Torrentio query: {url}");

        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .timeout(TORRENTIO_TIMEOUT)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 404 {
            return Ok(Vec::new());
        }
        if status != 200 {
            return Err(anyhow!("Torrentio HTTP {status}"));
        }

        let body = resp.text().await?;
        let parsed: TorrentioResponse =
            serde_json::from_str(&body).map_err(|e| anyhow!("Torrentio parse error: {e}"))?;

        debug!("Torrentio returned {} streams for {}", parsed.streams.len(), meta.imdb_id);

        let mut all_streams = Vec::new();

        for torrent in &parsed.streams {
            if let Some(resolved) = build_resolved_stream(torrent) {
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

fn build_resolved_stream(torrent: &TorrentioStream) -> Option<ResolvedStream> {
    // Torrentio streams can have a direct URL or just a magnet/infoHash.
    // We only use streams that have a usable URL or build a magnet link.
    let stream_url = if let Some(ref u) = torrent.url {
        if !u.is_empty() {
            u.clone()
        } else {
            return None;
        }
    } else if let Some(ref hash) = torrent.info_hash {
        // Build a magnet link from the info hash
        format!("magnet:?xt=urn:btih:{hash}")
    } else {
        return None;
    };

    let combined = format!("{} {}", torrent.name, torrent.title);
    let hints_filename = torrent
        .behavior_hints
        .as_ref()
        .and_then(|h| h.filename.clone());
    let hints_size = torrent.behavior_hints.as_ref().and_then(|h| h.video_size);

    let size_bytes = hints_size.or_else(|| parse_human_size(&combined));
    let rel = parse_release_metadata(&combined, &stream_url, size_bytes);

    let lower_url = stream_url.to_ascii_lowercase();
    let lower_combined = combined.to_ascii_lowercase();
    let is_hls = lower_url.contains(".m3u8");
    let is_mkv = lower_url.contains(".mkv") || lower_combined.contains(".mkv");
    let fmt = if is_hls {
        "HLS".to_string()
    } else if is_mkv {
        "MKV".to_string()
    } else if lower_url.starts_with("https://") && !lower_url.starts_with("magnet:") {
        // Debrid direct download URLs — default to MP4 for direct link mode compatibility
        "MP4".to_string()
    } else {
        rel.container
    };

    let display_name = hints_filename
        .as_deref()
        .or_else(|| torrent.title.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or(torrent.name.trim())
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
        provider: "Torrentio".to_string(),
        url: stream_url,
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
        cdn_rank: 90,
        known_size: rel.size_bytes,
    })
}
