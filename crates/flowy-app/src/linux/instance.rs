use flowy_app::launch::{Launch, parse_args};
use flowy_integrations::deep_link::DeepLink;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LIMIT: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(2);

enum Request {
    Raise,
    Link(DeepLink),
    File(PathBuf),
}

fn request(raw: &str) -> Option<Request> {
    if raw.is_empty() {
        return Some(Request::Raise);
    }
    if let Launch::Run(Some(link)) = parse_args([raw.into()]) {
        return Some(Request::Link(link));
    }
    let path = if raw.starts_with("file:") {
        let url = url::Url::parse(raw).ok()?;
        if url.has_host() || url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        PathBuf::from(raw)
    };
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return None;
    }
    Some(Request::File(path))
}

fn argument() -> io::Result<String> {
    let args = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string().map_err(|_| io::ErrorKind::InvalidInput))
        .collect::<Result<Vec<_>, _>>()?;
    if args.len() > 1
        && args.iter().any(|arg| {
            arg.trim_start()
                .get(..6)
                .is_some_and(|s| s.eq_ignore_ascii_case("flowy:"))
        })
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let raw = match args.as_slice() {
        [flag, arg] if flag == "--open" => arg,
        [arg] if !arg.starts_with('-') => arg,
        _ => return Ok(String::new()),
    };
    if raw.starts_with('-') || raw.len() > LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let text = if raw.starts_with("flowy:") || raw.starts_with("file:") {
        raw.clone()
    } else {
        std::path::absolute(raw)?
            .to_str()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_owned()
    };
    if request(&text).is_none() || text.len() > LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(text)
}

fn dispatch(item: Request) {
    crate::activate_window();
    match item {
        Request::Raise => {}
        Request::Link(link) => crate::open_deep_link(link),
        Request::File(path) => {
            if flowy_app::pages::import::open_file(&path) {
                return;
            }
            let weak = crate::sh_ui().map(|ui| slint::ComponentHandle::as_weak(&ui));
            let _ = std::thread::Builder::new()
                .name("flowy-open-file".into())
                .spawn(move || {
                    let track = flowy_core::external_track(&path);
                    if let Some(weak) = weak {
                        let _ = weak.upgrade_in_event_loop(move |ui| play_file(ui, track, 0));
                    }
                });
        }
    }
}

fn play_file(ui: flowy_app::AppWindow, track: Option<flowy_plugin_api::Track>, attempt: u32) {
    use slint::ComponentHandle;
    if let Some(track) = track {
        if ui.global::<flowy_app::AppState>().get_core_ready() {
            flowy_app::bridge::with_shell(|sh| {
                sh.send(flowy_core::AppCommand::PlayContext {
                    tracks: vec![track],
                    start: 0,
                    source: flowy_core::QueueSource::Search,
                })
            });
            return;
        }
        if attempt < 100 {
            slint::Timer::single_shot(Duration::from_millis(100), move || {
                play_file(ui, Some(track), attempt + 1)
            });
            return;
        }
    }
    flowy_app::bridge::with_shell(|sh| sh.show_toast(flowy_app::i18n::t("Dosya okunamadı.")));
}

fn receive(mut stream: UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut input = Vec::new();
    Read::by_ref(&mut stream)
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut input)?;
    if input.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let item = std::str::from_utf8(&input)
        .ok()
        .and_then(request)
        .ok_or(io::ErrorKind::InvalidData)?;
    slint::invoke_from_event_loop(move || dispatch(item)).map_err(io::Error::other)?;
    stream.write_all(b"1")
}

fn forward(path: &Path, raw: &str) -> io::Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(raw.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut ack = [0];
    stream.read_exact(&mut ack)?;
    if ack != [b'1'] {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

pub struct Instance {
    socket: PathBuf,
    _lock: File,
    initial: String,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        // SAFETY: getuid bağımsız değişken ve işaretçi almaz.
        let uid = unsafe { libc::getuid() };
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
        let meta = fs::symlink_metadata(&runtime)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let dir = runtime.join(if option_env!("FLOWY_DENEME").is_some() {
            "flowy-trial"
        } else {
            "flowy"
        });
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(dir.join("lock"))?;
        let socket = dir.join("instance.sock");
        let initial = argument()?;
        let restart = flowy_app::restart::parse_restart_pid(std::env::args()).is_some();
        let until = Instant::now() + Duration::from_secs(if restart { 15 } else { 5 });
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
            if !restart {
                match forward(&socket, &initial) {
                    Ok(()) => return Ok(None),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                        ) => {}
                    Err(e) => return Err(e),
                }
            }
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Eski soketi yalnız kilidin sahibi kaldırabilir.
        match fs::remove_file(&socket) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        std::thread::Builder::new()
            .name("flowy-instance".into())
            .spawn(move || {
                for client in listener.incoming() {
                    let Ok(stream) = client else { break };
                    let _ = receive(stream);
                }
            })?;
        Ok(Some(Self {
            socket,
            _lock: lock,
            initial,
        }))
    }

    pub fn open_initial(&self) {
        if !self.initial.is_empty()
            && let Some(item) = request(&self.initial)
        {
            dispatch(item);
        }
    }
}
