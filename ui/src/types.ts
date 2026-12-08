export type NetworkMode = "auto" | "strict" | "fast" | "compat";

export interface AppConfig {
  mode: NetworkMode;
  port: number;
  doh_enabled: boolean;
  auto_connect: boolean;
  start_with_windows: boolean;
  animations: boolean;
  bypass_domains: string[];
  force_fragment_domains: string[];
  game_mode_enabled: boolean;
  game_apps: string[];
  language: "tr" | "en";
  theme: "light" | "dark";
  ipv6_happy_eyeballs: boolean;
}

export interface ConnectionEvent {
  timestamp: number;
  host: string;
  strategy: string;
  ok: boolean;
  latency_ms: number;
  note: string;
}

export interface TelemetrySnapshot {
  uptime_sec: number;
  mode: string;
  doh_enabled: boolean;
  tunnel_ready: boolean;
  active_connections: number;
  total_connections: number;
  bytes_up: number;
  bytes_down: number;
  bps_up: number;
  bps_down: number;
  sparkline_down: number[];
  sparkline_up: number[];
  direct_count: number;
  tcp_frag_count: number;
  tls_record_count: number;
  tunnel_count: number;
  failed_count: number;
  doh_hits: number;
  doh_fallbacks: number;
  cached_hosts: number;
  events: ConnectionEvent[];
}

export interface ServiceStatus {
  version: string;
  connected: boolean;
  port: number;
  game_mode_active: boolean;
  game_mode_available: boolean;
  startup_enabled: boolean;
  config: AppConfig;
  telemetry: TelemetrySnapshot | null;
}

export interface DiagnosticTarget {
  name: string;
  url: string;
  ok: boolean;
  status_code: number;
  latency_ms: number;
  detail: string;
}

export interface RunningApp {
  exe_name: string;
  title: string;
}

export interface UpdateInfo {
  current_version: string;
  latest_version: string;
  update_available: boolean;
  download_url: string;
  notes: string;
}
