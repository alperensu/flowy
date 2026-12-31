# Flowy Linux x86_64

## Durum

Başlangıç noktası `6d33d945`. Hedef Ubuntu 22.04 üzerinde derlenen AppImage. Eski linux-1 günlüğü MCP istemci içe aktarmasında 101 ile bitiyor. Dalda 65f1cc03 bu yolu koşullu derliyor. Yeni Linux derlemesi ve masaüstü ile doğrulama bekleniyor.

## Platform envanteri

Kapsam masaüstünün kaynakları, bağımlı çalışma alanı sandıkları ve koşullu modüller. Aynı işlevin iki kolu tek satırda. Tamam kodda karşılığı var, gizli arayüzden çıkarıldı, kaldı ilk sürümde eksik. Koşullu sınama işlevleri en altta.

| Kaynak | İşlevler ve koşullu yollar | Linux etkisi | Durum |
|---|---|---|---|
| app/build | main | Windows kaynakları yerine paket simgesi | Kaldı |
| app/main | main, start_core, activate_window, wire_window_buttons, system | Örnek devri, dosya ve bağlantı, medya, pencere, tepsi | Kaldı |
| app/main | harden_dll_search, register_discord_launch, apply_discord_launch | DLL ve kayıt defteri Windows’a özgü. Discord üzerinden kapalı uygulamayı açma yok | Kaldı |
| app/system | single, startup, shell, media_controls, region, placement | Oturum başlangıcı, medya komutları, ülke seçimi, pencere konumu | Kaldı |
| app/system | game, taskbar, spotify, mod hotkeys | Oyun algılama, görev çubuğu düğmeleri, Spotify pano izleme, genel kısayollar | Kaldı |
| app/backend | creation_backdrop, mini_window | Çerçeve, saydamlık ve mini pencere düzeyi | Kaldı |
| app/titlebar | imp, schedule_install_styled, schedule_install, set_area, install, uninstall, toggle_maximize | Özel Windows başlık çubuğu | Kaldı |
| app/window | win32_hwnd, show_main, hide_caption_brand, apply_backdrop, apply_backdrop_live | Pencereyi öne alma, Mica ve Acrylic | Kaldı |
| app/window | open_folder_impl, open_folder, open_text_file | İndirmeler, raporlar | Kaldı |
| app/window | pick_file, pick_file_blocking, pick_folder, pick_folder_blocking, pick_exe, save_png_as | Yerel klasör, liste ve kart dosyası seçimi | Kaldı |
| app/transfer | pick | Profil ve ayar yedeği seçimi | Kaldı |
| app/mini_player | native, hwnd, areas, window_rect, apply_rect, window_ready, open, push_colors | Yerleşim, köşeler, odak ve üstte kalma | Kaldı |
| app/mini_player | drag_move, drag_end, show_menu | Sürükleme var, Shift ile serbest bırakma ve yerel menü yok | Kaldı |
| app/drag | primary_button_down | Pencere dışında bırakılan tuşu fiziksel sorguyla doğrulama yok | Kaldı |
| app/i18n | windows_ui_locales, decode_double_null_utf16 | Otomatik dil İngilizceye düşüyor | Kaldı |
| app/display_prefs, motion | local_day, windows_light_theme, system_animations | Takvim, sistem teması, azaltılmış hareket | Kaldı |
| app/pages/controller | today | Gün sınırı UTC | Kaldı |
| app/pages/account_library | launch_browser | xdg-open ile tarayıcı | Tamam |
| app/pages/share, card_sheet | copy_text, copy_dib | Metin, bağlantı ve kart panosu | Kaldı |
| app/web_login | available, code, run, run_child_if_requested, window, job, wait_for_go, url_allowed, is_landing, cookie_line, encode, decode, ChildArgs | WebView2 ve çocuk süreç yerine kodla giriş | Kaldı |
| app/mcp | winsec, write_config, spawn_server, check_acl_support, server::serve_pipe_ready | Windows borusu ve ACL gerektiren bağlantı | Kaldı |
| app/restart | spawn, NORMAL_PRIORITY_CLASS | Yeniden başlatma var, Windows öncelik bayrağı yok | Tamam |
| app/diag | HookCtx, install_panic_hook, persist_crash, is_local_path, os_build | Metin raporu ve işletim sistemi adı var | Tamam |
| app/diag | ui_window_responds, write_minidump, raise_thread_priority, module_base, capture_frames, exe_image, capture_stderr | Döküm, yerel yığın, pencere yanıtı ve stderr yakalama yok | Kaldı |
| app/perf_probe | cpu_ms | Geliştirici ölçümü için işlemci zamanı yok | Kaldı |
| audio/cache | reparse_tag, is_link, open_plain | Unix dosya ve bağlantı denetimi | Tamam |
| audio/local | read_at | Konumlu okuma | Tamam |
| audio/realtime | boost_current_thread, raise_producer_thread, lower_current_thread_priority, win | Windows ses iş parçacığı öncelikleri yok | Kaldı |
| core/disk, search_worker | imp, lower_priority | Windows disk ve arama öncelikleri yok | Kaldı |
| integrations/discord | Pipe, connect | Windows borusu dışında Discord bağlantısı | Kaldı |
| integrations/secrets, ytmusic/auth | classify, keyring | Secret Service var, geçici oturum eksik | Kaldı |
| lan/tls | ensure_private, create_private_new, owner_sddl, token_user, restrict_to_owner | Unix dosya izinleri | Tamam |
| local/access | is_link_like, comparable, final_path_of, identity_of, open_dir_no_follow, open_file | Unix kök ve dosya doğrulaması | Tamam |
| store/local_library, listening | comparable, tz | Dosya adı karşılaştırma ve tarih dilimi | Kaldı |
| mcp/lib, main | client, winpipe, kopru, main | Windows köprüsü kullanılamıyor | Kaldı |
| update/install, portable, verify | file_version, spawn_installer, spawn_helper, wait_for_pid, check_data_dir, registry_install_location, fetch_installer, open_shared | Windows kurucusu yerine sürüm duyurusu | Kaldı |

Windows’a özgü sınama yolları - launch::non_unicode_link_is_rejected, diag::dump_dir_must_be_local_and_stale_partials_are_pruned, restart::restart_child_does_not_inherit_below_normal_priority, mcp::enabling_rotates_the_key_and_disabling_removes_the_file ve pipe_round_trip_wrong_token_and_shutdown, realtime::producer_thread_gets_highest_priority_and_others_stay_normal, import::only_regular_files_are_opened, store::a_backup_that_cannot_be_deleted_is_retried, update::valid_signature_downloads_and_locks, locked_installer_can_still_be_launched, data_dir_must_be_under_local_app_data, reads_pe_file_version, failed_helper_launch_returns_the_installer, helper_runs_from_a_verified_locked_copy, helper_lock_coexists_with_app_lock, wait_for_pid_behaviour, helper_gets_app_local_runtime_dlls.
