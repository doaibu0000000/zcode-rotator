//! Cache DNS ter-shard dengan TTL.
//!
//! Tujuan: satu kali lookup per host per TTL, sehingga pada ratusan ribu request
//! tidak ada biaya resolusi DNS per request. Lock dipegang sangat singkat dan
//! tidak pernah melintasi titik `.await`.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const SHARDS: usize = 16;
/// Batasi jumlah alamat per entri agar happy-path connect tetap cepat.
const MAX_ADDRS: usize = 8;

#[derive(Debug)]
struct Entry {
    addrs: Arc<Vec<SocketAddr>>,
    expires: Instant,
}

#[derive(Debug)]
pub struct DnsCache {
    shards: Vec<Mutex<HashMap<String, Entry>>>,
    hasher: RandomState,
    ttl: Duration,
}

impl DnsCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            hasher: RandomState::new(),
            ttl,
        }
    }

    fn shard_idx(&self, key: &str) -> usize {
        let mut h = self.hasher.build_hasher();
        h.write(key.as_bytes());
        (h.finish() as usize) % SHARDS
    }

    fn get(&self, key: &str) -> Option<Arc<Vec<SocketAddr>>> {
        let shard = self.shards[self.shard_idx(key)]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match shard.get(key) {
            Some(e) if e.expires > Instant::now() => Some(e.addrs.clone()),
            _ => None,
        }
    }

    /// Resolve dengan cache. Key = `host:port` karena alamat hasil lookup
    /// sudah membawa port. IP literal di-fast-path tanpa getaddrinfo.
    pub async fn resolve(&self, host: &str, port: u16) -> io::Result<Arc<Vec<SocketAddr>>> {
        let key = format!("{host}:{port}");
        if let Some(hit) = self.get(&key) {
            return Ok(hit);
        }
        let mut list: Vec<SocketAddr> = if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            tokio::net::lookup_host((host, port))
                .await
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("DNS lookup '{host}:{port}' gagal: {e}"),
                    )
                })?
                .take(MAX_ADDRS)
                .collect()
        };
        list.sort_by_key(|a| a.is_ipv6());
        if list.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("DNS tidak menemukan alamat untuk {host}"),
            ));
        }
        let arc = Arc::new(list);
        let mut shard = self.shards[self.shard_idx(&key)]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shard.insert(
            key,
            Entry {
                addrs: arc.clone(),
                expires: Instant::now() + self.ttl,
            },
        );
        Ok(arc)
    }

    /// Pre-resolve tanpa memakai hasilnya (dipakai `warmup`).
    pub async fn warm(&self, host: &str, port: u16) -> io::Result<usize> {
        let addrs = self.resolve(host, port).await?;
        Ok(addrs.len())
    }

    /// Pin satu host:port ke alamat tertentu (DoH fallback / resolve manual).
    /// Entri berlaku seperti entri cache biasa (TTL) dan mengalahkan lookup.
    pub fn set_override(&self, host: &str, port: u16, addr: SocketAddr) {
        let key = format!("{host}:{port}");
        let mut shard = self.shards[self.shard_idx(&key)]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        shard.insert(
            key,
            Entry {
                addrs: Arc::new(vec![addr]),
                expires: Instant::now() + self.ttl,
            },
        );
    }

    /// Hapus seluruh cache (mis. setelah perubahan jaringan).
    pub fn purge(&self) {
        for shard in &self.shards {
            shard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
    }

    /// Jumlah entri ter-cache (semua shard).
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| {
                s.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len()
            })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_hit_returns_same_allocation() {
        let cache = DnsCache::new(Duration::from_secs(60));
        let a = cache.resolve("localhost", 12345).await.unwrap();
        let b = cache.resolve("localhost", 12345).await.unwrap();
        // Hit cache mengembalikan Arc yang sama persis (tanpa lookup baru).
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!a.is_empty());
        assert_eq!(cache.len(), 1);
        cache.purge();
        assert!(cache.is_empty());
    }
}
