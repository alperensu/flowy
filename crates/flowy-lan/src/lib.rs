//! LAN device sync, independent of the platform: an HTTPS host that exposes the published
//! library to paired devices, and the receiver (pairing, read-only mirror, streaming gateway,
//! offline downloads). No UI; the app wires approvals, device lists and settings.

mod account;
mod audio;
mod client;
pub mod discovery;
mod gateway;
pub mod handoff;
mod hub;
mod interfaces;
mod pairing;
mod receiver;
pub mod remote;
mod server;
mod stream;
mod tls;
mod token;
pub mod wire;

pub use audio::LanAudio;
pub use client::{Endpoint, LanClient, LanError};
pub use gateway::{GATEWAY_HEADER, LanGateway, upstream_readers};
pub use interfaces::{LanInterface, broadcast_of, private_interfaces};
pub use pairing::{
    ApprovalRequest, Attempt, ChannelApprover, FixedApprover, PairApproval, PairApprover,
    PairDecision, PairingOffer,
};
pub use receiver::{
    DEFAULT_OFFLINE_QUOTA, FlushReport, HelloOutcome, LanReceiver, MAX_OFFLINE_TRACK_BYTES,
    PairCancel, ReceiverConfig, RefreshReport, SyncReport, mirror_entries_to_tracks,
    ref_thumbnails,
};
pub use remote::{CoreCheck, RemoteExec, RemoteHandler, execute_at_core};
pub use server::{
    DevicePresence, HandoffTicket, HostConfig, LanHost, LibraryEditHandler, Listener,
    PresenceCallback, SendError,
};
pub use tls::{HostIdentity, ensure_private, fingerprint_of, write_private};
pub use token::{FileTokenStore, MemoryTokenStore, TokenStore};
pub use wire::{PairingString, is_private_lan_ipv4};
