//! Decoder: encodings, hashes and a "smart decode" that peels layers automatically.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    Base64,
    Base64Url,
    Url,
    UrlAll,
    Html,
    Hex,
    Unicode,
    Gzip,
    Jwt,
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Codec {
    pub const ALL: [Codec; 13] = [
        Codec::Base64,
        Codec::Base64Url,
        Codec::Url,
        Codec::UrlAll,
        Codec::Html,
        Codec::Hex,
        Codec::Unicode,
        Codec::Gzip,
        Codec::Jwt,
        Codec::Md5,
        Codec::Sha1,
        Codec::Sha256,
        Codec::Sha512,
    ];

    /// Lowercase, no-space identifier used by the workflow step DSL.
    pub fn slug(self) -> &'static str {
        match self {
            Codec::Base64 => "base64",
            Codec::Base64Url => "base64url",
            Codec::Url => "url",
            Codec::UrlAll => "urlall",
            Codec::Html => "html",
            Codec::Hex => "hex",
            Codec::Unicode => "unicode",
            Codec::Gzip => "gzip",
            Codec::Jwt => "jwt",
            Codec::Md5 => "md5",
            Codec::Sha1 => "sha1",
            Codec::Sha256 => "sha256",
            Codec::Sha512 => "sha512",
        }
    }

    pub fn from_slug(s: &str) -> Option<Codec> {
        let s = s.to_ascii_lowercase();
        Codec::ALL.into_iter().find(|c| c.slug() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Codec::Base64 => "Base64",
            Codec::Base64Url => "Base64URL",
            Codec::Url => "URL",
            Codec::UrlAll => "URL (all chars)",
            Codec::Html => "HTML entities",
            Codec::Hex => "Hex",
            Codec::Unicode => "Unicode escape",
            Codec::Gzip => "Gzip (base64)",
            Codec::Jwt => "JWT",
            Codec::Md5 => "MD5",
            Codec::Sha1 => "SHA-1",
            Codec::Sha256 => "SHA-256",
            Codec::Sha512 => "SHA-512",
        }
    }

    pub fn is_hash(self) -> bool {
        matches!(
            self,
            Codec::Md5 | Codec::Sha1 | Codec::Sha256 | Codec::Sha512
        )
    }
}

pub fn encode(c: Codec, input: &[u8]) -> Result<Vec<u8>, String> {
    use sha2::Digest;
    Ok(match c {
        Codec::Base64 => STANDARD.encode(input).into_bytes(),
        Codec::Base64Url | Codec::Jwt => URL_SAFE_NO_PAD.encode(input).into_bytes(),
        Codec::Url => {
            corvid_core::http::url_encode(&String::from_utf8_lossy(input), false).into_bytes()
        }
        Codec::UrlAll => {
            corvid_core::http::url_encode(&String::from_utf8_lossy(input), true).into_bytes()
        }
        Codec::Html => {
            let mut s = String::new();
            for ch in String::from_utf8_lossy(input).chars() {
                match ch {
                    '<' => s.push_str("&lt;"),
                    '>' => s.push_str("&gt;"),
                    '&' => s.push_str("&amp;"),
                    '"' => s.push_str("&quot;"),
                    '\'' => s.push_str("&#39;"),
                    c if (c as u32) > 126 => s.push_str(&format!("&#{};", c as u32)),
                    c => s.push(c),
                }
            }
            s.into_bytes()
        }
        Codec::Hex => hex(input),
        Codec::Unicode => String::from_utf8_lossy(input)
            .encode_utf16()
            .map(|u| format!("\\u{u:04x}"))
            .collect::<String>()
            .into_bytes(),
        Codec::Gzip => STANDARD
            .encode(oc_gzip(input).map_err(|e| e.to_string())?)
            .into_bytes(),
        Codec::Md5 => hex(&md5::Md5::digest(input)),
        Codec::Sha1 => hex(&sha1::Sha1::digest(input)),
        Codec::Sha256 => hex(&sha2::Sha256::digest(input)),
        Codec::Sha512 => hex(&sha2::Sha512::digest(input)),
    })
}

fn oc_gzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data)?;
    e.finish()
}

fn hex(b: &[u8]) -> Vec<u8> {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<String>()
        .into_bytes()
}

pub fn decode(c: Codec, input: &[u8]) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(input);
    let t = text.trim();
    Ok(match c {
        Codec::Base64 => {
            let cleaned: String = t.chars().filter(|c| !c.is_whitespace()).collect();
            let padded = pad(&cleaned.replace('-', "+").replace('_', "/"));
            STANDARD.decode(padded).map_err(|e| e.to_string())?
        }
        Codec::Base64Url => URL_SAFE_NO_PAD
            .decode(t.trim_end_matches('='))
            .map_err(|e| e.to_string())?,
        Codec::Url | Codec::UrlAll => corvid_core::http::url_decode(t, true).into_bytes(),
        Codec::Html => html_decode(&text).into_bytes(),
        Codec::Hex => {
            let clean: String = t.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            if !clean.len().is_multiple_of(2) {
                return Err("odd number of hex digits".into());
            }
            (0..clean.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?
        }
        Codec::Unicode => unicode_decode(&text).into_bytes(),
        Codec::Gzip => {
            let raw = STANDARD.decode(pad(t)).unwrap_or_else(|_| input.to_vec());
            gunzip_limited(&raw).ok_or("invalid gzip data")?
        }
        Codec::Jwt => jwt_decode(t)?.into_bytes(),
        Codec::Md5 | Codec::Sha1 | Codec::Sha256 | Codec::Sha512 => {
            return Err("hashes cannot be decoded".into())
        }
    })
}

/// Gunzip with the output capped (decompression bombs); a cut output ends with a note.
fn gunzip_limited(data: &[u8]) -> Option<Vec<u8>> {
    let (mut out, truncated) =
        corvid_core::http::read_limited(flate2::read::MultiGzDecoder::new(data))?;
    if truncated {
        out.extend_from_slice(
            format!(
                "\n[output truncated at {} bytes]",
                corvid_core::http::MAX_DECOMPRESSED
            )
            .as_bytes(),
        );
    }
    Some(out)
}

fn pad(s: &str) -> String {
    let mut s = s.to_string();
    while !s.len().is_multiple_of(4) {
        s.push('=');
    }
    s
}

fn html_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // Byte search: slicing at a fixed byte offset could split a multibyte char.
        let Some(end) = rest.bytes().take(12).position(|b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn unicode_decode(s: &str) -> String {
    let mut units: Vec<u16> = Vec::new();
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    let flush = |units: &mut Vec<u16>, out: &mut String| {
        if !units.is_empty() {
            out.push_str(&String::from_utf16_lossy(units));
            units.clear();
        }
    };
    while i < b.len() {
        if b[i] == b'\\' && i + 6 <= b.len() && (b[i + 1] == b'u' || b[i + 1] == b'U') {
            let digits = &b[i + 2..i + 6];
            if let Some(u) = digits
                .iter()
                .all(u8::is_ascii_hexdigit)
                .then(|| std::str::from_utf8(digits).ok())
                .flatten()
                .and_then(|d| u16::from_str_radix(d, 16).ok())
            {
                units.push(u);
                i += 6;
                continue;
            }
        }
        flush(&mut units, &mut out);
        let ch = s[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut units, &mut out);
    out
}

/// Header and payload of a JWT, pretty-printed, plus the raw signature.
pub fn jwt_decode(token: &str) -> Result<String, String> {
    let parts: Vec<&str> = token.trim().split('.').collect();
    if parts.len() < 2 {
        return Err("not a JWT (expected header.payload.signature)".into());
    }
    let part = |p: &str| -> Result<String, String> {
        let b = URL_SAFE_NO_PAD
            .decode(p.trim_end_matches('='))
            .map_err(|e| e.to_string())?;
        Ok(match serde_json::from_slice::<serde_json::Value>(&b) {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
            Err(_) => String::from_utf8_lossy(&b).into_owned(),
        })
    };
    Ok(format!(
        "{}\n.\n{}\n.\n{}",
        part(parts[0])?,
        part(parts[1])?,
        parts.get(2).copied().unwrap_or("")
    ))
}

/// Build a JWT from header and payload JSON, signing with HS256/384/512 or `none`.
pub fn jwt_encode(header: &str, payload: &str, secret: &str) -> Result<String, String> {
    use hmac::{Hmac, Mac};
    let h: serde_json::Value = serde_json::from_str(header).map_err(|e| format!("header: {e}"))?;
    let p: serde_json::Value =
        serde_json::from_str(payload).map_err(|e| format!("payload: {e}"))?;
    let alg = h
        .get("alg")
        .and_then(|a| a.as_str())
        .unwrap_or("HS256")
        .to_string();
    let signing = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&h).map_err(|e| e.to_string())?),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p).map_err(|e| e.to_string())?)
    );
    let sig = match alg.to_ascii_uppercase().as_str() {
        "NONE" => Vec::new(),
        "HS256" => {
            let mut m = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
                .map_err(|e| e.to_string())?;
            m.update(signing.as_bytes());
            m.finalize().into_bytes().to_vec()
        }
        "HS384" => {
            let mut m = Hmac::<sha2::Sha384>::new_from_slice(secret.as_bytes())
                .map_err(|e| e.to_string())?;
            m.update(signing.as_bytes());
            m.finalize().into_bytes().to_vec()
        }
        "HS512" => {
            let mut m = Hmac::<sha2::Sha512>::new_from_slice(secret.as_bytes())
                .map_err(|e| e.to_string())?;
            m.update(signing.as_bytes());
            m.finalize().into_bytes().to_vec()
        }
        other => {
            return Err(format!(
                "signing with {other} is not supported (use HS256/384/512 or none)"
            ))
        }
    };
    Ok(format!("{signing}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

/// Recover an HS256 JWT signing secret from a word list, if present.
pub fn jwt_crack(token: &str, words: &[&str]) -> Option<String> {
    use hmac::{Hmac, Mac};
    let (signing, sig) = token.trim().rsplit_once('.')?;
    let sig = URL_SAFE_NO_PAD.decode(sig.trim_end_matches('=')).ok()?;
    words
        .iter()
        .find(|w| {
            let Ok(mut m) = Hmac::<sha2::Sha256>::new_from_slice(w.as_bytes()) else {
                return false;
            };
            m.update(signing.as_bytes());
            m.verify_slice(&sig).is_ok()
        })
        .map(|w| w.to_string())
}

/// Peel encodings until nothing applies. Returns each step (codec, output).
pub fn smart_decode(input: &[u8]) -> Vec<(Codec, Vec<u8>)> {
    let mut steps = Vec::new();
    let mut cur = input.to_vec();
    for _ in 0..8 {
        let text = String::from_utf8_lossy(&cur).trim().to_string();
        let next = if text.split('.').count() == 3 && text.starts_with("eyJ") {
            decode(Codec::Jwt, text.as_bytes())
                .ok()
                .map(|o| (Codec::Jwt, o))
        } else if text.contains('%') && corvid_core::http::url_decode(&text, false) != text {
            Some((
                Codec::Url,
                corvid_core::http::url_decode(&text, false).into_bytes(),
            ))
        } else if text.contains("\\u") && unicode_decode(&text) != text {
            Some((Codec::Unicode, unicode_decode(&text).into_bytes()))
        } else if text.contains('&') && text.contains(';') && html_decode(&text) != text {
            Some((Codec::Html, html_decode(&text).into_bytes()))
        } else if text.len() >= 4
            && text.len().is_multiple_of(2)
            && text.bytes().all(|c| c.is_ascii_hexdigit())
            && !text.bytes().all(|c| c.is_ascii_digit())
        {
            decode(Codec::Hex, text.as_bytes())
                .ok()
                .filter(|o| printable(o))
                .map(|o| (Codec::Hex, o))
        } else if text.len() >= 4
            && text
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+/=-_".contains(&c))
        {
            decode(Codec::Base64, text.as_bytes())
                .ok()
                .filter(|o| printable(o) || o.starts_with(&[0x1f, 0x8b]))
                .map(|o| {
                    if o.starts_with(&[0x1f, 0x8b]) {
                        if let Some(out) = gunzip_limited(&o) {
                            return (Codec::Gzip, out);
                        }
                    }
                    (Codec::Base64, o)
                })
        } else {
            None
        };
        match next {
            Some((c, out)) if out != cur => {
                cur = out.clone();
                steps.push((c, out));
            }
            _ => break,
        }
    }
    steps
}

fn printable(b: &[u8]) -> bool {
    let s = String::from_utf8_lossy(b);
    !s.is_empty()
        && s.chars()
            .filter(|c| c.is_control() && !c.is_whitespace())
            .count()
            * 10
            <= s.chars().count()
        && !s.contains('\u{fffd}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multibyte_input_does_not_panic() {
        let ent = "&\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9};";
        assert_eq!(decode(Codec::Html, ent.as_bytes()).unwrap(), ent.as_bytes());
        assert_eq!(
            decode(Codec::Html, b"&#233;&lt;").unwrap(),
            "\u{e9}<".as_bytes()
        );
        let esc = "\\u000\u{e9}x";
        assert_eq!(
            decode(Codec::Unicode, esc.as_bytes()).unwrap(),
            esc.as_bytes()
        );
        assert_eq!(decode(Codec::Unicode, b"\\u+041").unwrap(), b"\\u+041");
        assert_eq!(decode(Codec::Unicode, b"\\u0041").unwrap(), b"A");
        let _ = smart_decode(ent.as_bytes());
        let _ = smart_decode(esc.as_bytes());
    }

    #[test]
    fn roundtrips() {
        for c in [
            Codec::Base64,
            Codec::Base64Url,
            Codec::Url,
            Codec::UrlAll,
            Codec::Html,
            Codec::Hex,
            Codec::Unicode,
            Codec::Gzip,
        ] {
            let input = "h\u{e9}llo <a&b> \"q\" / ? =".as_bytes();
            let enc = encode(c, input).unwrap();
            assert_eq!(decode(c, &enc).unwrap(), input, "{c:?}");
        }
        assert_eq!(
            encode(Codec::Md5, b"abc").unwrap(),
            b"900150983cd24fb0d6963f7d28e17f72"
        );
    }

    #[test]
    fn jwt() {
        let t = jwt_encode(r#"{"alg":"HS256","typ":"JWT"}"#, r#"{"sub":"1"}"#, "secret").unwrap();
        assert!(jwt_decode(&t).unwrap().contains("\"sub\": \"1\""));
        assert_eq!(jwt_crack(&t, &["a", "secret"]).as_deref(), Some("secret"));
        assert!(jwt_encode(r#"{"alg":"none"}"#, "{}", "")
            .unwrap()
            .ends_with('.'));
    }

    #[test]
    fn smart() {
        // base64 of URL-encoded "team" -> two peel steps.
        let layered = encode(Codec::Base64, b"%74%65%61%6d").unwrap();
        let steps = smart_decode(&layered);
        assert_eq!(
            steps.last().map(|(_, o)| o.as_slice()),
            Some(b"team".as_slice())
        );
    }
}
