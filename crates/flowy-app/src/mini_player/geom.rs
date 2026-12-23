//! Mini oynatıcının pencere hesapları: boylar, kenara yapışma, boy değişince sabit kalan köşe
//! ve ekran dışında kalan konumun düzeltilmesi. Saf işlevler; hepsi fiziksel piksel.

/// Kenara bu kadar mantıksal piksel yaklaşınca pencere yapışır.
const SNAP: f32 = 24.0;
/// Yapışan pencereyle ekran kenarı arasındaki boşluk (mantıksal piksel).
const MARGIN: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Size {
    Strip,
    #[default]
    Normal,
    Large,
}

impl Size {
    pub fn from_index(i: i32) -> Size {
        match i {
            0 => Size::Strip,
            2 => Size::Large,
            _ => Size::Normal,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Size::Strip => 0,
            Size::Normal => 1,
            Size::Large => 2,
        }
    }

    /// Boyut düğmesinin sırası.
    pub fn next(self) -> Size {
        match self {
            Size::Strip => Size::Normal,
            Size::Normal => Size::Large,
            Size::Large => Size::Strip,
        }
    }

    /// Mantıksal genişlik ve yükseklik.
    pub fn logical(self) -> (f32, f32) {
        match self {
            Size::Strip => (320.0, 56.0),
            Size::Normal => (344.0, 104.0),
            Size::Large => (280.0, 336.0),
        }
    }

    pub fn physical(self, scale: f32) -> (i32, i32) {
        let (w, h) = self.logical();
        ((w * scale).round() as i32, (h * scale).round() as i32)
    }

    /// Kapak alanı (mantıksal).
    pub fn cover(self) -> (f32, f32) {
        match self {
            Size::Strip => (56.0, 56.0),
            Size::Normal => (104.0, 104.0),
            Size::Large => (280.0, 232.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn right(&self) -> i32 {
        self.x + self.w
    }

    fn bottom(&self) -> i32 {
        self.y + self.h
    }

    fn overlap(&self, o: &Rect) -> i64 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.bottom().min(o.bottom()) - self.y.max(o.y);
        i64::from(w.max(0)) * i64::from(h.max(0))
    }
}

/// Bir ekranın çalışma alanı (görev çubuğu hariç) ve ölçeği.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub work: Rect,
    pub scale: f32,
}

/// Pencerenin en çok üstünde durduğu ekran; hiçbirinde değilse `None`.
pub fn area_of(areas: &[Area], r: &Rect) -> Option<Area> {
    areas
        .iter()
        .map(|a| (a, a.work.overlap(r)))
        .filter(|(_, o)| *o > 0)
        .max_by_key(|(_, o)| *o)
        .map(|(a, _)| *a)
}

fn pull_inside(r: Rect, work: &Rect) -> Rect {
    // Pencere ekrandan büyükse sol üst köşe görünür kalır.
    let x = r.x.min(work.right() - r.w).max(work.x);
    let y = r.y.min(work.bottom() - r.h).max(work.y);
    Rect { x, y, ..r }
}

/// Sürükleme bitince: kenara ya da köşeye yakın (veya kenardan taşmış) pencere 8 piksel boşlukla
/// yapışır. `free` (Shift basılı) ise yapışmaz, yalnız tutulabilir bir parçası ekranda kalır.
pub fn settle(r: Rect, area: &Area, free: bool) -> Rect {
    let px = |v: f32| (v * area.scale).round() as i32;
    let work = &area.work;
    if free {
        let (keep_w, keep_h) = (px(80.0).min(r.w), px(24.0).min(r.h));
        return Rect {
            x: r.x.clamp(work.x + keep_w - r.w, work.right() - keep_w),
            y: r.y.clamp(work.y + keep_h - r.h, work.bottom() - keep_h),
            ..r
        };
    }
    let (near, margin) = (px(SNAP), px(MARGIN));
    let axis = |pos: i32, len: i32, from: i32, to: i32| {
        let (before, after) = (pos - from, to - (pos + len));
        if len + 2 * margin > to - from || (before < near && before <= after) {
            from + margin.min((to - from - len).max(0))
        } else if after < near {
            to - len - margin
        } else {
            pos
        }
    };
    Rect {
        x: axis(r.x, r.w, work.x, work.right()),
        y: axis(r.y, r.h, work.y, work.bottom()),
        ..r
    }
}

/// Yeni boy: pencerenin en yakın olduğu ekran köşesi yerinde kalır.
pub fn resize(r: Rect, size: (i32, i32), work: &Rect) -> Rect {
    let (w, h) = size;
    let keep_right = r.x - work.x > work.right() - r.right();
    let keep_bottom = r.y - work.y > work.bottom() - r.bottom();
    let next = Rect {
        x: if keep_right { r.right() - w } else { r.x },
        y: if keep_bottom { r.bottom() - h } else { r.y },
        w,
        h,
    };
    pull_inside(next, work)
}

/// Açılış konumu: kayıtlı köşe bir ekranda tutulabilir biçimde görünüyorsa oraya (taşan kısım
/// içeri çekilir), değilse ana ekranın (`areas[0]`) sağ alt köşesine. Ekran yoksa `None`.
pub fn place(saved: Option<(i32, i32)>, size: Size, areas: &[Area]) -> Option<(Rect, Area)> {
    if let Some((x, y)) = saved {
        let home = areas.iter().find(|a| {
            super::visible_on(
                &[(
                    a.work.x,
                    a.work.y,
                    a.work.w.max(0) as u32,
                    a.work.h.max(0) as u32,
                )],
                x,
                y,
            )
        });
        // Sola ya da yukarı biraz taşmış pencere de o ekranındır.
        let home = home.copied().or_else(|| {
            areas.iter().copied().find(|a| {
                let (w, h) = size.physical(a.scale);
                let seen = |p: i32, len: i32, from: i32, to: i32| (p + len).min(to) - p.max(from);
                seen(x, w, a.work.x, a.work.right()) >= (80.0 * a.scale) as i32
                    && seen(y, h, a.work.y, a.work.bottom()) >= (24.0 * a.scale) as i32
            })
        });
        if let Some(a) = home {
            let (w, h) = size.physical(a.scale);
            return Some((pull_inside(Rect::new(x, y, w, h), &a.work), a));
        }
    }
    let a = *areas.first()?;
    let (w, h) = size.physical(a.scale);
    let margin = (MARGIN * a.scale).round() as i32;
    let corner = Rect::new(
        a.work.right() - w - margin,
        a.work.bottom() - h - margin,
        w,
        h,
    );
    Some((pull_inside(corner, &a.work), a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn main() -> Area {
        Area {
            work: Rect::new(0, 0, 1920, 1040),
            scale: 1.0,
        }
    }

    /// Solda, %150 ölçekli ikinci ekran.
    fn left() -> Area {
        Area {
            work: Rect::new(-2560, 0, 2560, 1380),
            scale: 1.5,
        }
    }

    #[test]
    fn sizes_cycle_and_scale_to_whole_pixels() {
        assert_eq!(Size::Strip.next(), Size::Normal);
        assert_eq!(Size::Normal.next(), Size::Large);
        assert_eq!(Size::Large.next(), Size::Strip);
        for s in [Size::Strip, Size::Normal, Size::Large] {
            assert_eq!(Size::from_index(s.index()), s);
            for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
                let (w, h) = s.logical();
                assert_eq!((w * scale).fract(), 0.0);
                assert_eq!((h * scale).fract(), 0.0);
            }
        }
        assert_eq!(Size::from_index(99), Size::Normal);
        assert_eq!(Size::Normal.physical(1.5), (516, 156));
    }

    #[test]
    fn near_edges_snap_with_a_margin() {
        let r = |x, y| Rect::new(x, y, 344, 104);
        // Köşe.
        let s = settle(r(1560, 920), &main(), false);
        assert_eq!((s.x, s.y), (1920 - 344 - 8, 1040 - 104 - 8));
        // Yalnız sol kenar.
        assert_eq!(settle(r(20, 400), &main(), false), r(8, 400));
        // Uzakta: olduğu yerde.
        assert_eq!(settle(r(600, 400), &main(), false), r(600, 400));
        // Kenardan taşan pencere geri gelir.
        assert_eq!(settle(r(1800, 400), &main(), false).x, 1920 - 344 - 8);
        assert_eq!(settle(r(-200, -50), &main(), false), r(8, 8));
        // Shift: yapışmaz ama tutulabilir parçası kalır.
        assert_eq!(settle(r(20, 400), &main(), true), r(20, 400));
        assert_eq!(settle(r(3000, 400), &main(), true).x, 1920 - 80);
        assert_eq!(settle(r(-900, 400), &main(), true).x, 80 - 344);
    }

    #[test]
    fn snapping_uses_the_scale_of_its_monitor() {
        // %150: eşik 36, boşluk 12 fiziksel piksel; eksi koordinatlı ekran.
        let r = Rect::new(-2560 + 30, 500, 516, 156);
        assert_eq!(settle(r, &left(), false).x, -2560 + 12);
        let r = Rect::new(-2560 + 40, 500, 516, 156);
        assert_eq!(settle(r, &left(), false).x, -2560 + 40);
    }

    #[test]
    fn a_tiny_work_area_does_not_panic() {
        let tiny = Area {
            work: Rect::new(0, 0, 200, 50),
            scale: 1.0,
        };
        let r = Rect::new(50, 20, 344, 104);
        let s = settle(r, &tiny, false);
        assert_eq!((s.x, s.y), (0, 0));
        let _ = settle(r, &tiny, true);
        assert_eq!(place(None, Size::Large, &[tiny]).unwrap().0.x, 0);
    }

    #[test]
    fn resizing_keeps_the_nearest_corner() {
        let work = main().work;
        let bottom_right = Rect::new(1920 - 344 - 8, 1040 - 104 - 8, 344, 104);
        let big = resize(bottom_right, (280, 336), &work);
        assert_eq!((big.right(), big.bottom()), (1912, 1032));
        let back = resize(big, (344, 104), &work);
        assert_eq!(back, bottom_right);
        let top_left = Rect::new(8, 8, 344, 104);
        assert_eq!(
            resize(top_left, (280, 336), &work),
            Rect::new(8, 8, 280, 336)
        );
        // Kenara dayalı küçük pencere büyüyünce ekrandan taşmaz.
        let r = resize(Rect::new(900, 980, 320, 56), (280, 336), &work);
        assert!(r.y >= 0 && r.bottom() <= 1040);
    }

    #[test]
    fn saved_position_is_restored_or_recovered() {
        let areas = [main(), left()];
        // Kayıtlı yer olduğu gibi.
        let (r, a) = place(Some((100, 200)), Size::Normal, &areas).unwrap();
        assert_eq!((r, a.scale), (Rect::new(100, 200, 344, 104), 1.0));
        // İkinci ekranda o ekranın ölçeği kullanılır.
        let (r, a) = place(Some((-1000, 300)), Size::Normal, &areas).unwrap();
        assert_eq!((r, a.scale), (Rect::new(-1000, 300, 516, 156), 1.5));
        // Ekran ayrılmışsa ana ekranın sağ alt köşesi.
        let (r, _) = place(Some((-1000, 300)), Size::Normal, &areas[..1]).unwrap();
        assert_eq!((r.x, r.y), (1568, 928));
        // İlk açılış.
        assert_eq!(place(None, Size::Normal, &areas).unwrap().0, r);
        // Kısmen taşan konum içeri çekilir.
        let (r, _) = place(Some((1800, 1000)), Size::Normal, &areas[..1]).unwrap();
        assert_eq!((r.right(), r.bottom()), (1920, 1040));
        let (r, _) = place(Some((-100, 500)), Size::Normal, &areas[..1]).unwrap();
        assert_eq!(r.x, 0);
        assert_eq!(place(None, Size::Normal, &[]), None);
    }

    #[test]
    fn the_monitor_under_most_of_the_window_wins() {
        let areas = [main(), left()];
        let r = Rect::new(-100, 10, 344, 104);
        assert_eq!(area_of(&areas, &r).unwrap().scale, 1.0);
        let r = Rect::new(-300, 10, 344, 104);
        assert_eq!(area_of(&areas, &r).unwrap().scale, 1.5);
        assert_eq!(area_of(&areas, &Rect::new(5000, 0, 10, 10)), None);
    }
}
