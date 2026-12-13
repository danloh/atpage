//! Canonical link form for deduplicating link entries on a page.

/// Query parameters that only track the visit (dropped when comparing links).
fn is_tracking(param: &str) -> bool {
    let key = param.split('=').next().unwrap_or("").to_ascii_lowercase();
    key.starts_with("utm_") || matches!(key.as_str(), "fbclid" | "gclid" | "igshid" | "mc_eid")
}

/// Validates and normalizes an authority (`host` or `host:port`), stripping
/// `default_port`. Rejects userinfo, backslashes, whitespace, control
/// characters, empty hosts, and invalid ports.
fn normalize_authority(authority: &str, default_port: u16) -> Option<String> {
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '@')
    {
        return None;
    }
    let lower = authority.to_ascii_lowercase();
    let (host, port) = if lower.starts_with('[') {
        let close = lower.find(']')?;
        let host = &lower[..=close];
        if host.len() <= 2 {
            return None;
        }
        let rest = &lower[close + 1..];
        if rest.is_empty() {
            (host, None)
        } else {
            (host, Some(rest.strip_prefix(':')?))
        }
    } else if let Some((h, p)) = lower.split_once(':') {
        (h, Some(p))
    } else {
        (lower.as_str(), None)
    };
    if host.is_empty() {
        return None;
    }
    match port {
        None => Some(host.to_owned()),
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num: u16 = p.parse().ok()?;
            if num == default_port {
                Some(host.to_owned())
            } else {
                Some(format!("{host}:{num}"))
            }
        }
    }
}

/// Canonical form of an http(s) URL, or `None` for anything else.
///
/// Lowercases the scheme and host, drops the default port, the fragment and
/// tracking parameters (`utm_*`, `fbclid`, `gclid`, `igshid`, `mc_eid`), and
/// writes an empty path as `/`. The path and the remaining query are kept as
/// they are (servers may treat case, order and trailing slashes as
/// meaningful), so different spellings of one page may still differ.
pub fn canonical_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let host = normalize_authority(authority, default_port)?;
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let mut out = format!(
        "{scheme}://{host}{}",
        if path.is_empty() { "/" } else { path }
    );
    let kept: Vec<&str> = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter(|p| !p.is_empty() && !is_tracking(p))
        .collect();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    Some(out)
}
