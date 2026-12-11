//! googlevideo düğüm yedeği: `mn=` listesindeki ikinci düğüme geçiş ve çalışan düğüm hafızası.

use std::collections::HashMap;
use std::sync::Mutex;

use flowy_plugin_api::UrlRewriter;

const MAX_ENTRIES: usize = 64;

/// `scheme://host` sonrası ana makine adının bayt aralığını verir.
fn host_range(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some((start, start + end))
}

fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let q = url.split_once('?')?.1;
    q.split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

/// URL'deki `mn=` listesinin ikinci düğümüyle ana makineyi değiştirir
/// (`rr1---sn-aaa.googlevideo.com` -> `rr1---sn-bbb.googlevideo.com`). Sorgu ve yol
/// bayt bayt korunur. `mn` yoksa, tek düğümlüyse veya ana makine beklenen biçimde
/// değilse `None`.
pub fn failover_url(url: &str) -> Option<String> {
    let mn = query_param(url, "mn")?;
    let second = mn.split("%2C").flat_map(|p| p.split(',')).nth(1)?;
    if second.is_empty()
        || !second
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    let (hs, he) = host_range(url)?;
    let host = &url[hs..he];
    let (prefix, tail) = host.split_once("---")?;
    let domain = tail.split_once('.')?.1;
    Some(format!(
        "{}{prefix}---{second}.{domain}{}",
        &url[..hs],
        &url[he..]
    ))
}

/// İlk düğüm -> çalışan düğüm eşlemesini tutar; aynı oturumdaki sonraki istekler
/// doğrudan çalışan düğüme gider.
#[derive(Default)]
pub struct NodeMemory {
    map: Mutex<HashMap<String, String>>,
}

impl NodeMemory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rewrite(&self, url: &str) -> String {
        let Some((hs, he)) = host_range(url) else {
            return url.to_string();
        };
        let to = self
            .map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&url[hs..he])
            .cloned();
        match to {
            Some(to) => format!("{}{to}{}", &url[..hs], &url[he..]),
            None => url.to_string(),
        }
    }

    /// Öğrenilmiş düğüm eşlemelerini siler (hesap değişiminde).
    pub fn clear(&self) {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn remember(&self, from_host: &str, to_host: &str) {
        let ok = |h: &str| h.ends_with(".googlevideo.com") && !h.contains(['/', '?', '#', '@']);
        if from_host == to_host || !ok(from_host) || !ok(to_host) {
            return;
        }
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() >= MAX_ENTRIES && !m.contains_key(from_host) {
            m.clear();
        }
        m.insert(from_host.to_string(), to_host.to_string());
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
