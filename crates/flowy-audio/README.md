# flowy-audio

Flowy ses motoru: HTTP Range ile akış okuma, AAC (m4a) çözme, çapraz geçiş karıştırıcı ve cpal çıkışı.

## Test dosyası

`tests/fixtures/tone_44k.m4a` ffmpeg ile üretildi (5 sn, 440 Hz sinüs, AAC-LC 128k, 44,1 kHz stereo):

```
ffmpeg -f lavfi -i "sine=frequency=440:duration=5:sample_rate=44100" \
  -af "volume=4,aformat=channel_layouts=stereo" \
  -c:a aac -profile:a aac_low -b:a 128k -ar 44100 -ac 2 -movflags +faststart \
  tests/fixtures/tone_44k.m4a
```

## Testler

- `cargo test -p flowy-audio`: aygıt gerektirmez (yerel `tiny_http` sunucusu).
- `cargo test -p flowy-audio --test engine -- --ignored --nocapture`: gerçek ses aygıtı gerekir, ses düzeyi 0,2.

## Ek test dosyaları

- `tone_long_40s.m4a`: 40 sn, AAC 256k (1 MiB üstü; bellek sınırı ve ağ takılması testleri).
- `tone_44k_dash.m4a`: parçalı (DASH benzeri) MP4, `sidx` ile:
  `ffmpeg ... -f mp4 -movflags +frag_keyframe+empty_moov+default_base_moof+global_sidx -frag_duration 1000000`
