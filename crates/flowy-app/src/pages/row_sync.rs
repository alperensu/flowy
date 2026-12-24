//! Ekrandaki bir listeyi yeni veriye yerinde uydurur: model nesnesi aynı kalır, yalnız değişen
//! satırlar bildirilir. ListView böylece kaydırma konumunu ve görünen satırları korur. (Yeni bir
//! model verilince satırlar bir an sıfır yükseklikte ölçülebilir ve liste yukarı kayar.)

use std::collections::HashMap;

use slint::{Image, Model, ModelRc, SharedString, VecModel};

use crate::{DownloadItem, QueueItem, TrackRow};

/// Bundan çok ekleme/silme/taşıma gerekiyorsa kalan satırlar yerlerinde değiştirilir.
const MAX_OPS: usize = 256;

/// Modele bildirilen değişiklikler.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// Eklenen ve çıkarılan satırlar (taşıma ikisidir).
    moved: usize,
    /// Yerinde güncellenen satırlar.
    updated: usize,
}

/// Kapağı sonradan yüklenen liste satırı.
pub(crate) trait Row: Clone + 'static {
    fn cover(&self) -> (&SharedString, &Image);
    fn set_cover(&mut self, img: Image);
    /// Kapak görüntüsü dışında aynı mı görünür (iç içe modeller içerikleriyle karşılaştırılır).
    fn same(&self, other: &Self) -> bool;
}

impl Row for TrackRow {
    fn cover(&self) -> (&SharedString, &Image) {
        (&self.art_url, &self.art)
    }
    fn set_cover(&mut self, img: Image) {
        self.art = img;
    }
    fn same(&self, other: &Self) -> bool {
        let bare = |r: &Self| TrackRow {
            art: Image::default(),
            artists: ModelRc::default(),
            ..r.clone()
        };
        self.artists.iter().eq(other.artists.iter()) && bare(self) == bare(other)
    }
}

impl Row for QueueItem {
    fn cover(&self) -> (&SharedString, &Image) {
        (&self.art_url, &self.art)
    }
    fn set_cover(&mut self, img: Image) {
        self.art = img;
    }
    fn same(&self, other: &Self) -> bool {
        let bare = |r: &Self| QueueItem {
            art: Image::default(),
            artists: ModelRc::default(),
            ..r.clone()
        };
        self.artists.iter().eq(other.artists.iter()) && bare(self) == bare(other)
    }
}

impl Row for DownloadItem {
    fn cover(&self) -> (&SharedString, &Image) {
        (&self.art_url, &self.art)
    }
    fn set_cover(&mut self, img: Image) {
        self.art = img;
    }
    fn same(&self, other: &Self) -> bool {
        let bare = |r: &Self| DownloadItem {
            art: Image::default(),
            ..r.clone()
        };
        bare(self) == bare(other)
    }
}

/// Şarkı satırları: anahtarları kendilerindedir.
pub(crate) fn sync_tracks(model: &ModelRc<TrackRow>, new: Vec<TrackRow>) -> Option<Changes> {
    let old = model.iter().map(|r| r.key.to_string()).collect();
    let keys = new.iter().map(|r| r.key.to_string()).collect();
    sync(model, old, new, keys)
}

/// `model`i `new`e uydurur; `old_keys` modeldeki, `new_keys` yeni satırların kimlikleridir.
/// `None` ise model yerinde değiştirilemiyordur (çağıran yenisini kurar).
pub(crate) fn sync<T: Row>(
    model: &ModelRc<T>,
    old_keys: Vec<String>,
    mut new: Vec<T>,
    new_keys: Vec<String>,
) -> Option<Changes> {
    let vm = model.as_any().downcast_ref::<VecModel<T>>()?;
    if old_keys.len() != vm.row_count() || new_keys.len() != new.len() {
        return None;
    }
    let loaded = |r: &T| r.cover().1.size().width > 0;
    // Yüklenmiş kapaklar yeni satırlara taşınır.
    let art: HashMap<SharedString, Image> = vm
        .iter()
        .filter(loaded)
        .map(|r| (r.cover().0.clone(), r.cover().1.clone()))
        .collect();
    for r in &mut new {
        if !loaded(r)
            && let Some(img) = art.get(r.cover().0)
        {
            r.set_cover(img.clone());
        }
    }
    let same = |a: &T, b: &T| loaded(a) == loaded(b) && a.same(b);
    let mut keys = old_keys;
    // Kalan satırlarda her anahtardan kaç tane var: aynı şarkı listede birden çok olabilir.
    let mut have: HashMap<String, usize> = HashMap::new();
    let mut want: HashMap<String, usize> = HashMap::new();
    for k in &keys {
        *have.entry(k.clone()).or_default() += 1;
    }
    for k in &new_keys {
        *want.entry(k.clone()).or_default() += 1;
    }
    let count = |m: &HashMap<String, usize>, k: &String| m.get(k).copied().unwrap_or(0);
    let mut done = Changes::default();
    for i in 0..new.len() {
        if done.moved > MAX_OPS {
            // Bambaşka bir liste: satırlar yerlerinde yenilenir, eksik kalan sona eklenir.
            if i < vm.row_count() {
                vm.set_row_data(i, new[i].clone());
                done.updated += 1;
            } else {
                vm.push(new[i].clone());
                done.moved += 1;
            }
            continue;
        }
        let k = new_keys[i].clone();
        while let Some(o) = keys.get(i) {
            // Fazla olan ya da aşağı taşınan satır çıkar.
            if *o == k || (count(&have, o) <= count(&want, o) && keys.get(i + 1) != Some(&k)) {
                break;
            }
            let o = keys.remove(i);
            *have.entry(o).or_default() -= 1;
            vm.remove(i);
            done.moved += 1;
        }
        if keys.get(i) != Some(&k) {
            if count(&have, &k) > 0
                && let Some(j) = (i..keys.len()).find(|j| keys[*j] == k)
            {
                // Yukarı taşındı.
                keys.remove(j);
                vm.remove(j);
                done.moved += 1;
            } else {
                *have.entry(k.clone()).or_default() += 1;
            }
            keys.insert(i, k.clone());
            vm.insert(i, new[i].clone());
            done.moved += 1;
        } else if vm.row_data(i).is_none_or(|r| !same(&r, &new[i])) {
            vm.set_row_data(i, new[i].clone());
            done.updated += 1;
        }
        *have.entry(k.clone()).or_default() -= 1;
        *want.entry(k).or_default() -= 1;
    }
    while vm.row_count() > new.len() {
        vm.remove(vm.row_count() - 1);
        done.moved += 1;
    }
    Some(done)
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn rows(keys: &str) -> Vec<TrackRow> {
        keys.chars()
            .map(|c| TrackRow {
                key: c.to_string().into(),
                artists: ModelRc::new(VecModel::from(vec![crate::ArtistLink::default()])),
                ..TrackRow::default()
            })
            .collect()
    }

    /// Eklenen + çıkarılan ve güncellenen satır sayısı.
    fn check(from: &str, to: &str) -> (usize, usize) {
        let model = ModelRc::new(VecModel::from(rows(from)));
        let done = sync_tracks(&model, rows(to)).unwrap();
        let got: String = model.iter().map(|r| r.key.to_string()).collect();
        assert_eq!(got, to);
        (done.moved, done.updated)
    }

    #[test]
    fn only_the_difference_reaches_the_list() {
        assert_eq!(check("abcd", "abcd"), (0, 0));
        assert_eq!(check("abcd", "xabcd"), (1, 0));
        assert_eq!(check("abcd", "acd"), (1, 0));
        assert_eq!(check("abcd", "bcda"), (2, 0));
        assert_eq!(check("abcd", "dabc"), (2, 0));
        assert_eq!(check("abcd", ""), (4, 0));
        // Aynı şarkı iki kez.
        assert_eq!(check("abab", "aba"), (1, 0));
        assert_eq!(check("aab", "ab"), (1, 0));
        for (a, b) in [
            ("", "abc"),
            ("abcde", "edcba"),
            ("aabbc", "cbaab"),
            ("abc", "xyz"),
        ] {
            check(a, b);
        }
        let many: String = (0..400u32)
            .filter_map(|n| char::from_u32(0x4e00 + n))
            .collect();
        check("abc", &many);
        check(&many, "abc");
        let back: String = many.chars().rev().collect();
        check(&many, &back);
    }

    #[test]
    fn a_changed_row_is_updated_and_keeps_its_cover() {
        let cover = Image::from_rgba8(slint::SharedPixelBuffer::new(4, 4));
        let mut old = rows("abc");
        for r in &mut old {
            r.art_url = "k".into();
            r.art = cover.clone();
        }
        let model = ModelRc::new(VecModel::from(old));
        let mut new = rows("abc");
        for r in &mut new {
            r.art_url = "k".into();
        }
        new[1].liked = true;
        let done = sync_tracks(&model, new).unwrap();
        assert_eq!((done.moved, done.updated), (0, 1));
        let row = model.row_data(1).unwrap();
        assert!(row.liked && row.art.size().width == 4);
    }
}
