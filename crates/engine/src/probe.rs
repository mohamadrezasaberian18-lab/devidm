//! Server capability detection: size, range support, validators and filename.

use crate::error::{EngineError, Result};
use crate::fsutil::sanitize_filename;
use percent_encoding::percent_decode_str;
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub final_url: String,
    pub total: Option<u64>,
    pub accepts_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub filename: String,
    pub http_version: String,
    pub server: Option<String>,
    /// Selected response headers for the diagnostics panel.
    pub headers: Vec<(String, String)>,
}

pub fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(EngineError::UnsupportedScheme(other.to_string())),
    }
}

pub(crate) fn base_headers(extra: &[(String, String)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    // Identity encoding: byte offsets must refer to the file, not a compressed stream.
    h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    for (k, v) in extra {
        let lk = k.to_ascii_lowercase();
        // Never let callers override framing headers.
        if matches!(lk.as_str(), "range" | "if-range" | "accept-encoding" | "host" | "content-length" | "connection") {
            continue;
        }
        if let (Ok(name), Ok(val)) = (header::HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            h.insert(name, val);
        }
    }
    h
}

pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

/// Request headers for downloading from `final_url`, which a redirect may have moved to another
/// host (a CDN). Credentials the user supplied for the address they chose (`Authorization`,
/// `Cookie`, `Proxy-Authorization`) are dropped when the origin changed, exactly as browsers and
/// the HTTP client do for redirects, so a token never reaches a host it was not given for.
pub(crate) fn headers_for_final(original: &Url, final_url: &str, extra: &[(String, String)]) -> HeaderMap {
    let moved = Url::parse(final_url).map(|f| !same_origin(original, &f)).unwrap_or(true);
    if !moved {
        return base_headers(extra);
    }
    let kept: Vec<(String, String)> = extra
        .iter()
        .filter(|(k, _)| !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "cookie" | "proxy-authorization"))
        .cloned()
        .collect();
    base_headers(&kept)
}

pub async fn probe(client: &Client, url: &Url, extra: &[(String, String)]) -> Result<ProbeInfo> {
    Ok(begin(client, url, extra, Some(1)).await?.0)
}

/// Discover file metadata and keep the first response as data. A server ignoring Range
/// has already started sending the whole file, and a small ranged file fits in one GET.
pub(crate) async fn begin(
    client: &Client,
    url: &Url,
    extra: &[(String, String)],
    first_bytes: Option<u64>,
) -> Result<(ProbeInfo, reqwest::Response)> {
    let range = match first_bytes {
        Some(n) => format!("bytes=0-{}", n.saturating_sub(1)),
        None => "bytes=0-".to_owned(),
    };
    let mut resp = client.get(url.clone()).headers(base_headers(extra)).header(header::RANGE, range).send().await?;
    if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE
        || (resp.status() == StatusCode::PARTIAL_CONTENT
            && resp
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.ends_with("/*")))
    {
        // Empty files and unknown-size partial responses need a plain GET. Only use
        // metadata from the successful response, never the length of an error page.
        resp = client.get(url.clone()).headers(base_headers(extra)).send().await?;
        if resp.status() == StatusCode::PARTIAL_CONTENT {
            return Err(EngineError::BadRange);
        }
    }
    let final_url = resp.url().clone();
    let h = resp.headers();
    let version = format!("{:?}", resp.version());
    let (total, accepts_ranges) = match resp.status() {
        StatusCode::PARTIAL_CONTENT => {
            let (start, _, total) = response_range(h)?;
            if start != 0 {
                return Err(EngineError::BadRange);
            }
            (Some(total), true)
        }
        s if s.is_success() => (content_length(h), false),
        s => return Err(status_error(s.as_u16())),
    };

    let get = |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_type = get(header::CONTENT_TYPE);
    let filename = h
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(filename_from_disposition)
        .or_else(|| filename_from_url(&final_url))
        .unwrap_or_else(|| final_url.host_str().unwrap_or("download").to_string());
    let filename = add_extension_from_mime(sanitize_filename(&filename), content_type.as_deref());

    let interesting = [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
        "server",
        "cache-control",
        "content-disposition",
        "alt-svc",
    ];
    let headers = h
        .iter()
        .filter(|(k, _)| interesting.contains(&k.as_str()))
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("<binary>").to_string()))
        .collect();

    let info = ProbeInfo {
        final_url: final_url.to_string(),
        total,
        accepts_ranges,
        etag: get(header::ETAG).filter(|e| !e.starts_with("W/")),
        last_modified: get(header::LAST_MODIFIED),
        content_type,
        filename,
        http_version: version,
        server: get(header::SERVER),
        headers,
    };
    Ok((info, resp))
}

/// Validate both offsets and length. A short *declared* range can be continued
/// immediately, but a truncated body still needs the ordinary retry policy.
pub(crate) fn response_range(headers: &HeaderMap) -> Result<(u64, u64, u64)> {
    let raw = headers.get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).ok_or(EngineError::BadRange)?;
    let (unit, range) = raw.trim().split_once(' ').ok_or(EngineError::BadRange)?;
    let (span, total) = range.split_once('/').ok_or(EngineError::BadRange)?;
    let (start, end) = span.split_once('-').ok_or(EngineError::BadRange)?;
    let parse = |s: &str| s.trim().parse::<u64>().map_err(|_| EngineError::BadRange);
    let (start, end, total) = (parse(start)?, parse(end)?, parse(total)?);
    if !unit.eq_ignore_ascii_case("bytes")
        || start > end
        || end >= total
        || total == u64::MAX
        || content_length(headers).is_some_and(|n| n != end - start + 1)
    {
        return Err(EngineError::BadRange);
    }
    Ok((start, end, total))
}

pub(crate) fn status_error(code: u16) -> EngineError {
    match code {
        401 | 403 | 404 | 410 => EngineError::LinkExpired(code),
        429 | 503 => EngineError::Throttled(code),
        c => EngineError::Http(c),
    }
}

fn content_length(h: &HeaderMap) -> Option<u64> {
    h.get(header::CONTENT_LENGTH)?.to_str().ok()?.trim().parse().ok()
}

/// "bytes 0-0/12345" -> Some(12345); "bytes 0-0/*" -> None
pub fn parse_content_range_total(v: &str) -> Option<u64> {
    let v = v.trim();
    let rest = v.strip_prefix("bytes")?.trim();
    let (_, total) = rest.split_once('/')?;
    total.trim().parse().ok()
}

/// "bytes 100-199/1000" -> Some(100)
pub fn parse_content_range_start(v: &str) -> Option<u64> {
    let rest = v.trim().strip_prefix("bytes")?.trim();
    let (range, _) = rest.split_once('/')?;
    range.split_once('-')?.0.trim().parse().ok()
}

pub fn filename_from_disposition(v: &str) -> Option<String> {
    // RFC 6266: prefer filename*=UTF-8''percent-encoded over filename="..."
    let mut plain = None;
    for part in v.split(';').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let val = &part[10..];
            let val = val.trim_matches('"');
            let encoded = match val.find("''") {
                Some(i) => &val[i + 2..],
                None => val,
            };
            let decoded = percent_decode_str(encoded).decode_utf8_lossy().to_string();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if lower.starts_with("filename=") {
            let val = part[9..].trim().trim_matches('"');
            if !val.is_empty() {
                plain = Some(percent_decode_str(val).decode_utf8_lossy().to_string());
            }
        }
    }
    plain
}

pub fn filename_from_url(url: &Url) -> Option<String> {
    let seg = url.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_decode_str(seg).decode_utf8_lossy().to_string();
    (!decoded.is_empty()).then_some(decoded)
}

fn add_extension_from_mime(name: String, mime: Option<&str>) -> String {
    if crate::fsutil::split_ext(&name).1.is_some() {
        return name;
    }
    let ext = match mime.map(|m| m.split(';').next().unwrap_or("").trim().to_ascii_lowercase()) {
        Some(m) => match m.as_str() {
            "application/zip" => "zip",
            "application/pdf" => "pdf",
            "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
            "application/x-7z-compressed" => "7z",
            "application/gzip" => "gz",
            "application/x-iso9660-image" => "iso",
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            "video/x-matroska" => "mkv",
            "audio/mpeg" => "mp3",
            "audio/flac" => "flac",
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "text/html" => "html",
            "text/plain" => "txt",
            _ => return name,
        },
        None => return name,
    };
    format!("{name}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_stay_with_the_origin_they_were_given_for() {
        let orig = Url::parse("https://huggingface.co/o/n/resolve/main/m.bin").unwrap();
        let extra = vec![
            ("Authorization".to_string(), "Bearer t".to_string()),
            ("COOKIE".to_string(), "a=b".to_string()),
            ("Proxy-Authorization".to_string(), "x".to_string()),
            ("Referer".to_string(), "https://huggingface.co/".to_string()),
        ];
        let has = |h: &HeaderMap, n: &str| h.contains_key(n);
        // Same origin: everything is sent.
        let h = headers_for_final(&orig, "https://huggingface.co/other/path", &extra);
        assert!(has(&h, "authorization") && has(&h, "cookie") && has(&h, "referer"));
        // Different host, different port, or a downgrade to http: credentials dropped, the rest kept.
        for moved in [
            "https://cdn.example.net/x",
            "https://huggingface.co:8443/x",
            "http://huggingface.co/x",
            "https://huggingface.co.evil.net/x",
            "not a url",
        ] {
            let h = headers_for_final(&orig, moved, &extra);
            assert!(!has(&h, "authorization") && !has(&h, "cookie") && !has(&h, "proxy-authorization"), "{moved}");
            assert!(has(&h, "referer"), "ordinary headers are kept: {moved}");
            assert_eq!(h.get("accept-encoding").unwrap(), "identity");
        }
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range_total("bytes 0-0/12345"), Some(12345));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_start("bytes 100-199/1000"), Some(100));
    }

    #[test]
    fn disposition() {
        assert_eq!(filename_from_disposition("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(
            filename_from_disposition("attachment; filename=\"fallback.zip\"; filename*=UTF-8''%E2%82%AC%20rates.zip")
                .as_deref(),
            Some("€ rates.zip")
        );
        assert_eq!(filename_from_disposition("inline").as_deref(), None);
    }

    #[test]
    fn url_name() {
        let u = Url::parse("https://x.test/files/My%20File.iso?token=1").unwrap();
        assert_eq!(filename_from_url(&u).as_deref(), Some("My File.iso"));
    }
}
