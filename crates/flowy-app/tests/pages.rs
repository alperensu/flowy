use flowy_app::Page;
use flowy_app::pages::detail::{album_vm, total_duration};
use flowy_app::pages::home::{dedup_recent, home_shelves, picker_shelves};
use flowy_app::pages::library::{
    LibraryFilter, LibraryInput, PinMeta, clean_name, library_cards, pin_meta_key, sort_key,
};
use flowy_app::pages::search::{debounce_key, search_tabs, tab_label};
use flowy_app::pages::settings::{crossfade_ms, format_bytes, sleep_option};
use flowy_app::pages::{
    LYRICS_NOT_FOUND, LyricsTracker, LyricsView, MenuAction, MenuEffect, PlaylistRoute,
    active_line, card_route, drag_target, menu_effect, menu_entries, menu_entries_with_share,
    move_selection, palette_items, queue_sections, track_row,
};
use flowy_app::pages::{SMART_MIN_TRACKS, SmartEntry, SmartPlaylist, smart_entries, smart_entry};
use flowy_core::{AppCommand, SleepTimer};
use flowy_plugin_api::{
    Album, AlbumRef, AlbumSummary, ArtistRef, ArtistSummary, HomeShelf, Lyrics, LyricsLine,
    MediaItem, PlaylistSummary, SearchResults, Thumbnail, Track,
};
use flowy_store::{LibrarySort, LocalPlaylist, PinKind};
use slint::Model;
use std::collections::HashMap;

fn thumb(px: u32) -> Thumbnail {
    Thumbnail {
        url: format!("https://i.ytimg.com/{px}.jpg"),
        width: px,
        height: px,
    }
}

fn track(id: &str, title: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: title.into(),
        artists: vec![ArtistRef {
            id: Some("UCsezen".into()),
            name: "Sezen Aksu".into(),
        }],
        album: Some(AlbumRef {
            id: "MPREb1".into(),
            name: "Gülümse".into(),
        }),
        duration_ms: Some(185_000),
        thumbnails: vec![thumb(60), thumb(120), thumb(544)],
        explicit: false,
        view_count: None,
    }
}

fn bare_track() -> Track {
    Track {
        artists: vec![ArtistRef {
            id: None,
            name: "Bilinmeyen".into(),
        }],
        album: None,
        ..track("x", "Şarkı")
    }
}

fn results() -> SearchResults {
    SearchResults {
        tracks: vec![
            track("a", "Gidiyorum"),
            track("b", "Kaçın Kurası"),
            track("c", "Firuze"),
        ],
        albums: vec![AlbumSummary {
            provider: "ytmusic".into(),
            id: "MPREb1".into(),
            title: "Gülümse".into(),
            artists: vec![],
            year: Some(1991),
            thumbnails: vec![thumb(226)],
            kind: None,
        }],
        artists: vec![
            ArtistSummary {
                provider: "ytmusic".into(),
                id: "UC1".into(),
                name: "Sezen Aksu".into(),
                thumbnails: vec![],
            },
            ArtistSummary {
                provider: "ytmusic".into(),
                id: "UC2".into(),
                name: "Sertab Erener".into(),
                thumbnails: vec![],
            },
        ],
        playlists: vec![],
    }
}

// --- Arama ---

#[test]
fn debounce_key_empty_is_none() {
    assert_eq!(debounce_key(""), None);
    assert_eq!(debounce_key("   "), None);
    assert_eq!(debounce_key("  Sezen Aksu "), Some("Sezen Aksu".into()));
    let long = "ş".repeat(300);
    assert_eq!(debounce_key(&long).unwrap().chars().count(), 200);
}

#[test]
fn debounce_key_matches_normalize_query() {
    for q in ["", " a ", "Sezen\tAksu  ", "İstanbul"] {
        assert_eq!(debounce_key(q), flowy_ytmusic::normalize_query(q));
    }
}

#[test]
fn search_tabs_preserve_counts_and_order() {
    let r = results();
    let tabs = search_tabs(&r, |t| t.id == "b");
    assert_eq!(tabs.counts(), [3, 2, 1, 0]);
    assert_eq!(tabs.tracks[1].title, "Kaçın Kurası");
    assert!(tabs.tracks[1].liked);
    assert!(!tabs.tracks[0].liked);
    assert_eq!(tabs.tracks[0].number, "1");
    assert_eq!(tabs.artists[1].title, "Sertab Erener");
    assert!(tabs.artists[0].round);
    assert_eq!(tabs.albums[0].subtitle, "1991");
    assert!(!tabs.is_empty());
    assert_eq!(tabs.first_tab(), 0);
    assert_eq!(tab_label(0, 3), "Şarkılar 3");
}

#[test]
fn empty_results_have_empty_tabs() {
    let r = SearchResults {
        tracks: vec![],
        albums: vec![],
        artists: vec![],
        playlists: vec![],
    };
    let tabs = search_tabs(&r, |_| false);
    assert!(tabs.is_empty());
    assert_eq!(tabs.counts(), [0, 0, 0, 0]);
}

#[test]
fn track_row_carries_artist_ids_and_plain_segments() {
    let mut t = track("a", "Gidiyorum");
    t.artists = vec![
        ArtistRef {
            id: Some("UC1".into()),
            name: "Sezen Aksu".into(),
        },
        ArtistRef {
            id: None,
            name: "Konuk".into(),
        },
        ArtistRef {
            id: Some("  ".into()),
            name: "Bosluk".into(),
        },
        ArtistRef {
            id: Some("UC9".into()),
            name: String::new(),
        },
    ];
    let row = track_row(&t, 1, false);
    let links: Vec<_> = row
        .artists
        .iter()
        .map(|a| (a.name.to_string(), a.id.to_string()))
        .collect();
    assert_eq!(
        links,
        vec![
            ("Sezen Aksu".to_string(), "UC1".to_string()),
            ("Konuk".to_string(), String::new()),
            ("Bosluk".to_string(), String::new()),
        ]
    );
    assert_eq!(row.artist, "Sezen Aksu, Konuk, Bosluk, ");
}

#[test]
fn track_row_maps_fields() {
    let row = track_row(&track("a", "Gidiyorum"), 4, false);
    assert_eq!(row.key, "ytmusic:a");
    assert_eq!(row.number, "4");
    assert_eq!(row.artist, "Sezen Aksu");
    assert_eq!(row.album, "Gülümse");
    assert_eq!(row.duration, "3:05");
    // 72 px satır görseli: 120 px olan seçilir.
    assert_eq!(row.art_url, "https://i.ytimg.com/120.jpg");
    // Unknown play count: the "Dinlenme" cell stays empty (never a guessed number).
    assert_eq!(row.plays, "");
    let mut known = track("a", "Gidiyorum");
    known.view_count = Some(1_234_567);
    assert_eq!(track_row(&known, 1, false).plays, "1,2 Mn");
    known.view_count = Some(845_123);
    assert_eq!(track_row(&known, 1, false).plays, "845 B");
}

// --- Bağlam menüsü ---

#[test]
fn context_menu_has_fourteen_actions() {
    let items = menu_entries(&track("a", "Gidiyorum"), false, false, 0);
    let labels: Vec<String> = items.iter().map(|e| e.label.to_string()).collect();
    assert_eq!(
        labels,
        [
            "Sıraya ekle",
            "Sonra çal",
            "Listeye ekle",
            "Beğen",
            "Radyo başlat",
            "İndir",
            "Sanatçıya git",
            "Albüme git",
            "Şarkı ayrıntıları",
            "Başka kayıt seç",
            "Kart olarak paylaş",
            "Bunu önerme",
            "30 gün önerme",
            "Bunu bir daha çalma"
        ]
    );
    assert!(items.iter().all(|e| e.enabled));
    let liked = menu_entries(&track("a", "x"), true, true, 0);
    assert_eq!(liked[3].label, "Beğeniyi kaldır");
    assert_eq!(liked.len(), 15);
    assert_eq!(liked[13].label, "Listeden çıkar");
}

#[test]
fn share_for_a_friend_entry_follows_the_setting_and_is_a_file_action() {
    let t = track("a", "Gidiyorum");
    // Ayar kapalıyken (varsayılan) giriş yok.
    let (off, _) = menu_entries_with_share(&t, false, false, 0, None, false);
    assert!(off.iter().all(|e| e.label != "Arkadaşa gönder"));
    assert_eq!(off.len(), 14);
    let (on, subs) = menu_entries_with_share(&t, false, true, 0, None, true);
    assert_eq!(on.len(), 16);
    assert_eq!(subs.len(), on.len());
    let at = on
        .iter()
        .position(|e| e.label == "Arkadaşa gönder")
        .unwrap();
    assert!(on[at].enabled);
    // Gezinme grubunda kalır, yıkıcı gruptan (Listeden çıkar) önce gelir.
    assert_eq!(on[at].group, 2);
    assert!(on.iter().position(|e| e.label == "Listeden çıkar").unwrap() > at);
    assert_eq!(on[at].action, MenuAction::ShareFile.index());
    assert!(matches!(
        menu_effect(MenuAction::ShareFile, &t),
        Some(MenuEffect::ShareFile)
    ));
    // Eylem numaraları benzersiz.
    let mut actions: Vec<i32> = on.iter().map(|e| e.action).collect();
    actions.sort_unstable();
    actions.dedup();
    assert_eq!(actions.len(), on.len());
}

#[test]
fn context_menu_download_entry_follows_the_download_state() {
    use flowy_app::pages::downloads::{DL_ACTIVE, DL_DONE, DL_FAILED, DL_NONE, DL_PAUSED};
    let label = |dl| {
        menu_entries(&track("a", "x"), false, false, dl)
            .iter()
            .find(|e| {
                [MenuAction::Download, MenuAction::RemoveDownload]
                    .contains(&MenuAction::from_index(e.action).expect("bilinen eylem"))
            })
            .map(|e| (e.label.to_string(), e.danger))
            .expect("indirme girişi")
    };
    assert_eq!(label(DL_NONE), ("İndir".to_string(), false));
    assert_eq!(label(DL_FAILED), ("İndir".to_string(), false));
    for dl in [DL_DONE, DL_ACTIVE, DL_PAUSED] {
        assert_eq!(label(dl), ("İndirilenlerden kaldır".to_string(), true));
    }
}

#[test]
fn artist_popular_dedupes_and_drops_lyric_uploads() {
    use flowy_app::pages::detail::popular_tracks;
    let no_album = |id: &str, title: &str| Track {
        album: None,
        ..track(id, title)
    };
    let list = vec![
        no_album("1", "Sezen Aksu - Zalim (Lyrics | Şarkı Sözleri)"),
        no_album("2", "Sezen Aksu - Her Şeyi Yak (Official Video)"),
        track("3", "Her Şeyi Yak"),
        track("4", "Son Bakış"),
        no_album("5", "Sezen Aksu - Son Bakış (Official Audio)"),
        no_album("6", "Sezen Aksu - Gidiyorum (Canlı)"),
        track("7", "Firuze"),
    ];
    let ids: Vec<String> = popular_tracks(&list, "Sezen Aksu", 10)
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["3", "4", "7", "6"]);
    assert_eq!(popular_tracks(&list, "Sezen Aksu", 2).len(), 2);
}

#[test]
fn context_menu_groups_and_marks_destructive() {
    let items = menu_entries(&track("a", "x"), false, true, 0);
    let groups: Vec<i32> = items.iter().map(|e| e.group).collect();
    assert!(groups.windows(2).all(|w| w[0] <= w[1]), "gruplar sıralı");
    assert_eq!(groups.first(), Some(&0));
    let danger: Vec<&str> = items
        .iter()
        .filter(|e| e.danger)
        .map(|e| e.label.as_str())
        .collect();
    assert_eq!(danger, ["Listeden çıkar", "Bunu bir daha çalma"]);
    assert_eq!(items.last().map(|e| e.group), Some(3));
    assert!(items.iter().all(|e| !e.icon.is_empty()));
}

#[test]
fn context_menu_personal_group_sits_before_the_destructive_group_with_submenus() {
    use flowy_app::pages::menu_entries_with;
    use flowy_app::pages::personal::{PersonalFacts, RATE_BASE, TAG_NEW};
    let facts = PersonalFacts {
        rating: 3,
        has_note: true,
        own_tags: vec!["gece".into()],
        all_tags: vec![flowy_store::TagCount {
            label: "gece".into(),
            count: 2,
        }],
    };
    let (items, subs) = menu_entries_with(&track("a", "x"), false, true, 0, Some(&facts));
    assert_eq!(items.len(), subs.len(), "her girişin alt menü yuvası var");
    let labels: Vec<String> = items.iter().map(|e| e.label.to_string()).collect();
    assert_eq!(
        &labels[11..],
        [
            "Puan ver",
            "Notu düzenle",
            "Etiketler",
            "Bunu önerme",
            "30 gün önerme",
            "Listeden çıkar",
            "Bunu bir daha çalma"
        ]
    );
    let groups: Vec<i32> = items.iter().map(|e| e.group).collect();
    assert!(groups.windows(2).all(|w| w[0] <= w[1]), "gruplar sıralı");
    assert_eq!(&groups[11..], [3, 3, 3, 3, 3, 4, 4]);
    // Yalnız Puan ver ve Etiketler alt menü açar; eylem numaraları ana menüyle çakışmaz.
    assert!(items[11].submenu && !items[12].submenu && items[13].submenu);
    assert_eq!(subs[11][0].action, RATE_BASE + 1);
    assert_eq!(subs[13][0].action, TAG_NEW);
    assert!(subs[12].is_empty());
    for (i, e) in items.iter().enumerate() {
        assert!(MenuAction::from_index(e.action).is_some(), "{i}");
        assert_eq!(e.submenu, !subs[i].is_empty(), "{i}");
    }
    assert!(menu_effect(MenuAction::Rate, &track("a", "x")).is_none());
    assert!(menu_effect(MenuAction::Tags, &track("a", "x")).is_none());
    assert!(matches!(
        menu_effect(MenuAction::Note, &track("a", "x")),
        Some(MenuEffect::EditNote)
    ));
    // Kişisel olgu yoksa menü eskisi gibidir.
    let (plain, plain_subs) = menu_entries_with(&track("a", "x"), false, true, 0, None);
    assert_eq!(plain.len(), 15);
    assert!(plain_subs.iter().all(Vec::is_empty));
}

#[test]
fn context_menu_disables_missing_links() {
    let items = menu_entries(&bare_track(), false, false, 0);
    assert!(!items[6].enabled, "sanatçı kimliği yok");
    assert!(!items[7].enabled, "albüm yok");
    assert!(menu_effect(MenuAction::GoArtist, &bare_track()).is_none());
    assert!(menu_effect(MenuAction::GoAlbum, &bare_track()).is_none());
}

#[test]
fn context_menu_actions_map_to_commands() {
    let t = track("a", "Gidiyorum");
    let cmd = |a| match menu_effect(a, &t) {
        Some(MenuEffect::Command(c)) => format!("{c:?}"),
        other => format!("{other:?}"),
    };
    assert!(cmd(MenuAction::AddLast).starts_with("AddLast("));
    assert!(cmd(MenuAction::AddNext).starts_with("AddNext("));
    assert!(cmd(MenuAction::Like).starts_with("ToggleLike("));
    assert!(cmd(MenuAction::Radio).starts_with("StartRadio("));
    assert!(matches!(
        menu_effect(MenuAction::AddToPlaylist, &t),
        Some(MenuEffect::PickPlaylist)
    ));
    assert!(matches!(
        menu_effect(MenuAction::GoArtist, &t),
        Some(MenuEffect::Navigate(Page::Artist, id)) if id == "UCsezen"
    ));
    assert!(matches!(
        menu_effect(MenuAction::GoAlbum, &t),
        Some(MenuEffect::Navigate(Page::Album, id)) if id == "MPREb1"
    ));
    for a in MenuAction::ALL {
        assert_eq!(MenuAction::from_index(a.index()), Some(a));
    }
    assert_eq!(MenuAction::from_index(-1), None);
    assert_eq!(MenuAction::from_index(99), None);
    match menu_effect(MenuAction::AddNext, &t) {
        Some(MenuEffect::Command(AppCommand::AddNext(x))) => assert_eq!(x.id, "a"),
        e => panic!("{e:?}"),
    }
}

// --- Sözler ---

fn lines() -> Vec<LyricsLine> {
    [(1000, "Bir"), (5000, ""), (9000, "Üç")]
        .iter()
        .map(|(ms, t)| LyricsLine {
            start_ms: *ms,
            text: (*t).into(),
            words: Vec::new(),
        })
        .collect()
}

#[test]
fn lyrics_not_found_state() {
    let mut l = LyricsTracker::default();
    l.track_changed();
    assert_eq!(l.view(), &LyricsView::Loading);
    // Şarkı başındaki sıfırlama yükleniyor durumunu bozmaz.
    l.on_event(None);
    assert_eq!(l.view(), &LyricsView::Loading);
    // Gerçek sonuç: yok.
    l.on_event(None);
    assert_eq!(l.view(), &LyricsView::NotFound);
    assert_eq!(l.view().kind(), 3);
    assert_eq!(l.view().message(), LYRICS_NOT_FOUND);
    assert_eq!(LYRICS_NOT_FOUND, "Bu şarkının sözleri bulunamadı");
}

#[test]
fn lyrics_synced_and_plain() {
    let mut l = LyricsTracker::default();
    l.track_changed();
    l.on_event(None);
    l.on_event(Some(Lyrics::Synced(lines())));
    assert_eq!(l.view().kind(), 1);
    // Aynı şarkı yeniden yüklenince gelen sıfırlama sözleri silmez.
    l.on_event(None);
    assert_eq!(l.view().kind(), 1);
    l.track_changed();
    l.on_event(None);
    l.on_event(Some(Lyrics::Plain("  ".into())));
    assert_eq!(l.view(), &LyricsView::NotFound);
    l.track_changed();
    l.on_event(Some(Lyrics::Plain("söz".into())));
    assert_eq!(l.view().kind(), 2);
}

#[test]
fn active_line_follows_position() {
    let ls = lines();
    assert_eq!(active_line(&ls, 0), -1);
    assert_eq!(active_line(&ls, 1000), 0);
    assert_eq!(active_line(&ls, 4999), 0);
    assert_eq!(active_line(&ls, 5000), 1);
    assert_eq!(active_line(&ls, 60_000), 2);
    assert_eq!(active_line(&[], 5000), -1);
}

// --- Kuyruk, palet, rotalar ---

#[test]
fn queue_sections_and_drag() {
    assert_eq!(queue_sections(5, 2), (2, 3));
    assert_eq!(queue_sections(1, 4), (1, 0));
    assert_eq!(drag_target(2, 104.0, 52.0, 5), 4);
    assert_eq!(drag_target(2, -500.0, 52.0, 5), 0);
    assert_eq!(drag_target(2, 20.0, 52.0, 5), 2);
    assert_eq!(drag_target(0, 10.0, 52.0, 0), 0);
}

#[test]
fn palette_items_and_selection() {
    let items = palette_items(&results());
    assert_eq!(items.len(), 3 + 2 + 1);
    assert_eq!(items[0].0.kind, "Şarkı");
    assert_eq!(items[3].0.kind, "Sanatçı");
    assert_eq!(move_selection(-1, 1, 6), 0);
    assert_eq!(move_selection(5, 1, 6), 0);
    assert_eq!(move_selection(0, -1, 6), 5);
    assert_eq!(move_selection(0, 1, 0), -1);
}

#[test]
fn sized_thumb_rewrites_google_sizes_only() {
    use flowy_app::pages::sized_thumb;
    assert_eq!(
        sized_thumb(
            "https://lh3.googleusercontent.com/abc=w120-h120-l90-rj",
            480
        ),
        "https://lh3.googleusercontent.com/abc=w480-h480-l90-rj"
    );
    assert_eq!(
        sized_thumb("https://yt3.ggpht.com/x=w60-h60", 480),
        "https://yt3.ggpht.com/x=w480-h480"
    );
    let yt = "https://i.ytimg.com/vi/id/hqdefault.jpg?sqp=a=b";
    assert_eq!(sized_thumb(yt, 480), yt);
    let odd = "https://lh3.googleusercontent.com/abc=s120";
    assert_eq!(sized_thumb(odd, 480), odd);
}

/// Telefondaki Keşfet kapağı kart boyutunda istenir; elde yalnız küçük adres varsa sunucudan
/// büyüğü istenir, yeterince büyüğü varsa ana sayfayla aynı adres kullanılır.
#[test]
fn related_covers_ask_for_the_card_size() {
    use flowy_app::pages::{PHONE_CARD_ART_PX, panel_art_url_at};
    use flowy_plugin_api::Thumbnail;
    let t = |w: u32| Thumbnail {
        url: format!("https://lh3.googleusercontent.com/a=w{w}-h{w}-l90-rj"),
        width: w,
        height: w,
    };
    assert_eq!(
        panel_art_url_at(&[t(60), t(120)], PHONE_CARD_ART_PX),
        "https://lh3.googleusercontent.com/a=w512-h512-l90-rj"
    );
    assert_eq!(
        panel_art_url_at(&[t(120), t(544)], PHONE_CARD_ART_PX),
        "https://lh3.googleusercontent.com/a=w544-h544-l90-rj"
    );
    assert_eq!(panel_art_url_at(&[], PHONE_CARD_ART_PX), "");
}

#[test]
fn now_art_prefers_high_resolution() {
    use flowy_app::pages::now_art_urls;
    use flowy_plugin_api::Thumbnail;
    let t = |url: &str, w: u32| Thumbnail {
        url: url.into(),
        width: w,
        height: w,
    };
    let (hi, fb) = now_art_urls(&[t("https://i.ytimg.com/vi/abc/hqdefault.jpg?sqp=x", 480)]);
    assert_eq!(hi, "https://i.ytimg.com/vi/abc/maxresdefault.jpg");
    assert_eq!(
        fb.as_deref(),
        Some("https://i.ytimg.com/vi/abc/hqdefault.jpg?sqp=x")
    );
    let (g, fb) = now_art_urls(&[t(
        "https://lh3.googleusercontent.com/a=w544-h544-l90-rj",
        544,
    )]);
    assert_eq!(g, "https://lh3.googleusercontent.com/a=w800-h800-l90-rj");
    assert!(fb.is_none());
    assert_eq!(now_art_urls(&[]).0, "");
}

#[test]
fn palette_shows_up_to_eight_tracks() {
    let mut r = results();
    r.tracks = (0..12).map(|i| track(&format!("t{i}"), "Şarkı")).collect();
    let songs = palette_items(&r)
        .iter()
        .filter(|(it, _)| it.kind == "Şarkı")
        .count();
    assert_eq!(songs, 8);
}

#[test]
fn playlist_routes() {
    assert_eq!(PlaylistRoute::parse("liked"), Some(PlaylistRoute::Liked));
    assert_eq!(
        PlaylistRoute::parse("local:12"),
        Some(PlaylistRoute::Local(12))
    );
    assert_eq!(PlaylistRoute::parse("local:x"), None);
    assert_eq!(
        PlaylistRoute::parse("PL123"),
        Some(PlaylistRoute::Remote("PL123".into()))
    );
    assert_eq!(PlaylistRoute::parse(""), None);
    assert_eq!(
        card_route("local", "3"),
        Some((Page::Playlist, "local:3".into()))
    );
    assert_eq!(
        card_route("liked", "liked"),
        Some((Page::Playlist, "liked".into()))
    );
    assert_eq!(card_route("album", "MP"), Some((Page::Album, "MP".into())));
    assert_eq!(card_route("track", "k"), None);
}

// --- Ana sayfa, detay, kütüphane, ayarlar ---

#[test]
fn home_shelves_skip_empty_and_add_recent() {
    let remote = vec![
        HomeShelf {
            title: "Yeni albümler".into(),
            items: vec![MediaItem::Track(track("a", "x"))],
        },
        HomeShelf {
            title: "Boş".into(),
            items: vec![],
        },
        HomeShelf {
            title: "Listeler".into(),
            items: vec![MediaItem::Playlist(PlaylistSummary {
                provider: "ytmusic".into(),
                id: "PL".into(),
                title: "Liste".into(),
                owner: None,
                thumbnails: vec![],
                track_count: Some(12),
            })],
        },
    ];
    let recent = dedup_recent(vec![track("a", "x"), track("a", "x"), track("b", "y")]);
    assert_eq!(recent.len(), 2);
    let smart = smart_entries_for(SMART_MIN_TRACKS);
    let s = home_shelves(&recent, &remote, &smart);
    assert_eq!(s.len(), 4);
    assert_eq!(s[0].title, "Son çalınanlar");
    assert_eq!(s[1].title, "Akıllı listeler");
    assert_eq!(
        s[1].items
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["smart"; 8]
    );
    // Kapak: ilk dört farklı şarkının mozaiği; açıklama kartın alt satırı.
    assert!(
        s[1].items
            .iter()
            .all(|c| c.art_url.starts_with("flowy-mosaic:"))
    );
    assert_eq!(
        s[1].items[3].subtitle,
        SmartPlaylist::ReplayedLately.description()
    );
    // Az geçmişte yalnız ilk üç liste görünür.
    let few = home_shelves(&recent, &remote, &smart_entries_for(SMART_MIN_TRACKS - 1));
    assert_eq!(few[1].items.len(), 3);
    assert_eq!(
        s[1].items
            .iter()
            .map(|c| c.id.to_string())
            .collect::<Vec<_>>(),
        SmartPlaylist::ALL.map(|playlist| playlist.route_id().to_string())
    );
    assert_eq!(s[3].items[0].subtitle, "12 şarkı");
    assert_eq!(picker_shelves(&[], &[]).len(), 0);
    assert!(
        picker_shelves(&[], &remote)
            .iter()
            .all(|shelf| shelf.title != "Akıllı listeler")
    );
}

#[test]
fn album_detail_meta() {
    let a = Album {
        summary: AlbumSummary {
            provider: "ytmusic".into(),
            id: "MP".into(),
            title: "Gülümse".into(),
            artists: vec![ArtistRef {
                id: Some("UC1".into()),
                name: "Sezen Aksu".into(),
            }],
            year: Some(1991),
            thumbnails: vec![thumb(544)],
            kind: None,
        },
        tracks: (0..20).map(|i| track(&i.to_string(), "t")).collect(),
    };
    let vm = album_vm(&a);
    assert_eq!(vm.eyebrow, "Albüm");
    assert_eq!(vm.meta, "1991 · 20 şarkı · 1 sa 2 dk");
    assert_eq!(vm.artist_id, "UC1");
    assert_eq!(total_duration(&[]), "");
}

fn lp(id: i64, name: &str, folder: Option<i64>) -> LocalPlaylist {
    LocalPlaylist {
        id,
        name: name.into(),
        folder,
        track_count: 2,
        pinned: false,
        updated_at: 0,
    }
}

#[test]
fn library_filters() {
    let liked = vec![track("a", "x"), track("b", "y")];
    let playlists = vec![lp(1, "Yol", None), lp(2, "İş", Some(7))];
    let folders = vec![flowy_store::Folder {
        id: 7,
        name: "Klasör".into(),
        parent: None,
    }];
    let pins = vec![(PinKind::Artist, "UCx".into())];
    let mut meta = HashMap::new();
    meta.insert(
        pin_meta_key(PinKind::Artist, "UCx"),
        PinMeta {
            title: "Barış Manço".into(),
            subtitle: "Sanatçı".into(),
            art_url: String::new(),
        },
    );
    let covers = HashMap::new();
    let smart_all = smart_entries_for(SMART_MIN_TRACKS);
    let input = |filter, folder, show_smart_playlists: bool| LibraryInput {
        liked: &liked,
        liked_count: liked.len(),
        playlists: &playlists,
        folders: &folders,
        pins: &pins,
        pin_meta: &meta,
        filter,
        sort: LibrarySort::Recent,
        folder,
        smart: if show_smart_playlists {
            &smart_all
        } else {
            &[]
        },
        covers: &covers,
        local_count: None,
        lan: &[],
    };
    let lists = library_cards(&input(LibraryFilter::Lists, None, false));
    let kinds: Vec<_> = lists.iter().map(|c| c.kind.to_string()).collect();
    assert_eq!(kinds, ["liked", "folder", "local"]);
    assert_eq!(lists[0].subtitle, "2 şarkı");
    let enabled = library_cards(&input(LibraryFilter::Lists, None, true));
    let enabled_kinds: Vec<_> = enabled.iter().map(|c| c.kind.to_string()).collect();
    assert_eq!(
        enabled_kinds,
        [
            "liked", "smart", "smart", "smart", "smart", "smart", "smart", "smart", "smart",
            "folder", "local"
        ]
    );
    let all = library_cards(&input(LibraryFilter::All, None, false));
    assert!(all.iter().all(|c| c.kind != "smart"));
    let artists = library_cards(&input(LibraryFilter::Artists, None, false));
    assert_eq!(artists[0].title, "Barış Manço");
    assert_eq!(artists[1].title, "Sezen Aksu");
    assert_eq!(artists.len(), 2);
    let albums = library_cards(&input(LibraryFilter::Albums, None, false));
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Gülümse");
    let in_folder = library_cards(&input(LibraryFilter::All, Some(7), true));
    assert_eq!(in_folder.len(), 1);
    assert_eq!(in_folder[0].title, "İş");
    assert!(sort_key("Işık") < sort_key("iz"));
    assert_eq!(clean_name("  "), None);
    assert_eq!(clean_name(" Yol "), Some("Yol".into()));
}

#[test]
fn settings_helpers() {
    assert_eq!(crossfade_ms(0.0), 0);
    assert_eq!(crossfade_ms(4.6), 5000);
    assert_eq!(crossfade_ms(30.0), 12_000);
    assert_eq!(sleep_option(0), None);
    assert_eq!(sleep_option(2), Some(SleepTimer::Minutes(30)));
    assert_eq!(sleep_option(5), Some(SleepTimer::EndOfTrack));
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(13 * 1024 * 1024 + 400 * 1024), "13,4 MB");
}

#[test]
fn title_key_keeps_distinct_titles_apart() {
    use flowy_app::pages::detail::{popular_tracks, title_key};
    assert_eq!(title_key("Gidiyorum (Official Audio)", "X"), "gidiyorum");
    assert_eq!(title_key("X - Gidiyorum [Lyrics]", "X"), "gidiyorum");
    assert_eq!(title_key("Gidiyorum (Canlı)", "X"), "gidiyorum (canlı)");
    assert_eq!(
        title_key("(I Can't Get No) Satisfaction", "X"),
        "(i can't get no) satisfaction"
    );
    assert_ne!(
        title_key("(Intro)", "X"),
        title_key("(Outro)", "X"),
        "parantezle başlayan farklı başlıklar birleşmez"
    );
    // Yalnız biçim ayracından oluşan başlıklar (boş anahtar) birbirine katılmaz.
    let list = vec![
        track("1", "(Official Video)"),
        track("2", "(Official Audio)"),
    ];
    assert_eq!(popular_tracks(&list, "X", 10).len(), 2);
}

#[test]
fn display_text_strips_bidi_and_control_and_caps() {
    use flowy_app::pages::{DISPLAY_MAX_CHARS, safe_text, ui_text};
    assert_eq!(ui_text("Normal başlık").as_str(), "Normal başlık");
    assert_eq!(
        ui_text("a\u{202E}b\u{2066}c\u{0007}d\u{0085}e\tf\ng").as_str(),
        "abcde\tfg"
    );
    let long = "ş".repeat(1000);
    assert_eq!(ui_text(&long).chars().count(), DISPLAY_MAX_CHARS);
    assert_eq!(safe_text("x\u{2069}y", 10), "xy");
}

#[test]
fn clean_name_drops_unsafe_chars() {
    assert_eq!(
        clean_name("  \u{202E}Liste\u{0000} ").as_deref(),
        Some("Liste")
    );
    assert_eq!(clean_name("\u{202E}\u{2066}"), None);
    assert_eq!(clean_name(&"a".repeat(300)).map(|s| s.len()), Some(100));
}

#[test]
fn plain_lyrics_split_and_capped() {
    use flowy_app::pages::{PLAIN_LYRICS_MAX_BYTES, PLAIN_LYRICS_MAX_LINES, plain_lyric_lines};
    let l = plain_lyric_lines("bir\r\niki\u{202E}\n\nüç");
    let l: Vec<&str> = l.iter().map(|s| s.as_str()).collect();
    assert_eq!(l, ["bir", "iki", "", "üç"]);
    let many = "x\n".repeat(PLAIN_LYRICS_MAX_LINES * 2);
    assert_eq!(plain_lyric_lines(&many).len(), PLAIN_LYRICS_MAX_LINES);
    let huge = "ğ".repeat(PLAIN_LYRICS_MAX_BYTES);
    let total: usize = plain_lyric_lines(&huge).iter().map(|s| s.len()).sum();
    assert!(total <= PLAIN_LYRICS_MAX_BYTES);
}

/// Albüm kimliği ve kapak adresi verilen örnek şarkı (mozaik testleri).
fn album_track(id: &str, album: &str, cover: &str) -> Track {
    Track {
        album: Some(AlbumRef {
            id: album.into(),
            name: album.into(),
        }),
        thumbnails: vec![Thumbnail {
            url: format!("https://i.ytimg.com/{cover}.jpg"),
            width: 120,
            height: 120,
        }],
        ..track(id, id)
    }
}

#[test]
fn mosaic_uses_first_four_distinct_album_covers() {
    use flowy_app::images::parse_mosaic;
    use flowy_app::pages::{CARD_ART_PX, mosaic_art_url};
    let tracks = vec![
        album_track("1", "A", "a"),
        album_track("2", "A", "a2"), // aynı albüm: atlanır
        album_track("3", "B", "b"),
        album_track("4", "C", "a"), // aynı kapak: atlanır
        album_track("5", "D", "d"),
        album_track("6", "E", "e"),
        album_track("7", "F", "f"),
    ];
    let key = mosaic_art_url(&tracks, CARD_ART_PX);
    let (px, urls) = parse_mosaic(&key).expect("mozaik");
    assert_eq!(px, CARD_ART_PX);
    let names: Vec<_> = urls
        .iter()
        .map(|u| {
            u.trim_start_matches("https://i.ytimg.com/")
                .trim_end_matches(".jpg")
        })
        .collect();
    assert_eq!(names, ["a", "b", "d", "e"]);
    // İlk şarkılar değişince adres de değişir (önbellek kendiliğinden geçersizleşir).
    let mut moved = tracks.clone();
    moved.swap(0, 2);
    assert_ne!(mosaic_art_url(&moved, CARD_ART_PX), key);
}

#[test]
fn mosaic_rejected_candidates_do_not_block_later_ones() {
    use flowy_app::images::parse_mosaic;
    use flowy_app::pages::{CARD_ART_PX, mosaic_art_url};
    // A/b ve B/c albüm yinelemesiyle reddedilir; kapakları (b, c) sonraki adayları engellememeli.
    let tracks = vec![
        album_track("1", "A", "a"),
        album_track("2", "A", "b"),
        album_track("3", "B", "b"),
        album_track("4", "B", "c"),
        album_track("5", "C", "d"),
        album_track("6", "D", "e"),
    ];
    let key = mosaic_art_url(&tracks, CARD_ART_PX);
    let (_, urls) = parse_mosaic(&key).expect("mozaik");
    assert_eq!(urls.len(), 4);
}

#[test]
fn mosaic_scans_past_a_long_run_of_one_album() {
    use flowy_app::images::parse_mosaic;
    use flowy_app::pages::{CARD_ART_PX, mosaic_art_url};
    let mut tracks: Vec<Track> = (0..90)
        .map(|i| album_track(&format!("x{i}"), "A", "a"))
        .collect();
    tracks.extend([
        album_track("b", "B", "b"),
        album_track("c", "C", "c"),
        album_track("d", "D", "d"),
    ]);
    let key = mosaic_art_url(&tracks, CARD_ART_PX);
    let (_, urls) = parse_mosaic(&key).expect("mozaik");
    assert_eq!(urls.len(), 4);
}

#[test]
fn mosaic_falls_back_to_one_cover_and_empty() {
    use flowy_app::images::parse_mosaic;
    use flowy_app::pages::{ROW_ART_PX, mosaic_art_url};
    let three = vec![
        album_track("1", "A", "a"),
        album_track("2", "B", "b"),
        album_track("3", "C", "c"),
    ];
    let key = mosaic_art_url(&three, ROW_ART_PX);
    let (_, urls) = parse_mosaic(&key).expect("tek parça");
    assert_eq!(urls, ["https://i.ytimg.com/a.jpg"]);
    // Kapaksız şarkılar ve boş liste: adres yok (simge gösterilir).
    let bare = Track {
        thumbnails: vec![],
        ..album_track("9", "Z", "z")
    };
    assert!(mosaic_art_url(&[bare], ROW_ART_PX).is_empty());
    assert!(mosaic_art_url(&[], ROW_ART_PX).is_empty());
}

#[test]
fn pasted_list_default_name_has_the_date() {
    assert_eq!(
        flowy_app::pages::import::pasted_list_name(3, 7, 2026),
        "Spotify’dan aktarılan — 03.07.2026"
    );
}

#[test]
fn liked_sidebar_subtitle() {
    assert_eq!(
        flowy_app::bridge::liked_subtitle(Some(214)),
        "Çalma listesi • 214 şarkı"
    );
    assert_eq!(flowy_app::bridge::liked_subtitle(None), "Çalma listesi");
}

#[test]
fn paste_default_name_does_not_follow_a_new_source() {
    use flowy_app::pages::import::{keeps_name_on_new_source, pasted_list_name};
    let default = pasted_list_name(12, 12, 2026);
    assert!(!keeps_name_on_new_source(&default, &default));
    assert!(!keeps_name_on_new_source("  ", &default));
    assert!(keeps_name_on_new_source("Yol listem", &default));
}

/// `n` farklı albümden şarkıdan kurulan akıllı liste girdileri (`smart_entry` gizleme kuralı).
fn smart_entries_for(n: usize) -> Vec<SmartEntry> {
    let tracks: Vec<Track> = (0..n)
        .map(|i| album_track(&format!("s{i}"), &format!("alb{i}"), &format!("c{i}")))
        .collect();
    SmartPlaylist::ALL
        .into_iter()
        .filter_map(|playlist| smart_entry(playlist, &tracks, flowy_app::pages::CARD_ART_PX))
        .collect()
}

#[test]
fn new_smart_lists_hide_under_five_tracks_but_the_first_three_stay() {
    let ids = |n| {
        smart_entries_for(n)
            .into_iter()
            .map(|e| e.playlist)
            .collect::<Vec<_>>()
    };
    assert_eq!(SMART_MIN_TRACKS, 5);
    assert_eq!(ids(0), SmartPlaylist::ALL[..3]);
    assert_eq!(ids(4), SmartPlaylist::ALL[..3]);
    assert_eq!(ids(5), SmartPlaylist::ALL);
    for playlist in &SmartPlaylist::ALL[3..] {
        assert_eq!(playlist.min_tracks(), 5, "{}", playlist.title());
    }
    // Her liste benzersiz adres, ad ve açıklama taşır; adresten geri çözülür.
    for (i, playlist) in SmartPlaylist::ALL.iter().enumerate() {
        assert!(!playlist.description().is_empty());
        for other in &SmartPlaylist::ALL[i + 1..] {
            assert_ne!(playlist.route_id(), other.route_id());
            assert_ne!(playlist.title(), other.title());
        }
        assert_eq!(
            PlaylistRoute::parse(playlist.route_id()),
            Some(PlaylistRoute::Smart(*playlist))
        );
    }
}

#[test]
fn smart_cover_is_the_mosaic_of_the_first_four_distinct_tracks() {
    use flowy_app::images::parse_mosaic;
    let entries = smart_entries_for(8);
    let (px, urls) = parse_mosaic(&entries[0].cover).expect("mozaik");
    assert_eq!(px, flowy_app::pages::CARD_ART_PX);
    assert_eq!(urls.len(), 4);
    // Kapaksız şarkılar: boş kapak, kart simgeye düşer.
    let bare: Vec<Track> = (0..6)
        .map(|i| Track {
            thumbnails: Vec::new(),
            ..track(&format!("b{i}"), "Şarkı")
        })
        .collect();
    let entry = smart_entry(
        SmartPlaylist::NightListens,
        &bare,
        flowy_app::pages::CARD_ART_PX,
    )
    .expect("yeterli şarkı");
    assert!(entry.cover.is_empty());
}

#[test]
fn smart_entries_of_an_empty_history_are_the_three_always_visible_lists() {
    let store = flowy_store::Store::open_in_memory().unwrap();
    let entries = smart_entries(&store, flowy_app::pages::ROW_ART_PX);
    assert_eq!(
        entries.iter().map(|e| e.playlist).collect::<Vec<_>>(),
        SmartPlaylist::ALL[..3]
    );
    assert!(entries.iter().all(|e| e.cover.is_empty()));
}

#[test]
fn nested_folders_show_under_their_parent_with_a_path_title() {
    use flowy_app::pages::library::folder_title;
    let folders = vec![
        flowy_store::Folder {
            id: 1,
            name: "Müzik".into(),
            parent: None,
        },
        flowy_store::Folder {
            id: 2,
            name: "Rock".into(),
            parent: Some(1),
        },
        flowy_store::Folder {
            id: 3,
            name: "90lar".into(),
            parent: Some(2),
        },
    ];
    let playlists = vec![
        lp(10, "Yol", Some(1)),
        lp(11, "Gece", Some(2)),
        lp(12, "Düz", None),
    ];
    let covers = HashMap::new();
    let meta = HashMap::new();
    let input = |folder| LibraryInput {
        liked: &[],
        liked_count: 0,
        playlists: &playlists,
        folders: &folders,
        pins: &[],
        pin_meta: &meta,
        filter: LibraryFilter::Lists,
        sort: LibrarySort::Recent,
        folder,
        smart: &[],
        covers: &covers,
        local_count: None,
        lan: &[],
    };
    let titles = |folder| -> Vec<(String, String)> {
        library_cards(&input(folder))
            .iter()
            .map(|c| (c.kind.to_string(), c.title.to_string()))
            .collect()
    };
    // Kök: yalnız üst düzey klasör (alt klasörler içinde kalır), klasörsüz liste.
    assert_eq!(
        titles(None),
        [
            ("liked".to_string(), "Beğenilen şarkılar".to_string()),
            ("folder".to_string(), "Müzik".to_string()),
            ("local".to_string(), "Düz".to_string())
        ]
    );
    // Klasörün içinde önce alt klasör, sonra kendi listeleri.
    assert_eq!(
        titles(Some(1)),
        [
            ("folder".to_string(), "Rock".to_string()),
            ("local".to_string(), "Yol".to_string())
        ]
    );
    let root = library_cards(&input(None));
    assert_eq!(root[1].subtitle, "Klasör · 1 liste · 1 alt klasör");
    assert_eq!(titles(Some(3)), []);
    assert_eq!(
        folder_title(&folders, 3).as_deref(),
        Some("Müzik › Rock › 90lar")
    );
    assert_eq!(folder_title(&folders, 99), None);
}

fn local_track() -> Track {
    Track {
        provider: flowy_core::LOCAL_PROVIDER.into(),
        id: "0b0c9c3e-6f64-4f2c-9d62-2d1d2f9c7a11".into(),
        title: "Çalıntı Şarkı".into(),
        artists: vec![ArtistRef {
            id: None,
            name: "Yerel Sanatçı".into(),
        }],
        album: Some(AlbumRef {
            id: String::new(),
            name: "Yerel Albüm".into(),
        }),
        duration_ms: Some(200_000),
        thumbnails: vec![Thumbnail {
            url: "local-cover:0123456789abcdef0123456789abcdef".into(),
            width: 512,
            height: 512,
        }],
        explicit: false,
        view_count: None,
    }
}

#[test]
fn local_track_menu_offers_only_what_works_for_a_file() {
    let t = local_track();
    let (entries, _) = menu_entries_with_share(&t, false, false, 0, None, true);
    let has = |a: MenuAction| entries.iter().any(|e| e.action == a.index());
    for gone in [
        MenuAction::Radio,
        MenuAction::Download,
        MenuAction::RemoveDownload,
        MenuAction::OtherRecording,
        MenuAction::ShareFile,
    ] {
        assert!(!has(gone), "{gone:?} yerel dosyada olmamalı");
    }
    for kept in [
        MenuAction::AddNext,
        MenuAction::AddLast,
        MenuAction::AddToPlaylist,
        MenuAction::Like,
        MenuAction::ShareCard,
    ] {
        assert!(has(kept), "{kept:?} yerel dosyada olmalı");
    }
    // Sanatçı ve albüm sayfası yok: giriş devre dışı, tıklansa da gezinme üretmez.
    for a in [MenuAction::GoArtist, MenuAction::GoAlbum] {
        assert!(
            entries
                .iter()
                .filter(|e| e.action == a.index())
                .all(|e| !e.enabled)
        );
        assert!(menu_effect(a, &t).is_none());
    }
    // Eylem numaraları benzersiz kalır.
    let mut actions: Vec<i32> = entries.iter().map(|e| e.action).collect();
    actions.sort_unstable();
    actions.dedup();
    assert_eq!(actions.len(), entries.len());
}

#[test]
fn local_library_route_is_its_own_page_and_card() {
    use flowy_app::pages::{LOCAL_LIBRARY_ROUTE, library};
    assert_eq!(
        PlaylistRoute::parse(LOCAL_LIBRARY_ROUTE),
        Some(PlaylistRoute::LocalLibrary)
    );
    assert_eq!(
        card_route("locallib", LOCAL_LIBRARY_ROUTE),
        Some((Page::Playlist, LOCAL_LIBRARY_ROUTE.to_string()))
    );
    assert_eq!(
        PlaylistRoute::LocalLibrary.source(),
        flowy_core::QueueSource::Playlist(LOCAL_LIBRARY_ROUTE.into())
    );
    // Hiç klasör yokken de kart görünür: boş durum ve "Klasör ekle" oradan bulunur.
    let empty = library::local_library_card(0);
    assert_eq!(empty.title.as_str(), "Yerel müzik");
    assert_eq!(empty.kind.as_str(), "locallib");
    assert_eq!(library::local_library_card(3).subtitle.as_str(), "3 şarkı");
}

#[test]
fn local_rows_carry_their_cover_and_no_artist_link() {
    let row = track_row(&local_track(), 1, false);
    assert!(row.art_url.starts_with("local-cover:"));
    assert_eq!(row.artists.row_count(), 1);
    assert!(
        row.artists.iter().all(|a| a.id.is_empty()),
        "yerel sanatçının sayfası yok"
    );
    assert!(!row.unavailable);
}

#[test]
fn computer_lists_appear_in_all_and_lists_after_own_ones_and_computer_likes_get_no_card() {
    use flowy_app::pages::library::LanLibEntry;
    use flowy_store::{LanHostRecord, MirrorPlaylist};
    let host = LanHostRecord {
        host_id: "h1".into(),
        label: "PC".into(),
        address: "10.0.0.2".into(),
        port: 1,
        fingerprint: String::new(),
        device_id: String::new(),
        paired_at: 0,
        active_snapshot: Some(1),
        catalog_revision: 1,
        refreshed_at: Some(1),
        stale: true,
    };
    let lan = vec![LanLibEntry {
        host,
        playlists: vec![
            MirrorPlaylist {
                playlist_id: "p1".into(),
                name: "16.".into(),
                track_count: 161,
            },
            MirrorPlaylist {
                playlist_id: "p2".into(),
                name: "laubali".into(),
                track_count: 155,
            },
        ],
        covers: HashMap::from([("p1".to_string(), "kapak-p1".to_string())]),
    }];
    let playlists = vec![LocalPlaylist {
        id: 1,
        name: "Benim".into(),
        folder: None,
        track_count: 0,
        pinned: false,
        updated_at: 0,
    }];
    let (liked, folders, pins, meta, covers) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        HashMap::new(),
        HashMap::new(),
    );
    let run = |filter, lan: &[LanLibEntry]| {
        library_cards(&LibraryInput {
            liked: &liked,
            liked_count: liked.len(),
            playlists: &playlists,
            folders: &folders,
            pins: &pins,
            pin_meta: &meta,
            filter,
            sort: LibrarySort::Recent,
            folder: None,
            smart: &[],
            covers: &covers,
            local_count: None,
            lan,
        })
    };
    for f in [LibraryFilter::All, LibraryFilter::Lists] {
        let cards = run(f, &lan);
        let kinds: Vec<_> = cards.iter().map(|c| c.kind.to_string()).collect();
        // Bilgisayarın beğenileri ayrı kart değil: telefonun Beğenilenler listesine karışır.
        assert_eq!(kinds, ["liked", "local", "lanlist", "lanlist"]);
        assert!(!kinds.iter().any(|k| k == "lanlikes"));
        // Kapağı olmayan liste boş kalır (bilgisayar simgesi).
        assert_eq!(cards[2].art_url.as_str(), "kapak-p1");
        assert_eq!(cards[3].art_url.as_str(), "");
        assert_eq!(cards[2].title, "16.");
        assert_eq!(cards[2].subtitle, "PC · 161 şarkı");
    }
    // Masaüstü (lan boş) ve diğer süzgeçler değişmez.
    let kinds: Vec<_> = run(LibraryFilter::Lists, &[])
        .iter()
        .map(|c| c.kind.to_string())
        .collect();
    assert_eq!(kinds, ["liked", "local"]);
    assert!(run(LibraryFilter::Artists, &lan).is_empty());
}

#[test]
fn computer_list_cover_follows_the_first_entries_like_desktop_lists() {
    use flowy_app::pages::library::lan_cover_url;
    use flowy_app::pages::{CARD_ART_PX, mosaic_art_url};
    let st = flowy_store::Store::open_in_memory().unwrap();
    let r = |provider: &str, id: &str| {
        serde_json::json!({
            "kind": "ref", "provider": provider, "id": id, "title": "T",
            "artists": ["A"], "album": null, "duration_ms": null
        })
        .to_string()
    };
    let ids = [
        "dQw4w9WgXcQ",
        "9bZkp7q19f0",
        "kJQP7kiw5Fk",
        "fJ9rUzIMcZQ",
        "JGwWNGJdvx8",
    ];
    let five: Vec<String> = ids.iter().map(|i| r("ytmusic", i)).collect();
    let key = lan_cover_url(&st, "h", &five);
    assert!(!key.is_empty());
    // Dört parçalı mozaik: ilk dört şarkıdan; beşinci sonucu değiştirmez.
    assert_eq!(key, lan_cover_url(&st, "h", &five[..4]));
    // Dörtten azsa ilk şarkının kapağı.
    let one = lan_cover_url(&st, "h", &five[..1]);
    let two = lan_cover_url(&st, "h", &five[..2]);
    assert_eq!(one, two);
    assert_ne!(one, key);
    // Kapaksız girdiler atlanır; hiç kapak yoksa boş.
    let mixed = vec![
        r("spotify", ids[0]),
        r("ytmusic", "../../x"),
        r("ytmusic", ids[1]),
    ];
    assert_eq!(lan_cover_url(&st, "h", &mixed), one_of(&st, ids[1]));
    assert!(lan_cover_url(&st, "h", &[r("spotify", ids[0])]).is_empty());
    assert!(lan_cover_url(&st, "h", &[]).is_empty());
    fn one_of(st: &flowy_store::Store, id: &str) -> String {
        let t = flowy_lan::mirror_entries_to_tracks(
            st,
            "h",
            &[
                serde_json::json!({"kind":"ref","provider":"ytmusic","id":id,"title":"T",
                "artists":[],"album":null,"duration_ms":null})
                .to_string(),
            ],
            9,
        )
        .unwrap();
        mosaic_art_url(&t, CARD_ART_PX)
    }
}

/// Aynada `host` bilgisayarının beğenilerini (YouTube Music başvuruları) kurar.
fn mirror_host_with_likes(st: &flowy_store::Store, host: &str, ids: &[&str]) {
    st.lan_host_put(&flowy_store::LanHostRecord {
        host_id: host.into(),
        label: "PC".into(),
        address: "10.0.0.2".into(),
        port: 1,
        fingerprint: String::new(),
        device_id: "dev".into(),
        paired_at: 0,
        active_snapshot: None,
        catalog_revision: 0,
        refreshed_at: None,
        stale: false,
    })
    .unwrap();
    let snap = st.lan_mirror_begin(host).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let json = serde_json::json!({
            "kind": "ref", "provider": "ytmusic", "id": id, "title": format!("PC {id}"),
            "artists": ["A"], "album": null, "duration_ms": null
        })
        .to_string();
        st.lan_mirror_put_like(host, snap, i as i64, &json).unwrap();
    }
    st.lan_mirror_activate(host, snap, 1, "dev").unwrap();
}

// Geçerli (11 karakterlik) YouTube video kimlikleri.
const OWN: &str = "own_only_01";
const BOTH: &str = "both_both_1";
const PC1: &str = "pc_only_001";
const PC2: &str = "pc_only_002";

#[test]
fn computer_likes_merge_into_own_liked_without_duplicates_local_first() {
    use flowy_app::pages::library::{liked_merged, merge_liked};
    let st = flowy_store::Store::open_in_memory().unwrap();
    st.like(&track(BOTH, "Ortak")).unwrap();
    st.like(&track(OWN, "Telefon")).unwrap();
    // Bilgisayar: aynı şarkı + iki yeni; bir ikinci bilgisayar ilkini tekrar beğenmiş.
    mirror_host_with_likes(&st, "h1", &[BOTH, PC1, PC2]);
    mirror_host_with_likes(&st, "h2", &[PC1]);
    let ids: Vec<String> = liked_merged(&st)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    // Telefonun beğenileri yeniden eskiye önde; ardından bilgisayarlarınki, tekrarsız.
    assert_eq!(ids, [OWN, BOTH, PC1, PC2]);
    // Telefonun kendi kaydı kazanır (başlığı bilgisayarınkine dönmez).
    let merged = liked_merged(&st).unwrap();
    assert_eq!(merged[1].title, "Ortak");
    // Saf birleştirme: boş taraflar ve sıra.
    assert!(merge_liked(Vec::new(), Vec::new()).is_empty());
    let only_pc = merge_liked(Vec::new(), vec![track("a", "A"), track("a", "A2")]);
    assert_eq!(only_pc.len(), 1);
}

#[test]
fn computer_likes_never_touch_own_liked_table_or_mirror_when_merged() {
    use flowy_app::pages::library::liked_merged;
    let st = flowy_store::Store::open_in_memory().unwrap();
    mirror_host_with_likes(&st, "h1", &[PC1, PC2]);
    assert_eq!(liked_merged(&st).unwrap().len(), 2);
    // Birleştirme yalnız okur: telefonun beğeni tablosu boş, ayna aynı kalır.
    assert!(st.liked().unwrap().is_empty());
    assert_eq!(st.lan_mirror_likes_count("h1").unwrap(), 2);
}

#[test]
fn mirror_like_keys_match_tracks_and_skip_invalid_youtube_ids() {
    use flowy_app::pages::library::{merged_like_count, mirror_like_keys, mirror_liked_tracks};
    let st = flowy_store::Store::open_in_memory().unwrap();
    // Geçersiz kimlikler (boşluklu, yol benzeri) ne anahtar ne şarkı olur.
    mirror_host_with_likes(&st, "h1", &[BOTH, PC1, "pc_only_003 ", "../../evil", "x"]);
    let keys = mirror_like_keys(&st);
    let from_tracks: std::collections::HashSet<String> = mirror_liked_tracks(&st)
        .iter()
        .map(flowy_core::track_key)
        .collect();
    assert_eq!(keys, from_tracks);
    assert_eq!(keys.len(), 2);
    // Sayaç yalnız anahtarlardan: yerel BOTH ile ortak olan bir kez sayılır.
    let local: std::collections::HashSet<String> = [format!("ytmusic:{BOTH}")].into();
    assert_eq!(merged_like_count(&local, &keys), 2);
}

#[test]
fn mirror_like_keys_equal_the_visible_list_with_phantom_local_and_foreign_entries() {
    use flowy_app::pages::library::{liked_count_ui, mirror_like_keys, mirror_liked_tracks};
    let st = flowy_store::Store::open_in_memory().unwrap();
    let host = "11111111-1111-4111-8111-111111111111";
    let real = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let phantom = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    st.lan_host_put(&flowy_store::LanHostRecord {
        host_id: host.into(),
        label: "PC".into(),
        address: "10.0.0.2".into(),
        port: 1,
        fingerprint: String::new(),
        device_id: "dev".into(),
        paired_at: 0,
        active_snapshot: None,
        catalog_revision: 0,
        refreshed_at: None,
        stale: false,
    })
    .unwrap();
    let snap = st.lan_mirror_begin(host).unwrap();
    st.lan_mirror_put_tracks(
        host,
        snap,
        &[flowy_store::MirrorTrack {
            track_id: real.into(),
            title: "Dosya".into(),
            artists: vec!["A".into()],
            album: None,
            duration_ms: Some(1000),
            container: "mp3".into(),
            size_bytes: 10,
            media_rev: "r".into(),
            has_cover: false,
        }],
    )
    .unwrap();
    let r = |provider: &str, id: &str| {
        serde_json::json!({
            "kind": "ref", "provider": provider, "id": id, "title": "T",
            "artists": [], "album": null, "duration_ms": null
        })
        .to_string()
    };
    let l = |id: &str| serde_json::json!({"kind": "local", "track_id": id}).to_string();
    let rows = [
        l(real),
        l(phantom),
        l("not-a-uuid"),
        r("ytmusic", PC1),
        r("spotify", "abc"),
        r("evil:x", PC2),
        r("ytmusic", "bad id here"),
    ];
    for (i, j) in rows.iter().enumerate() {
        st.lan_mirror_put_like(host, snap, i as i64, j).unwrap();
    }
    st.lan_mirror_activate(host, snap, 1, "dev").unwrap();
    let keys = mirror_like_keys(&st);
    let from_tracks: std::collections::HashSet<String> = mirror_liked_tracks(&st)
        .iter()
        .map(flowy_core::track_key)
        .collect();
    // Yalnız gerçek yerel parça ve geçerli YouTube Music başvurusu: sayaç = gerçek liste.
    assert_eq!(keys, from_tracks);
    assert_eq!(keys.len(), 2);
    assert!(keys.contains(&format!("lan:{host}_{real}")));
    assert!(keys.contains(&format!("ytmusic:{PC1}")));
    if !cfg!(target_os = "android") {
        assert_eq!(liked_count_ui(&st), Some(0));
    }
}

#[test]
fn mirror_like_reads_are_capped_across_hosts() {
    use flowy_app::pages::library::{MAX_MIRROR_LIKES, mirror_like_keys, mirror_liked_tracks};
    let st = flowy_store::Store::open_in_memory().unwrap();
    let put_host = |host: &str| {
        st.lan_host_put(&flowy_store::LanHostRecord {
            host_id: host.into(),
            label: "PC".into(),
            address: "10.0.0.2".into(),
            port: 1,
            fingerprint: String::new(),
            device_id: "dev".into(),
            paired_at: 0,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        })
        .unwrap();
        st.lan_mirror_begin(host).unwrap()
    };
    let like = |host: &str, snap, i: usize| {
        let json = serde_json::json!({
            "kind": "ref", "provider": "ytmusic", "id": format!("{i:011}"), "title": "T",
            "artists": [], "album": null, "duration_ms": null
        })
        .to_string();
        st.lan_mirror_put_like(host, snap, i as i64, &json).unwrap();
    };
    let s1 = put_host("h1");
    for i in 0..MAX_MIRROR_LIKES + 5 {
        like("h1", s1, i);
    }
    st.lan_mirror_activate("h1", s1, 1, "dev").unwrap();
    // İkinci bilgisayarın beğenileri tavan dolu olduğu için hiç okunmaz.
    let s2 = put_host("h2");
    for i in 0..10 {
        like("h2", s2, MAX_MIRROR_LIKES + 100 + i);
    }
    st.lan_mirror_activate("h2", s2, 1, "dev").unwrap();
    assert_eq!(mirror_like_keys(&st).len(), MAX_MIRROR_LIKES);
    assert_eq!(mirror_liked_tracks(&st).len(), MAX_MIRROR_LIKES);
}

#[test]
fn mirrored_youtube_entries_are_downloadable_and_pc_local_files_are_not() {
    use flowy_app::pages::downloads::DL_NONE;
    let st = flowy_store::Store::open_in_memory().unwrap();
    mirror_host_with_likes(&st, "h1", &["dQw4w9WgXcQ"]);
    let jsons = st.lan_mirror_likes("h1").unwrap();
    let t = flowy_lan::mirror_entries_to_tracks(&st, "h1", &jsons, usize::MAX).unwrap();
    assert_eq!(t.len(), 1);
    // Sıradan YouTube Music şarkısı: yerel değil, menüde "İndir" var.
    assert!(!flowy_core::is_local(&t[0]));
    let e = menu_entries(&t[0], false, false, DL_NONE);
    assert!(e.iter().any(|e| e.action == MenuAction::Download.index()));
    // Bilgisayarın yerel dosyası (`lan` sağlayıcı): koleksiyon indirmesine girmez.
    let mut file = t[0].clone();
    file.provider = flowy_store::LAN_PROVIDER.into();
    assert!(flowy_core::is_local(&file));
}

#[test]
fn slint_paths_never_format_floats_into_command_strings() {
    // Slint kayan noktalı sayıyı yerel ayara göre yazar (Türkçede ondalık virgül): `commands`
    // dizesine sayı eklemek çizimi bozar (ilerleme halkası). Sayılar `ArcTo`/`LineTo` gibi
    // yol öğelerinin özelliklerinde verilmeli.
    fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "slint") {
                let src = std::fs::read_to_string(&p).unwrap();
                for (n, l) in src.lines().enumerate() {
                    let l = l.trim();
                    let concat = l.starts_with("commands:")
                        && l.contains("\" + ")
                        && (l.contains("Math.") || l.contains("root.") || l.contains("self."));
                    if concat {
                        out.push(format!("{}:{}", p.display(), n + 1));
                    }
                }
            }
        }
    }
    let mut bad = Vec::new();
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"),
        &mut bad,
    );
    assert!(bad.is_empty(), "sayı birleştiren yol komutları: {bad:?}");
    let ring = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/components/download.slint"),
    )
    .unwrap();
    assert!(
        ring.contains("ArcTo"),
        "halka yayı sayısal özelliklerle çizilmeli"
    );
}
