//! Shared HTTPS policy for launcher-managed release downloads.
use crate::{Control, titanium::fetch::Pace, transfers, trust};
use anyhow::{Context, Result, ensure};
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    header, redirect,
};
use std::time::Duration;
use std::{io::Read, sync::atomic::Ordering};

pub(crate) fn permitted(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

pub(crate) fn request(url: &str, expected_size: u64, rate: Option<u64>) -> Result<Response> {
    let url = Url::parse(url)?;
    ensure!(
        permitted(&url) && url.domain() == Some("github.com"),
        "Invalid release URL"
    );
    #[allow(
        deprecated,
        reason = "Use the same configured TLS provider as the other launcher downloads"
    )]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(12))
        .timeout(transfers::timeout(expected_size, rate))
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 5 && permitted(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("Refused GitHub release redirect")
            }
        }))
        .build()?;
    let response = client
        .get(url)
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .map_err(|e| e.without_url())?;
    ensure!(
        response.status() == StatusCode::OK,
        "GitHub release request returned HTTP {}",
        response.status()
    );
    let headers = response.headers();
    ensure!(
        !headers.contains_key(header::CONTENT_RANGE)
            && headers
                .get(header::CONTENT_ENCODING)
                .is_none_or(|v| v == "identity"),
        "Unexpected GitHub response encoding or range"
    );
    if let Some(length) = headers.get(header::CONTENT_LENGTH) {
        let size = length.to_str()?.parse::<u64>()?;
        ensure!(size == expected_size, "Unexpected GitHub asset length");
    }
    Ok(response)
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

// The raw GitHub endpoint serves two tiny, fixed files. Do not allow
// redirects or relax the release-asset download policy in github::request.
fn metadata(
    index: &str,
    client: &Client,
    name: &str,
    max: usize,
    pace: &mut Pace,
    control: &Control<'_>,
) -> Result<Option<Vec<u8>>> {
    active(control)?;
    let response = match client
        .get(format!("{index}.{name}"))
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
    {
        Ok(response) => response,
        Err(error) if error.is_connect() || error.is_timeout() => return Ok(None),
        Err(error) => return Err(error.without_url().into()),
    };
    let status = response.status();
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::TOO_MANY_REQUESTS
        )
    {
        return Ok(None);
    }
    ensure!(
        status == StatusCode::OK,
        "update index returned HTTP {status}"
    );
    let headers = response.headers();
    ensure!(
        !headers.contains_key(header::CONTENT_RANGE)
            && headers
                .get(header::CONTENT_ENCODING)
                .is_none_or(|v| v == "identity"),
        "Unexpected update metadata encoding or range"
    );
    if let Some(length) = headers.get(header::CONTENT_LENGTH) {
        ensure!(
            length.to_str()?.parse::<usize>()? <= max,
            "Oversized update metadata"
        );
    }
    let data = read_metadata(response, max, pace, control)?;
    ensure!(!data.is_empty(), "Empty update metadata");
    Ok(Some(data))
}

pub(super) fn read_metadata(
    mut input: impl Read,
    max: usize,
    pace: &mut Pace,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let limit = buffer.len().min(max - bytes.len() + 1);
        let limit = pace.limit(control, limit, std::thread::sleep)?;
        let n = input.read(&mut buffer[..limit])?;
        active(control)?;
        if n == 0 {
            return Ok(bytes);
        }
        pace.charge(n, control)?;
        ensure!(n <= max - bytes.len(), "Oversized update metadata");
        bytes.extend_from_slice(&buffer[..n]);
    }
}

pub(super) struct SignedIndex {
    pub doc: Vec<u8>,
    pub sig: Vec<u8>,
}

pub(super) fn fetch_index(index: &str, control: &Control<'_>) -> Result<Option<SignedIndex>> {
    active(control)?;
    let rate = transfers::load(&crate::transfer_settings_path()?)?.bytes_per_second();
    let mut pace = Pace::new(rate)?;
    #[allow(deprecated, reason = "Use the launcher's existing TLS provider")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()?;
    let Some(doc) = metadata(
        index,
        &client,
        "json",
        trust::MAX_INDEX_BYTES,
        &mut pace,
        control,
    )?
    else {
        active(control)?;
        return Ok(None);
    };
    let sig = metadata(index, &client, "sig", 64, &mut pace, control)?
        .context("update signature unavailable. Try again online.")?;
    Ok(Some(SignedIndex { doc, sig }))
}
