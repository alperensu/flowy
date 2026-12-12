//! Ses iş parçacıklarının zamanlama önceliği.
//!
//! Çıkış tarafı (halkayı dolduran `flowy-audio` iş parçacığı ve cpal'in çıkış geri çağrısı)
//! Windows'ta MMCSS "Pro Audio" görevine kaydedilir; kayıt başarısız olursa iş parçacığı
//! önceliği yükseltilir. Çözücü ve yükleme iş parçacıkları varsayılan (normal) önceliktedir:
//! her zaman çıkış iş parçacığının altında kalırlar, bu yüzden arayüz yükü altında önce onlar
//! beklemeye düşer, ses halkası boşalmaz.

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
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
        THREAD_PRIORITY_TIME_CRITICAL,
    };

    pub fn lower_priority() -> bool {
        // SAFETY: GetCurrentThread sahte tutamak döndürür; kapatılması gerekmez.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) != 0 }
    }

    pub fn register_pro_audio() -> bool {
        let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut index = 0u32;
        // SAFETY: `task` NUL ile biter ve çağrı süresince yaşar; `index` yerel değişkendir.
        // Dönen tutamak iş parçacığı bitince sistem tarafından bırakılır.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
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
