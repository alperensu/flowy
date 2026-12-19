//! `provider = "lan"` as an [`AudioProvider`]: resolves a mirrored track to the loopback
//! gateway address, which the audio layer plays like any HTTP range input.

use std::sync::Arc;

use async_trait::async_trait;
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, ProviderError, ProviderResult, Track,
};
use flowy_store::{LAN_PROVIDER, LAN_STREAM_HEADER, split_lan_track_id};

use crate::gateway::LanGateway;
use crate::receiver::LanReceiver;

pub struct LanAudio {
    receiver: Arc<LanReceiver>,
    gateway: Arc<LanGateway>,
}

impl LanAudio {
    pub fn new(receiver: Arc<LanReceiver>, gateway: Arc<LanGateway>) -> Self {
        Self { receiver, gateway }
    }
}

fn codec_of(container: &str) -> AudioCodec {
    match container {
        "mp3" => AudioCodec::Mp3,
        "flac" => AudioCodec::Flac,
        "opus" => AudioCodec::Opus,
        other => AudioCodec::Other(other.to_string()),
    }
}

#[async_trait]
impl AudioProvider for LanAudio {
    fn id(&self) -> &str {
        LAN_PROVIDER
    }

    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>> {
        let not_found = |m: &str| ProviderError::new(ErrorKind::NotFound, m.to_string());
        if track.provider != LAN_PROVIDER {
            return Err(not_found("Bu parça yerel ağ cihazından değil"));
        }
        let (host, tid) = split_lan_track_id(&track.id)
            .ok_or_else(|| not_found("Geçersiz yerel ağ parça kimliği"))?;
        let (host, tid) = (host.to_string(), tid.to_string());
        let receiver = self.receiver.clone();
        let url = self
            .gateway
            .url_for(&track.id)
            .ok_or_else(|| not_found("Geçersiz yerel ağ parça kimliği"))?;
        let info = tokio::task::spawn_blocking(move || {
            if let Some((_, row)) = receiver.offline_file(&host, &tid) {
                return Some((row.container, row.expected_len));
            }
            receiver
                .store()
                .lan_mirror_track(&host, &tid)
                .ok()
                .flatten()
                .map(|t| (t.container, t.size_bytes))
        })
        .await
        .map_err(|_| {
            ProviderError::new(ErrorKind::Internal, "Yerel ağ çözümü çöktü".to_string())
        })?;
        let (container, len) = info
            .ok_or_else(|| not_found("Parça artık cihazın yayınında yok (kitaplığı yenileyin)"))?;
        Ok(vec![AudioStream {
            url,
            codec: codec_of(&container),
            bitrate: 0,
            content_length: Some(len),
            expires_at: None,
            loudness_db: None,
            // Marks the stream as LAN so the player accepts any container.
            headers: {
                let mut h = vec![(LAN_STREAM_HEADER.to_string(), "1".to_string())];
                h.extend(self.gateway.stream_headers());
                h
            },
        }])
    }
}
