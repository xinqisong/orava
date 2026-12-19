use super::{UpdateError, UpdateError::*};
use reqwest::{
    Client, Response,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use std::{net::ToSocketAddrs, time::Duration};
use url::Url;

const API: &str = "https://api.github.com/repos/xinqisong/orava/releases/latest";
const HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

pub(super) fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| HOSTS.contains(&h))
}

struct Resolver;
impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            // 仅直连目标过滤内网，系统代理本身可以是本机地址。
            let host = name.as_str().trim_end_matches('.').to_ascii_lowercase();
            let direct = host == "api.github.com" || HOSTS.contains(&host.as_str());
            let addresses: Vec<_> =
                tokio::task::spawn_blocking(move || (name.as_str(), 0).to_socket_addrs())
                    .await??
                    .collect();
            let raw_non_empty = !addresses.is_empty();
            let allowed: Vec<_> = addresses
                .into_iter()
                .filter(|a| !direct || orava_mailbox::s3::is_allowed_resolved_ip(a.ip()))
                .collect();
            if direct && raw_non_empty && allowed.is_empty() {
                tracing::warn!(
                    host = %host,
                    "updater endpoint resolved only to blocked non-public addresses"
                );
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

pub(super) fn redirect_ok(next: &Url, hops: usize) -> bool {
    hops <= 5 && allowed(next)
}

pub(super) fn client(assets: bool) -> Result<Client, UpdateError> {
    #[allow(deprecated)]
    if rustls::crypto::CryptoProvider::get_default().is_none()
        && rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
    {
        tracing::debug!("TLS provider installed concurrently");
    }
    Client::builder()
        .https_only(true)
        .dns_resolver(Resolver)
        .user_agent(format!("Orava/{}", super::CURRENT))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(Policy::custom(move |attempt| {
            if assets && redirect_ok(attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(network)
}

pub(super) fn network(error: reqwest::Error) -> UpdateError {
    tracing::warn!(
        timeout = error.is_timeout(),
        connect = error.is_connect(),
        status = ?error.status().map(|s| s.as_u16()),
        "updater HTTP request failed"
    );
    transport_error(error.is_timeout())
}
pub(super) fn transport_error(timeout: bool) -> UpdateError {
    if timeout { Timeout } else { NetworkError }
}
pub(super) fn status(code: u16) -> Result<(), UpdateError> {
    match code {
        200 => Ok(()),
        404 => Err(NotFoundOrPrivate),
        403 | 429 => Err(RateLimited),
        300..=399 => Err(InvalidMetadata),
        _ => Err(NetworkError),
    }
}
pub(super) async fn asset(client: &Client, url: Url) -> Result<Response, UpdateError> {
    if !allowed(&url) {
        return Err(InvalidMetadata);
    }
    let response = client
        .get(url)
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .map_err(network)?;
    status(response.status().as_u16())?;
    Ok(response)
}
pub(super) async fn limited(mut response: Response, limit: usize) -> Result<Vec<u8>, UpdateError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if chunk.len() > limit - bytes.len() {
            return Err(InvalidMetadata);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) async fn metadata() -> Result<Vec<u8>, UpdateError> {
    let response = client(false)?
        .get(API)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(network)?;
    status(response.status().as_u16())?;
    limited(response, 1024 * 1024).await
}
