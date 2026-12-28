//! Giriş penceresinin çocuk süreci: bir Win32 penceresi ve içinde WebView2.
//!
//! Sayfaya betik eklenmez, ileti köprüsü açılmaz, içerik okunmaz; yalnız gidilen adres
//! denetlenir ve sonda `music.youtube.com`'a gidecek çerezler tarayıcının çerez yöneticisinden
//! alınır.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DownloadStartingEventHandler,
    GetCookiesCompletedHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    take_pwstr,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DPICHANGED, WM_MOVE,
    WM_SETFOCUS, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, Interface, PCWSTR, PWSTR, w};

use super::{
    Cookies, Failure, Outcome, cookie_line, encode, is_landing, remove_profile, url_allowed,
    wait_for_go,
};

/// Google'ın YouTube için giriş sayfası; bitince YouTube Music'e döner.
const START: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F";
const LANDING: &str = "https://music.youtube.com/";
/// Yalnız oturum açıkken bulunan çerez.
const SESSION_COOKIE: &str = "SAPISID";

/// Google, cihaza bağlı oturum (Device Bound Session Credentials) sunan tarayıcıda girişi o
/// tarayıcının anahtarına bağlar; anahtar bu geçici profille birlikte silindiği için alınan
/// oturum birkaç saatte düşerdi. Bu iki özellik yalnız bu geçici pencerede kapatılır; Google
/// o zaman özelliği bulunmayan tarayıcılardaki gibi oturum açar. Bedeli: saklanan oturum
/// donanıma bağlı değildir, onu yalnız Windows Kimlik Bilgisi Yöneticisi korur.
const BROWSER_ARGUMENTS: &str =
    "--disable-features=DeviceBoundSessions,EnableBoundSessionCredentials";

/// 96 DPI'da pencere boyutu.
const SIZE: (i32, i32) = (520, 760);

thread_local! {
    /// Pencere yordamının kullandığı denetleyici.
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
}

/// Olay işleyicilerinin ortak sonucu; ilk yazılan kalır.
type Slot = Rc<RefCell<Option<Outcome>>>;

fn finish(slot: &Slot, outcome: Outcome) {
    let mut slot = slot.borrow_mut();
    if slot.is_none() {
        *slot = Some(outcome);
        // SAFETY: yalnız bu iş parçacığının ileti kuyruğuna çıkış iletisi koyar.
        unsafe { PostQuitMessage(0) };
    }
}

/// Çocuk sürecin tamamı: pencereyi çalıştırır, sonucu boruya yazar, profili siler.
pub(super) fn child_main(profile: &Path, language: &str) {
    detach_pipes();
    // Ana süreç bu süreci işe bağlamadan hiçbir tarayıcı süreci açılmaz.
    if !wait_for_go(&mut std::io::stdin()) {
        remove_profile(profile, 1, || {});
        return;
    }
    let (outcome, hwnd) = match open(profile, language) {
        Ok(done) => done,
        Err(why) => (Outcome::Failed(why), None),
    };
    {
        // Ana süreç kapandıysa yazma başarısız olur; yapılacak bir şey yok.
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(encode(&outcome).as_bytes());
        let _ = out.flush();
    }
    drop(outcome);
    if let Some(hwnd) = hwnd {
        // SAFETY: pencere bu iş parçacığında açıldı ve hâlâ geçerli.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    if let Some(controller) = CONTROLLER.with(|c| c.borrow_mut().take()) {
        // SAFETY: denetleyici bu STA iş parçacığında oluşturuldu.
        unsafe {
            let _ = controller.Close();
        }
    }
    // Tarayıcı kapanana kadar dosyalar tutulabilir; bu arada iletiler işlenmeli. Süre biterse
    // ana süreç, o da kapandıysa sonraki açılış siler.
    remove_profile(profile, 20, || pump_for(Duration::from_millis(300)));
}

/// Standart uçlar tarayıcı süreçlerine miras kalmasın.
fn detach_pipes() {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
        // SAFETY: sürecin kendi standart tutamacının yalnız miras bayrağı değişir.
        unsafe {
            SetHandleInformation(GetStdHandle(id), HANDLE_FLAG_INHERIT, 0);
        }
    }
}

/// Verilen süre boyunca bekleyen iletileri işler.
fn pump_for(time: Duration) {
    let until = Instant::now() + time;
    let mut msg = MSG::default();
    while Instant::now() < until {
        // SAFETY: `msg` geçerli bir yerel değişkendir; iletiler bu iş parçacığına aittir.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn runtime_installed() -> bool {
    let mut version = PWSTR::null();
    // SAFETY: `version` geçerli bir çıkış işaretçisidir; dönen bellek `take_pwstr` ile bırakılır.
    let found =
        unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
    let version = take_pwstr(version);
    found.is_ok() && !version.is_empty()
}

/// Ana süreç boruyu kapatınca (vazgeçildi ya da kapandı) pencere de kapanır.
fn close_with_parent(hwnd: HWND) {
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        while matches!(std::io::stdin().read(&mut byte), Ok(n) if n > 0) {}
        // SAFETY: tutamaç yalnız ileti göndermek için kullanılır; pencere kapandıysa çağrı
        // hata döner.
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    });
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let controller = || CONTROLLER.with(|c| c.borrow().clone());
    // SAFETY: sistem bu yordamı pencerenin iş parçacığında, iletinin belgelenen parametreleriyle
    // çağırır (`WM_DPICHANGED`'de `lparam` geçerli bir RECT'tir).
    unsafe {
        match msg {
            WM_CLOSE => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(controller) = controller() {
                    fill(hwnd, &controller);
                }
                LRESULT(0)
            }
            WM_MOVE => {
                if let Some(controller) = controller() {
                    let _ = controller.NotifyParentWindowPositionChanged();
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                if let Some(controller) = controller() {
                    let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let to = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    to.left,
                    to.top,
                    to.right - to.left,
                    to.bottom - to.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Tarayıcıyı pencerenin içine yayar.
fn fill(hwnd: HWND, controller: &ICoreWebView2Controller) {
    let mut area = RECT::default();
    // SAFETY: `hwnd` bu iş parçacığının penceresi, `area` geçerli bir yerel değişkendir.
    unsafe {
        if GetClientRect(hwnd, &mut area).is_ok() {
            let _ = controller.SetBounds(area);
        }
    }
}

fn create_window() -> windows::core::Result<HWND> {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext,
    };
    const CLASS: PCWSTR = w!("FlowyWebGiris");
    // SAFETY: sınıf ve başlık durağan dizelerdir; pencere yordamı sürecin ömrü boyunca vardır.
    // DPI ayarı bildirimde zaten yapıldıysa çağrı zararsızca başarısız olur.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = GetDpiForSystem().max(96) as i32;
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        });
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("Flowy · YouTube Music"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SIZE.0 * dpi / 96,
            SIZE.1 * dpi / 96,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

/// Kullanıcı pencereyi kurulum sürerken kapattıysa `Cancelled`, yoksa kurulum hatası.
fn setup_error(error: webview2_com::Error) -> Outcome {
    match error {
        webview2_com::Error::TaskCanceled => Outcome::Cancelled,
        _ => Outcome::Failed(Failure::Window),
    }
}

/// Pencereyi açar ve sonuç gelene kadar çalıştırır.
fn open(profile: &Path, language: &str) -> Result<(Outcome, Option<HWND>), Failure> {
    // SAFETY: ana iş parçacığı COM'u ilk kez burada kurar; süreç sonuna kadar kalır.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(|_| Failure::Window)?;
    if !runtime_installed() {
        return Err(Failure::Runtime);
    }
    let hwnd = create_window().map_err(|_| Failure::Window)?;
    // SAFETY: pencere bu iş parçacığında açıldı.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    close_with_parent(hwnd);
    let outcome = match start(hwnd, profile, language) {
        Ok(slot) => {
            message_loop();
            slot.borrow_mut().take().unwrap_or(Outcome::Cancelled)
        }
        Err(e) => setup_error(e),
    };
    Ok((outcome, Some(hwnd)))
}

fn message_loop() {
    let mut msg = MSG::default();
    // SAFETY: `msg` geçerli bir yerel değişkendir. 0 çıkış, -1 hatadır; ikisinde de durulur.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn start(hwnd: HWND, profile: &Path, language: &str) -> webview2_com::Result<Slot> {
    let environment = create_environment(profile, language)?;
    let controller = create_controller(hwnd, &environment)?;
    fill(hwnd, &controller);
    CONTROLLER.with(|c| *c.borrow_mut() = Some(controller.clone()));
    let slot = Slot::default();
    // SAFETY: bütün COM çağrıları nesnelerin oluşturulduğu STA iş parçacığındadır.
    unsafe {
        controller.SetIsVisible(true)?;
        let webview = controller.CoreWebView2()?;
        restrict(&webview)?;
        watch(&webview, &slot)?;
        let start = CoTaskMemPWSTR::from(START);
        webview.Navigate(*start.as_ref().as_pcwstr())?;
        let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
    Ok(slot)
}

fn missing<T>(value: Option<T>) -> webview2_com::Result<T> {
    value.ok_or(webview2_com::Error::SendError)
}

fn create_environment(
    profile: &Path,
    language: &str,
) -> webview2_com::Result<ICoreWebView2Environment> {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: nesne henüz paylaşılmadı; ayarlar tek iş parçacığında yazılır.
    unsafe {
        options.set_additional_browser_arguments(BROWSER_ARGUMENTS.to_string());
        options.set_language(language.to_string());
        // Çökme verisi Microsoft'a gönderilmez, geçici profilde kalır ve silinir.
        options.set_is_custom_crash_reporting_enabled(true);
        options.set_exclusive_user_data_folder_access(true);
        // Windows'taki iş/okul hesabı girişe karışmaz.
        options.set_allow_single_sign_on_using_os_primary_account(false);
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let folder = profile.to_string_lossy().into_owned();
    let result = Rc::new(RefCell::new(None));
    let sink = result.clone();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            let folder = CoTaskMemPWSTR::from(folder.as_str());
            // SAFETY: dizeler ve seçenekler çağrı boyunca yaşar.
            unsafe {
                CreateCoreWebView2EnvironmentWithOptions(
                    PCWSTR::null(),
                    *folder.as_ref().as_pcwstr(),
                    &options,
                    &handler,
                )
            }
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |status, environment| {
            status?;
            *sink.borrow_mut() = environment;
            Ok(())
        }),
    )?;
    let environment = result.borrow_mut().take();
    missing(environment)
}

fn create_controller(
    hwnd: HWND,
    environment: &ICoreWebView2Environment,
) -> webview2_com::Result<ICoreWebView2Controller> {
    // InPrivate: çerezler ve geçmiş geçici profile bile yazılmaz.
    let environment: ICoreWebView2Environment10 = environment.cast()?;
    // SAFETY: ortam bu STA iş parçacığında oluşturuldu.
    let options = unsafe {
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        options.SetIsInPrivateModeEnabled(true)?;
        options
    };
    let result = Rc::new(RefCell::new(None));
    let sink = result.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: pencere ve seçenekler çağrı boyunca geçerlidir.
            unsafe { environment.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &handler) }
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |status, controller| {
            status?;
            *sink.borrow_mut() = controller;
            Ok(())
        }),
    )?;
    let controller = result.borrow_mut().take();
    missing(controller)
}

/// Girişin gerektirmediği her şey kapalı: ileti köprüsü, konak nesneleri, geliştirici araçları,
/// bağlam menüsü, parola kaydı, otomatik doldurma.
unsafe fn restrict(webview: &ICoreWebView2) -> webview2_com::Result<()> {
    // SAFETY: çağıran, nesnenin kendi STA iş parçacığında olduğunu garanti eder.
    unsafe {
        let settings = webview.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        let settings: ICoreWebView2Settings4 = settings.cast()?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
    }
    Ok(())
}

/// Gezinme sınırlarını ve girişin bittiği anı izleyen olaylar.
unsafe fn watch(webview: &ICoreWebView2, slot: &Slot) -> webview2_com::Result<()> {
    let mut token = 0i64;
    // SAFETY: çağıran, nesnenin kendi STA iş parçacığında olduğunu garanti eder; işleyiciler
    // de aynı iş parçacığında çağrılır.
    unsafe {
        let result = slot.clone();
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                if url_allowed(&navigation_uri(&args), false) {
                    return Ok(());
                }
                args.SetCancel(true)?;
                let mut redirected = BOOL::default();
                let mut clicked = BOOL::default();
                args.IsRedirected(&mut redirected)?;
                args.IsUserInitiated(&mut clicked)?;
                // Sayfadaki bir bağlantıya tıklamak girişi bitirmez; yönlendirme ise girişin
                // burada süremeyeceği anlamına gelir (ör. kurumun kendi giriş sayfası).
                if redirected.as_bool() || !clicked.as_bool() {
                    finish(&result, Outcome::Failed(Failure::Blocked));
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                if !url_allowed(&navigation_uri(&args), true) {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        // Yeni pencere (yardım, gizlilik bağlantıları) açılmaz.
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| match args {
                Some(args) => args.SetHandled(true),
                None => Ok(()),
            })),
            &mut token,
        )?;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| match args {
                Some(args) => args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY),
                None => Ok(()),
            })),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| match args {
                Some(args) => {
                    args.SetHandled(true)?;
                    args.SetCancel(true)
                }
                None => Ok(()),
            })),
            &mut token,
        )?;
        // Başka uygulama açan şemalar (`mailto:` gibi).
        webview
            .cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| match args {
                    Some(args) => args.SetCancel(true),
                    None => Ok(()),
                })),
                &mut token,
            )?;
        let result = slot.clone();
        webview.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                {
                    finish(&result, Outcome::Failed(Failure::Window));
                }
                Ok(())
            })),
            &mut token,
        )?;
        let result = slot.clone();
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                let mut source = PWSTR::null();
                webview.Source(&mut source)?;
                if is_landing(&take_pwstr(source)) {
                    take_cookies(&webview, &result)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

fn navigation_uri(args: &ICoreWebView2NavigationStartingEventArgs) -> String {
    let mut uri = PWSTR::null();
    // SAFETY: `uri` geçerli bir çıkış işaretçisidir; bellek `take_pwstr` ile bırakılır.
    // Okunamazsa boş kalır ve izin verilmez.
    unsafe {
        let _ = args.Uri(&mut uri);
    }
    take_pwstr(uri)
}

/// YouTube Music'e gidecek çerezleri ister. Oturum açılmadan da buraya dönülebilir; oturum
/// çerezi yoksa pencere açık kalır.
fn take_cookies(webview: &ICoreWebView2, slot: &Slot) -> windows::core::Result<()> {
    let slot = slot.clone();
    let landing = CoTaskMemPWSTR::from(LANDING);
    // SAFETY: nesneler bu STA iş parçacığındadır; dize çağrı boyunca yaşar.
    unsafe {
        webview
            .cast::<ICoreWebView2_2>()?
            .CookieManager()?
            .GetCookies(
                *landing.as_ref().as_pcwstr(),
                &GetCookiesCompletedHandler::create(Box::new(move |status, list| {
                    status?;
                    let Some(list) = list else { return Ok(()) };
                    let mut count = 0;
                    list.Count(&mut count)?;
                    let mut lines = Vec::new();
                    let mut signed_in = false;
                    for i in 0..count {
                        let cookie = list.GetValueAtIndex(i)?;
                        let field = |read: &dyn Fn(*mut PWSTR) -> windows::core::Result<()>| {
                            let mut text = PWSTR::null();
                            read(&mut text).map(|()| take_pwstr(text))
                        };
                        let name = field(&|out| cookie.Name(out))?;
                        let domain = field(&|out| cookie.Domain(out))?;
                        // Değer yalnız saklanacak çerez için okunur.
                        if !flowy_ytmusic::auth::cookie_wanted(&domain, &name) {
                            continue;
                        }
                        let value = field(&|out| cookie.Value(out))?;
                        if let Some(line) = cookie_line(&domain, &name, &value) {
                            signed_in |= name == SESSION_COOKIE;
                            lines.push(line);
                        }
                    }
                    if signed_in {
                        finish(&slot, Outcome::Cookies(Cookies(lines.join("\n"))));
                    }
                    Ok(())
                })),
            )
    }
}
