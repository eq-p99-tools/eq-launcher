//! Fetch only the manifest-selected ZIP. The caller compares its SHA-256
//! before passing any bytes to the archive reader.
use super::super::{active, fetch::Pace};
use crate::{
    Control,
    manifest::P99Release,
    transfers::{self, Settings},
};
use anyhow::{Context, Result, ensure};
use reqwest::{
    StatusCode,
    header::{self, HeaderMap},
};
use std::io::Read;

pub(super) fn fetch(
    release: &P99Release,
    settings: Settings,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    active(control)?;
    settings.validate()?;
    release.validate()?;
    let client = crate::pack_download::client()?;
    active(control)?;
    let response = client
        .get(release.url.as_str())
        .timeout(transfers::timeout(
            release.size,
            settings.bytes_per_second(),
        ))
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .map_err(|e| e.without_url())
        .context("Cannot download the selected P99 ZIP")?;
    active(control)?;
    validate(response.status(), response.headers(), release.size)?;
    read_body(
        response,
        release.size,
        Pace::new(settings.bytes_per_second())?,
        control,
    )
}

fn validate(status: StatusCode, headers: &HeaderMap, expected: u64) -> Result<()> {
    ensure!(
        status == StatusCode::OK,
        "P99 ZIP download returned HTTP {status}"
    );
    ensure!(
        !headers.contains_key(header::CONTENT_RANGE)
            && headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .all(|v| v == "identity"),
        "Expected a complete unencoded P99 ZIP"
    );
    for ty in headers.get_all(header::CONTENT_TYPE) {
        ensure!(
            !ty.as_bytes()
                .get(..9)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"text/html")),
            "Received a web page instead of a P99 ZIP"
        );
    }
    for length in headers.get_all(header::CONTENT_LENGTH) {
        ensure!(
            length.to_str()?.parse::<u64>()? == expected,
            "Unexpected P99 ZIP size"
        );
    }
    Ok(())
}

pub(super) fn read_local(
    file: std::fs::File,
    expected: u64,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    read_body(file, expected, Pace::new(None)?, control)
}

fn read_body(
    mut body: impl Read,
    expected: u64,
    mut pace: Pace,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    active(control)?;
    ensure!(
        (1..=super::LIMIT).contains(&expected),
        "Invalid P99 ZIP size"
    );
    let cap = usize::try_from(expected)?;
    let mut bytes = Vec::with_capacity(cap);
    let mut buffer = [0u8; 64 * 1024];
    let mut reported = 0;
    (control.progress)(0, cap);
    loop {
        let max = buffer.len().min(cap - bytes.len() + 1);
        let n = pace.limit(control, max, std::thread::sleep)?;
        let n = body.read(&mut buffer[..n]).context("Reading the P99 ZIP")?;
        active(control)?;
        if n == 0 {
            break;
        }
        pace.charge(n, control)?;
        ensure!(n <= cap - bytes.len(), "P99 ZIP exceeds the expected size");
        bytes.extend_from_slice(&buffer[..n]);
        if bytes.len() - reported >= 256 * 1024 {
            reported = bytes.len();
            (control.progress)(reported, cap);
        }
    }
    ensure!(bytes.len() == cap, "Incomplete P99 ZIP");
    ensure!(bytes.starts_with(b"PK\x03\x04"), "Expected a ZIP file");
    (control.progress)(cap, cap);
    active(control)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    #[test]
    fn rejects_redirect_partial_html_encoded_and_wrong_length() {
        let mut h = HeaderMap::new();
        for status in [
            StatusCode::FORBIDDEN,
            StatusCode::FOUND,
            StatusCode::PARTIAL_CONTENT,
        ] {
            assert!(validate(status, &h, 7).is_err());
        }
        assert!(validate(StatusCode::OK, &h, 7).is_ok());
        h.insert(header::CONTENT_LENGTH, "7".parse().unwrap());
        assert!(validate(StatusCode::OK, &h, 7).is_ok());
        for (name, value) in [
            (header::CONTENT_LENGTH, "8"),
            (header::CONTENT_ENCODING, "gzip"),
            (header::CONTENT_RANGE, "bytes 0-6/7"),
            (header::CONTENT_TYPE, "text/html; charset=UTF-8"),
        ] {
            let mut invalid = h.clone();
            invalid.append(name, value.parse().unwrap());
            assert!(validate(StatusCode::OK, &invalid, 7).is_err());
        }
    }

    #[test]
    fn enforce_exact_size_even_without_content_length() -> Result<()> {
        let control = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let input = b"PK\x03\x04abc";
        let read = |n| read_body(input.as_slice(), n, Pace::new(None).unwrap(), &control);
        for size in [0, 6, 8, super::super::LIMIT + 1] {
            assert!(read(size).is_err());
        }
        assert_eq!(read(7)?, input);
        let mut excessive = std::io::repeat(0).take(200);
        assert!(read_body(&mut excessive, 7, Pace::new(None)?, &control).is_err());
        assert_eq!(excessive.limit(), 192);
        assert!(read_body(&b"not zip"[..], 7, Pace::new(None)?, &control).is_err());
        Ok(())
    }

    #[test]
    fn cancellation_and_transfer_limit_apply_to_manifest_zip() -> Result<()> {
        let cancel = AtomicBool::new(true);
        let control = Control {
            cancel: &cancel,
            progress: &|done, _| {
                if done > 0 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        };
        let mut input = std::io::repeat(0).take(500_000);
        assert!(read_body(&mut input, 500_000, Pace::new(None)?, &control).is_err());
        assert_eq!(input.limit(), 500_000);
        cancel.store(false, Ordering::Relaxed);
        let error = read_body(&mut input, 500_000, Pace::new(None)?, &control).unwrap_err();
        assert!(error.to_string().contains("cancel") && input.limit() > 0);
        let mut zip = vec![0; 80_000];
        zip[..4].copy_from_slice(b"PK\x03\x04");
        let control = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let start = std::time::Instant::now();
        read_body(
            zip.as_slice(),
            80_000,
            Pace::new(Some(1_000_000))?,
            &control,
        )?;
        assert!(start.elapsed() >= Duration::from_millis(80));
        Ok(())
    }
}
