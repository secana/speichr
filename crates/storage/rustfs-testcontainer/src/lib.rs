use std::borrow::Cow;

use testcontainers::core::wait::HttpWaitStrategy;
use testcontainers::core::{ContainerPort, ImageSelection, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, Image, TestcontainersError};

const NAME: &str = "rustfs/rustfs";
// Pinned by tag and by digest: the tag alone could be moved.
const TAG: &str = "1.0.0-alpha.85-glibc";
const DIGEST: &str = "sha256:98fd93657797715ed1332352241e6294f4ce03d7a941fe02b66669e34858cc2a";
const PORT: ContainerPort = ContainerPort::Tcp(9000);

const ACCESS_KEY: &str = "rustfsadmin";
const SECRET_KEY: &str = "rustfsadmin";
const BUCKET: &str = "speichr-test";

/// The image: rustfs serving `/data`, where the directory `BUCKET` is the bucket.
#[derive(Debug, Clone, Copy)]
struct RustFs;

impl Image for RustFs {
    fn name(&self) -> &str {
        NAME
    }

    fn image_selection(&self) -> ImageSelection {
        ImageSelection::TagAndDigest {
            tag: TAG.to_owned(),
            digest: DIGEST.to_owned(),
        }
    }

    fn ready_conditions(&self) -> Vec<WaitFor> {
        // An unauthenticated request gets 403: the server is up.
        vec![WaitFor::http(
            HttpWaitStrategy::new("/")
                .with_port(PORT)
                .with_expected_status_code(403_u16),
        )]
    }

    fn entrypoint(&self) -> Option<&str> {
        Some("sh")
    }

    fn cmd(&self) -> impl IntoIterator<Item = impl Into<Cow<'_, str>>> {
        [
            "-c".to_owned(),
            format!(
                "mkdir -p /data/{BUCKET} && exec /usr/bin/rustfs --access-key {ACCESS_KEY} --secret-key {SECRET_KEY} /data"
            ),
        ]
    }

    fn expose_ports(&self) -> &[ContainerPort] {
        &[PORT]
    }
}

/// A running rustfs with an empty bucket. The container stops when this is dropped.
pub struct RustFsContainer {
    _container: ContainerAsync<RustFs>,
    endpoint: String,
}

impl RustFsContainer {
    pub async fn start() -> Result<Self, TestcontainersError> {
        let container = RustFs.start().await?;
        let host = container.get_host().await?;
        let port = container.get_host_port_ipv4(PORT).await?;
        Ok(Self {
            endpoint: format!("http://{host}:{port}"),
            _container: container,
        })
    }

    /// The `speichr` settings of the section `[s3]` that point at this server, as TOML lines.
    pub fn s3_toml(&self) -> String {
        format!(
            "enabled = true\nendpoint = {:?}\nregion = \"us-east-1\"\nbucket = {:?}\naccess_key = {:?}\nsecret_key = {:?}\nallow_http = true\n",
            self.endpoint, BUCKET, ACCESS_KEY, SECRET_KEY
        )
    }
}
