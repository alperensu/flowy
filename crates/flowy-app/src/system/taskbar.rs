use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::warn;
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::{
    DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, THB_FLAGS, THB_ICON,
    THB_TOOLTIP, THBF_DISABLED, THBF_ENABLED, THBN_CLICKED, THUMBBUTTON, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, DestroyIcon, HICON, IMAGE_FLAGS, RegisterWindowMessageW, WM_ACTIVATE,
    WM_COMMAND, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};
use windows::core::{Error, Result, w};

use super::{Action, Buttons, post_action, post_taskbar_reassert, post_taskbar_refresh};

const WM_DWMCOMPOSITIONCHANGED: u32 = 0x031E;
const WM_DWMNCRENDERINGCHANGED: u32 = 0x031F;
const SUBCLASS_ID: usize = 1;
const PREVIOUS: u32 = 0x6110;
const TOGGLE: u32 = 0x6111;
const NEXT: u32 = 0x6112;
/// Kalıcı bir yazma hatasından sonra etkinleştirme kaynaklı yeniden yazmaların bekleme süresi.
const REASSERT_BACKOFF: Duration = Duration::from_secs(5);

struct Hook {
    attached: Cell<bool>,
    taskbar_created: u32,
}

pub(super) struct Taskbar {
    hwnd: HWND,
    list: ITaskbarList3,
    hook: Rc<Hook>,
    sync: Sync,
    icons: Vec<IconSet>,
}

/// Görev çubuğu küçük resim çubuğuna yazma yüzeyi (testte sahte kabukla değiştirilir).
trait Thumbs {
    fn add(&self, buttons: &[THUMBBUTTON]) -> Result<()>;
    fn update(&self, buttons: &[THUMBBUTTON]) -> Result<()>;
}

struct Shell<'a> {
    hwnd: HWND,
    list: &'a ITaskbarList3,
}

impl Thumbs for Shell<'_> {
    fn add(&self, buttons: &[THUMBBUTTON]) -> Result<()> {
        // SAFETY: HWND ve düğme simgeleri çağrı boyunca canlıdır.
        unsafe { self.list.ThumbBarAddButtons(self.hwnd, buttons) }
    }

    fn update(&self, buttons: &[THUMBBUTTON]) -> Result<()> {
        // SAFETY: HWND ve düğme simgeleri çağrı boyunca canlıdır.
        unsafe { self.list.ThumbBarUpdateButtons(self.hwnd, buttons) }
    }
}

/// Kayıt ve yayımlanan durum. Güncelleme hatası kaydı bozmaz: düğmeler Explorer'da durur,
/// yalnız güncel durum bekleyen (`stale`) kalır ve sonra yeniden denenir. Yeniden ekleme
/// yalnız gerçek `TaskbarButtonCreated` ile (`reset`) yapılır.
#[derive(Default)]
struct Sync {
    added: bool,
    last: Option<(Buttons, u8)>,
    stale: bool,
    retry_at: Option<Instant>,
    warned: bool,
}

impl Sync {
    fn reset(&mut self) {
        self.added = false;
        self.last = None;
        self.stale = true;
        self.retry_at = None;
    }

    fn up_to_date(&self, state: Buttons, color: u8) -> bool {
        self.added && !self.stale && self.last == Some((state, color))
    }

    fn backing_off(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now < at)
    }

    fn commit(
        &mut self,
        thumbs: &dyn Thumbs,
        buttons: &[THUMBBUTTON],
        key: (Buttons, u8),
        now: Instant,
    ) -> Result<()> {
        let result = if self.added {
            thumbs.update(buttons)
        } else {
            // Ekleme HWND başına bir kez çalışır: düğmeler zaten varsa güncelle.
            thumbs.add(buttons).or_else(|_| thumbs.update(buttons))
        };
        match result {
            Ok(()) => {
                self.added = true;
                self.last = Some(key);
                self.stale = false;
                self.retry_at = None;
                self.warned = false;
                Ok(())
            }
            Err(e) => {
                self.stale = true;
                self.retry_at = Some(now + REASSERT_BACKOFF);
                Err(e)
            }
        }
    }

    /// Aynı hata serisinde yalnız ilk seferde `true` döner (günlük şişmesin).
    fn first_failure(&mut self) -> bool {
        !std::mem::replace(&mut self.warned, true)
    }
}

/// Tema rengi başına bir kez üretilen düğme simgeleri.
struct IconSet {
    color: u8,
    previous: Icon,
    play: Icon,
    pause: Icon,
    next: Icon,
}

fn create_list() -> Result<ITaskbarList3> {
    // SAFETY: kabuk COM sınıfı, aynı iş parçacığında başlatılmış STA'da oluşturulur.
    let list: ITaskbarList3 =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
    unsafe { list.HrInit()? };
    Ok(list)
}

impl Taskbar {
    pub(super) fn new(hwnd: HWND) -> Result<Self> {
        let list = create_list()?;
        // SAFETY: sabit, NUL sonlu Windows ileti adı.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
        if taskbar_created == 0 {
            return Err(Error::from_thread());
        }
        let hook = Rc::new(Hook {
            attached: Cell::new(true),
            taskbar_created,
        });
        let data = Rc::into_raw(hook.clone());
        // SAFETY: pencereyi oluşturan iş parçacığındayız. Alt sınıf kendi Rc payını tutar.
        if !unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, data as usize) }.as_bool()
        {
            // SAFETY: kayıt başarısız oldu, callback bu payı hiçbir zaman görmeyecek.
            unsafe { drop(Rc::from_raw(data)) };
            return Err(Error::new(E_FAIL, "SetWindowSubclass başarısız oldu"));
        }
        Ok(Self {
            hwnd,
            list,
            hook,
            sync: Sync::default(),
            icons: Vec::new(),
        })
    }

    /// Explorer yeniden başlayınca (TaskbarButtonCreated) eski COM nesnesi ölür: yenisini
    /// oluştur ve düğmeleri baştan ekle.
    pub(super) fn recreate(&mut self) -> Result<()> {
        self.list = create_list()?;
        self.sync.reset();
        Ok(())
    }

    /// Parça değişti: görünür düğmeler aynı kalsa da bir sonraki yenileme yeniden yazsın.
    pub(super) fn mark_stale(&mut self) {
        self.sync.stale = true;
    }

    /// Düğmeleri `state` ile eşler. Her oynat/duraklat, parça ve etkin/pasif değişiminde
    /// UI iş parçacığından çağrılır. Hatalar kendi içinde günlüğe yazılır.
    pub(super) fn refresh(&mut self, state: Buttons) {
        if !self.hook.attached.get() {
            return;
        }
        let color = taskbar_icon_color();
        if self.sync.up_to_date(state, color) {
            return;
        }
        self.write(state, color);
    }

    /// Önbellek denemesi olmadan GÜNCEL durumu görev çubuğuna yeniden yazar (DWM önizleme
    /// geçişlerinde düğmeler kaybolursa geri getirir). Kalıcı hatadan sonra 5 sn bekler.
    pub(super) fn reassert(&mut self, state: Buttons) {
        if !self.hook.attached.get() || self.sync.backing_off(Instant::now()) {
            return;
        }
        self.write(state, taskbar_icon_color());
    }

    fn write(&mut self, state: Buttons, color: u8) {
        if let Err(e) = self.apply(state, color)
            && self.sync.first_failure()
        {
            warn(format!("görev çubuğu düğmeleri güncellenemedi: {e}"));
        }
    }

    fn icon_set(&mut self, color: u8) -> Result<usize> {
        // Simgeler uygulama ömrü boyunca canlı kalır: görev çubuğu yazdığımız HICON'ları
        // kullanmaya devam edebilir, yok edilmeleri düğmeyi boşaltır.
        if let Some(index) = self.icons.iter().position(|set| set.color == color) {
            return Ok(index);
        }
        self.icons.push(IconSet {
            color,
            previous: Icon::new(Glyph::Previous, color)?,
            play: Icon::new(Glyph::Play, color)?,
            pause: Icon::new(Glyph::Pause, color)?,
            next: Icon::new(Glyph::Next, color)?,
        });
        Ok(self.icons.len() - 1)
    }

    fn apply(&mut self, state: Buttons, color: u8) -> Result<()> {
        let index = self.icon_set(color)?;
        let icons = &self.icons[index];
        let (face, tip) = toggle_face(state);
        let enabled = state != Buttons::Disabled;
        let buttons = [
            button(PREVIOUS, "Önceki", &icons.previous, enabled),
            button(
                TOGGLE,
                tip,
                match face {
                    ToggleFace::Pause => &icons.pause,
                    ToggleFace::Play => &icons.play,
                },
                enabled,
            ),
            button(NEXT, "Sonraki", &icons.next, enabled),
        ];
        let shell = Shell {
            hwnd: self.hwnd,
            list: &self.list,
        };
        self.sync
            .commit(&shell, &buttons, (state, color), Instant::now())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ToggleFace {
    Play,
    Pause,
}

/// Oynat/duraklat düğmesinin simgesi ve Türkçe ipucu: çalarken "Duraklat", aksi hâlde "Oynat".
fn toggle_face(state: Buttons) -> (ToggleFace, &'static str) {
    if state == Buttons::Pause {
        (ToggleFace::Pause, "Duraklat")
    } else {
        (ToggleFace::Play, "Oynat")
    }
}

impl Drop for Taskbar {
    fn drop(&mut self) {
        // SAFETY: aynı iş parçacığı ve SetWindowSubclass'a verilen Rc payı.
        let data = Rc::as_ptr(&self.hook);
        if self.hook.attached.get() && !unsafe { detach(self.hwnd, &self.hook, data) } {
            // Kayıt bulunamadı (pencere önceden yok edildi): callback artık bu payı görmez.
            self.hook.attached.set(false);
            // SAFETY: SetWindowSubclass'a verilen pay, kayıt yokken tam bir kez geri alınır.
            unsafe { drop(Rc::from_raw(data)) };
            warn("görev çubuğu pencere kancası kaldırılamadı");
        }
    }
}

unsafe fn detach(hwnd: HWND, hook: &Hook, data: *const Hook) -> bool {
    // SAFETY: çağıran, pencere iş parçacığında kayıtlı alt sınıfı ve ona ait Rc'yi sağlıyor.
    if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) }.as_bool() {
        hook.attached.set(false);
        // SAFETY: RemoveWindowSubclass başarılı ve kayıt payı tam bir kez geri alınıyor.
        unsafe { drop(Rc::from_raw(data)) };
        true
    } else {
        false
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let result = std::panic::catch_unwind(|| {
        let data = data as *const Hook;
        // SAFETY: comctl32 kayıtlı alt sınıfın Rc payını geçirir. Yerel pay, kaldırma
        // sırasında da veriyi canlı tutar.
        unsafe { Rc::increment_strong_count(data) };
        let hook = unsafe { Rc::from_raw(data) };
        if msg == WM_NCDESTROY {
            if !unsafe { detach(hwnd, &hook, data) } {
                // Alt sınıf kayıtları HWND ile birlikte yok edilir. Sonraki
                // alt sınıflar bu iletiyi işlerken yerel Rc hâlâ canlı kalsın.
                hook.attached.set(false);
                let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                unsafe { drop(Rc::from_raw(data)) };
                let _ =
                    std::panic::catch_unwind(|| warn("görev çubuğu pencere kancası kaldırılamadı"));
                return Some(result);
            }
        } else if msg == hook.taskbar_created {
            post_taskbar_refresh(true);
        } else if matches!(
            msg,
            WM_ACTIVATE | WM_DWMCOMPOSITIONCHANGED | WM_DWMNCRENDERINGCHANGED
        ) {
            post_taskbar_reassert();
        } else if matches!(msg, WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE) {
            post_taskbar_refresh(false);
        } else if msg == WM_COMMAND && ((wparam.0 >> 16) & 0xffff) as u32 == THBN_CLICKED {
            let action = match (wparam.0 & 0xffff) as u32 {
                PREVIOUS => Action::Previous,
                TOGGLE => Action::Toggle,
                NEXT => Action::Next,
                _ => return None,
            };
            post_action(action);
            return Some(LRESULT(0));
        }
        None
    });
    if let Ok(Some(result)) = result {
        return result;
    }
    if result.is_err() {
        let _ = std::panic::catch_unwind(|| warn("görev çubuğu iletisi işlenemedi"));
    }
    // SAFETY: pencerenin işlenmeyen iletileri comctl32'nin sonraki yordamına iletilir.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn button(id: u32, tip: &str, icon: &Icon, enabled: bool) -> THUMBBUTTON {
    let mut tip_buffer = [0; 260];
    for (dst, unit) in tip_buffer.iter_mut().take(259).zip(tip.encode_utf16()) {
        *dst = unit;
    }
    THUMBBUTTON {
        dwMask: THB_FLAGS | THB_ICON | THB_TOOLTIP,
        iId: id,
        iBitmap: 0,
        hIcon: icon.0,
        szTip: tip_buffer,
        dwFlags: if enabled { THBF_ENABLED } else { THBF_DISABLED },
    }
}

fn taskbar_icon_color() -> u8 {
    let mut light = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: kayıt defteri yolu sabit; değer, boyutu bildirilen yerel DWORD'a yazılır.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut light as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if result.is_ok() && light != 0 {
        32
    } else {
        245
    }
}

#[derive(Clone, Copy)]
enum Glyph {
    Previous,
    Play,
    Pause,
    Next,
}

impl Glyph {
    fn contains(self, x: usize, y: usize) -> bool {
        let slope = y.abs_diff(7).min(y.abs_diff(8));
        match self {
            Self::Play => (3..=12).contains(&x) && x + 2 * slope <= 12,
            Self::Pause => (3..=12).contains(&y) && ((4..=6).contains(&x) || (9..=11).contains(&x)),
            Self::Next => {
                (3..=12).contains(&y)
                    && ((2..=10).contains(&x) && x + 2 * slope <= 10 || (11..=12).contains(&x))
            }
            Self::Previous => Self::Next.contains(15 - x, y),
        }
    }
}

struct Icon(HICON);

impl Icon {
    fn new(glyph: Glyph, color: u8) -> Result<Self> {
        const SIDE: usize = 16;
        const HEADER: usize = 40;
        const PIXELS: usize = SIDE * SIDE * 4;
        const MASK_ROW: usize = 4;
        let mut bitmap = [0u8; HEADER + PIXELS + SIDE * MASK_ROW];
        bitmap[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
        bitmap[4..8].copy_from_slice(&(SIDE as i32).to_le_bytes());
        bitmap[8..12].copy_from_slice(&((2 * SIDE) as i32).to_le_bytes());
        bitmap[12..14].copy_from_slice(&1u16.to_le_bytes());
        bitmap[14..16].copy_from_slice(&32u16.to_le_bytes());
        bitmap[HEADER + PIXELS..].fill(0xff);
        for y in 0..SIDE {
            for x in 0..SIDE {
                if glyph.contains(x, y) {
                    let row = SIDE - 1 - y;
                    let offset = HEADER + (row * SIDE + x) * 4;
                    bitmap[offset..offset + 4].copy_from_slice(&[color, color, color, 255]);
                    bitmap[HEADER + PIXELS + row * MASK_ROW + x / 8] &= !(0x80 >> (x % 8));
                }
            }
        }
        // SAFETY: tampon, alt satırdan başlayan 32 bit BGRA DIB ve 1 bit AND maskesi içerir.
        unsafe {
            CreateIconFromResourceEx(&bitmap, true, 0x0003_0000, 16, 16, IMAGE_FLAGS(0)).map(Self)
        }
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: bu sarmalayıcı kendi paylaşımsız HICON değerinin tek sahibidir.
        if let Err(e) = unsafe { DestroyIcon(self.0) } {
            warn(format!("görev çubuğu simgesi serbest bırakılamadı: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_shows_pause_while_playing_and_play_otherwise() {
        assert_eq!(toggle_face(Buttons::Pause), (ToggleFace::Pause, "Duraklat"));
        assert_eq!(toggle_face(Buttons::Play), (ToggleFace::Play, "Oynat"));
        assert_eq!(toggle_face(Buttons::Disabled), (ToggleFace::Play, "Oynat"));
    }

    #[test]
    fn button_mask_carries_icon_tooltip_and_flags_with_stable_ids() {
        let icon = Icon(HICON::default());
        let on = button(TOGGLE, "Duraklat", &icon, true);
        assert_eq!(on.dwMask, THB_FLAGS | THB_ICON | THB_TOOLTIP);
        assert_eq!(on.iId, TOGGLE);
        assert_eq!(on.dwFlags, THBF_ENABLED);
        assert_eq!(String::from_utf16_lossy(&on.szTip[..8]), "Duraklat");
        assert_eq!(on.szTip[8], 0);
        let off = button(NEXT, "Sonraki", &icon, false);
        assert_eq!(off.dwFlags, THBF_DISABLED);
        std::mem::forget(icon);
    }

    #[derive(Default)]
    struct Fake {
        calls: std::cell::RefCell<Vec<&'static str>>,
        fail_add: Cell<bool>,
        fail_update: Cell<bool>,
    }

    impl Thumbs for Fake {
        fn add(&self, _: &[THUMBBUTTON]) -> Result<()> {
            self.calls.borrow_mut().push("add");
            if self.fail_add.get() {
                Err(Error::from(E_FAIL))
            } else {
                Ok(())
            }
        }

        fn update(&self, _: &[THUMBBUTTON]) -> Result<()> {
            self.calls.borrow_mut().push("update");
            if self.fail_update.get() {
                Err(Error::from(E_FAIL))
            } else {
                Ok(())
            }
        }
    }

    fn put(sync: &mut Sync, fake: &Fake, state: Buttons, now: Instant) -> Result<()> {
        let buttons: [THUMBBUTTON; 3] = std::array::from_fn(|_| THUMBBUTTON::default());
        sync.commit(fake, &buttons, (state, 245), now)
    }

    #[test]
    fn first_write_adds_then_updates_and_skips_identical_state() {
        let (mut sync, fake, now) = (Sync::default(), Fake::default(), Instant::now());
        put(&mut sync, &fake, Buttons::Pause, now).unwrap();
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        assert_eq!(*fake.calls.borrow(), ["add", "update"]);
        assert!(sync.up_to_date(Buttons::Play, 245));
        assert!(!sync.up_to_date(Buttons::Pause, 245));
        assert!(!sync.up_to_date(Buttons::Play, 32));
        sync.stale = true;
        assert!(!sync.up_to_date(Buttons::Play, 245));
    }

    #[test]
    fn add_rejected_for_existing_buttons_falls_back_to_update() {
        let (mut sync, fake) = (Sync::default(), Fake::default());
        fake.fail_add.set(true);
        put(&mut sync, &fake, Buttons::Play, Instant::now()).unwrap();
        assert_eq!(*fake.calls.borrow(), ["add", "update"]);
        assert!(sync.added);
    }

    #[test]
    fn failed_update_keeps_registration_and_stays_pending() {
        let (mut sync, fake, now) = (Sync::default(), Fake::default(), Instant::now());
        put(&mut sync, &fake, Buttons::Pause, now).unwrap();
        fake.fail_update.set(true);
        assert!(put(&mut sync, &fake, Buttons::Play, now).is_err());
        // Kayıt korunur (yeniden Add yok), durum bekleyen ve eski yayım silinmez.
        assert!(sync.added);
        assert!(!sync.up_to_date(Buttons::Play, 245));
        fake.fail_update.set(false);
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        assert_eq!(*fake.calls.borrow(), ["add", "update", "update"]);
        assert!(sync.up_to_date(Buttons::Play, 245));
    }

    #[test]
    fn playing_paused_playing_republishes_the_latest_state() {
        let (mut sync, fake, now) = (Sync::default(), Fake::default(), Instant::now());
        put(&mut sync, &fake, Buttons::Pause, now).unwrap();
        fake.fail_update.set(true);
        assert!(put(&mut sync, &fake, Buttons::Play, now).is_err());
        fake.fail_update.set(false);
        // Eski (Pause) durumu değil, çağıranın verdiği güncel durum yazılır ve önbelleğe girer.
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        assert_eq!(sync.last, Some((Buttons::Play, 245)));
    }

    #[test]
    fn failure_backs_off_and_warns_once_until_success() {
        let (mut sync, fake, now) = (Sync::default(), Fake::default(), Instant::now());
        fake.fail_add.set(true);
        fake.fail_update.set(true);
        assert!(put(&mut sync, &fake, Buttons::Play, now).is_err());
        assert!(sync.backing_off(now));
        assert!(sync.backing_off(now + REASSERT_BACKOFF - Duration::from_millis(1)));
        assert!(!sync.backing_off(now + REASSERT_BACKOFF));
        assert!(sync.first_failure());
        assert!(!sync.first_failure());
        fake.fail_add.set(false);
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        assert!(!sync.backing_off(now));
        assert!(sync.first_failure());
    }

    #[test]
    fn explorer_restart_resets_registration_and_adds_again() {
        let (mut sync, fake, now) = (Sync::default(), Fake::default(), Instant::now());
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        sync.reset();
        assert!(!sync.up_to_date(Buttons::Play, 245));
        put(&mut sync, &fake, Buttons::Play, now).unwrap();
        assert_eq!(*fake.calls.borrow(), ["add", "add"]);
    }
}
