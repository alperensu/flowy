use super::{MEDIA, Shared, State};
use flowy_app::bridge::post;
use flowy_audio::PlaybackState;
use flowy_core::AppCommand;
use slint::ComponentHandle;
use std::{collections::HashMap, path::Path, sync::atomic::Ordering};
use zbus::{
    blocking::Connection,
    zvariant::{ObjectPath, Value},
};

const NAME: &str = "org.mpris.MediaPlayer2.flowy";
const PATH: &str = "/org/mpris/MediaPlayer2";
const INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
type Properties = HashMap<&'static str, Value<'static>>;

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        super::raise();
    }
    fn quit(&self) {
        super::quit();
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "Flowy"
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "flowy"
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

fn micros(ms: u64) -> i64 {
    ms.saturating_mul(1000).min(i64::MAX as u64) as i64
}

impl State {
    fn track_id(&self) -> ObjectPath<'static> {
        ObjectPath::try_from(format!("/org/mpris/MediaPlayer2/track/{}", self.serial))
            .expect("sayısal parça kimliği")
    }

    pub(super) fn status(&self) -> &'static str {
        match self.now.as_ref().map(|n| n.state) {
            Some(PlaybackState::Playing) => "Playing",
            Some(PlaybackState::Paused) => "Paused",
            _ => "Stopped",
        }
    }

    fn metadata(&self) -> Properties {
        let Some(track) = self.now.as_ref().and_then(|n| n.track.as_ref()) else {
            return Properties::new();
        };
        let mut props = Properties::from([
            ("mpris:trackid", Value::from(self.track_id())),
            ("xesam:title", Value::from(track.title.clone())),
            (
                "xesam:artist",
                Value::from(
                    track
                        .artists
                        .iter()
                        .map(|a| a.name.clone())
                        .collect::<Vec<_>>(),
                ),
            ),
        ]);
        if let Some(album) = &track.album {
            props.insert("xesam:album", Value::from(album.name.clone()));
        }
        if let Some(ms) = self.duration {
            props.insert("mpris:length", Value::from(micros(ms)));
        }
        if let Some(url) = &self.cover {
            props.insert("mpris:artUrl", Value::from(url.clone()));
        }
        props
    }

    pub(super) fn has_track(&self) -> bool {
        self.now.as_ref().is_some_and(|n| n.track.is_some())
    }

    fn volume(&self) -> f64 {
        self.now.as_ref().map_or(0.6, |n| f64::from(n.volume))
    }
}

fn seek_target(position: u64, duration: u64, absolute: bool, value: i64) -> Option<AppCommand> {
    let end = micros(duration);
    let us = if absolute {
        if !(0..=end).contains(&value) {
            return None;
        }
        value
    } else {
        let target = micros(position).saturating_add(value);
        if target > end {
            return Some(AppCommand::Next);
        }
        target.max(0)
    };
    Some(AppCommand::Seek((us / 1000) as u64))
}

struct Controls(Shared);

impl Controls {
    fn read<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn send(&self, command: AppCommand) {
        if MEDIA.load(Ordering::Acquire) && self.can_play() {
            post(move |sh| sh.send(command));
        }
    }

    fn seek_to(&self, id: Option<&ObjectPath<'_>>, value: i64) {
        let target = self.read(|s| {
            let duration = s.duration?;
            if id.is_some_and(|id| id.as_str() != s.track_id().as_str()) {
                return None;
            }
            let command = seek_target(s.position, duration, id.is_some(), value)?;
            Some((s.serial, command))
        });
        if let Some((serial, command)) = target {
            let shared = self.0.clone();
            post(move |sh| {
                if MEDIA.load(Ordering::Acquire)
                    && shared.lock().unwrap_or_else(|e| e.into_inner()).serial == serial
                {
                    if let AppCommand::Seek(ms) = command {
                        sh.seek(ms.min(i32::MAX as u64) as i32);
                    } else {
                        sh.send(command);
                    }
                }
            });
        }
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Controls {
    fn play(&self) {
        self.send(AppCommand::Play);
    }
    fn pause(&self) {
        self.send(AppCommand::Pause);
    }
    fn play_pause(&self) {
        self.send(AppCommand::TogglePlay);
    }
    fn next(&self) {
        self.send(AppCommand::Next);
    }
    fn previous(&self) {
        self.send(AppCommand::Prev);
    }
    fn stop(&self) {
        self.pause();
    }
    fn seek(&self, offset: i64) {
        self.seek_to(None, offset);
    }
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        self.seek_to(Some(&track_id), position);
    }
    fn open_uri(&self, _uri: &str) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported("OpenUri".into()))
    }
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        self.read(State::status)
    }
    #[zbus(property)]
    fn metadata(&self) -> Properties {
        self.read(State::metadata)
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.read(State::volume)
    }
    #[zbus(property)]
    fn set_volume(&self, value: f64) {
        if value.is_finite() && MEDIA.load(Ordering::Acquire) {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = crate::sh_ui() {
                    ui.global::<flowy_app::AppState>()
                        .invoke_commit_volume(value.clamp(0., 1.) as f32);
                }
            });
        }
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.read(|s| micros(s.position))
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.read(State::has_track)
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.can_play()
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.can_play()
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.can_play()
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.read(|s| s.has_track() && s.duration.is_some())
    }
}

pub struct Player {
    state: Shared,
    registered: bool,
    last: Properties,
    next_cover: std::time::Instant,
}

impl Player {
    pub fn install(bus: &Connection, state: &Shared) -> zbus::Result<Self> {
        bus.object_server().at(PATH, Root)?;
        bus.object_server().at(PATH, Controls(state.clone()))?;
        Ok(Self {
            state: state.clone(),
            registered: false,
            last: Properties::new(),
            next_cover: std::time::Instant::now(),
        })
    }

    fn cover(&mut self, images: &Path) {
        if self.next_cover > std::time::Instant::now() {
            return;
        }
        self.next_cover = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (serial, track) = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cover.is_some() {
                return;
            }
            let Some(track) = s.now.as_ref().and_then(|n| n.track.clone()) else {
                return;
            };
            (s.serial, track)
        };
        if let Some(url) = flowy_app::session_cover::local_file(images, &track)
            .and_then(|path| url::Url::from_file_path(path).ok())
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.serial == serial {
                s.cover = Some(url.to_string());
            }
        }
    }

    pub fn update(&mut self, bus: &Connection, images: &Path) {
        if !MEDIA.load(Ordering::Acquire) {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .seeked
                .clear();
            if self.registered {
                let _ = bus.release_name(NAME);
                self.registered = false;
                self.last.clear();
            }
            return;
        }
        if !self.registered {
            if bus.request_name(NAME).is_err() {
                return;
            }
            self.registered = true;
        }
        self.cover(images);
        let (mut props, seeked) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut props = Properties::from([
                ("PlaybackStatus", Value::from(s.status())),
                ("Metadata", Value::from(s.metadata())),
                ("Volume", Value::from(s.volume())),
                (
                    "CanSeek",
                    Value::from(s.has_track() && s.duration.is_some()),
                ),
            ]);
            for key in ["CanPlay", "CanPause", "CanGoNext", "CanGoPrevious"] {
                props.insert(key, Value::from(s.has_track()));
            }
            (props, std::mem::take(&mut s.seeked))
        };
        props.retain(|k, v| self.last.get(k) != Some(v));
        if !props.is_empty() {
            let _ = bus.emit_signal(
                None::<&str>,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(INTERFACE, &props, Vec::<String>::new()),
            );
            self.last.extend(props);
        }
        for ms in seeked {
            let _ = bus.emit_signal(None::<&str>, PATH, INTERFACE, "Seeked", &micros(ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_seek_past_end_advances_but_absolute_position_is_checked() {
        assert!(matches!(
            seek_target(30_000, 60_000, false, 40_000_000),
            Some(AppCommand::Next)
        ));
        assert!(matches!(
            seek_target(30_000, 60_000, false, 30_000_000),
            Some(AppCommand::Seek(60_000))
        ));
        assert!(matches!(
            seek_target(30_000, 60_000, false, i64::MIN),
            Some(AppCommand::Seek(0))
        ));
        assert!(seek_target(30_000, 60_000, true, 60_000_001).is_none());
        assert!(seek_target(30_000, 60_000, true, -1).is_none());
        assert!(matches!(
            seek_target(30_000, 60_000, true, 30_500_000),
            Some(AppCommand::Seek(30_500))
        ));
    }
}
