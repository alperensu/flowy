//! Komut satırından gelen `flowy://` bağlantısının ayrıştırılması.
//!
//! Protokol çağrısı (`Flowy.exe "flowy://sarki/ID"`) başka bir komut satırı işlemiyle
//! karıştırılamaz. Bağlantı varsa yanına yalnızca izin listesindeki bayraklar gelebilir
//! (yeniden başlatma devri ve yazılım çizimi yedeği) yalnız bağlantısız açılışta geçerlidir; bağlantıyla
//! birlikte gelen her ek argüman reddedilir. Böylece bir bağlantıya enjekte edilen `--apply-update`
//! ya da `--yeniden-baslat` gibi bayraklar işlem görmez.

use std::ffi::OsString;

use flowy_integrations::deep_link::DeepLink;

/// Bağlantı aramasında kullanılan ön ek (büyük/küçük harf ayırt etmez).
const SCHEME: &str = "flowy:";

/// Başlatma sonucu.
#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    /// Bağlantı yok ya da geçerli tek bir bağlantı var; normal açılışa devam edilir.
    Run(Option<DeepLink>),
    /// Bağlantı var ama komut satırı beklenmeyen bir şey içeriyor: süreç hiçbir şey yapmadan çıkar.
    Reject,
}

fn is_link(arg: &OsString) -> bool {
    // Baştaki boşluk bağlantıyı gizleyemesin: bağlantı sayılır, sonra `parse` katı davranıp reddeder.
    let arg = arg.to_string_lossy();
    arg.trim_start()
        .get(..SCHEME.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(SCHEME))
}

/// `args`: program adı olmadan komut satırı.
pub fn parse_args<I>(args: I) -> Launch
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    match args.iter().filter(|a| is_link(a)).count() {
        0 => return Launch::Run(None),
        1 => {}
        _ => return Launch::Reject,
    }
    // Bağlantı varsa komut satırında başka hiçbir argüman olamaz (bayrak enjeksiyonu kapalı).
    // Yeniden başlatma bağlantıyı taşımaz (restart::relaunch_args), bu yüzden bayrak gerekmez.
    if args.len() != 1 {
        return Launch::Reject;
    }
    match args[0].to_str().and_then(DeepLink::parse) {
        Some(parsed) => Launch::Run(Some(parsed)),
        None => Launch::Reject,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::RESUME_FLAG;
    use flowy_integrations::deep_link::Kind;

    const SONG: &str = "flowy://sarki/dQw4w9WgXcQ";

    fn parse(args: &[&str]) -> Launch {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn no_link_means_normal_start_whatever_the_other_flags_are() {
        assert_eq!(parse(&[]), Launch::Run(None));
        assert_eq!(
            parse(&["--apply-update", "x", "--wait-pid", "1"]),
            Launch::Run(None)
        );
        assert_eq!(parse(&["--yeniden-baslat", "42"]), Launch::Run(None));
    }

    #[test]
    fn a_lone_valid_link_opens() {
        let Launch::Run(Some(link)) = parse(&[SONG]) else {
            panic!("bağlantı bekleniyordu");
        };
        assert_eq!(link.kind, Kind::Song);
        assert_eq!(link.id, "dQw4w9WgXcQ");
        // Şema harf büyüklüğüne duyarsız aranır ama ayrıştırma sıkıdır.
        assert_eq!(parse(&["FLOWY://sarki/dQw4w9WgXcQ"]), Launch::Reject);
    }

    #[test]
    fn leading_whitespace_link_is_not_silently_ignored() {
        // Boşlukla başlayan bağlantı "bağlantı yok" sayılıp normal açılışa düşmez.
        assert_eq!(parse(&[" flowy://sarki/dQw4w9WgXcQ"]), Launch::Reject);
    }

    #[test]
    fn a_link_allows_no_other_argument_even_restart_or_fallback_flags() {
        // Yeniden başlatma bağlantıyı taşımaz (relaunch_args), bu yüzden bağlantı + bayrak reddedilir.
        assert_eq!(parse(&[SONG, "--yeniden-baslat", "4242"]), Launch::Reject);
        assert_eq!(parse(&["--yeniden-baslat", "4242", SONG]), Launch::Reject);
        assert_eq!(
            parse(&[SONG, "--yeniden-baslat", "7", "--devam-et"]),
            Launch::Reject
        );
        assert_eq!(parse(&["--software-fallback", SONG]), Launch::Reject);
        assert_eq!(parse(&[SONG, "--software-fallback"]), Launch::Reject);
        assert_eq!(parse(&[SONG, "--devam-et"]), Launch::Reject);
        // Bağlantısız yeniden başlatma ve yazılım yedeği hâlâ çalışır.
        assert_eq!(
            parse(&["--software-fallback", "--yeniden-baslat", "9"]),
            Launch::Run(None)
        );
    }

    #[test]
    fn injection_attempts_are_rejected() {
        for args in [
            &[SONG, "--apply-update", "C:\\x.exe"][..],
            &[SONG, "--apply-update"],
            &["--apply-update", "C:\\x.exe", SONG],
            &[SONG, "--demo-play", "x"],
            &[SONG, "--probe-home"],
            &[SONG, crate::web_login::FLAG],
            &[SONG, "--wait-pid", "1"],
            &[SONG, "baska-bir-arguman"],
            &[SONG, SONG],
            &[SONG, "flowy://sanatci/UCabcdefghijklmnopqrstuv"],
            // Tırnak/boşluk içeren tek bir argüman bayrak sayılmaz, bağlantı da geçersizdir.
            &["flowy://sarki/dQw4w9WgXcQ\" --apply-update"],
            &["flowy://sarki/dQw4w9WgXcQ --apply-update"],
            &["flowy://sarki/dQw4w9WgXcQ?x=1"],
            &["flowy://sarki/kisa"],
            &["flowy:"],
            &["flowy://"],
            &["flowy://bilinmeyen/dQw4w9WgXcQ"],
            // Bayrak değerleri doğrulanır.
            &[SONG, "--yeniden-baslat"],
            &[SONG, "--yeniden-baslat", "abc"],
            &[SONG, "--yeniden-baslat", "--apply-update"],
            &[SONG, "--yeniden-baslat", "-1"],
            &[SONG, "--software-fallback"],
            &[SONG, RESUME_FLAG],
        ] {
            assert_eq!(parse(args), Launch::Reject, "{args:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_link_is_rejected() {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = "flowy://sarki/".encode_utf16().collect();
        wide.push(0xD800);
        assert_eq!(parse_args([OsString::from_wide(&wide)]), Launch::Reject);
    }
}
