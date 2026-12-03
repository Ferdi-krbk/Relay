"""Zero-DNS Proxy Auto-Configuration (PAC) generator.

Never emits `isInNet()`, because Windows/Chrome PAC engines trigger a synchronous
system DNS query for `isInNet()`, which stalls or bypasses ISP DNS-blocked domains.
"""
from __future__ import annotations

from typing import Iterable

from relay.core.config import STRICT_DIRECT_DOMAINS, sanitize_domain


def generate_pac(
    port: int,
    bypass_domains: Iterable[str] = (),
    proxy_domains: Iterable[str] = (),
) -> bytes:
    """Build a fast, zero-DNS PAC script routing HTTPS, WSS, and HTTP via 127.0.0.1:port.

    When `proxy_domains` is provided (Smart Split mode), ONLY those domains route through
    Relay and every other site returns `DIRECT` — preserving 100% native bandwidth (1 Gbps+),
    0 ms proxy overhead, and native QUIC/HTTP3 on all unblocked sites and speed tests.
    When `proxy_domains` is empty (Strict / fallback mode), all traffic routes through Relay
    except `STRICT_DIRECT_DOMAINS` and `bypass_domains`.
    """
    if not 1 <= port <= 65535:
        raise ValueError(f"Invalid proxy port: {port}")

    cleaned_bypass = sorted(
        {
            d
            for d in (
                sanitize_domain(item)
                for item in (bypass_domains if proxy_domains else (*STRICT_DIRECT_DOMAINS, *bypass_domains))
            )
            if d
        }
    )
    bypass_clause = ""
    if cleaned_bypass:
        checks = (f'(host === "{domain}" || dnsDomainIs(host, ".{domain}"))' for domain in cleaned_bypass)
        bypass_clause = "if (" + " || ".join(checks) + ') return "DIRECT"; '

    cleaned_proxy = sorted({d for d in (sanitize_domain(item) for item in proxy_domains) if d})
    if cleaned_proxy:
        p_checks = (f'(host === "{domain}" || dnsDomainIs(host, ".{domain}"))' for domain in cleaned_proxy)
        route_clause = (
            "if (" + " || ".join(p_checks) + f') return "PROXY 127.0.0.1:{port}; DIRECT"; '
            'return "DIRECT";'
        )
    else:
        route_clause = f'return "PROXY 127.0.0.1:{port}; DIRECT";'

    script = (
        "function FindProxyForURL(url, host) {"
        'host = host.toLowerCase().replace(/\\.$/, ""); '
        'if (isPlainHostName(host) || host === "localhost" || host === "127.0.0.1" || host === "::1" || host === "[::1]" || '
        '/^(10\\.|127\\.|192\\.168\\.|172\\.(1[6-9]|2\\d|3[01])\\.)/.test(host)) return "DIRECT"; '
        "var proto = url.substring(0, 6).toLowerCase(); "
        'if (proto !== "https:" && proto !== "wss://" && proto.substring(0, 5) !== "http:") return "DIRECT"; '
        + bypass_clause
        + route_clause
        + "}"
    )
    return script.encode("utf-8")
