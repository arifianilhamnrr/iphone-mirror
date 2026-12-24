// language: Rust, file: src/lib.rs, target: macOS 14+/15+ (Hackintosh / Mac)
pub mod fsutil;

pub mod airplay;
pub mod android;
pub mod audio;
pub mod codec;
pub mod input;
pub mod media;
pub mod notifications;
pub mod protocol;
pub mod transfer;
pub mod transport;
pub mod ui;
pub mod updater;

pub use protocol::display_client::DisplayClient;
pub use protocol::negotiator::MediaNegotiationOffer;
pub use transport::device_scanner::DeviceScanner;
