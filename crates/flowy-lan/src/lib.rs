//! LAN device sync, independent of the platform: an HTTPS host that exposes the published
//! library to paired devices, and the receiver (pairing, read-only mirror, streaming gateway,
//! offline downloads). No UI; the app wires approvals, device lists and settings.

mod audio;
mod client;
mod gateway;
mod interfaces;
mod pairing;
mod receiver;
mod server;
mod stream;
mod tls;
mod token;
pub mod wire;

pub use audio::LanAudio;
pub use client::{Endpoint, LanClient, LanError};
pub use gateway::{GATEWAY_HEADER, LanGateway, upstream_readers};
pub use interfaces::{LanInterface, private_interfaces};
pub use pairing::{
    ApprovalRequest, Attempt, ChannelApprover, FixedApprover, PairApproval, PairApprover,
    PairingOffer,
};
pub use receiver::{
    DEFAULT_OFFLINE_QUOTA, LanReceiver, MAX_MIRROR_LIKES, MAX_OFFLINE_TRACK_BYTES, PairCancel,
    ReceiverConfig, RefreshReport, mirror_entries_to_tracks, mirror_entry_keys, ref_thumbnails,
};
pub use server::{HostConfig, LanHost};
pub use tls::{HostIdentity, ensure_private, fingerprint_of, write_private};
pub use token::{FileTokenStore, MemoryTokenStore, TokenStore};
pub use wire::{PairingString, is_private_lan_ipv4};
