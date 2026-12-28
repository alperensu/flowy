//! Kartın çizim listesi: hesaplar burada biter, çizici (`paint`) yalnız sırayla çizer. Birim
//! kart genişliğinin 1/360'ıdır; dışa aktarmada 3 katı çizilir (1080 piksel genişlik).

use std::sync::Arc;

use super::color::{Palette, Rgb};
use super::fit::Fitted;

/// Kart genişliği (birim).
pub const WIDTH: f32 = 360.0;
/// Dışa aktarma ölçeği: 1080 piksel genişlik.
pub const EXPORT_SCALE: f32 = 3.0;
/// Ad ve söz kalınlığı. Onaylanan taslak kalın (700) ve yarı kalın (600) çizilmiştir: tarayıcı
/// sözleşmedeki 650 ve 500'ü en yakın hazır kalınlığa yuvarlar, çizicimiz ise sayıyı aynen uygular.
pub const BOLD: i32 = 700;
pub const SEMIBOLD: i32 = 600;
/// Yan kenar boşluğu.
pub const MARGIN: f32 = 28.0;

/// Kartın biçimi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// 4:5
    #[default]
    Post,
    /// 9:16
    Story,
}

impl Format {
    pub fn from_index(i: i32) -> Format {
        if i == 1 { Format::Story } else { Format::Post }
    }

    pub fn index(self) -> i32 {
        match self {
            Format::Post => 0,
            Format::Story => 1,
        }
    }

    pub fn height(self) -> f32 {
        match self {
            Format::Post => 450.0,
            Format::Story => 640.0,
        }
    }

    /// Metnin giremediği üst ve alt pay. Hikâyede başka uygulamaların düğmeleri buralardadır.
    pub fn safe(self) -> (f32, f32) {
        match self {
            Format::Post => (MARGIN, 26.0),
            Format::Story => (72.0, 72.0),
        }
    }
}

/// Kapak görüntüsü (8 bit RGBA).
#[derive(Clone, PartialEq, Eq)]
pub struct Cover {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cover({}x{})", self.width, self.height)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Box {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Rgb,
        radius: f32,
    },
    /// Yukarıdan aşağı saydamlaşan örtü: %80 → %60 (boyun %60'ında) → %0.
    Shade {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Rgb,
    },
    /// Alanı doldurur (kırpılır); `focus` yatay ve dikey odaktır (0 sol/üst, 1 sağ/alt).
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        cover: Arc<Cover>,
        focus: (f32, f32),
        radius: f32,
    },
    /// Kart koordinatlarında dolu yol (çift-tek kuralı: içteki kapalı yollar deliktir).
    Fill { path: String, color: Rgb },
    /// Kart koordinatlarında çizgi yolu.
    Stroke {
        path: String,
        color: Rgb,
        alpha: f32,
        width: f32,
        /// Yuvarlak uç; değilse düz.
        round: bool,
    },
    Text {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: String,
        px: f32,
        weight: i32,
        color: Rgb,
        /// Başlık yazı tipi ve dar harf aralığı; değilse gövde yazısı.
        display: bool,
        /// Yazının kutudaki yeri.
        align: Align,
    },
    /// Flowy işareti.
    Mark {
        x: f32,
        y: f32,
        size: f32,
        color: Rgb,
    },
}

/// Yazının `w` genişlikli kutudaki yeri.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Right,
    Center,
}

/// Çizilmeye hazır kart (ya da yıl özeti slaytı).
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub width: f32,
    pub height: f32,
    pub ground: Rgb,
    pub items: Vec<Item>,
}

impl Card {
    pub fn new(format: Format, ground: Rgb) -> Card {
        Card {
            width: WIDTH,
            height: format.height(),
            ground,
            items: Vec::new(),
        }
    }

    /// Tek satır yazı. 20 birim ve üstü başlık yazı tipiyle çizilir; sığmazsa "…" ile biter.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        text: &str,
        (x, y): (f32, f32),
        w: f32,
        px: f32,
        weight: i32,
        line: f32,
        color: Rgb,
    ) {
        self.aligned(text, (x, y), w, px, weight, line, color, Align::Left);
    }

    /// [`Card::text`]'in yaslaması seçilebilen hâli; `x` kutunun soludur.
    #[allow(clippy::too_many_arguments)]
    pub fn aligned(
        &mut self,
        text: &str,
        (x, y): (f32, f32),
        w: f32,
        px: f32,
        weight: i32,
        line: f32,
        color: Rgb,
        align: Align,
    ) {
        self.items.push(Item::Text {
            x,
            y,
            w,
            h: px * line,
            text: text.to_string(),
            px,
            weight,
            color,
            display: px >= 20.0,
            align,
        });
    }

    /// Sığdırılmış metin (`fit`): her satır kendi yerinde, bölme yapılmaz.
    pub fn fitted(&mut self, f: &Fitted, x: f32, y: f32, color: Rgb) {
        let mut top = y;
        for rows in &f.lines {
            for row in rows {
                self.items.push(Item::Text {
                    x,
                    y: top,
                    // Satır ölçülerek bölündü; yuvarlama yüzünden "…" çıkmasın diye pay bırakılır.
                    w: self.width - x,
                    h: f.line_height,
                    text: row.clone(),
                    px: f.px,
                    weight: f.weight,
                    color,
                    display: true,
                    align: Align::Left,
                });
                top += f.line_height;
            }
            top += f.gap;
        }
    }

    /// Şarkı künyesi: ad ve altında sanatçı.
    pub fn credit(&mut self, title: &str, artist: &str, at: (f32, f32), w: f32, p: &Palette) {
        self.text(title, at, w, 15.0, BOLD, 1.3, p.ink);
        self.text(artist, (at.0, at.1 + 20.0), w, 13.0, 400, 1.3, p.secondary);
    }

    /// Flowy işareti ve adı; `right` sağ kenarıdır.
    pub fn brand(&mut self, right: f32, y: f32, p: &Palette) {
        self.items.push(Item::Mark {
            x: right - 54.0,
            y: y + 1.0,
            size: 14.0,
            color: p.brand,
        });
        self.text(
            "Flowy",
            (right - 35.0, y - 1.0),
            40.0,
            13.0,
            BOLD,
            1.3,
            p.ink,
        );
    }
}
