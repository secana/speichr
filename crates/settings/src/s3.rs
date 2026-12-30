use provcfg::{ClapArgs, Configurable, Secret};
use serde::{Deserialize, Serialize};

use crate::types::Seconds;

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq, Clone, Configurable, ClapArgs)]
#[serde(default)]
#[configurable(clap_prefix = "s3")]
pub struct S3 {
    #[arg(help = "Store the NARs in an S3 bucket instead of the data directory")]
    pub enabled: bool,

    #[arg(help = "URL of the S3 endpoint; unset means the endpoint of the region")]
    pub endpoint: Option<String>,

    #[arg(help = "Region of the bucket")]
    pub region: Option<String>,

    #[arg(help = "Name of the bucket")]
    pub bucket: String,

    #[arg(help = "Access key ID")]
    pub access_key: Option<String>,

    // Secrets have no flag: a command line is visible to other users
    #[configurable(secret)]
    #[arg(skip)]
    pub secret_key: Option<Secret>,

    #[arg(help = "Allow an endpoint without TLS")]
    pub allow_http: bool,

    #[arg(
        help = "Use UNSIGNED-PAYLOAD for S3 requests, skipping per-request SHA-256 hashing; safe with TLS or a trusted network"
    )]
    pub unsigned_payload: bool,

    #[arg(help = "Timeout to connect to the endpoint, in seconds")]
    pub connect_timeout_seconds: Seconds,

    // The limit of one wait on the endpoint, not of a whole transfer: from the start of a
    // request, the response and each later chunk of it must arrive within this time. Sending one part of
    // an upload (8 MiB, up to four at a time) must therefore finish within it, and a reader that
    // pauses longer than this ends a download. The default needs about 1 Mbit/s of upload
    // bandwidth; raise it for slower links.
    #[arg(
        help = "Longest wait for the S3 endpoint to answer or to send the next data, in seconds; includes sending one 8 MiB part"
    )]
    pub read_timeout_seconds: Seconds,
}

impl Default for S3 {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            region: None,
            bucket: "speichr".to_string(),
            access_key: None,
            secret_key: None,
            allow_http: false,
            unsigned_payload: false,
            connect_timeout_seconds: Seconds(5),
            read_timeout_seconds: Seconds(300),
        }
    }
}
