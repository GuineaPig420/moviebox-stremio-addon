use crate::cache::{CachedImdbMeta, ResolvedStream};
use crate::providers::fourkhdhub::{parse_human_size, parse_release_metadata};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use tracing::debug;
use url::Url;

const TORRENTIO_TIMEOUT: Duration = Duration::from_secs(5);
const TORBOX_TIMEOUT: Duration = Duration::from_secs(5);
const TORBOX_API_BASE: &str = "https://api.torbox.app/v1/api";
const DEFAULT_TORRENTIO_BASE: &str = "https://torrentio.strem.fun";
const MAX_CACHED_TO_RESOLVE: usize = 2;

// --- Torrentio response types ---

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
    info_hash: Option<String>,
    #[serde(default, rename = "fileIdx")]
    file_idx: Option<i64>,
    #[serde(default, rename = "behaviorHints")]
    behavior_hints: Option<TorrentioBehaviorHints>,
}

#[derive(Debug, Deserialize)]
struct TorrentioBehaviorHints {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default, rename = "videoSize")]
    video_size: Option<u64>,
}

// --- TorBox response types ---

#[derive(Debug, Deserialize)]
struct TorBoxResponse<T> {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    data: Option<T>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TorBoxCachedFile {
    #[serde(default)]
    #[allow(dead_code)]
    name: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Default, Deserialize)]
struct TorBoxCreateData {
    #[serde(default)]
    torrent_id: u64,
    #[serde(default)]
    #[allow(dead_code)]
    hash: String,
}

#[derive(Debug, Serialize)]
struct TorBoxCreateRequest {
    magnet: String,
    seed: u8,
    allow_zip: bool,
}

pub struct TorBoxClient {
    client: reqwest::Client,
    api_key: String,
    torrentio_base: String,
}

impl TorBoxClient {
    pub fn new(client: reqwest::Client, api_key: String, torrentio_base: String) -> Self {
        let torrentio_base = if torrentio_base.is_empty() {
            DEFAULT_TORRENTIO_BASE.to_string()
        } else {
            torrentio_base.trim().trim_end_matches('/').to_string()
        };
        Self {
            client,
            api_key: api_key.trim().to_string(),
            torrentio_base,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.api_key.is_empty()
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

        // Step 1: Query Torrentio for torrent hashes
        let torrents = self.query_torrentio(meta, season, episode).await?;
        if torrents.is_empty() {
            return Ok(Vec::new());
        }
        debug!(
            "TorBox: Torrentio returned {} torrents for {}",
            torrents.len(),
            meta.imdb_id
        );

        // Step 2: Batch-check TorBox cache
        let hashes: Vec<&str> = torrents
            .iter()
            .filter_map(|t| t.info_hash.as_deref())
            .collect();
        if hashes.is_empty() {
            return Ok(Vec::new());
        }

        let cached = self.check_cached(&hashes).await?;
        if cached.is_empty() {
            debug!("TorBox: no cached hashes for {}", meta.imdb_id);
            return Ok(Vec::new());
        }
        debug!(
            "TorBox: {}/{} hashes cached for {}",
            cached.len(),
            hashes.len(),
            meta.imdb_id
        );

        // Step 3: Resolve download links for top cached results
        let mut streams = Vec::new();
        let mut resolved_count = 0;

        for torrent in &torrents {
            if resolved_count >= MAX_CACHED_TO_RESOLVE {
                break;
            }
            let hash = match torrent.info_hash.as_deref() {
                Some(h) => h,
                None => continue,
            };
            let hash_lower = hash.to_ascii_lowercase();
            if !cached.contains_key(&hash_lower) {
                continue;
            }

            match self.create_and_get_link(hash, torrent.file_idx).await {
                Ok(download_url) => {
                    if let Some(stream) =
                        build_resolved_stream(torrent, &download_url, &cached, &hash_lower)
                    {
                        streams.push(stream);
                        resolved_count += 1;
                    }
                }
                Err(e) => {
                    debug!("TorBox: failed to resolve link for {}: {e}", &hash[..8]);
                }
            }
        }

        streams.sort_by(|a, b| {
            a.is_hindi
                .cmp(&b.is_hindi)
                .then_with(|| b.height.cmp(&a.height))
                .then_with(|| {
                    a.file_size
                        .unwrap_or(u64::MAX)
                        .cmp(&b.file_size.unwrap_or(u64::MAX))
                })
        });

        Ok(streams)
    }

    async fn query_torrentio(
        &self,
        meta: &CachedImdbMeta,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Vec<TorrentioStream>> {
        let is_tv = meta.media_type == "series" || season.is_some() || episode.is_some();
        // Torrentio config: 1080p only, English, sorted by quality then size.
        // qualityfilter=brremux,hdrall,dolbyvision,4k = exclude those (keep 1080p/720p)
        // language=english
        let cfg = "sort=qualitysize|qualityfilter=brremux,hdrall,dolbyvision,4k|language=english";
        let url = if is_tv {
            format!(
                "{}/{cfg}/stream/series/{}:{}:{}.json",
                self.torrentio_base,
                meta.imdb_id,
                season.unwrap_or(1),
                episode.unwrap_or(1),
            )
        } else {
            format!(
                "{}/{cfg}/stream/movie/{}.json",
                self.torrentio_base, meta.imdb_id
            )
        };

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

        Ok(parsed
            .streams
            .into_iter()
            .filter(|s| {
                s.info_hash.is_some() && {
                    let t = s.title.to_lowercase();
                    t.contains("1080p")
                }
            })
            .collect())
    }

    async fn check_cached(
        &self,
        hashes: &[&str],
    ) -> Result<HashMap<String, Vec<TorBoxCachedFile>>> {
        let hash_param = hashes.join(",");
        let url = format!(
            "{}/torrents/checkcached?hash={}&format=list&list_files=true",
            TORBOX_API_BASE, hash_param
        );

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .timeout(TORBOX_TIMEOUT)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(anyhow!("TorBox auth failed (HTTP {status})"));
        }
        if status != 200 {
            return Err(anyhow!("TorBox checkcached HTTP {status}"));
        }

        let body = resp.text().await?;
        let parsed: TorBoxResponse<HashMap<String, Vec<TorBoxCachedFile>>> =
            serde_json::from_str(&body).map_err(|e| anyhow!("TorBox checkcached parse: {e}"))?;

        if !parsed.success {
            let detail = parsed.detail.unwrap_or_default();
            return Err(anyhow!("TorBox checkcached failed: {detail}"));
        }

        Ok(parsed
            .data
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, files)| !files.is_empty())
            .collect())
    }

    async fn create_and_get_link(
        &self,
        hash: &str,
        file_idx: Option<i64>,
    ) -> Result<String> {
        let magnet = format!("magnet:?xt=urn:btih:{hash}");

        // Create/add the torrent (instant for cached content)
        let create_resp = self
            .client
            .post(&format!("{}/torrents/createtorrent", TORBOX_API_BASE))
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&TorBoxCreateRequest {
                magnet,
                seed: 1,
                allow_zip: false,
            })
            .timeout(TORBOX_TIMEOUT)
            .send()
            .await?;

        let _status = create_resp.status().as_u16();
        let body = create_resp.text().await?;

        let created: TorBoxResponse<TorBoxCreateData> =
            serde_json::from_str(&body).map_err(|e| anyhow!("TorBox create parse: {e}"))?;

        if !created.success {
            let detail = created.detail.unwrap_or_default();
            return Err(anyhow!("TorBox create failed: {detail}"));
        }

        let data = created
            .data
            .ok_or_else(|| anyhow!("TorBox create returned no data"))?;

        let torrent_id = data.torrent_id;

        // Build the file_id param — use file_idx from Torrentio if available
        let file_id_param = match file_idx {
            Some(idx) if idx >= 0 => format!("&file_id={idx}"),
            _ => String::new(),
        };

        // Request the download link
        let dl_url = format!(
            "{}/torrents/requestdl?token={}&torrent_id={}{}&zip_link=false",
            TORBOX_API_BASE, self.api_key, torrent_id, file_id_param
        );

        let dl_resp = self
            .client
            .get(&dl_url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .timeout(TORBOX_TIMEOUT)
            .send()
            .await?;

        let dl_status = dl_resp.status().as_u16();
        if dl_status != 200 {
            return Err(anyhow!("TorBox requestdl HTTP {dl_status}"));
        }

        let dl_body = dl_resp.text().await?;
        let dl_parsed: TorBoxResponse<String> =
            serde_json::from_str(&dl_body).map_err(|e| anyhow!("TorBox requestdl parse: {e}"))?;

        if !dl_parsed.success {
            let detail = dl_parsed.detail.unwrap_or_default();
            return Err(anyhow!("TorBox requestdl failed: {detail}"));
        }

        dl_parsed
            .data
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow!("TorBox requestdl returned empty URL"))
    }
}

fn build_resolved_stream(
    torrent: &TorrentioStream,
    download_url: &str,
    cached: &HashMap<String, Vec<TorBoxCachedFile>>,
    hash_lower: &str,
) -> Option<ResolvedStream> {
    let url_ok = Url::parse(download_url)
        .map(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or(false);
    if !url_ok {
        return None;
    }

    let combined = format!("{} {}", torrent.name, torrent.title);
    let hints_filename = torrent
        .behavior_hints
        .as_ref()
        .and_then(|h| h.filename.clone());
    let hints_size = torrent.behavior_hints.as_ref().and_then(|h| h.video_size);

    // Try to get size from TorBox cached file info, then hints, then parse from title
    let cached_size = cached.get(hash_lower).and_then(|files| {
        if files.len() == 1 {
            Some(files[0].size)
        } else if let Some(idx) = torrent.file_idx {
            files.get(idx as usize).map(|f| f.size)
        } else {
            files.iter().max_by_key(|f| f.size).map(|f| f.size)
        }
    });
    let size_bytes = cached_size
        .or(hints_size)
        .or_else(|| parse_human_size(&combined));

    let rel = parse_release_metadata(&combined, download_url, size_bytes);

    let lower_url = download_url.to_ascii_lowercase();
    let is_hls = lower_url.contains(".m3u8");
    let is_mkv = lower_url.contains(".mkv") || combined.to_ascii_lowercase().contains(".mkv");
    let fmt = if is_hls {
        "HLS".to_string()
    } else if is_mkv {
        "MKV".to_string()
    } else {
        rel.container
    };

    let display_name = hints_filename
        .as_deref()
        .or_else(|| {
            torrent
                .title
                .lines()
                .find(|l| !l.trim().is_empty())
        })
        .unwrap_or(torrent.name.trim())
        .trim()
        .to_string();

    let filename = if display_name.is_empty() {
        None
    } else {
        Some(display_name)
    };

    let lower_combined = combined.to_ascii_lowercase();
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
        provider: "TorBox".to_string(),
        url: download_url.to_string(),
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
        cdn_rank: 98,
        known_size: rel.size_bytes,
    })
}
