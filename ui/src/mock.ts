import { DiagnosticTarget, RunningApp, ServiceStatus } from "./types";

export const isTauriRuntime = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export const MOCK_STATUS: ServiceStatus = {
  version: "3.0.0",
  connected: true,
  port: 11893,
  game_mode_active: false,
  game_mode_available: true,
  startup_enabled: true,
  config: {
    mode: "auto",
    port: 11893,
    doh_enabled: true,
    auto_connect: false,
    start_with_windows: true,
    animations: true,
    bypass_domains: ["turkiye.gov.tr", "garantibbva.com.tr"],
    force_fragment_domains: [
      "discord.com",
      "discordapp.com",
      "roblox.com",
      "rbxcdn.com",
      "wattpad.com",
      "pastebin.com",
    ],
    game_mode_enabled: false,
    game_apps: ["RobloxPlayerBeta.exe", "Discord.exe", "steam.exe"],
    language: "tr",
    theme: "light",
    ipv6_happy_eyeballs: true,
  },
  telemetry: {
    uptime_sec: 1482,
    mode: "auto",
    doh_enabled: true,
    tunnel_ready: true,
    active_connections: 14,
    total_connections: 186,
    bytes_up: 14_200_000,
    bytes_down: 184_500_000,
    bps_up: 420_000,
    bps_down: 14_820_000,
    sparkline_down: [
      1800000, 3200000, 2900000, 6100000, 9400000, 7800000, 12400000, 15200000,
      11800000, 13900000, 16400000, 14820000,
    ],
    sparkline_up: [120000, 240000, 310000, 420000],
    direct_count: 118,
    tcp_frag_count: 54,
    tls_record_count: 8,
    tunnel_count: 6,
    failed_count: 0,
    doh_hits: 42,
    doh_fallbacks: 0,
    cached_hosts: 29,
    events: [
      { timestamp: 1796690340, host: "gateway.discord.gg", strategy: "tcp_frag", ok: true, latency_ms: 142, note: "DoH" },
      { timestamp: 1796690338, host: "www.roblox.com", strategy: "tcp_frag", ok: true, latency_ms: 218, note: "DoH" },
      { timestamp: 1796690334, host: "static.wattpad.com", strategy: "tunnel", ok: true, latency_ms: 278, note: "MASQUE" },
      { timestamp: 1796690330, host: "store.steampowered.com", strategy: "direct", ok: true, latency_ms: 94, note: "" },
      { timestamp: 1796690326, host: "cdn.discordapp.com", strategy: "tls_record", ok: true, latency_ms: 168, note: "DoH" },
    ],
  },
};

export const MOCK_DIAG: DiagnosticTarget[] = [
  { name: "Discord", url: "https://discord.com/api/v10/gateway", ok: true, status_code: 200, latency_ms: 184, detail: "HTTP 200" },
  { name: "Roblox", url: "https://www.roblox.com/", ok: true, status_code: 200, latency_ms: 268, detail: "HTTP 200" },
  { name: "Steam Store", url: "https://store.steampowered.com/", ok: true, status_code: 200, latency_ms: 112, detail: "HTTP 200" },
  { name: "Epic Games", url: "https://store.epicgames.com/", ok: true, status_code: 200, latency_ms: 146, detail: "HTTP 200" },
  { name: "Cloudflare DoH", url: "https://1.1.1.1/dns-query", ok: true, status_code: 200, latency_ms: 24, detail: "HTTP 200" },
];

export const MOCK_APPS: RunningApp[] = [
  { exe_name: "Discord.exe", title: "Discord" },
  { exe_name: "RobloxPlayerBeta.exe", title: "Roblox" },
  { exe_name: "chrome.exe", title: "Google Chrome" },
];
