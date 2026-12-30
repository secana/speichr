//! The agent of speichr: a post-build hook queues every path a device builds, a daemon uploads
//! the queue to the server in the background.

pub mod agent;
pub mod backoff;
pub mod cli;
pub mod clock;
pub mod commands;
pub mod daemon;
pub mod gcroots;
pub mod hook;
pub mod nix;
pub mod queue;
pub mod server_client;
pub mod settings;
pub mod socket_client;
pub mod uploader;
pub mod wire;

#[cfg(feature = "test-support")]
pub use clock::ManualClock;
