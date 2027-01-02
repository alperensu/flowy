//! Hafif mod çizim ilkelleri: kaynak düzeyinde koruma testleri. (Slint arayüzü başsız ortamda
//! kurulamadığı için anahtarların yerinde olduğu `.slint` kaynağından doğrulanır.)

const THEME: &str = include_str!("../ui/theme.slint");
const BACKGROUND: &str = include_str!("../ui/shell/background.slint");
const CARDS: &str = include_str!("../ui/components/cards.slint");
const PAGE_PARTS: &str = include_str!("../ui/components/page_parts.slint");
const LIST: &str = include_str!("../ui/components/list.slint");
const QUEUE: &str = include_str!("../ui/pages/queue_panel.slint");
const IMPORT: &str = include_str!("../ui/pages/import.slint");
const DETAIL_COVER: &str = include_str!("../ui/components/detail_cover.slint");
const ARTIST: &str = include_str!("../ui/pages/artist.slint");

#[test]
fn theme_lite_follows_light_mode_setting() {
    assert!(THEME.contains("out property <bool> lite: Settings.light-mode;"));
}

#[test]
fn window_sized_glow_and_cover_layers_are_not_built_in_light_mode() {
    // Pencere boyunda radyal degrade ve kapak katmanları yalnız normal modda kurulur.
    assert!(BACKGROUND.contains("if ((Theme.kind == 0 && !Theme.siyah && Settings.cover-blur) || Theme.kind == 2) && !Theme.lite && !Theme.light: layers := Rectangle"));
    assert_eq!(
        BACKGROUND
            .matches("if Theme.kind == 0 && !Theme.siyah && Settings.cover-blur && !Theme.lite && Settings.ambient-background: Rectangle")
            .count(),
        1
    );
    assert_eq!(BACKGROUND.matches("@radial-gradient").count(), 1);
}

#[test]
fn row_and_card_covers_skip_rounded_clip_in_light_mode() {
    for (name, src) in [
        ("page_parts", PAGE_PARTS),
        ("list", LIST),
        ("queue_panel", QUEUE),
        ("import", IMPORT),
    ] {
        assert!(src.contains("clip: !Theme.lite;"), "{name}");
    }
    // Kartta yalnız yuvarlak (sanatçı) kapak kırpılır; ölçek ve gölge kapanır.
    assert!(CARDS.contains("clip: !Theme.lite || root.round-cover;"));
    assert!(CARDS.contains("transform-scale: Theme.lite ? 1.0 :"));
    assert!(
        CARDS.contains("drop-shadow-blur: self.lift && !Theme.lite ? Theme.elevation(20px) : 0px")
    );
}

#[test]
fn header_shadow_and_tint_gradient_are_off_in_light_mode() {
    assert!(DETAIL_COVER.contains("drop-shadow-blur: Theme.lite ? 0px : Theme.elevation(24px);"));
    assert!(
        ARTIST.contains(": Theme.lite ? DetailState.tint.with-alpha(0.14) : @linear-gradient(")
    );
}

#[test]
fn sidebar_thumbnails_skip_scale_and_round_clip_in_light_mode() {
    const SIDEBAR: &str = include_str!("../ui/shell/sidebar.slint");
    // Kenar çubuğu kapağı hafif modda ölçeklenmez; yalnız yuvarlak (sanatçı) kapak kırpılır.
    assert!(SIDEBAR.contains("transform-scale: Theme.lite ? 1.0 :"));
    assert!(SIDEBAR.contains("clip: !Theme.lite || root.item.kind == \"artist\";"));
    // Şarkı satırı kapağının üzerine gelme yakınlaşması da hafif modda kapalı.
    assert!(PAGE_PARTS.contains(
        "transform-scale: root.hot && !Theme.lite && !root.duz && !root.tube ? 1.08 : 1.0;"
    ));
}
