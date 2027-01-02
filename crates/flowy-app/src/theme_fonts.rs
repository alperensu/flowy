//! Bitmiş temaların (Plakçı, Sinema, Hi-Fi, Flowfy, Flowtube) yazı tipleri her derlemede, diğerleri yalnız `theme-preview` ile gömülür. Slint 1.19.1 yazı koleksiyonu arayüz iş parçacığına aittir.
use std::cell::Cell;
use std::sync::Arc;

use slint::fontique_012::{fontique::Blob, shared_collection};
use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, SettingsState};

const ONEST: &[&[u8]] = &[
    include_bytes!("../fonts/Onest-Regular.ttf"),
    include_bytes!("../fonts/Onest-SemiBold.ttf"),
    include_bytes!("../fonts/Onest-ExtraBold.ttf"),
];

// Etkin tema ne olursa olsun gömülü yazı tiplerinin lisansları gösterilir.
#[cfg(not(feature = "theme-preview"))]
const NOTICES: &str = concat!(
    include_str!("../fonts/commissioner-OFL.txt"),
    "\n",
    include_str!("../fonts/onest-OFL.txt"),
    "\n",
    include_str!("../fonts/exo2-OFL.txt"),
    "\n",
    include_str!("../fonts/handjet-OFL.txt"),
    "\n",
    include_str!("../fonts/wixmadefordisplay-OFL.txt"),
    "\n",
    include_str!("../fonts/wixmadefortext-OFL.txt"),
    "\n",
    include_str!("../fonts/roboto-OFL.txt")
);
#[cfg(feature = "theme-preview")]
const NOTICES: &str = concat!(
    include_str!("../fonts/commissioner-OFL.txt"),
    "\n",
    include_str!("../fonts/onest-OFL.txt"),
    "\n",
    include_str!("../fonts/exo2-OFL.txt"),
    "\n",
    include_str!("../fonts/handjet-OFL.txt"),
    "\n",
    include_str!("../fonts/alumnisans-OFL.txt"),
    "\n",
    include_str!("../fonts/nunito-OFL.txt"),
    "\n",
    include_str!("../fonts/wixmadefordisplay-OFL.txt"),
    "\n",
    include_str!("../fonts/wixmadefortext-OFL.txt"),
    "\n",
    include_str!("../fonts/roboto-OFL.txt")
);

/// Temanın yazı tiplerini bu iş parçacığının koleksiyonuna ekler (bir kez).
pub(crate) fn register(kind: i32) {
    thread_local! {
        static REGISTERED: Cell<u8> = const { Cell::new(0) };
    }
    let families: &[(u8, &[&[u8]])] = match kind {
        1 => &[(
            1,
            &[
                include_bytes!("../fonts/CommissionerFlair-Regular.ttf"),
                include_bytes!("../fonts/CommissionerFlair-SemiBold.ttf"),
                include_bytes!("../fonts/CommissionerFlair-ExtraBold.ttf"),
            ],
        )],
        2 => &[(2, ONEST)],
        3 => &[
            (
                4,
                &[
                    include_bytes!("../fonts/Exo2-Medium.ttf"),
                    include_bytes!("../fonts/Exo2-Bold.ttf"),
                ],
            ),
            (8, &[include_bytes!("../fonts/Handjet-Medium.ttf")]),
        ],
        #[cfg(feature = "theme-preview")]
        4 => &[
            (2, ONEST),
            (16, &[include_bytes!("../fonts/AlumniSans-Black.ttf")]),
        ],
        #[cfg(feature = "theme-preview")]
        5 => &[(
            32,
            &[
                include_bytes!("../fonts/Nunito-SemiBold.ttf"),
                include_bytes!("../fonts/Nunito-ExtraBold.ttf"),
            ],
        )],
        7 => &[(
            64,
            &[
                include_bytes!("../fonts/WixMadeforDisplay-Bold.ttf"),
                include_bytes!("../fonts/WixMadeforDisplay-ExtraBold.ttf"),
                include_bytes!("../fonts/WixMadeforText-Regular.ttf"),
                include_bytes!("../fonts/WixMadeforText-Bold.ttf"),
            ],
        )],
        9 => &[(
            128,
            &[
                include_bytes!("../fonts/Roboto-Regular.ttf"),
                include_bytes!("../fonts/Roboto-Medium.ttf"),
                include_bytes!("../fonts/Roboto-Bold.ttf"),
                include_bytes!("../fonts/Commissioner-Bold.ttf"),
            ],
        )],
        _ => &[],
    };
    REGISTERED.with(|registered| {
        for &(bit, fonts) in families {
            if registered.get() & bit != 0 {
                continue;
            }
            let mut collection = shared_collection();
            for &font in fonts {
                let faces = collection.register_fonts(Blob::new(Arc::new(font)), None);
                if faces.is_empty() {
                    eprintln!("Tema yazı tipi yüklenemedi (aile: {bit})");
                }
            }
            registered.set(registered.get() | bit);
        }
    });
}

pub(crate) fn prepare(ui: &AppWindow, kind: i32) {
    register(kind);
    let settings = ui.global::<SettingsState>();
    if settings.get_font_notices().as_str() != NOTICES {
        settings.set_font_notices(SharedString::from(NOTICES));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn onest_licence_matches_the_font_name_table() {
        let licence = include_str!("../fonts/onest-OFL.txt");
        let copyright = licence.lines().next().unwrap().trim();
        // TTF ad tablosundaki Windows kayıtları UTF-16BE yazılır.
        let wide: Vec<u8> = copyright
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        for font in [
            &include_bytes!("../fonts/Onest-Regular.ttf")[..],
            include_bytes!("../fonts/Onest-SemiBold.ttf"),
            include_bytes!("../fonts/Onest-ExtraBold.ttf"),
        ] {
            assert!(font.windows(wide.len()).any(|w| w == wide));
        }
        assert!(include_str!("../../../THIRD_PARTY_NOTICES.md").contains(copyright));
    }

    #[test]
    fn roboto_and_commissioner_licences_match_the_font_name_tables() {
        let notices = include_str!("../../../THIRD_PARTY_NOTICES.md");
        for (licence, fonts) in [
            (
                include_str!("../fonts/roboto-OFL.txt"),
                &[
                    &include_bytes!("../fonts/Roboto-Regular.ttf")[..],
                    include_bytes!("../fonts/Roboto-Medium.ttf"),
                    include_bytes!("../fonts/Roboto-Bold.ttf"),
                ][..],
            ),
            (
                include_str!("../fonts/commissioner-OFL.txt"),
                &[&include_bytes!("../fonts/Commissioner-Bold.ttf")[..]][..],
            ),
        ] {
            let copyright = licence.lines().next().unwrap().trim();
            let wide: Vec<u8> = copyright
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect();
            for font in fonts {
                assert!(font.windows(wide.len()).any(|w| w == wide));
            }
            assert!(notices.contains(copyright));
        }
    }

    #[test]
    fn wix_madefor_licences_match_the_font_name_tables() {
        let notices = include_str!("../../../THIRD_PARTY_NOTICES.md");
        for (licence, fonts) in [
            (
                include_str!("../fonts/wixmadefordisplay-OFL.txt"),
                [
                    &include_bytes!("../fonts/WixMadeforDisplay-Bold.ttf")[..],
                    include_bytes!("../fonts/WixMadeforDisplay-ExtraBold.ttf"),
                ],
            ),
            (
                include_str!("../fonts/wixmadefortext-OFL.txt"),
                [
                    &include_bytes!("../fonts/WixMadeforText-Regular.ttf")[..],
                    include_bytes!("../fonts/WixMadeforText-Bold.ttf"),
                ],
            ),
        ] {
            let copyright = licence.lines().next().unwrap().trim();
            // Lisans dosyası 2023, yazı tipinin ad tablosu 2021 yazar; sahip aynıdır.
            let owner = "The Wix Madefor Project Authors";
            assert!(copyright.contains(owner));
            let wide: Vec<u8> = owner.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for font in fonts {
                assert!(font.windows(wide.len()).any(|w| w == wide));
            }
            assert!(notices.contains(copyright));
        }
    }
}
