/// Case-insensitive exact or subdomain matcher.
pub fn domain_matches(host: &str, patterns: &[String]) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    for pat in patterns {
        let p = pat.trim().trim_start_matches("*.").trim_matches('.').to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        if h == p || (h.len() > p.len() && h.ends_with(&p) && h.as_bytes()[h.len() - p.len() - 1] == b'.') {
            return true;
        }
    }
    false
}

pub fn domain_matches_static(host: &str, patterns: &[&str]) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    for &pat in patterns {
        let p = pat.trim().trim_matches('.');
        if h == p || (h.len() > p.len() && h.ends_with(p) && h.as_bytes()[h.len() - p.len() - 1] == b'.') {
            return true;
        }
    }
    false
}

/// Zero-DNS PAC script generator (never calls `isInNet()` or `dnsResolve()` so browsers never stall).
pub fn generate_pac(port: u16, bypass_domains: &[String]) -> String {
    let mut bypass_checks = String::new();
    for d in bypass_domains {
        let clean = d.trim().trim_matches('.').to_ascii_lowercase();
        if clean.is_empty() || clean.contains('"') || clean.contains('\\') {
            continue;
        }
        bypass_checks.push_str(&format!(
            "  if (h === \"{clean}\" || dnsDomainIs(h, \".{clean}\")) return \"DIRECT\";\n"
        ));
    }

    format!(
        r#"function FindProxyForURL(url, host) {{
  var h = (host || "").toLowerCase();
  if (
    isPlainHostName(h) ||
    h === "localhost" ||
    h === "127.0.0.1" ||
    h === "::1" ||
    h.indexOf("127.") === 0 ||
    h.indexOf("10.") === 0 ||
    h.indexOf("192.168.") === 0 ||
    h.indexOf("169.254.") === 0 ||
    dnsDomainIs(h, ".local") ||
    dnsDomainIs(h, ".lan") ||
    dnsDomainIs(h, ".internal")
  ) {{
    return "DIRECT";
  }}
{bypass_checks}  return "PROXY 127.0.0.1:{port}; DIRECT";
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_matching_exact_and_subdomain() {
        let list = vec!["discord.com".to_string(), "roblox.com".to_string()];
        assert!(domain_matches("discord.com", &list));
        assert!(domain_matches("gateway.discord.com", &list));
        assert!(!domain_matches("notdiscord.com", &list));
        assert!(!domain_matches("discord.com.evil.org", &list));
    }

    #[test]
    fn pac_has_no_dns_calls_and_includes_bypass() {
        let pac = generate_pac(11893, &["bank.com.tr".to_string()]);
        assert!(!pac.contains("isInNet"));
        assert!(!pac.contains("dnsResolve"));
        assert!(pac.contains("PROXY 127.0.0.1:11893; DIRECT"));
        assert!(pac.contains("bank.com.tr"));
    }
}
