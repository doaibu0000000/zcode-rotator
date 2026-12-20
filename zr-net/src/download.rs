//! Unduhan besar: pecah menjadi beberapa Range request paralel (hanya bila
//! server membuktikan dukungan Range), tulis tiap bagian pada offsetnya di
//! file tujuan, lalu verifikasi ukuran total.
//!
//! PERHATIAN RATE LIMIT SERVER PIHAK KETIGA:
//! - Setiap part adalah request penuh — N part = N request bersamaan, dan
//!   semuanya tetap melewati token bucket host + semaphore global.
//! - Default 8 part sudah agresif untuk server pihak ketiga. Turunkan lewat
//!   `HostConfig::download_parts` bila server/WAF-nya ketat, atau biarkan
//!   fallback streaming tunggal (dipakai otomatis bila Range tidak didukung).
//! - Probe memakai `Range: bytes=0-0` alih-alih membaca `Accept-Ranges`,
//!   karena lebih dapat diandalkan; bila server membalas 200 (Range diabaikan),
//!   body probe = seluruh file dan kita langsung stream — tanpa transfer ganda.

use std::io::SeekFrom;
use std::path::Path;
use std::sync::Weak;
use std::time::{Duration, Instant};

use http::HeaderValue;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::client::HttpClient;
use crate::error::{Error, Result};
use crate::spec::RequestSpec;

const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Jumlah Range request paralel. JAGA TETAP KECIL untuk server pihak ketiga.
    pub parts: usize,
    /// Unduhan di bawah ukuran ini tidak dipecah (hemat request).
    pub min_parallel_bytes: u64,
    pub write_buf: usize,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            parts: 8,
            min_parallel_bytes: 8 * MIB,
            write_buf: 128 * 1024,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadReport {
    pub bytes: u64,
    pub parts: usize,
    pub parallel: bool,
    pub elapsed: Duration,
    /// Throughput MB/s (1 MB = 1.048.576 byte).
    pub mbps: f64,
}

impl HttpClient {
    /// Unduh `url` ke `dest` dengan strategi paralel bila memungkinkan.
    pub async fn download_to(
        &self,
        url: &str,
        dest: &Path,
        opts: DownloadOptions,
    ) -> Result<DownloadReport> {
        let started = Instant::now();

        // Probe: GET dengan Range bytes=0-0.
        let probe = RequestSpec::get(url).header("range", "bytes=0-0");
        let probe_resp = self.send(probe).await?;

        if probe_resp.status == http::StatusCode::PARTIAL_CONTENT {
            let host_cfg = self.host_config_for(url);
            let parts = host_cfg.download_parts.unwrap_or(opts.parts).max(1);
            let total = content_range_total(probe_resp.headers.get("content-range"))
                .ok_or_else(|| {
                    Error::Protocol(String::from("Content-Range tidak bisa diparse"))
                })?;

            // Drain byte probe (1 byte) agar koneksi rapi kembali ke pool.
            let _ = probe_resp.drain().await;

            let file = tokio::fs::File::create(dest).await?;
            file.set_len(total).await?;
            drop(file);

            if total == 0 {
                return Ok(report(0, 0, true, started));
            }

            let ranges = split_ranges(total, parts);
            let part_count = ranges.len();
            let mut handles = Vec::with_capacity(part_count);
            for (start, end) in ranges {
                let weak: Weak<HttpClient> = self.weak();
                let url = url.to_string();
                let dest = dest.to_path_buf();
                let write_buf = opts.write_buf;
                handles.push(tokio::spawn(async move {
                    let client = weak.upgrade().ok_or(Error::Cancelled)?;
                    fetch_part(&client, &url, start, end, &dest, write_buf).await
                }));
            }
            let mut sum = 0u64;
            for handle in handles {
                sum += handle
                    .await
                    .map_err(|e| Error::Other(format!("task part: {e}")))??;
            }
            if sum != total {
                return Err(Error::Protocol(format!(
                    "ukuran unduhan {sum} byte != total {total} byte"
                )));
            }
            Ok(report(sum, part_count, true, started))
        } else if probe_resp.status == http::StatusCode::OK {
            // Server mengabaikan Range → body probe adalah seluruh file.
            let mut reader = probe_resp.into_reader();
            let mut file = tokio::fs::File::create(dest).await?;
            let n = copy_reader(&mut reader, &mut file, opts.write_buf).await?;
            file.flush().await?;
            Ok(report(n, 1, false, started))
        } else {
            Err(Error::Protocol(format!(
                "probe unduhan mengembalikan status {}",
                probe_resp.status
            )))
        }
    }
}

/// Unduh satu range ke offset file-nya. Melewati `send()` penuh: retries,
/// limiter host, dan semaphore global berlaku juga untuk part.
async fn fetch_part(
    client: &HttpClient,
    url: &str,
    start: u64,
    end: u64,
    dest: &Path,
    write_buf: usize,
) -> Result<u64> {
    let spec = RequestSpec::get(url)
        .header("range", format!("bytes={start}-{end}"))
        .cache(false);
    let resp = client.send(spec).await?;
    let status = resp.status;
    if status != http::StatusCode::PARTIAL_CONTENT {
        // Server mengabaikan Range pada part → jangan lanjut (hindari transfer ganda).
        let _ = resp.drain().await;
        return Err(Error::Protocol(format!(
            "range {start}-{end} bukan 206 (status {status})"
        )));
    }
    let mut reader = resp.into_reader();
    let mut file = tokio::fs::OpenOptions::new().write(true).open(dest).await?;
    file.seek(SeekFrom::Start(start)).await?;
    let mut buf = vec![0u8; write_buf.max(4096)];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).await?;
        total += n as u64;
    }
    let expect = end - start + 1;
    if total != expect {
        return Err(Error::Protocol(format!(
            "range {start}-{end}: {total}/{expect} byte"
        )));
    }
    Ok(total)
}

async fn copy_reader<R, W>(reader: &mut R, writer: &mut W, buf_size: usize) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
    W: tokio::io::AsyncWrite + Unpin + ?Sized,
{
    let mut buf = vec![0u8; buf_size.max(4096)];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            return Ok(total);
        }
        writer.write_all(&buf[..n]).await?;
        total += n as u64;
    }
}

fn report(bytes: u64, parts: usize, parallel: bool, started: Instant) -> DownloadReport {
    let elapsed = started.elapsed();
    let secs = elapsed.as_secs_f64();
    DownloadReport {
        bytes,
        parts,
        parallel,
        elapsed,
        mbps: if secs > 0.0 {
            bytes as f64 / MIB as f64 / secs
        } else {
            0.0
        },
    }
}

/// Total dari header `Content-Range: bytes 0-0/12345` (`*` = tidak diketahui).
fn content_range_total(value: Option<&HeaderValue>) -> Option<u64> {
    let text = value?.to_str().ok()?;
    let (_range, total) = text.rsplit_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    total.parse().ok()
}

/// Bagi [0, total) menjadi range inklusif [start, end] yang seimbang.
fn split_ranges(total: u64, parts: usize) -> Vec<(u64, u64)> {
    let parts = parts.max(1);
    let chunk = total.div_ceil(parts as u64);
    let mut out = Vec::new();
    let mut start = 0u64;
    while start < total {
        let end = (start + chunk).min(total) - 1;
        out.push((start, end));
        start = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_balanced_and_inclusive() {
        assert_eq!(split_ranges(10, 4), vec![(0, 2), (3, 5), (6, 8), (9, 9)]);
        assert_eq!(split_ranges(3, 8), vec![(0, 0), (1, 1), (2, 2)]);
        assert_eq!(split_ranges(0, 4), Vec::<(u64, u64)>::new());
        // Semua range meng-cover total tanpa lubang/tumpang tindih.
        let total = 123_457;
        let parts = split_ranges(total, 7);
        let mut covered = 0u64;
        for (s, e) in &parts {
            assert!(e >= s);
            assert_eq!(*s, covered);
            covered = e + 1;
        }
        assert_eq!(covered, total);
    }

    #[test]
    fn content_range_parsing() {
        let v = HeaderValue::from_static("bytes 0-0/10485760");
        assert_eq!(content_range_total(Some(&v)), Some(10_485_760));
        let v = HeaderValue::from_static("bytes 0-0/*");
        assert_eq!(content_range_total(Some(&v)), None);
        let v = HeaderValue::from_static("sampah");
        assert_eq!(content_range_total(Some(&v)), None);
    }
}
