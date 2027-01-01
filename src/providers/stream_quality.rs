use crate::cache::ResolvedStream;

/// Score a stream's release quality. Higher = better.
/// WEB-DL from premium sources > WEB-DL > WEBRip > BDRip > HDRip > unknown
pub fn release_quality_score(s: &ResolvedStream) -> u32 {
    let text = format!(
        "{} {} {}",
        s.filename.as_deref().unwrap_or(""),
        s.codec,
        s.format
    )
    .to_ascii_lowercase();

    let source_score = if text.contains("remux") {
        100
    } else if text.contains("bluray") || text.contains("blu-ray") || text.contains("bdremux") {
        90
    } else if text.contains("web-dl") || text.contains("webdl") {
        80
    } else if text.contains("webrip") || text.contains("web-rip") {
        70
    } else if text.contains("bdrip") || text.contains("brrip") {
        60
    } else if text.contains("hdrip") {
        50
    } else if text.contains("hdtv") {
        40
    } else if text.contains("cam") || text.contains("hdcam") || text.contains("telesync") {
        10
    } else {
        55
    };

    // Bonus for premium sources (Amazon, Netflix, Apple, Disney)
    let premium_bonus = if text.contains("amzn")
        || text.contains("amazon")
        || text.contains("nf")
        || text.contains("netflix")
        || text.contains("atvp")
        || text.contains("apple")
        || text.contains("dsnp")
        || text.contains("disney")
        || text.contains("hmax")
        || text.contains("hbo")
    {
        10
    } else {
        0
    };

    // Codec efficiency bonus (x265/HEVC is better compression = higher quality per GB)
    let codec_bonus = if text.contains("x265") || text.contains("hevc") || text.contains("h265") {
        5
    } else {
        0
    };

    source_score + premium_bonus + codec_bonus
}

/// Compute a composite score for ranking streams.
/// Combines resolution match, release quality, and file size.
pub fn stream_rank_score(s: &ResolvedStream) -> u64 {
    let res_score: u64 = if s.height >= 1000 && s.height <= 1100 {
        10000
    } else if s.height >= 2000 {
        9000 // 4K is great but user prefers 1080p
    } else if s.height >= 700 && s.height < 1000 {
        7000 // 720p acceptable fallback
    } else {
        1000
    };

    let quality = release_quality_score(s) as u64 * 10;

    // Normalize file size to 0-999 range (bigger = better bitrate, cap at ~10GB)
    let size_score = s
        .file_size
        .unwrap_or(0)
        .min(10_000_000_000)
        / 10_000_000;

    // Season pack bonus: if cached, all episodes are instant
    let pack_bonus: u64 = if s.is_season_pack { 500 } else { 0 };

    res_score + quality + size_score + pack_bonus
}

/// Deduplicate streams by normalized filename.
/// Returns true if this stream is a duplicate of one already seen.
pub fn is_duplicate(s: &ResolvedStream, existing: &[ResolvedStream]) -> bool {
    let norm = normalize_filename(s);
    if norm.is_empty() {
        return false; // Can't determine, keep it
    }
    existing.iter().any(|e| normalize_filename(e) == norm)
}

fn normalize_filename(s: &ResolvedStream) -> String {
    s.filename
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_alphanumeric(), "")
}
