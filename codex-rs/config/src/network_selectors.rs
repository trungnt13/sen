use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use codex_http_client::is_non_public_ip;
use std::net::IpAddr;
use std::net::Ipv6Addr;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobalWildcard {
    Allow,
    Reject,
}

/// Validate and normalize an allow selector using the proxy matcher's syntax.
pub fn canonical_allow_pattern(pattern: &str) -> Result<String> {
    let host = canonical_pattern(pattern, GlobalWildcard::Allow)?;
    // A wildcard in a stripped port still disqualifies this rule from the local-binding
    // exception. Retain a wildcard port in the comparison key for that case.
    if pattern.contains(['*', '?']) && !host.contains(['*', '?']) && is_local_literal(&host) {
        return Ok(if host.contains(':') {
            format!("[{host}]:*")
        } else {
            format!("{host}:*")
        });
    }
    Ok(host)
}

/// Validate and normalize a deny selector, including the restriction on global wildcards.
pub fn canonical_deny_pattern(pattern: &str) -> Result<String> {
    canonical_pattern(pattern, GlobalWildcard::Reject).map(restrictive_pattern_identity)
}

/// Review rules allow global wildcards and, like denials, compare unscoped IPv6 literals by address.
pub fn canonical_review_pattern(pattern: &str) -> Result<String> {
    canonical_pattern(pattern, GlobalWildcard::Allow).map(restrictive_pattern_identity)
}

fn restrictive_pattern_identity(pattern: String) -> String {
    match pattern.parse::<Ipv6Addr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => pattern,
    }
}

fn canonical_pattern(pattern: &str, global_wildcard: GlobalWildcard) -> Result<String> {
    let pattern = validated_pattern(pattern, global_wildcard)?;
    // Subdomains-only selectors compile to one byte glob with this prefix. Treat the
    // explicitly written glob as the same selector for list/constraint comparisons.
    if let Some(domain) = pattern.strip_prefix("?*.") {
        return Ok(format!("*.{domain}"));
    }
    Ok(pattern)
}

fn validated_pattern(pattern: &str, global_wildcard: GlobalWildcard) -> Result<String> {
    if global_wildcard == GlobalWildcard::Reject && is_global_wildcard_domain_pattern(pattern) {
        bail!(
            "unsupported global wildcard domain pattern \"*\"; use exact hosts or scoped wildcards like *.example.com or **.example.com"
        );
    }
    let raw = pattern.trim();
    ensure!(
        !raw.contains(['{', '}', '\\', '/']) && !raw.chars().any(char::is_whitespace),
        "unsupported domain pattern syntax: {pattern}"
    );
    let host = raw
        .strip_prefix("**.")
        .or_else(|| raw.strip_prefix("*."))
        .unwrap_or(raw);
    ensure!(
        !host.contains("**"),
        "unsupported repeated wildcard: {pattern}"
    );
    if host.contains(['[', ']']) {
        let literal = host.strip_prefix('[').and_then(|s| s.split_once(']'));
        ensure!(
            literal.is_some_and(|(ip, suffix)| {
                let normalized = normalize_dns_host_or_ip_literal(ip);
                let unscoped = normalized.split('%').next().unwrap_or_default();
                !ip.contains(['[', ']'])
                    && (normalized == "*" || unscoped.parse::<Ipv6Addr>().is_ok())
                    && !suffix.contains(['[', ']'])
                    && (suffix.chars().all(|c| c == '.') || suffix.starts_with(':'))
            }),
            "brackets are only supported for IPv6 literals or [*]: {pattern}"
        );
    }
    let pattern = normalize_pattern(pattern);
    ensure!(
        !matches!(pattern.as_str(), "" | "*." | "**."),
        "domain pattern is empty"
    );
    Ok(pattern)
}

/// Normalize host fragments for policy matching (trim whitespace, strip ports/brackets, lowercase).
pub fn normalize_host(host: &str) -> String {
    let host = host.trim();
    if host.starts_with('[')
        && let Some(end) = host.find(']')
    {
        return normalize_dns_host_or_ip_literal(&host[1..end]);
    }

    // The proxy stack should typically hand us a host without a port, but be
    // defensive and strip `:port` when there is exactly one `:`.
    if host.bytes().filter(|b| *b == b':').count() == 1 {
        let host = host.split(':').next().unwrap_or_default();
        return normalize_dns_host_or_ip_literal(host);
    }

    // Avoid mangling unbracketed IPv6 literals, but strip trailing dots so fully qualified domain
    // names are treated the same as their dotless variants.
    normalize_dns_host_or_ip_literal(host)
}

fn normalize_dns_host_or_ip_literal(host: &str) -> String {
    let host = host.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    if let Some(ip) = normalize_ip_literal(host) {
        return ip;
    }
    host.to_string()
}

pub(crate) fn unscoped_ip_literal(host: &str) -> Option<&str> {
    let (ip, _) = host.split_once('%')?;
    ip.parse::<IpAddr>().ok()?;
    Some(ip)
}

fn normalize_ip_literal(host: &str) -> Option<String> {
    if host.parse::<IpAddr>().is_ok() {
        return Some(host.to_string());
    }
    for delimiter in ["%25", "%"] {
        if let Some((ip, scope)) = host.split_once(delimiter)
            && ip.parse::<IpAddr>().is_ok()
        {
            return Some(format!("{ip}%{scope}"));
        }
    }
    None
}

fn normalize_pattern(pattern: &str) -> String {
    let pattern = pattern.trim();
    if pattern == "*" {
        return "*".to_string();
    }

    let (prefix, remainder) = if let Some(domain) = pattern.strip_prefix("**.") {
        ("**.", domain)
    } else if let Some(domain) = pattern.strip_prefix("*.") {
        ("*.", domain)
    } else {
        ("", pattern)
    };

    let remainder = normalize_host(remainder);
    if prefix.is_empty() {
        remainder
    } else {
        format!("{prefix}{remainder}")
    }
}

pub(crate) fn is_global_wildcard_domain_pattern(pattern: &str) -> bool {
    let normalized = normalize_pattern(pattern);
    expand_domain_pattern(&normalized)
        .iter()
        .any(|candidate| candidate == "*")
}

fn expand_domain_pattern(pattern: &str) -> Vec<String> {
    let pattern = pattern.trim();
    let Some(domain) = pattern
        .strip_prefix("**.")
        .or_else(|| pattern.strip_prefix("*."))
    else {
        return vec![pattern.to_string()];
    };
    let domain = domain.trim();
    if domain.is_empty() {
        return vec![String::new()];
    }
    if pattern.starts_with("**.") {
        vec![domain.to_string(), format!("?*.{domain}")]
    } else {
        vec![format!("?*.{domain}")]
    }
}

// Only the latest star needs retrying: it can absorb any extension that an earlier star could.
// Its retry position advances monotonically, bounding work by O(pattern length * host length).

pub(crate) fn is_local_literal(host: &str) -> bool {
    let unscoped = unscoped_ip_literal(host).unwrap_or(host);
    host == "localhost" || unscoped.parse::<IpAddr>().is_ok_and(is_non_public_ip)
}
