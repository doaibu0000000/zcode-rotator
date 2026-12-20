//! Tipe error terpusat (thiserror). Tidak ada `unwrap`/`expect` di kode non-test.

use thiserror::Error;

/// Alias hasil standar modul ini.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("url tidak valid: {0}")]
    InvalidUrl(String),

    #[error("header tidak valid: {0}")]
    InvalidHeader(String),

    /// Kesalahan transport. `retryable` menandai apakah percobaan ulang masuk akal
    /// (connect gagal, timeout, dsb).
    #[error("transport: {msg}")]
    Transport { msg: String, retryable: bool },

    #[error("timeout setelah {0:?}")]
    Timeout(std::time::Duration),

    #[error("terlalu banyak redirect (maksimal {max})")]
    TooManyRedirects { max: usize },

    #[error("encoding kompresi tidak didukung: {0}")]
    UnsupportedEncoding(String),

    #[error("dekompresi gagal: {0}")]
    Decompression(String),

    #[error("json: {0}")]
    Json(String),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("header wajib hilang: {0}")]
    MissingHeader(&'static str),

    #[error("body melebihi batas ({0} byte)")]
    BodyTooLarge(u64),

    #[error("channel tertutup (consumer berhenti)")]
    ChannelClosed,

    #[error("dibatalkan")]
    Cancelled,

    #[error("protokol: {0}")]
    Protocol(String),

    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Apakah error ini layak dicoba ulang (dipakai mesin retry).
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Timeout(_) => true,
            Error::Transport { retryable, .. } => *retryable,
            _ => false,
        }
    }
}
