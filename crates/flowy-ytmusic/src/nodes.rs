//! googlevideo düğüm yedeği: `mn=` listesindeki diğer düğüme geçiş ve çalışan düğüm hafızası.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use flowy_plugin_api::UrlRewriter;

use crate::stream::is_stream_url;

const MAX_ENTRIES: usize = 64;
/// Öğrenilen eşleme ve ulaşılamaz düğüm kaydı bu süre geçerlidir; sonra birincil düğüm
/// yeniden denenir (ISS önbellek düğümleri aralıklı olarak geri geliyor).
pub const NODE_TTL: Duration = Duration::from_secs(180);

/// `scheme://host` sonrası ana makine adının bayt aralığını verir.
fn host_range(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some((start, start + end))
}

pub(crate) fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let q = url.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

fn mn_nodes(url: &str) -> Vec<&str> {
    query_param(url, "mn")
        .map(|mn| mn.split("%2C").flat_map(|p| p.split(',')).collect())
        .unwrap_or_default()
}

/// Yeniden yazılmış bir URL'nin akış politikası: `is_stream_url` (ayrıştırılmış URL, https,
/// `*.googlevideo.com`) ve ayrıştırıcının gördüğü ana makine metinle kurulanla aynı.
fn policy_ok(url: &str, built_host: &str) -> bool {
    is_stream_url(url)
        && url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| h == built_host.to_ascii_lowercase())
}

/// Ana makinedeki düğümü URL'nin `mn=` listesindeki bir sonraki düğümle değiştirir
/// (`rr1---sn-aaa.googlevideo.com` -> `rr1---sn-bbb.googlevideo.com`; listenin sonundan başa
/// döner, böylece yedek de başarısız olunca birincil yeniden denenir). Düğüm listede yoksa
/// ikinci öğe seçilir. Sorgu ve yol bayt bayt korunur. `mn` yoksa, tek düğümlüyse, ana makine
/// beklenen biçimde değilse veya sonuç akış politikasına uymuyorsa `None`.
pub fn failover_url(url: &str) -> Option<String> {
    if !is_stream_url(url) {
        return None;
    }
    let nodes = mn_nodes(url);
    if nodes.len() < 2 {
        return None;
    }
    let (hs, he) = host_range(url)?;
    let host = &url[hs..he];
    let (prefix, tail) = host.split_once("---")?;
    let (current, domain) = tail.split_once('.')?;
    let next = match nodes.iter().position(|n| *n == current) {
        Some(i) => nodes[(i + 1) % nodes.len()],
        None => nodes[1],
    };
    if next.is_empty()
        || next == current
        || !next.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    let new_host = format!("{prefix}---{next}.{domain}");
    let out = format!("{}{new_host}{}", &url[..hs], &url[he..]);
    policy_ok(&out, &new_host).then_some(out)
}

/// `rr1---sn-bbb.googlevideo.com` -> `sn-bbb`.
fn node_of(host: &str) -> Option<&str> {
    host.split_once("---")
        .and_then(|(_, t)| t.split_once('.'))
        .map(|(n, _)| n)
}

/// `host` (`rr1---sn-bbb.googlevideo.com`) düğümü URL'nin `mn=` listesinde mi?
fn node_listed(url: &str, host: &str) -> bool {
    node_of(host).is_some_and(|node| mn_nodes(url).contains(&node))
}

fn fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < NODE_TTL
}

/// İlk düğüm -> çalışan düğüm eşlemesini tutar; aynı oturumdaki sonraki istekler
/// doğrudan çalışan düğüme gider. Kayıtlar [`NODE_TTL`] sonra unutulur.
#[derive(Default)]
pub struct NodeMemory {
    map: Mutex<HashMap<String, (String, Instant)>>,
    /// Ulaşılamadığı görülen düğümler (`sn-...`): aynı düğümün başka `rrN` ana makineleri de
    /// bağlantı zaman aşımı beklenmeden doğrudan `mn=` yedeğine gider.
    dead: Mutex<HashMap<String, Instant>>,
}

impl NodeMemory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rewrite(&self, url: &str) -> String {
        self.rewrite_at(url, Instant::now())
    }

    /// [`NodeMemory::rewrite`], verilen anda (testler için).
    pub fn rewrite_at(&self, url: &str, now: Instant) -> String {
        if !is_stream_url(url) {
            return url.to_string();
        }
        let Some((hs, he)) = host_range(url) else {
            return url.to_string();
        };
        let to = self
            .map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&url[hs..he])
            .filter(|(_, at)| fresh(*at, now))
            .map(|(to, _)| to.clone())
            // Only a node from this URL's own `mn=` list can serve its signature; any other host
            // answers HTTP 400.
            .filter(|to| node_listed(url, to));
        let candidate = match to {
            Some(to) => {
                let out = format!("{}{to}{}", &url[..hs], &url[he..]);
                policy_ok(&out, &to).then_some(out)
            }
            None => {
                let dead = node_of(&url[hs..he]).is_some_and(|n| {
                    self.dead
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(n)
                        .is_some_and(|at| fresh(*at, now))
                });
                // Yedek, URL'nin kendi `mn=` listesinden seçilir (imzası orada geçerli).
                dead.then(|| failover_url(url)).flatten()
            }
        };
        candidate.unwrap_or_else(|| url.to_string())
    }

    /// Öğrenilmiş düğüm eşlemelerini siler (hesap değişiminde).
    pub fn clear(&self) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.dead.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn remember(&self, from_host: &str, to_host: &str) {
        self.remember_at(from_host, to_host, Instant::now())
    }

    /// [`NodeMemory::remember`], verilen anda (testler için). `to_host` az önce yanıt verdi:
    /// onun ölü kaydı ve ondan yapılan eşleme silinir.
    pub fn remember_at(&self, from_host: &str, to_host: &str, now: Instant) {
        let ok = |h: &str| h.ends_with(".googlevideo.com") && !h.contains(['/', '?', '#', '@']);
        if from_host == to_host || !ok(from_host) || !ok(to_host) {
            return;
        }
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, (_, at)| fresh(*at, now));
        m.remove(to_host);
        if m.len() >= MAX_ENTRIES && !m.contains_key(from_host) {
            m.clear();
        }
        m.insert(from_host.to_string(), (to_host.to_string(), now));
        drop(m);
        let mut d = self.dead.lock().unwrap_or_else(|e| e.into_inner());
        d.retain(|_, at| fresh(*at, now));
        if let Some(b) = node_of(to_host) {
            d.remove(b);
        }
        if let (Some(a), Some(b)) = (node_of(from_host), node_of(to_host))
            && a != b
        {
            if d.len() >= MAX_ENTRIES && !d.contains_key(a) {
                d.clear();
            }
            d.insert(a.to_string(), now);
        }
    }

    /// Kayıt sayıları (eşleme, ölü düğüm); sınır testleri için.
    pub fn entry_counts(&self) -> (usize, usize) {
        (
            self.map.lock().unwrap_or_else(|e| e.into_inner()).len(),
            self.dead.lock().unwrap_or_else(|e| e.into_inner()).len(),
        )
    }
}

impl UrlRewriter for NodeMemory {
    fn rewrite(&self, url: &str) -> String {
        NodeMemory::rewrite(self, url)
    }
    fn failover(&self, url: &str) -> Option<String> {
        failover_url(url)
    }
    fn remember(&self, from_host: &str, to_host: &str) {
        NodeMemory::remember(self, from_host, to_host)
    }
}
