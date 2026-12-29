//! Yalnız tema geliştirme derlemesinde. Slint 1.19.1 yazı koleksiyonu arayüz iş parçacığına aittir.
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

pub(crate) fn prepare(ui: &AppWindow, kind: i32) {
    thread_local! {
        static REGISTERED: Cell<u8> = const { Cell::new(0) };
    }
    let (families, notices): (&[(u8, &[&[u8]])], &str) = match kind {
        1 => (
            &[(
                1,
                &[
                    include_bytes!("../fonts/CommissionerFlair-Regular.ttf"),
                    include_bytes!("../fonts/CommissionerFlair-SemiBold.ttf"),
                    include_bytes!("../fonts/CommissionerFlair-ExtraBold.ttf"),
                ],
            )],
            include_str!("../fonts/commissioner-OFL.txt"),
        ),
        2 => (&[(2, ONEST)], include_str!("../fonts/onest-OFL.txt")),
        3 => (
            &[
                (
                    4,
                    &[
                        include_bytes!("../fonts/Exo2-Medium.ttf"),
                        include_bytes!("../fonts/Exo2-Bold.ttf"),
                    ],
                ),
                (8, &[include_bytes!("../fonts/Handjet-Medium.ttf")]),
            ],
            concat!(
                include_str!("../fonts/exo2-OFL.txt"),
                "\n",
                include_str!("../fonts/handjet-OFL.txt")
            ),
        ),
        4 => (
            &[
                (2, ONEST),
                (16, &[include_bytes!("../fonts/AlumniSans-Black.ttf")]),
            ],
            concat!(
                include_str!("../fonts/onest-OFL.txt"),
                "\n",
                include_str!("../fonts/alumnisans-OFL.txt")
            ),
        ),
        5 => (
            &[(
                32,
                &[
                    include_bytes!("../fonts/Nunito-SemiBold.ttf"),
                    include_bytes!("../fonts/Nunito-ExtraBold.ttf"),
                ],
            )],
            include_str!("../fonts/nunito-OFL.txt"),
        ),
        _ => (&[], ""),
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
                    return;
                }
            }
            registered.set(registered.get() | bit);
        }
    });
    let settings = ui.global::<SettingsState>();
    if settings.get_font_notices().as_str() != notices {
        settings.set_font_notices(SharedString::from(notices));
    }
}
