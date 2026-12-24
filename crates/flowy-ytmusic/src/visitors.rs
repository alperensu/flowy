//! Akış adreslerinin kaynağı: ziyaretçi kimliği ve o kimlikle verilen adresler.
//!
//! YouTube bazı ziyaretçi kimlikleriyle üretilen adreslerin yalnız ilk 1 MiB'ını verir, sonraki
//! her aralığa 403 döner. Bu, kimlik alınırken görülmez. Ses katmanı ilk parçayı çalarken
//! sonrakini önden okur; ret orada, sesten yaklaşık bir dakika önce ortaya çıkar ve
//! [`UrlRewriter::renew`] ile buraya gelir: kimlik değiştirilir, aynı dosyanın yeni adresi
//! verilir, okuyucu aynı aralığı onunla ister. Yeni kimliğin denemesi de o istektir: yine ret
//! gelirse bir sonraki kimlik denenir. Böylece olağan şarkı açılışında ek istek yoktur.
//!
//! Kimlikler ve adresler yalnız bellekte durur; günlüğe veya diske yazılmaz.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use flowy_plugin_api::{
    AudioStream, ErrorKind, ProviderError, ProviderResult, UrlRewriter, with_timeout,
};

use crate::client::VISITOR_MAX_AGE;
use crate::clients;
use crate::nodes::{NodeMemory, query_param};
use crate::stream::{expire_of, parse_player_response, resolve_with_visitor};

/// Ret sonrası alınan yeni kimliklerin sınırları: [`SCRAPE_WINDOW`] içinde şarkı başına ve toplam.
const MAX_SCRAPES_PER_SONG: usize = 4;
const MAX_SCRAPES: usize = 12;
const SCRAPE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Bir yenilemenin (ana sayfa + oynatıcı isteği) toplam süresi.
const RENEW_TIMEOUT: Duration = Duration::from_secs(20);
/// Hatırlanan çözüm ve kısıtlı kimlik sayısı.
const MAX_ISSUED: usize = 64;
const MAX_LIMITED: usize = 32;

/// YouTube'a giden iki istek (testler yerel sunucuyla değiştirir).
#[async_trait]
pub(crate) trait Web: Send + Sync {
    async fn scrape(&self) -> ProviderResult<String>;
    async fn player(&self, video_id: &str, visitor: &str) -> ProviderResult<Vec<AudioStream>>;
}

struct YouTube(reqwest::Client);

#[async_trait]
impl Web for YouTube {
    async fn scrape(&self) -> ProviderResult<String> {
        clients::scrape_visitor_data(&self.0).await
    }
    async fn player(&self, video_id: &str, visitor: &str) -> ProviderResult<Vec<AudioStream>> {
        parse_player_response(&clients::fetch_player(&self.0, video_id, visitor).await?)
    }
}

/// Her işlem kendi istemcisini kurar: yenileme kısa ömürlü bir çalışma zamanında koşar.
type Connect = Box<dyn Fn() -> ProviderResult<Box<dyn Web>> + Send + Sync>;

fn youtube() -> ProviderResult<Box<dyn Web>> {
    let http =
        clients::http_client().map_err(|e| ProviderError::new(ErrorKind::Other, e.to_string()))?;
    Ok(Box::new(YouTube(http)))
}

#[derive(Clone)]
pub(crate) struct Visitor {
    pub(crate) id: String,
    at: Instant,
    /// Artan sıra numarası; adresler hangi kimlikle alındığını bununla bilir.
    generation: u64,
}

/// Bir çözümün verdiği adresler.
struct Issued {
    video_id: String,
    generation: u64,
    urls: Vec<String>,
}

#[derive(Default)]
struct State {
    visitor: Option<Visitor>,
    last_generation: u64,
    issued: VecDeque<Issued>,
    /// Adresleri reddedilen kimlikler.
    limited: VecDeque<(u64, String)>,
    /// Ret sonrası kimlik istekleri (an, şarkı).
    scrapes: VecDeque<(Instant, String)>,
}

impl State {
    fn adopt(&mut self, id: String) -> u64 {
        self.last_generation += 1;
        self.visitor = Some(Visitor {
            id,
            at: Instant::now(),
            generation: self.last_generation,
        });
        self.last_generation
    }
}

pub(crate) struct StreamSource {
    nodes: NodeMemory,
    state: Mutex<State>,
    /// Yenilemeler sırayla yapılır: aynı anda gelen retler tek kimlik değişimine iner.
    renewing: Mutex<()>,
    connect: Connect,
}

fn expired(url: &str) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    expire_of(url).is_some_and(|t| t <= now)
}

/// İki adres bayt bayt aynı dosyayı mı gösteriyor (biçim, uzunluk, sürüm)?
fn same_file(a: &str, b: &str) -> bool {
    query_param(a, "itag").is_some()
        && ["itag", "clen", "lmt"]
            .iter()
            .all(|k| query_param(a, k) == query_param(b, k))
}

impl StreamSource {
    pub(crate) fn new() -> Self {
        Self::with_web(Box::new(youtube))
    }

    fn with_web(connect: Connect) -> Self {
        StreamSource {
            nodes: NodeMemory::new(),
            state: Mutex::default(),
            renewing: Mutex::new(()),
            connect,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Saklanan kimlik; [`VISITOR_MAX_AGE`]'den eskiyse `None`.
    pub(crate) fn visitor_at(&self, now: Instant) -> Option<Visitor> {
        self.state()
            .visitor
            .clone()
            .filter(|v| now.saturating_duration_since(v.at) < VISITOR_MAX_AGE)
    }

    pub(crate) fn set_visitor(&self, id: Option<String>) {
        let mut s = self.state();
        match id {
            Some(id) => {
                s.adopt(id);
            }
            None => s.visitor = None,
        }
    }

    pub(crate) fn is_limited(&self, id: &str) -> bool {
        self.state().limited.iter().any(|(_, l)| l == id)
    }

    /// Hesap değişiminde her şeyi unutur. Sıra numarası ve istek sınırları sürer.
    pub(crate) fn clear(&self) {
        let mut s = self.state();
        s.visitor = None;
        s.issued.clear();
        s.limited.clear();
        drop(s);
        self.nodes.clear();
    }

    /// Şarkının adreslerini saklanan kimlikle, o reddedilirse yenisiyle alır.
    pub(crate) async fn resolve(&self, video_id: &str) -> ProviderResult<Vec<AudioStream>> {
        let web = (self.connect)()?;
        let web = &*web;
        let cached = self.visitor_at(Instant::now());
        let generation = cached.as_ref().map_or(0, |v| v.generation);
        let (res, fresh) = resolve_with_visitor(
            cached.map(|v| v.id),
            |v| async move { web.player(video_id, &v).await },
            || web.scrape(),
        )
        .await;
        let streams = res?;
        let mut s = self.state();
        // Eski kimlik oynatıcı isteğinde reddedildi, yenisi çalıştı: sonrakiler onu kullanır.
        let generation = fresh.map_or(generation, |v| s.adopt(v));
        Self::register(&mut s, video_id, generation, &streams);
        Ok(streams)
    }

    fn register(s: &mut State, video_id: &str, generation: u64, streams: &[AudioStream]) {
        if s.issued.len() >= MAX_ISSUED {
            s.issued.pop_front();
        }
        s.issued.push_back(Issued {
            video_id: video_id.to_string(),
            generation,
            urls: streams.iter().map(|x| x.url.clone()).collect(),
        });
    }

    fn issue_of(&self, url: &str) -> Option<(String, u64)> {
        self.state()
            .issued
            .iter()
            .find(|i| i.urls.iter().any(|u| u == url))
            .map(|i| (i.video_id.clone(), i.generation))
    }

    /// Kısıtlı olduğu anlaşılan bir kimliğin adresi mi? Bilinmeyen adres kullanılabilir sayılır.
    pub(crate) fn usable(&self, url: &str) -> bool {
        let Some((_, generation)) = self.issue_of(url) else {
            return true;
        };
        !self.state().limited.iter().any(|(g, _)| *g == generation)
    }

    /// Yeni kimlik istemeye hak var mı; varsa sayar.
    fn may_scrape(&self, video_id: &str) -> bool {
        let mut s = self.state();
        s.scrapes.retain(|(at, _)| at.elapsed() < SCRAPE_WINDOW);
        let of_song = s.scrapes.iter().filter(|(_, v)| v == video_id).count();
        if of_song >= MAX_SCRAPES_PER_SONG || s.scrapes.len() >= MAX_SCRAPES {
            return false;
        }
        s.scrapes.push_back((Instant::now(), video_id.to_string()));
        true
    }

    /// `generation` kimliğinin adresi reddedildi: kısıtlı sayar ve yerine yenisini koyar. Yenisi
    /// alınamazsa eskisi kalır (eldekinin en iyisi).
    async fn replace_visitor(
        &self,
        web: &dyn Web,
        video_id: &str,
        generation: u64,
    ) -> ProviderResult<(String, u64)> {
        while self.may_scrape(video_id) {
            let id = web.scrape().await?;
            let mut s = self.state();
            if s.limited.iter().any(|(_, l)| *l == id)
                || s.visitor.as_ref().is_some_and(|v| v.id == id)
            {
                continue;
            }
            if let Some(old) = s.visitor.take().filter(|v| v.generation == generation) {
                if s.limited.len() >= MAX_LIMITED {
                    s.limited.pop_front();
                }
                s.limited.push_back((generation, old.id));
            }
            let generation = s.adopt(id.clone());
            return Ok((id, generation));
        }
        Err(ProviderError::new(
            ErrorKind::RateLimited,
            "yeni ziyaretçi kimliği sınırı doldu",
        ))
    }

    async fn renewed(&self, url: &str, video_id: &str, generation: u64) -> ProviderResult<String> {
        let web = (self.connect)()?;
        let (id, generation) = match self.visitor_at(Instant::now()) {
            // Kimlik bu arada değişmiş: geç gelen ret yenisine dokunmaz.
            Some(v) if v.generation != generation => (v.id, v.generation),
            _ => self.replace_visitor(&*web, video_id, generation).await?,
        };
        // Aynı şarkının başka bir okuyucusu yeni adresi az önce almış olabilir.
        let known = self
            .state()
            .issued
            .iter()
            .filter(|i| i.generation == generation && i.video_id == video_id)
            .flat_map(|i| &i.urls)
            .find(|u| same_file(url, u) && !expired(u))
            .cloned();
        if let Some(u) = known {
            return Ok(u);
        }
        let streams = web.player(video_id, &id).await?;
        Self::register(&mut self.state(), video_id, generation, &streams);
        streams
            .into_iter()
            .map(|s| s.url)
            .find(|u| same_file(url, u))
            .ok_or_else(|| ProviderError::new(ErrorKind::Unavailable, "aynı biçim bulunamadı"))
    }
}

impl UrlRewriter for StreamSource {
    fn rewrite(&self, url: &str) -> String {
        self.nodes.rewrite(url)
    }
    fn failover(&self, url: &str) -> Option<String> {
        UrlRewriter::failover(&self.nodes, url)
    }
    fn remember(&self, from_host: &str, to_host: &str) {
        self.nodes.remember(from_host, to_host)
    }
    /// Yalnız bu kaynağın verdiği, süresi dolmamış adresler yenilenir; hesap (TV) ve yt-dlp
    /// adresleri burada bilinmez.
    fn renew(&self, url: &str, cancelled: &dyn Fn() -> bool) -> Option<String> {
        if expired(url) {
            return None;
        }
        let (video_id, generation) = self.issue_of(url)?;
        let _one = self.renewing.lock().unwrap_or_else(|e| e.into_inner());
        // Sıra beklenirken okuyucu kapanmış veya iş iptal edilmiş olabilir.
        if cancelled() {
            return None;
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let renewed = rt.block_on(with_timeout(
            RENEW_TIMEOUT,
            self.renewed(url, &video_id, generation),
        ));
        // Olağan kapanış, takılan bir DNS sorgusunu kilit elde beklerdi.
        rt.shutdown_background();
        renewed.ok()
    }
}

#[cfg(test)]
mod tests;
