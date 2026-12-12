use std::path::Path;
use std::time::{Duration, Instant};

use flowy_app::{
    images::{COVER_PX, LARGE_PX},
    pages::{DISPLAY_MAX_CHARS, safe_text},
    warn,
};
use flowy_audio::PlaybackState;
use flowy_core::NowPlaying;
use flowy_plugin_api::Track;
use sha2::{Digest, Sha256};
use url::Url;
use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::{IRandomAccessStream, RandomAccessStreamReference};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::System::WinRT::{
    BSOS_DEFAULT, CreateRandomAccessStreamOverStream, ISystemMediaTransportControlsInterop,
    RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HSTRING, Result, factory};

use super::{Action, post_action};

const TICKS_PER_MS: u64 = 10_000;
const TIMELINE_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct Apartment;

impl Apartment {
    pub(super) fn enter() -> Result<Self> {
        // SAFETY: winit'in pencere iş parçacığındaki STA'ya dengeli bir WinRT kaydı ekler.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: aynı iş parçacığında başarılı RoInitialize çağrısını dengeler.
        unsafe { RoUninitialize() }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Metadata {
    title: String,
    artist: String,
    album: String,
    cover_url: Option<String>,
    large_cover_url: Option<String>,
}

impl From<&Track> for Metadata {
    fn from(track: &Track) -> Self {
        Self {
            title: safe_text(&track.title, DISPLAY_MAX_CHARS),
            artist: safe_text(&track.artist_line(), DISPLAY_MAX_CHARS),
            album: track
                .album
                .as_ref()
                .map_or_else(String::new, |a| safe_text(&a.name, DISPLAY_MAX_CHARS)),
            cover_url: track
                .best_thumbnail(COVER_PX)
                .map(|thumb| thumb.url.clone()),
            large_cover_url: track
                .best_thumbnail(LARGE_PX)
                .map(|thumb| thumb.url.clone()),
        }
    }
}

pub(super) struct MediaControls {
    controls: SystemMediaTransportControls,
    button_token: Option<i64>,
    seek_token: Option<i64>,
    last_metadata: Option<Metadata>,
    last_timeline: Option<(Instant, u64, Option<u64>)>,
}

impl MediaControls {
    pub(super) fn new(hwnd: HWND) -> Result<Self> {
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: HWND aynı süreçteki canlı üst düzey winit penceresine ait.
        let controls = unsafe { interop.GetForWindow(hwnd)? };
        let mut media = Self {
            controls,
            button_token: None,
            seek_token: None,
            last_metadata: None,
            last_timeline: None,
        };
        let button_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(|_, args| {
            ffi_callback(|| {
                let action = match args.ok()?.Button()? {
                    Button::Play => Action::Play,
                    Button::Pause => Action::Pause,
                    Button::Next => Action::Next,
                    Button::Previous => Action::Previous,
                    _ => return Ok(()),
                };
                post_action(action);
                Ok(())
            })
        });
        media.button_token = Some(media.controls.ButtonPressed(&button_handler)?);
        let seek_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(|_, args| {
            ffi_callback(|| {
                let ticks = args.ok()?.RequestedPlaybackPosition()?.Duration;
                if let Ok(ticks) = u64::try_from(ticks) {
                    post_action(Action::Seek(ticks / TICKS_PER_MS));
                }
                Ok(())
            })
        });
        media.seek_token = Some(
            media
                .controls
                .PlaybackPositionChangeRequested(&seek_handler)?,
        );
        Ok(media)
    }

    pub(super) fn publish(&mut self, now: Option<&NowPlaying>, images: &Path) {
        if let Err(e) = self.publish_inner(now, images) {
            warn(format!("Windows oynatma bilgileri güncellenemedi: {e}"));
        }
    }

    fn publish_inner(&mut self, now: Option<&NowPlaying>, images: &Path) -> Result<()> {
        let metadata = now.and_then(|n| n.track.as_ref()).map(Metadata::from);
        let enabled = metadata.is_some();
        let status = match now.map(|n| n.state).filter(|_| enabled) {
            Some(PlaybackState::Playing) => MediaPlaybackStatus::Playing,
            Some(PlaybackState::Paused) => MediaPlaybackStatus::Paused,
            Some(PlaybackState::Stopped) => MediaPlaybackStatus::Stopped,
            None => MediaPlaybackStatus::Closed,
        };
        self.controls.SetIsPlayEnabled(enabled)?;
        self.controls.SetIsPauseEnabled(enabled)?;
        self.controls.SetIsNextEnabled(enabled)?;
        self.controls.SetIsPreviousEnabled(enabled)?;
        self.controls.SetPlaybackStatus(status)?;
        if metadata != self.last_metadata {
            let display = self.controls.DisplayUpdater()?;
            display.ClearAll()?;
            if let Some(metadata) = &metadata {
                display.SetType(MediaPlaybackType::Music)?;
                let music = display.MusicProperties()?;
                music.SetTitle(&HSTRING::from(&metadata.title))?;
                music.SetArtist(&HSTRING::from(&metadata.artist))?;
                music.SetAlbumTitle(&HSTRING::from(&metadata.album))?;
                match cover_reference(images, metadata) {
                    Ok(Some(cover)) => {
                        if let Err(e) = display.SetThumbnail(&cover) {
                            warn(format!("Windows medya kapağı ayarlanamadı: {e}"));
                        }
                    }
                    Ok(None) => {}
                    Err(e) => warn(format!("Windows medya kapağı açılamadı: {e}")),
                }
            }
            display.Update()?;
            self.last_metadata = metadata;
        }
        self.controls.SetIsEnabled(enabled)
    }

    pub(super) fn timeline(&mut self, ms: u64, duration: Option<u64>, playing: bool, force: bool) {
        let ms = duration.map_or(ms, |end| ms.min(end));
        let now = Instant::now();
        if !force
            && let Some((at, previous, previous_duration)) = self.last_timeline
            && duration == previous_duration
        {
            let elapsed = now.duration_since(at);
            let expected = previous.saturating_add(elapsed.as_millis() as u64);
            if (playing && elapsed < TIMELINE_INTERVAL && ms.abs_diff(expected) < 300)
                || (!playing && ms == previous)
            {
                return;
            }
        }
        self.last_timeline = Some((now, ms, duration));
        if let Err(e) = self.publish_timeline(ms, duration) {
            warn(format!("Windows oynatma konumu güncellenemedi: {e}"));
        }
    }

    fn publish_timeline(&self, ms: u64, duration: Option<u64>) -> Result<()> {
        let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
        let end = timespan(duration.unwrap_or(ms));
        timeline.SetStartTime(timespan(0))?;
        timeline.SetMinSeekTime(timespan(if duration.is_some() { 0 } else { ms }))?;
        timeline.SetEndTime(end)?;
        timeline.SetMaxSeekTime(end)?;
        timeline.SetPosition(timespan(ms))?;
        self.controls.UpdateTimelineProperties(&timeline)
    }
}

impl Drop for MediaControls {
    fn drop(&mut self) {
        if let Some(token) = self.button_token
            && let Err(e) = self.controls.RemoveButtonPressed(token)
        {
            warn(format!("Windows medya tuşu aboneliği kaldırılamadı: {e}"));
        }
        if let Some(token) = self.seek_token
            && let Err(e) = self.controls.RemovePlaybackPositionChangeRequested(token)
        {
            warn(format!(
                "Windows oynatma konumu aboneliği kaldırılamadı: {e}"
            ));
        }
        if let Err(e) = self.controls.SetIsEnabled(false) {
            warn(format!("Windows medya denetimleri kapatılamadı: {e}"));
        }
    }
}

fn ffi_callback(run: impl FnOnce() -> Result<()>) -> Result<()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            let _ =
                std::panic::catch_unwind(|| warn(format!("Windows medya komutu alınamadı: {e}")));
            Err(e)
        }
        Err(_) => Err(E_FAIL.into()),
    }
}

fn timespan(ms: u64) -> TimeSpan {
    TimeSpan {
        Duration: ms.saturating_mul(TICKS_PER_MS).min(i64::MAX as u64) as i64,
    }
}

fn allowed_cover_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("i.ytimg.com" | "lh3.googleusercontent.com")
        )
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none())
    .then_some(url)
}

fn cover_reference(
    images: &Path,
    metadata: &Metadata,
) -> Result<Option<RandomAccessStreamReference>> {
    // ImageCache'in diskteki standart anahtarı: sha256(url)_size.webp. WebP kodeği sistemde
    // olmayabilir; bu yüzden uygulamanın kendi çözücüsüyle bellekte PNG'ye çevrilir.
    for (url, size) in [
        (metadata.large_cover_url.as_deref(), LARGE_PX),
        (metadata.cover_url.as_deref(), COVER_PX),
    ] {
        let Some(url) = url else { continue };
        let digest = Sha256::digest(url.as_bytes());
        let path = images.join(format!("{digest:x}_{size}.webp"));
        if path.is_file() {
            match local_cover(&path) {
                Ok(stream) => return Ok(Some(stream)),
                Err(e) => warn(format!("önbellekteki Windows medya kapağı açılamadı: {e}")),
            }
        }
    }
    [
        metadata.cover_url.as_deref(),
        metadata.large_cover_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(allowed_cover_url)
    .map(|url| {
        let uri = Uri::CreateUri(&HSTRING::from(url.as_str()))?;
        RandomAccessStreamReference::CreateFromUri(&uri)
    })
    .transpose()
}

fn local_cover(path: &Path) -> Result<RandomAccessStreamReference> {
    let png = webp_to_png(path).map_err(|e| windows::core::Error::new(E_FAIL, e))?;
    // SAFETY: bellek akışı baytları kopyalar; WinRT akışı COM akışının sahipliğini paylaşır.
    let stream = unsafe { SHCreateMemStream(Some(&png)) }
        .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let stream: IRandomAccessStream =
        unsafe { CreateRandomAccessStreamOverStream(&stream, BSOS_DEFAULT) }?;
    RandomAccessStreamReference::CreateFromStream(&stream)
}

fn webp_to_png(path: &Path) -> std::result::Result<Vec<u8>, String> {
    let image = image::open(path).map_err(|e| e.to_string())?;
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(png.into_inner())
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumRef, ArtistRef, Thumbnail};

    use super::*;

    #[test]
    fn maps_track_metadata_and_uses_the_player_cover() {
        let mut track = Track {
            provider: "test".into(),
            id: "1".into(),
            title: "Şarkı".into(),
            artists: ["Birinci", "İkinci"]
                .into_iter()
                .map(|name| ArtistRef {
                    id: None,
                    name: name.into(),
                })
                .collect(),
            album: Some(AlbumRef {
                id: "a".into(),
                name: "Albüm".into(),
            }),
            duration_ms: None,
            thumbnails: [64, 128, 512]
                .into_iter()
                .map(|width| Thumbnail {
                    url: width.to_string(),
                    width,
                    height: width,
                })
                .collect(),
            explicit: false,
            view_count: None,
        };
        assert_eq!(
            Metadata::from(&track),
            Metadata {
                title: "Şarkı".into(),
                artist: "Birinci, İkinci".into(),
                album: "Albüm".into(),
                cover_url: Some("128".into()),
                large_cover_url: Some("512".into()),
            }
        );
        track.album = None;
        track.thumbnails.clear();
        assert_eq!(Metadata::from(&track).album, "");
        assert_eq!(Metadata::from(&track).cover_url, None);
    }

    #[test]
    fn caps_and_sanitizes_display_strings() {
        let track = Track {
            provider: "test".into(),
            id: "1".into(),
            title: format!("a\u{202E}b\0c{}", "x".repeat(1000)),
            artists: vec![],
            album: Some(AlbumRef {
                id: "a".into(),
                name: "\u{2066}Alb\u{7}üm".into(),
            }),
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let meta = Metadata::from(&track);
        assert_eq!(meta.title.chars().count(), DISPLAY_MAX_CHARS);
        assert!(meta.title.starts_with("abc"));
        assert_eq!(meta.album, "Albüm");
    }

    #[test]
    fn converts_cached_webp_to_png_in_memory() {
        let dir = std::env::temp_dir().join(format!("flowy-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.webp");
        image::RgbaImage::new(4, 4)
            .save_with_format(&path, image::ImageFormat::WebP)
            .unwrap();
        let png = webp_to_png(&path).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert!(webp_to_png(&dir.join("yok.webp")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permits_only_the_two_https_cover_hosts() {
        for url in [
            "https://i.ytimg.com/vi/abc/0.jpg",
            "https://lh3.googleusercontent.com/abc",
        ] {
            assert!(allowed_cover_url(url).is_some());
        }
        for url in [
            "http://i.ytimg.com/test",
            "https://i.ytimg.com.example.org/test",
            "https://user@lh3.googleusercontent.com/test",
            "https://lh3.googleusercontent.com@localhost/test",
            "https://i.ytimg.com:8080/test",
            "file:///C:/test",
        ] {
            assert!(allowed_cover_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn converts_milliseconds_to_winrt_ticks_without_overflow() {
        assert_eq!(timespan(0).Duration, 0);
        assert_eq!(timespan(1_234).Duration, 12_340_000);
        assert_eq!(timespan(u64::MAX).Duration, i64::MAX);
    }
}
