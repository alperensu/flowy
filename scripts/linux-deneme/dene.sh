#!/usr/bin/env bash
# Sanal ekranda masaüstünü açar, Flowy'yi kullanır, her adımda görüntü ve kısa sonuç yazar.
export LIBGL_ALWAYS_SOFTWARE=1 LANG=C.UTF-8 XDG_SESSION_TYPE=x11
C=$PWD/cikti; F="$HOME/Uygulama lar/Flowy.AppImage"; n=0
kare() { n=$((n+1)); import -window root "$C/$(printf %02d $n)-$1.png"; }
sonuc() { echo "SONUC $1: $2"; }
pulseaudio --start --exit-idle-time=-1; pactl load-module module-null-sink >/dev/null
eval "$(printf 'deneme' | gnome-keyring-daemon --unlock --components=secrets)" 2>/dev/null
if [ "$MASA" = kde ]; then
  export XDG_CURRENT_DESKTOP=KDE KDE_FULL_SESSION=true KDE_SESSION_VERSION=5
  kded5 & sleep 2; kwin_x11 --replace & sleep 4; plasmashell & 
else
  export XDG_CURRENT_DESKTOP=ubuntu:GNOME XDG_SESSION_DESKTOP=gnome GNOME_SHELL_SESSION_MODE=ubuntu
  gsettings set org.gnome.shell enabled-extensions "['ubuntu-appindicators@ubuntu.com','appindicatorsupport@rgcjonas.gmail.com']"
  gsettings set org.gnome.shell welcome-dialog-last-shown-version 99
  gnome-shell --x11 --replace &
fi
sleep 25; [ "$MASA" = gnome ] && xdotool key Escape; sleep 2; kare masaustu
"$F" > "$C/flowy.txt" 2>&1 & P=$!
for i in $(seq 40); do W=$(xdotool search --onlyvisible --name Flowy 2>/dev/null | tail -1); [ -n "$W" ] && break; sleep 1; done
sonuc pencere "${W:-YOK} (${i}s)"; sleep 8; kare acilis
kill -0 $P 2>/dev/null && sonuc calisiyor evet || sonuc calisiyor HAYIR
xprop -id "$W" WM_CLASS _NET_WM_NAME _MOTIF_WM_HINTS _GTK_FRAME_EXTENTS 2>&1
xdotool getwindowgeometry "$W"
# Kurulum ekranını Enter ile değil, adım adım tıklayarak geç: görüntüler yol gösterir.
for a in 1 2 3 4 5 6; do xdotool windowactivate --sync "$W" key Return; sleep 2; kare kurulum-$a; done
xdotool mousemove --window "$W" 1145 758 click 1; sleep 6; kare ana
sonuc bosta-islemci "$(top -b -n 2 -d 6 -p $P | tail -1)"
busctl --user list 2>/dev/null | grep -iE "mpris|StatusNotifier|secrets|flowy"
gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListNames | tr ',' '\n' | grep -iE "mpris|StatusNotifier|secrets"
gdbus call --session --dest org.kde.StatusNotifierWatcher --object-path /StatusNotifierWatcher --method org.freedesktop.DBus.Properties.Get org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems && sonuc tepsi bak
# Yerel dosya aç: ikinci süreç ilkine iletmeli.
ffmpeg -loglevel error -f lavfi -i "sine=frequency=440:duration=60" -metadata title="Deneme sesi" -metadata artist="Örnek" "$HOME/deneme sesi.mp3"
timeout 20 "$F" "$HOME/deneme sesi.mp3"; sonuc ikinci-surec-cikis $?
sleep 5; kare dosya
playerctl -l; playerctl metadata; playerctl status; playerctl position
playerctl pause; sleep 1; sonuc calarken-islemci "$(top -b -n 2 -d 6 -p $P | tail -1)"; sonuc duraklat "$(playerctl status)"; playerctl position 30; sleep 1; sonuc konum "$(playerctl position)"; playerctl play; sleep 2; sonuc cal "$(playerctl status) $(playerctl position)"
xdotool windowactivate --sync "$W" key ctrl+f; sleep 2; xdotool type "tarkan"; sleep 6; kare arama
xdotool windowsize "$W" 700 700; sleep 2; kare dar; xdotool windowsize "$W" 1280 800; sleep 1
xdotool windowquit "$W"; sleep 4; kare kapat
kill -0 $P 2>/dev/null && sonuc kapaninca "tepside çalışıyor" || sonuc kapaninca cikti
timeout 20 "$F"; sonuc ikinci-acilis $?; sleep 4; kare yeniden
sonuc geri-geldi "$(xdotool search --onlyvisible --name Flowy | wc -l) pencere"
ls -la "$HOME/.local/share/flowy" "$HOME/.config/autostart" 2>/dev/null; stat -c '%a %n' "$HOME/.local/share/flowy"
ps -o pid,rss,pcpu,cmd -C flowy-app; ps aux | grep -i flowy | grep -v grep | head -5
echo "--- flowy çıktısı"; tail -40 "$C/flowy.txt"; pkill -f Flowy.AppImage; sleep 1; exit 0
