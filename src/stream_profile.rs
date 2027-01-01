#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProfile {
    English,
    Indian,
    Anime,
}

impl StreamProfile {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "english" | "en" => Some(Self::English),
            "indian" | "hindi" | "in" => Some(Self::Indian),
            "anime" | "jp" | "japanese" => Some(Self::Anime),
            _ => None,
        }
    }

    pub fn manifest_name(&self) -> &'static str {
        match self {
            Self::English => "MovieBox English",
            Self::Indian => "MovieBox Indian",
            Self::Anime => "MovieBox Anime",
        }
    }

    pub fn wants_hindi_audio(&self) -> bool {
        matches!(self, Self::Indian)
    }

    pub fn wants_japanese_audio(&self) -> bool {
        matches!(self, Self::Anime)
    }

    pub fn wants_english_audio(&self) -> bool {
        matches!(self, Self::English)
    }
}
