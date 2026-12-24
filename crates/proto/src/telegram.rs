//! Telegram sticker packs: the server fetches them by name with its bot (`KOKSHA_TELEGRAM_TOKEN`),
//! the client builds its own pack from them (spec 03 §3.4.3).

use serde::{Deserialize, Serialize};

/// Kind of a sticker file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramStickerKind {
    /// WebP.
    Image,
    /// Lottie in gzip (`.tgs`).
    Animated,
    /// WebM (VP9 with transparency).
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSticker {
    /// For `GET /telegram/files/{file_id}`.
    pub file_id: String,
    /// The same sticker always has the same one, whichever bot asks; `file_id` may change. Empty from
    /// servers before 0.1.7.
    #[serde(default)]
    pub unique_id: String,
    pub emoji: String,
    pub kind: TelegramStickerKind,
}

/// `GET /telegram/stickers/{name}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramStickerSet {
    pub name: String,
    pub title: String,
    pub stickers: Vec<TelegramSticker>,
}
