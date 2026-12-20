//! Pembacaan body respons: dekompresi streaming (br/zstd/gzip) tanpa menampung
//! seluruh body di memori, dan dukungan respons tanpa kompresi.
//!
//! `BodyReader` menyalurkan frame HTTP menjadi `AsyncRead`; dekoder
//! async-compression dibangun berlapis bila `Content-Encoding` berisi beberapa
//! token (mis. `gzip, br` — diurai dari dalam ke luar).

use std::error::Error as StdError;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZstdDecoder};
use bytes::Bytes;
use http::HeaderValue;
use tokio::io::{AsyncRead, AsyncReadExt, BufReader, ReadBuf};

use crate::error::{Error, Result};

/// Body yang sudah siap dibaca (dekompresi streaming mengalir di dalamnya).
pub type DecodedBody = Box<dyn AsyncRead + Unpin + Send>;

/// Konversi frame HTTP body menjadi `AsyncRead`. Generik agar bisa diuji dengan
/// body sintetis; produksi memakai `hyper::body::Incoming`.
struct BodyReader<B: http_body::Body<Data = Bytes> + Unpin> {
    body: Pin<Box<B>>,
    chunk: Bytes,
    pos: usize,
}

impl<B: http_body::Body<Data = Bytes> + Unpin> BodyReader<B> {
    fn new(body: B) -> Self {
        Self {
            body: Box::pin(body),
            chunk: Bytes::new(),
            pos: 0,
        }
    }
}

impl<B> AsyncRead for BodyReader<B>
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: StdError + Send + Sync + 'static,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        // Sisa chunk sebelumnya masih ada → salin dulu tanpa poll.
        if this.pos < this.chunk.len() {
            let n = (this.chunk.len() - this.pos).min(buf.remaining());
            buf.put_slice(&this.chunk[this.pos..this.pos + n]);
            this.pos += n;
            return Poll::Ready(Ok(()));
        }
        loop {
            match this.body.as_mut().poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Some(data) = frame.data_ref() {
                        this.chunk = data.clone();
                        this.pos = 0;
                        let n = this.chunk.len().min(buf.remaining());
                        buf.put_slice(&this.chunk[..n]);
                        this.pos = n;
                        return Poll::Ready(Ok(()));
                    }
                    // Frame trailer — lewati dan lanjut ke frame berikutnya.
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())), // EOF
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(io::Error::other(e))),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

const DECODE_BUF: usize = 64 * 1024;

/// Bangun rantai dekompresi dari header `Content-Encoding`.
/// Respons tanpa kompresi dikembalikan apa adanya (identitas).
pub fn decode<B>(encoding: Option<&HeaderValue>, body: B) -> Result<DecodedBody>
where
    B: http_body::Body<Data = Bytes> + Unpin + Send + 'static,
    B::Error: StdError + Send + Sync + 'static,
{
    let tokens: Vec<String> = match encoding.and_then(|v| v.to_str().ok()) {
        None | Some("") => Vec::new(),
        Some(s) => s
            .split(',')
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty() && t != "identity")
            .collect(),
    };

    let mut reader: DecodedBody = Box::new(BodyReader::new(body));
    // RFC 7231: daftar encoding urut sesuai penerapan; layer terluar adalah
    // token terakhir → bongkar dari depan (gzip dulu untuk "gzip, br").
    for token in tokens.iter() {
        reader = match token.as_str() {
            "gzip" | "x-gzip" => {
                Box::new(GzipDecoder::new(BufReader::with_capacity(DECODE_BUF, reader)))
            }
            "br" => Box::new(BrotliDecoder::new(BufReader::with_capacity(
                DECODE_BUF,
                reader,
            ))),
            "zstd" => Box::new(ZstdDecoder::new(BufReader::with_capacity(
                DECODE_BUF,
                reader,
            ))),
            other => {
                return Err(Error::UnsupportedEncoding(other.to_string()));
            }
        };
    }
    Ok(reader)
}

/// Baca seluruh body (sudah ter-dekompresi) ke memori.
/// `cap_hint` dipakai untuk pre-allocation dari Content-Length.
pub(crate) async fn read_all(
    reader: &mut DecodedBody,
    cap_hint: Option<u64>,
) -> Result<Vec<u8>, Error> {
    let prealloc = cap_hint
        .unwrap_or(0)
        .min(16 * 1024 * 1024)
        .min(usize::MAX as u64) as usize;
    let mut out = Vec::with_capacity(prealloc);
    reader.read_to_end(&mut out).await?;
    Ok(out)
}

/// Kompresi body request brotli. Dipakai hanya bila host dikonfigurasi
/// `brotli_request = true` (default mati) — body di-buffer dulu karena
/// request body pada praktiknya kecil.
pub(crate) async fn compress_brotli(data: &[u8]) -> Result<Bytes, Error> {
    use tokio::io::AsyncWriteExt;
    let mut enc = async_compression::tokio::write::BrotliEncoder::new(Vec::with_capacity(
        data.len() / 2 + 64,
    ));
    enc.write_all(data).await?;
    enc.shutdown().await?;
    Ok(Bytes::from(enc.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;

    async fn roundtrip(encoding: &'static str) {
        use async_compression::tokio::write::{BrotliEncoder, GzipEncoder, ZstdEncoder};
        use tokio::io::AsyncWriteExt;

        let raw = b"zr-net | kompresi streaming | ".repeat(200);
        let mut compressed = Vec::new();
        match encoding {
            "gzip" => {
                let mut e = GzipEncoder::new(&mut compressed);
                e.write_all(&raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            "br" => {
                let mut e = BrotliEncoder::new(&mut compressed);
                e.write_all(&raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            "zstd" => {
                let mut e = ZstdEncoder::new(&mut compressed);
                e.write_all(&raw).await.unwrap();
                e.shutdown().await.unwrap();
            }
            _ => panic!("encoding uji tidak dikenal"),
        }

        // Simulasikan body HTTP terkompresi → decode harus mengembalikan raw.
        let hdr = HeaderValue::from_static(encoding);
        let mut reader = decode(Some(&hdr), Full::new(Bytes::from(compressed))).unwrap();
        let out = read_all(&mut reader, Some(raw.len() as u64)).await.unwrap();
        assert_eq!(out, raw.to_vec(), "roundtrip {encoding} gagal");
    }

    #[tokio::test]
    async fn gzip_roundtrip() {
        roundtrip("gzip").await;
    }

    #[tokio::test]
    async fn brotli_roundtrip() {
        roundtrip("br").await;
    }

    #[tokio::test]
    async fn zstd_roundtrip() {
        roundtrip("zstd").await;
    }

    #[tokio::test]
    async fn identity_when_no_encoding() {
        let raw = b"tanpa kompresi".to_vec();
        let mut reader = decode(None, Full::new(Bytes::from(raw.clone()))).unwrap();
        let out = read_all(&mut reader, None).await.unwrap();
        assert_eq!(out, raw);
    }

    #[tokio::test]
    async fn stacked_encoding_gzip_over_brotli() {
        use async_compression::tokio::write::{BrotliEncoder, GzipEncoder};
        use tokio::io::AsyncWriteExt;

        let raw = b"berlapis: br di dalam, gzip di luar ".repeat(50);
        // 1) kompresi brotli (dalam)
        let mut br = Vec::new();
        let mut e1 = BrotliEncoder::new(&mut br);
        e1.write_all(&raw).await.unwrap();
        e1.shutdown().await.unwrap();
        // 2) kompresi gzip (luar)
        let mut gz = Vec::new();
        let mut e2 = GzipEncoder::new(&mut gz);
        e2.write_all(&br).await.unwrap();
        e2.shutdown().await.unwrap();

        let hdr = HeaderValue::from_static("gzip, br");
        let mut reader = decode(Some(&hdr), Full::new(Bytes::from(gz))).unwrap();
        let out = read_all(&mut reader, None).await.unwrap();
        assert_eq!(out, raw.to_vec());
    }

    #[tokio::test]
    async fn unknown_encoding_is_error() {
        let hdr = HeaderValue::from_static("snappy");
        let err = match decode(Some(&hdr), Full::new(Bytes::new())) {
            Ok(_) => panic!("seharusnya gagal"),
            Err(e) => e,
        };
        assert!(matches!(err, Error::UnsupportedEncoding(_)));
    }
}
