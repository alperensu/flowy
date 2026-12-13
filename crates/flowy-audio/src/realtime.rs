//! Ses iş parçacıklarının zamanlama önceliği.
//!
//! Çıkış tarafı (halkayı dolduran `flowy-audio` iş parçacığı ve cpal'in çıkış geri çağrısı)
//! Windows'ta MMCSS "Pro Audio" görevine kaydedilir; kayıt başarısız olursa iş parçacığı
//! önceliği yükseltilir.
//!
//! Üretici iş parçacıkları (çözücü, parça/aralık okuma, açma ve ön yükleme işçileri) çıkış
//! halkasını besler; onlar durursa halka boşalır. Süreç sınıfı düşürüldüğünde (oyun modu,
//! BELOW_NORMAL) normal iş parçacıklarının taban önceliği 8'den 6'ya iner ve CPU'yu dolduran bir
//! oyun karşısında üreticiler aç kalırdı. Bu yüzden her üretici başlarken
//! `THREAD_PRIORITY_HIGHEST` alır: süreç sınıfı BELOW_NORMAL iken taban 8 (normal sınıftaki
//! normal iş parçacığıyla aynı), normal sınıfta 10. MMCSS yerine iş parçacığı önceliği seçildi:
//! kısa ömürlü işçilerde kayıt başına sistem çağrısı ve görev sınırı yok, davranış süreç
//! sınıfından bağımsız ve deterministik. Üreticiler çoğunlukla uyur (kuyruk dolunca bekler), bu
//! yüzden arayüzü aç bırakmazlar. Arka plan önbellek doldurma ve ön getirme yükseltilmez.

/// Önceliği yükseltmenin sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boost {
    /// MMCSS "Pro Audio" görevine kaydedildi.
    Mmcss,
    /// MMCSS olmadı; iş parçacığı önceliği yükseltildi.
    Priority,
    /// Hiçbiri uygulanamadı (ya da Windows dışı).
    None,
}

/// MMCSS kaydı denenir; olmazsa `fallback` çalışır. Denetlenebilir saf mantık.
fn boost_with(mmcss: impl FnOnce() -> bool, fallback: impl FnOnce() -> bool) -> Boost {
    if mmcss() {
        Boost::Mmcss
    } else if fallback() {
        Boost::Priority
    } else {
        Boost::None
    }
}

/// Çağıran iş parçacığını ses çıkışı için yükseltir.
pub fn boost_current_thread() -> Boost {
    #[cfg(windows)]
    {
        boost_with(win::register_pro_audio, win::raise_priority)
    }
    #[cfg(not(windows))]
    {
        boost_with(|| false, || false)
    }
}

/// Çağıran iş parçacığını ses üretici işi için yükseltir (süreç sınıfı düşse de aç kalmasın).
/// Yükseltme uygulandıysa `true`; Windows dışında hiçbir şey yapmaz.
pub fn raise_producer_thread() -> bool {
    #[cfg(windows)]
    {
        win::raise_producer()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Çağıran iş parçacığını arka plan işi (analiz) için düşük önceliğe alır; çalmayı ve
/// arayüzü hiçbir zaman geciktirmez. Windows dışında etkisizdir.
pub fn lower_current_thread_priority() -> bool {
    #[cfg(windows)]
    {
        win::lower_priority()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
        THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_TIME_CRITICAL,
    };

    const PRO_AUDIO_TASK: [u16; 10] = [80, 114, 111, 32, 65, 117, 100, 105, 111, 0];

    pub fn raise_producer() -> bool {
        // SAFETY: GetCurrentThread sahte tutamak döndürür; kapatılması gerekmez.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) != 0 }
    }

    pub fn lower_priority() -> bool {
        // SAFETY: GetCurrentThread sahte tutamak döndürür; kapatılması gerekmez.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) != 0 }
    }

    pub fn register_pro_audio() -> bool {
        let mut index = 0u32;
        // SAFETY: `PRO_AUDIO_TASK` NUL ile biter ve statik olarak yaşar; `index` yerel değişkendir.
        // Dönen tutamak iş parçacığı bitince sistem tarafından bırakılır.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(PRO_AUDIO_TASK.as_ptr(), &mut index) };
        !handle.is_null()
    }

    pub fn raise_priority() -> bool {
        // SAFETY: GetCurrentThread sahte tutamak döndürür; kapatılması gerekmez.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) != 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn producer_thread_gets_highest_priority_and_others_stay_normal() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
        };
        let prio = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let (raised, level) = std::thread::spawn(move || (raise_producer_thread(), prio()))
            .join()
            .unwrap();
        assert!(raised);
        assert_eq!(level, THREAD_PRIORITY_HIGHEST);
        let other = std::thread::spawn(prio).join().unwrap();
        assert_eq!(other, THREAD_PRIORITY_NORMAL);
    }

    #[test]
    fn mmcss_wins_without_touching_the_fallback() {
        let b = boost_with(|| true, || panic!("yedek çağrılmamalı"));
        assert_eq!(b, Boost::Mmcss);
    }

    #[test]
    fn falls_back_to_priority_then_none() {
        assert_eq!(boost_with(|| false, || true), Boost::Priority);
        assert_eq!(boost_with(|| false, || false), Boost::None);
    }
}
