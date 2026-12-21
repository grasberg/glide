// Part 14: Gateway URL normalization and private/loopback network classification
// (app/gateway-url.js). Enforces strict HTTPS on public hosts and rejects
// credentials, query strings, fragments, backslashes, and repeated routes.
use url::Url;

pub fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

pub fn is_private_host(host: &str) -> bool {
    // IPv4 RFC1918: 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
    let mut parts = host.split('.');
    if let (Some(p0), Some(p1), Some(p2), Some(p3), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        if !p0.is_empty()
            && !p1.is_empty()
            && !p2.is_empty()
            && !p3.is_empty()
            && p0.bytes().all(|b| b.is_ascii_digit())
            && p1.bytes().all(|b| b.is_ascii_digit())
            && p2.bytes().all(|b| b.is_ascii_digit())
            && p3.bytes().all(|b| b.is_ascii_digit())
        {
            if let (Ok(a), Ok(b)) = (p0.parse::<u32>(), p1.parse::<u32>()) {
                return a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
            }
        }
    }

    // IPv6 ULA fc00::/7 and link-local fe80::/10: ^\[(?:f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]):
    if let Some(rest) = host.strip_prefix('[') {
        let rb = rest.as_bytes();
        if rb.len() >= 5 && rb[4] == b':' {
            let is_hex = |c: u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
            let ula = rb[0] == b'f'
                && (rb[1] == b'c' || rb[1] == b'd')
                && is_hex(rb[2])
                && is_hex(rb[3]);
            let ll = rb[0] == b'f'
                && rb[1] == b'e'
                && matches!(rb[2], b'8' | b'9' | b'a' | b'b')
                && is_hex(rb[3]);
            if ula || ll {
                return true;
            }
        }
    }

    // mDNS .local single-label host: ^[a-z0-9-]+\.local$
    if let Some(label) = host.strip_suffix(".local") {
        if !label.is_empty()
            && label
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        {
            return true;
        }
    }
    false
}

pub fn normalize_base_url(value: &str) -> Result<String, &'static str> {
    let input = value.trim();
    const BAD_URL: &str = "Enter a base URL like https://gateway.example.com/v1 without credentials, a query or a fragment.";
    const NEED_HTTPS: &str = "Use an address that starts with https://. Without it, only servers on your own network are allowed.";
    const DUP_PATH: &str = "Enter the base URL without repeated /chat/completions paths.";

    let scheme_ok = input
        .as_bytes()
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"http://") && input.as_bytes().get(7).is_some_and(|&c| c != b'/'))
        || input
            .as_bytes()
            .get(..8)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"https://") && input.as_bytes().get(8).is_some_and(|&c| c != b'/'));

    if !scheme_ok
        || input
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
    {
        return Err(BAD_URL);
    }

    let parsed = Url::parse(input).map_err(|_| BAD_URL)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BAD_URL);
    }
    let host = parsed.host_str().ok_or(BAD_URL)?;
    if parsed.scheme() == "http" && !is_loopback(host) && !is_private_host(host) {
        return Err(NEED_HTTPS);
    }

    let trimmed_path = parsed.path().trim_end_matches('/');
    let path = if let Some(prefix) = trimmed_path.strip_suffix("/chat/completions") {
        prefix.trim_end_matches('/')
    } else {
        trimmed_path
    };
    if path.ends_with("/chat/completions") {
        return Err(DUP_PATH);
    }

    let origin = parsed.origin().ascii_serialization();
    Ok(format!("{}{}", origin, path))
}

pub fn chat_completions_path(root: &str) -> &'static str {
    if let Some(rest) = root.strip_prefix("https://") {
        if let Some(sub) = rest.strip_suffix(".openai.azure.com") {
            if !sub.is_empty()
                && sub
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            {
                return "/openai/v1/chat/completions";
            }
        }
    }
    "/chat/completions"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_public_private_and_azure_urls() {
        assert_eq!(
            normalize_base_url("https://api.example.com/v1/chat/completions/").unwrap(),
            "https://api.example.com/v1"
        );
        assert_eq!(
            normalize_base_url("http://192.168.1.10:8080/v1").unwrap(),
            "http://192.168.1.10:8080/v1"
        );
        assert!(normalize_base_url("http://example.com/v1").is_err());
        assert!(normalize_base_url("https://user:pass@example.com/v1").is_err());
        assert_eq!(
            chat_completions_path("https://my-res.openai.azure.com"),
            "/openai/v1/chat/completions"
        );
    }
}
