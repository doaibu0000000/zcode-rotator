//! JSON: parsing cepat via simd-json + streaming NDJSON.
//!
//! Streaming JSON benar-benar inkremental untuk format NDJSON (JSON Lines):
//! setiap baris di-parse dan dilepas ke pemanggil begitu datang, tanpa
//! menunggu seluruh body selesai. Untuk dokumen JSON tunggal yang besar,
//! parsing dilakukan sekaligus dengan simd-json (SIMD) setelah body terkumpul —
//! serde/simd-json tidak menyediakan parser inkremental dokumen tunggal.

use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;

use crate::body::DecodedBody;
use crate::error::{Error, Result};

/// Parse dokumen JSON dengan simd-json.
pub fn parse<T: DeserializeOwned>(mut bytes: Vec<u8>) -> Result<T> {
    simd_json::from_slice(&mut bytes).map_err(|e| Error::Json(e.to_string()))
}

/// Stream NDJSON (JSON Lines) dari body respons.
/// `next_json()` mengembalikan `None` saat stream habis.
pub struct NdjsonStream {
    reader: DecodedBody,
    buf: Vec<u8>,
    eof: bool,
}

impl NdjsonStream {
    pub(crate) fn new(reader: DecodedBody) -> Self {
        Self {
            reader,
            buf: Vec::with_capacity(8 * 1024),
            eof: false,
        }
    }

    async fn fill(&mut self) -> Result<()> {
        let mut tmp = [0u8; 16 * 1024];
        let n = self.reader.read(&mut tmp).await?;
        if n == 0 {
            self.eof = true;
        } else {
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    /// Baris JSON mentah berikutnya (tanpa '\n'). `None` = stream habis.
    pub async fn next_line(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                line.pop(); // buang '\n'
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    continue; // lewati baris kosong
                }
                return Ok(Some(line));
            }
            if self.eof {
                // Sisa tanpa newline di akhir stream tetap merupakan baris.
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(std::mem::take(&mut self.buf)));
            }
            self.fill().await?;
        }
    }

    /// Nilai JSON berikutnya (di-parse simd-json per baris, streaming).
    pub async fn next_json(&mut self) -> Result<Option<serde_json::Value>> {
        match self.next_line().await? {
            None => Ok(None),
            Some(mut line) => Ok(Some(
                simd_json::from_slice(&mut line).map_err(|e| Error::Json(e.to_string()))?,
            )),
        }
    }

    /// Deserialize baris berikutnya langsung ke tipe target.
    pub async fn next_deserialize<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        match self.next_line().await? {
            None => Ok(None),
            Some(mut line) => Ok(Some(
                simd_json::from_slice(&mut line).map_err(|e| Error::Json(e.to_string()))?,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn parse_with_simd_json() {
        let v: serde_json::Value = parse(br#"{"a": 1, "b": [true, null, "x"]}"#.to_vec()).unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"][2], "x");
    }

    #[tokio::test]
    async fn ndjson_lines_with_partial_tail() {
        let data = b"{\"i\":1}\n{\"i\":2}\r\n\n{\"i\":3}"; // tanpa newline di akhir
        let mut s = NdjsonStream::new(Box::new(Cursor::new(data.to_vec())));
        assert_eq!(s.next_json().await.unwrap().unwrap()["i"], 1);
        assert_eq!(s.next_json().await.unwrap().unwrap()["i"], 2);
        // Baris kosong dilewati.
        assert_eq!(s.next_json().await.unwrap().unwrap()["i"], 3);
        assert!(s.next_json().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn ndjson_deserialize_typed() {
        let data = b"1\n2\n3\n";
        let mut s = NdjsonStream::new(Box::new(Cursor::new(data.to_vec())));
        let mut sum = 0i64;
        while let Some(n) = s.next_deserialize::<i64>().await.unwrap() {
            sum += n;
        }
        assert_eq!(sum, 6);
    }

    #[tokio::test]
    async fn invalid_json_is_error() {
        let data = b"{oops}\n";
        let mut s = NdjsonStream::new(Box::new(Cursor::new(data.to_vec())));
        assert!(s.next_json().await.is_err());
    }
}
