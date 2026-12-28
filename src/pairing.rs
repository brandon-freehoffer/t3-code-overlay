//! Turns whatever the user pastes from T3 Code into a server address and a one-time code.
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingTarget {
    /// Origin with a trailing slash, such as `http://127.0.0.1:3773/`.
    pub base_url: String,
    pub credential: String,
}

fn token(url: &Url) -> Option<String> {
    let from = |s: &str| {
        url::form_urlencoded::parse(s.as_bytes())
            .find(|(k, v)| k == "token" && !v.trim().is_empty())
            .map(|(_, v)| v.trim().to_string())
    };
    url.fragment()
        .and_then(from)
        .or_else(|| url.query().and_then(from))
}

fn origin(url: &Url) -> Result<String, String> {
    let scheme = match url.scheme() {
        "http" | "ws" => "http",
        "https" | "wss" => "https",
        other => return Err(format!("“{other}” links aren't supported here.")),
    };
    let host = url.host_str().ok_or("That link has no server address.")?;
    Ok(match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}/"),
        None => format!("{scheme}://{host}/"),
    })
}

pub fn parse(input: &str) -> Result<PairingTarget, String> {
    const HELP: &str = "Paste the whole pairing link from T3 Code. It looks like http://127.0.0.1:3773/pair#token=…";
    let url = Url::parse(input.trim()).map_err(|_| HELP.to_string())?;
    let query = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    // `t3code://pair?pairingUrl=…` wraps an ordinary pairing link.
    if url.scheme().starts_with("t3code") && url.host_str() == Some("pair") {
        let inner = query("pairingUrl").ok_or(HELP)?;
        if inner.starts_with("t3code") {
            return Err(HELP.into());
        }
        return parse(&inner);
    }
    let credential = token(&url).ok_or(HELP)?;
    // Hosted links (`https://app.t3.codes/pair?host=…#token=…`) name the real server in `host`.
    if let Some(host) = query("host") {
        let host = if host.contains("://") { host } else { format!("https://{host}") };
        let server = Url::parse(&host).map_err(|_| HELP.to_string())?;
        return Ok(PairingTarget { base_url: origin(&server)?, credential });
    }
    Ok(PairingTarget { base_url: origin(&url)?, credential })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> (String, String) {
        let t = parse(input).unwrap();
        (t.base_url, t.credential)
    }

    #[test]
    fn reads_every_link_shape_t3_prints() {
        let want = ("http://127.0.0.1:3773/".to_string(), "ABC234".to_string());
        assert_eq!(ok("  http://127.0.0.1:3773/pair#token=ABC234\n"), want);
        assert_eq!(ok("http://127.0.0.1:3773/pair?token=ABC234"), want);
        assert_eq!(
            ok("t3code://pair?pairingUrl=http%3A%2F%2F127.0.0.1%3A3773%2Fpair%23token%3DABC234"),
            want
        );
        assert_eq!(
            ok("https://app.t3.codes/pair?host=box.tail1.ts.net#token=ABC234"),
            ("https://box.tail1.ts.net/".into(), "ABC234".into())
        );
    }

    #[test]
    fn rejects_links_without_a_code_or_server() {
        for bad in ["", "ABC234", "http://127.0.0.1:3773/pair", "file:///x#token=A", "t3code://pair"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
