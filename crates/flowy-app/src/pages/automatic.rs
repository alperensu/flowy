//! Üretilen listelerin sabit adresleri ve ana sayfa görünümü.
use flowy_core::{ListId, ListState, ListView};
use slint::Image;

use super::{CardItem, home::ShelfVm};
use crate::i18n::{mark, t, tf};

pub const PREFIX: &str = "automatic:";
pub const SHELF: &str = mark("Senin için");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub id: ListId,
    pub period: Option<i64>,
}

impl Route {
    pub fn parse(key: &str) -> Option<Self> {
        let rest = key.strip_prefix(PREFIX)?;
        let (id, period) = if let Some((id, period)) = rest.split_once(':') {
            (ListId::parse(id)?, Some(period.parse().ok()?))
        } else {
            (ListId::parse(rest)?, None)
        };
        if period.is_some() && id != ListId::WeeklyDiscovery {
            return None;
        }
        let route = Self { id, period };
        (route.key() == key).then_some(route)
    }

    pub fn key(self) -> String {
        let mut key = format!("{PREFIX}{}", self.id.key());
        if let Some(period) = self.period {
            key.push_str(&format!(":{period}"));
        }
        key
    }
}

pub fn title(id: ListId, artist: &str) -> String {
    match id {
        ListId::WeeklyDiscovery => t("Haftalık Keşif").into(),
        ListId::DailyMix(n) => tf("Günün Karışımı {n}", &[("n", &n)]),
        ListId::NewReleases => t("Yeni Çıkanlar").into(),
        ListId::Moment => t("Günün Anı").into(),
        ListId::OnRepeat => t("Dilinden Düşmeyenler").into(),
        ListId::ArtistMix if !artist.is_empty() => {
            tf("{artist} ve benzerleri", &[("artist", &artist)])
        }
        ListId::ArtistMix => t("Sanatçı karışımı").into(),
        ListId::OnceLoved => t("Eskiden Çok Dinlediklerin").into(),
        ListId::ForgottenLikes => t("Unutulan Beğeniler").into(),
    }
}

pub fn view_title(view: &ListView) -> String {
    title(
        view.id,
        view.content.artists.first().map_or("", String::as_str),
    )
}

pub fn description(view: &ListView) -> &'static str {
    match view.id {
        ListId::WeeklyDiscovery => t("Daha önce dinlemediğin şarkılar."),
        ListId::DailyMix(_) => t("Sevdiğin şarkılar ve yeni keşifler."),
        ListId::NewReleases if !view.content.recent_releases => t("Bu yılın yayınları"),
        ListId::NewReleases => t("Dinlediğin sanatçıların son 28 gündeki yayınları."),
        ListId::Moment => t("Bu saatlerde dinlediğin şarkılar."),
        ListId::OnRepeat => t("Son 30 günde en çok dinlediklerin."),
        ListId::ArtistMix => t("Sevdiğin bir sanatçı ve benzerleri."),
        ListId::OnceLoved => t("Eskiden sık dinlediğin şarkılar."),
        ListId::ForgottenLikes => t("90 gündür dinlemediğin beğeniler."),
    }
}

pub fn updated(ms: i64, now: i64, offset: i32) -> String {
    let date = flowy_store::format_local(ms, offset);
    let today = flowy_store::format_local(now, offset);
    let (day, time) = date.split_once(' ').unwrap_or_default();
    let time = time.replace(':', ".");
    if today.starts_with(day) {
        tf("Yenilendi: bugün {time}", &[("time", &time)])
    } else {
        tf(
            "Yenilendi: {date} {time}",
            &[("date", &day), ("time", &time)],
        )
    }
}

pub fn status(view: &ListView, refreshing: bool) -> &'static str {
    if refreshing {
        t("Yenileniyor")
    } else if view.refresh_failed {
        t("Yenilenemedi. Önceki liste gösteriliyor.")
    } else {
        ""
    }
}

fn order(id: ListId) -> u8 {
    match id {
        ListId::WeeklyDiscovery => 0,
        ListId::DailyMix(n) => n,
        ListId::NewReleases => 7,
        ListId::Moment => 8,
        ListId::OnRepeat => 9,
        ListId::ArtistMix => 10,
        ListId::OnceLoved => 11,
        ListId::ForgottenLikes => 12,
    }
}

pub fn card(view: &ListView) -> CardItem {
    CardItem {
        id: Route {
            id: view.id,
            period: None,
        }
        .key()
        .into(),
        kind: "automatic".into(),
        art_url: crate::images::automatic::key(view).into(),
        title: super::ui_text(&view_title(view)),
        subtitle: super::ui_text(description(view)),
        art: Image::default(),
        ..Default::default()
    }
}

pub fn shelf(views: &[ListView]) -> Option<(ShelfVm, String)> {
    let mut ready: Vec<_> = views
        .iter()
        .filter(|v| v.state == ListState::Ready)
        .collect();
    ready.sort_by_key(|v| order(v.id));
    let hint = if ready.is_empty() {
        let remaining = views.iter().find_map(|v| match v.state {
            ListState::NeedMoreHistory { counted, needed } => Some(needed.saturating_sub(counted)),
            _ => None,
        })?;
        tf(
            "Listelerin için {n} şarkı daha dinle.",
            &[("n", &remaining)],
        )
    } else {
        String::new()
    };
    Some((
        ShelfVm {
            title: SHELF.into(),
            items: ready.into_iter().map(card).collect(),
        },
        hint,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view(id: ListId, state: ListState) -> ListView {
        ListView {
            id,
            state,
            title_key: id.title_key(),
            content: Default::default(),
            period: 0,
            refreshed_at_ms: None,
            refresh_failed: false,
        }
    }

    #[test]
    fn shelf_orders_only_ready_lists_and_has_no_sample_cards() {
        use ListId::*;
        let ids = [
            WeeklyDiscovery,
            DailyMix(1),
            DailyMix(2),
            NewReleases,
            Moment,
            OnRepeat,
            ArtistMix,
            OnceLoved,
            ForgottenLikes,
        ];
        let mut views: Vec<_> = ids
            .iter()
            .rev()
            .map(|&id| view(id, ListState::Ready))
            .collect();
        views.push(view(DailyMix(3), ListState::NotGenerated));
        let (shelf, hint) = shelf(&views).unwrap();
        assert!(hint.is_empty());
        assert_eq!(
            shelf
                .items
                .iter()
                .map(|c| Route::parse(&c.id).unwrap().id)
                .collect::<Vec<_>>(),
            ids
        );
        assert!(super::shelf(&[]).is_none());
        assert!(
            super::shelf(&[
                view(Moment, ListState::Empty),
                view(OnRepeat, ListState::HistoryOff)
            ])
            .is_none()
        );
        let (short, hint) = super::shelf(&[view(
            Moment,
            ListState::NeedMoreHistory {
                counted: 13,
                needed: 20,
            },
        )])
        .unwrap();
        assert!(short.items.is_empty() && hint.contains("7"));
    }

    #[test]
    fn generated_keys_never_become_remote_playlists() {
        let route = Route {
            id: ListId::WeeklyDiscovery,
            period: Some(20123),
        };
        assert_eq!(Route::parse(&route.key()), Some(route));
        for key in [
            "automatic:daily_mix_7",
            "automatic:moment:1",
            "automatic:unknown",
        ] {
            assert!(super::super::PlaylistRoute::parse(key).is_none());
        }
        assert!(matches!(
            super::super::PlaylistRoute::parse(&route.key())
                .unwrap()
                .source(),
            flowy_core::QueueSource::Automatic(_)
        ));
    }

    #[test]
    fn states_keep_the_last_success_time_and_describe_the_release_fallback() {
        let mut v = view(ListId::NewReleases, ListState::Ready);
        v.refresh_failed = true;
        assert_eq!(description(&v), t("Bu yılın yayınları"));
        assert_eq!(status(&v, true), t("Yenileniyor"));
        assert_eq!(
            status(&v, false),
            t("Yenilenemedi. Önceki liste gösteriliyor.")
        );
        assert!(updated(6 * 3_600_000 + 12 * 60_000, 7 * 3_600_000, 180).contains("09.12"));
    }
}
