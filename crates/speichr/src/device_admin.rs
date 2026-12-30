//! The `speichr device` commands. They call the admin API of the running server with an admin
//! token, so every change goes through the server.

use std::fmt::Write as _;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use speichr_api::admin::{self, CreateDevice, CreatedDevice, IssuedToken, TokenScope};
use speichr_api::ui::{self, Device, DeviceDetail, Devices, ErrorBody};
use speichr_db::DeviceName;
use speichr_settings::Settings;
use url::Url;

use crate::error::with_causes;
use crate::login::is_loopback;
use crate::{AdminToken, Error};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The admin API of one server with the admin token of the caller.
pub struct AdminClient {
    http: reqwest::Client,
    base: String,
    token: AdminToken,
}

impl AdminClient {
    /// Fails before any request when the token is missing or the URL cannot be used.
    pub fn from_settings(settings: &Settings) -> Result<Self, Error> {
        let secret = settings.admin.token.as_ref().ok_or(Error::SettingMissing {
            key: "admin.token",
            reason: "set SPEICHR_ADMIN__TOKEN or `token` in the section [admin]; create an admin token with `speichr user token create <user>`",
        })?;
        let token = AdminToken::parse(secret.expose()).map_err(|_| {
            Error::setting(
                "admin.token",
                "<hidden>",
                "an admin token is `speichr_admin_` followed by 43 characters (create one with `speichr user token create <user>`; a device token does not work)",
            )
        })?;
        let base = server_url(settings)?;
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(Error::AdminClient)?;
        Ok(Self {
            http,
            base: base.as_str().trim_end_matches('/').to_string(),
            token,
        })
    }

    /// Adds the device and returns its tokens as lines `read <secret>` and, with `write`,
    /// `write <secret>`.
    pub async fn add(&self, name: &DeviceName, write: bool) -> Result<String, Error> {
        let body = CreateDevice {
            name: name.to_string(),
            write,
        };
        let created: CreatedDevice = self
            .send(Method::POST, admin::DEVICES, Some(&body))
            .await
            .map_err(|error| match error {
                Error::AdminApi { status, .. } if status == StatusCode::CONFLICT.as_u16() => {
                    Error::DeviceExists {
                        name: name.to_string(),
                    }
                }
                other => other,
            })?;
        Ok(created
            .tokens
            .iter()
            .map(|token| {
                let scope = match token.scope {
                    TokenScope::Read => "read",
                    TokenScope::Write => "write",
                };
                format!("{scope} {}", token.secret)
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// The devices as aligned text, one line each, never with a token or its hash.
    pub async fn list(&self) -> Result<String, Error> {
        Ok(render_table(&self.devices().await?))
    }

    pub async fn revoke(&self, name: &DeviceName) -> Result<(), Error> {
        let device = self
            .active_device(name)
            .await?
            .ok_or_else(|| Error::NoActiveDevice {
                name: name.to_string(),
            })?;
        let path = path_of(admin::DEVICE_REVOKE, device.id);
        self.send_empty(Method::POST, &path).await
    }

    /// Replaces the write token of the active device and returns the new one. A device without
    /// an active write token is refused: a token is added in the web UI.
    pub async fn rotate(&self, name: &DeviceName) -> Result<String, Error> {
        let device = self
            .active_device(name)
            .await?
            .ok_or_else(|| Error::NoDeviceToRotate {
                name: name.to_string(),
            })?;
        let detail: DeviceDetail = self
            .send(Method::GET, &path_of(ui::DEVICE, device.id), None::<&()>)
            .await?;
        let write_tokens: Vec<_> = detail
            .tokens
            .iter()
            .filter(|token| token.scope == TokenScope::Write && token.revoked_at.is_none())
            .collect();
        let issued: IssuedToken = match write_tokens.as_slice() {
            [] => {
                return Err(Error::NoWriteTokenToRotate {
                    name: name.to_string(),
                });
            }
            [token] => {
                let path = path_of(admin::TOKEN_ROTATE, token.id);
                self.send(Method::POST, &path, None::<&()>).await?
            }
            several => {
                return Err(Error::SeveralWriteTokens {
                    name: name.to_string(),
                    count: several.len(),
                });
            }
        };
        Ok(issued.secret)
    }

    async fn devices(&self) -> Result<Vec<Device>, Error> {
        let mut list: Devices = self.send(Method::GET, ui::DEVICES, None::<&()>).await?;
        list.devices
            .sort_by(|a, b| (&a.name, a.created_at, a.id).cmp(&(&b.name, b.created_at, b.id)));
        Ok(list.devices)
    }

    async fn active_device(&self, name: &DeviceName) -> Result<Option<Device>, Error> {
        Ok(self
            .devices()
            .await?
            .into_iter()
            .find(|device| device.name == name.as_str() && device.revoked_at.is_none()))
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T, Error> {
        let url = format!("{}{path}", self.base);
        let response = self.request(method, &url, body).await?;
        response.json().await.map_err(|error| Error::AdminRequest {
            reason: format!("unreadable answer: {}", with_causes(&error)),
            url,
        })
    }

    async fn send_empty(&self, method: Method, path: &str) -> Result<(), Error> {
        let url = format!("{}{path}", self.base);
        self.request(method, &url, None::<&()>).await.map(drop)
    }

    async fn request(
        &self,
        method: Method,
        url: &str,
        body: Option<&impl Serialize>,
    ) -> Result<reqwest::Response, Error> {
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.token.expose());
        if let Some(body) = body {
            request = request.json(body);
        }
        let unreachable = |error: reqwest::Error| Error::AdminRequest {
            url: url.to_string(),
            reason: with_causes(&error.without_url()),
        };
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.map_err(unreachable)?;
        let message = serde_json::from_str::<ErrorBody>(&text).map_or_else(
            |_| text.trim().chars().take(200).collect(),
            |body| body.error,
        );
        Err(Error::AdminApi {
            url: url.to_string(),
            status: status.as_u16(),
            message,
        })
    }
}

fn path_of(template: &str, id: impl std::fmt::Display) -> String {
    template.replace("{id}", &id.to_string())
}

/// `admin.server_url`, else `auth.public_url`, else the loopback address of the server. `http`
/// is for loopback hosts only, because the admin token is sent along.
fn server_url(settings: &Settings) -> Result<Url, Error> {
    let (key, text) = match (&settings.admin.server_url, &settings.auth.public_url) {
        (Some(url), _) => ("admin.server_url", url.clone()),
        (None, Some(url)) => ("auth.public_url", url.clone()),
        (None, None) => (
            "local.port",
            format!("http://127.0.0.1:{}", settings.local.port),
        ),
    };
    let url = Url::parse(&text).map_err(|e| Error::setting(key, &text, e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
        return Err(Error::setting(key, &text, "not an http or https URL"));
    }
    if url.scheme() == "http" && !is_loopback(&url) {
        return Err(Error::setting(
            key,
            &text,
            "would send the admin token unencrypted; use https (http is for a loopback host)",
        ));
    }
    Ok(url)
}

fn render_table(devices: &[Device]) -> String {
    let header = ["NAME", "CREATED", "LAST USED", "REVOKED"];
    let rows: Vec<[String; 4]> = devices
        .iter()
        .map(|device| {
            [
                device.name.clone(),
                time(device.created_at),
                device.last_used_at.map_or_else(|| "never".into(), time),
                device.revoked_at.map_or_else(|| "-".into(), time),
            ]
        })
        .collect();
    let widths: [usize; 4] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].len())
            .chain([header[column].len()])
            .max()
            .unwrap_or_default()
    });
    let mut out = String::new();
    write_row(&mut out, &header.map(String::from), &widths);
    for row in &rows {
        write_row(&mut out, row, &widths);
    }
    out
}

fn write_row(out: &mut String, cells: &[String; 4], widths: &[usize; 4]) {
    let line = cells
        .iter()
        .zip(widths)
        .map(|(cell, width)| format!("{cell:<width$}"))
        .collect::<Vec<_>>()
        .join("  ");
    // Writing to a String cannot fail
    let _ = writeln!(out, "{}", line.trim_end());
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
