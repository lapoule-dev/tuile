// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Signature Version 4, for the three read calls made on the store.
//!
//! Written here rather than taken from a cloud SDK because three reads — a
//! listing, an object's size, a byte range — do not justify one, and because
//! what is signed has to be readable to be trusted. It is pure: what it
//! returns is a set of headers, and a test pins them against a known instant.
//!
//! The secret is held by the caller and never travels: it signs, and what is
//! sent is the signature. Nothing here puts a credential in a URL, where it
//! would sit in every proxy log between the server and the store.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// SHA-256 of an empty body: what a `GET` or a `HEAD` signs as its payload.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The header naming the payload's hash.
pub const CONTENT_SHA256: &str = "x-amz-content-sha256";

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &str) -> String {
    hex::encode(Sha256::digest(data.as_bytes()))
}

/// Percent-encode one path segment as the canonical request wants it: every
/// byte but `A-Za-z0-9-._~` escaped, upper-case hex.
#[must_use]
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A key as a canonical URI path: each segment encoded, the separators kept.
#[must_use]
pub fn canonical_path(key: &str) -> String {
    let mut out = String::new();
    for segment in key.split('/') {
        out.push('/');
        out.push_str(&encode_segment(segment));
    }
    out
}

/// The canonical query string: parameters sorted by name, each name and value
/// encoded.
#[must_use]
pub fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (encode_segment(k), encode_segment(v)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// What one read needs signed.
pub struct Call<'a> {
    /// `GET` or `HEAD`.
    pub method: &'a str,
    pub host: &'a str,
    /// The canonical path, from [`canonical_path`].
    pub path: &'a str,
    pub query: &'a [(String, String)],
    /// Headers that must be signed besides the three always signed: a `range`.
    pub extra: &'a [(String, String)],
    pub region: &'a str,
    /// `20270101T120000Z`, as [`stamp`] writes it.
    pub amz_date: &'a str,
}

/// The instant as the signature wants it: `20270101T120000Z`.
#[must_use]
pub fn stamp(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y%m%dT%H%M%SZ").to_string()
}

/// The headers that authorise one read: `host`, `x-amz-date`,
/// `x-amz-content-sha256` and `authorization`, plus whatever `extra` carried.
///
/// The credential's id is named in the authorization; the secret signs and is
/// not in what is returned.
#[must_use]
pub fn headers(
    call: &Call<'_>,
    access_key_id: &str,
    secret_access_key: &str,
) -> Vec<(String, String)> {
    let date = &call.amz_date[..8];
    let mut signed: Vec<(String, String)> = vec![
        ("host".to_owned(), call.host.to_owned()),
        (CONTENT_SHA256.to_owned(), EMPTY_SHA256.to_owned()),
        ("x-amz-date".to_owned(), call.amz_date.to_owned()),
    ];
    for (name, value) in call.extra {
        signed.push((name.to_ascii_lowercase(), value.clone()));
    }
    signed.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers: String = signed
        .iter()
        .map(|(n, v)| format!("{n}:{}\n", v.trim()))
        .collect();
    let signed_names: String = signed
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        call.method,
        call.path,
        canonical_query(call.query),
        canonical_headers,
        signed_names,
        EMPTY_SHA256
    );
    let scope = format!("{date}/{}/s3/aws4_request", call.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        call.amz_date,
        sha256_hex(&canonical_request)
    );
    // The signing key is the secret narrowed to this day, this region and
    // this service, so what is sent can sign nothing else.
    let date_key = hmac(format!("AWS4{secret_access_key}").as_bytes(), date);
    let region_key = hmac(&date_key, call.region);
    let service_key = hmac(&region_key, "s3");
    let signing_key = hmac(&service_key, "aws4_request");
    let signature = hex::encode(hmac(&signing_key, &to_sign));

    let mut out = signed;
    out.push((
        "authorization".to_owned(),
        format!(
            "AWS4-HMAC-SHA256 Credential={access_key_id}/{scope}, SignedHeaders={signed_names}, Signature={signature}"
        ),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "AKIAEXAMPLE";
    const SECRET: &str = "not-a-real-secret-0123456789";

    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2027-01-01T12:00:00Z")
            .expect("an instant")
            .into()
    }

    fn call<'a>(
        extra: &'a [(String, String)],
        query: &'a [(String, String)],
        amz_date: &'a str,
    ) -> Call<'a> {
        Call {
            method: "GET",
            host: "store.example",
            path: "/bench/runs/a",
            query,
            extra,
            region: "auto",
            amz_date,
        }
    }

    #[test]
    fn the_instant_is_stamped_as_the_signature_wants_it() {
        assert_eq!(stamp(at()), "20270101T120000Z");
    }

    #[test]
    fn a_read_is_signed_with_host_date_and_payload() {
        let date = stamp(at());
        let h = headers(&call(&[], &[], &date), ID, SECRET);
        let map: std::collections::BTreeMap<_, _> = h.iter().cloned().collect();
        assert_eq!(map["x-amz-date"], "20270101T120000Z");
        assert_eq!(map[CONTENT_SHA256], EMPTY_SHA256);
        assert!(
            map["authorization"].contains("Credential=AKIAEXAMPLE/20270101/auto/s3/aws4_request")
        );
        assert!(map["authorization"].contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
    }

    /// The signature is over the whole canonical request: a range changes it,
    /// and the range is named among the signed headers.
    #[test]
    fn a_range_is_signed_too() {
        let date = stamp(at());
        let plain = headers(&call(&[], &[], &date), ID, SECRET);
        let extra = [("range".to_owned(), "bytes=0-36".to_owned())];
        let ranged = headers(&call(&extra, &[], &date), ID, SECRET);
        let auth = |h: &[(String, String)]| {
            h.iter()
                .find(|(n, _)| n == "authorization")
                .map(|(_, v)| v.clone())
                .expect("an authorization")
        };
        assert!(auth(&ranged).contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date"));
        assert_ne!(auth(&plain), auth(&ranged));
    }

    /// A credential in a URL sits in every proxy log on the way. It goes in a
    /// header, and the secret is never in what is returned at all.
    #[test]
    fn the_secret_is_in_nothing_that_is_sent() {
        let date = stamp(at());
        for (_, value) in headers(&call(&[], &[], &date), ID, SECRET) {
            assert!(!value.contains(SECRET));
        }
    }

    /// The same call at the same instant signs the same: the signature is a
    /// function of what is sent, not of when the process started.
    #[test]
    fn signing_is_a_function_of_the_call() {
        let date = stamp(at());
        assert_eq!(
            headers(&call(&[], &[], &date), ID, SECRET),
            headers(&call(&[], &[], &date), ID, SECRET)
        );
    }

    #[test]
    fn the_canonical_query_is_sorted_and_encoded() {
        let query = [
            ("prefix".to_owned(), "runs/a b/".to_owned()),
            ("list-type".to_owned(), "2".to_owned()),
            ("delimiter".to_owned(), "/".to_owned()),
        ];
        assert_eq!(
            canonical_query(&query),
            "delimiter=%2F&list-type=2&prefix=runs%2Fa%20b%2F"
        );
    }

    #[test]
    fn a_path_keeps_its_separators_and_encodes_the_rest() {
        assert_eq!(canonical_path("bench/runs/a b"), "/bench/runs/a%20b");
    }
}
