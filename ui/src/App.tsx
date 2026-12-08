import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  Activity,
  ArrowRight,
  ArrowUpRight,
  Check,
  Copy,
  FolderOpen,
  Gamepad2,
  Globe,
  Laptop,
  Loader2,
  Minus,
  Moon,
  Plus,
  Radar,
  RefreshCw,
  Shield,
  SlidersHorizontal,
  Sparkles,
  Sun,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import { CeramicSwitch } from "./components/CeramicSwitch";
import { Sparkline } from "./components/Sparkline";
import { isTauriRuntime, MOCK_APPS, MOCK_DIAG, MOCK_STATUS } from "./mock";
import {
  AppConfig,
  DiagnosticTarget,
  NetworkMode,
  RunningApp,
  ServiceStatus,
  UpdateInfo,
} from "./types";
import { STRINGS } from "./i18n";

const MODES: NetworkMode[] = ["auto", "strict", "fast", "compat"];
const TAB_ICONS = [Shield, Radar, SlidersHorizontal, Activity];

type ActivityFilter = "all" | "dpi" | "tunnel" | "direct" | "failed";

function fmtSpeed(bps: number): string {
  if (bps < 1024) return `${bps} B/s`;
  if (bps < 1024 * 1024) return `${(bps / 1024).toFixed(1)} KB/s`;
  return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
}

function fmtBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function fmtUptime(secs: number): string {
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  const s = secs % 60;
  if (h > 0) return `${h}s ${String(m).padStart(2, "0")}d`;
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function fmtClock(ts: number): string {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  return d.toTimeString().slice(0, 8);
}

function cleanDomain(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, "")
    .replace(/\/.*$/, "")
    .replace(/:\d+$/, "")
    .trim();
}

function addUniqueCI(list: string[], item: string): string[] | null {
  const trimmed = item.trim();
  if (!trimmed) return null;
  if (list.some((x) => x.toLowerCase() === trimmed.toLowerCase())) return null;
  return [...list, trimmed];
}

export default function App() {
  const inTauri = isTauriRuntime();
  const [status, setStatus] = useState<ServiceStatus | null>(inTauri ? null : MOCK_STATUS);
  const [tab, setTab] = useState(0);
  const [tabDir, setTabDir] = useState<"right" | "left">("right");
  const [busy, setBusy] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [gameBusy, setGameBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [flushedToast, setFlushedToast] = useState(false);
  const [copiedEndpoint, setCopiedEndpoint] = useState(false);
  const [peakBps, setPeakBps] = useState(inTauri ? 0 : 16_400_000);

  // Cinema choreography states (skip splash intro when reopening from system tray)
  const isReopen =
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).get("reopen") === "1";
  const [showIntro, setShowIntro] = useState(inTauri && !isReopen);
  const [isHiding, setIsHiding] = useState(false);
  const [rippleKey, setRippleKey] = useState(0);
  const wasConnectedRef = useRef(!inTauri);

  // Diagnostics & Update
  const [diagBusy, setDiagBusy] = useState(false);
  const [diagResults, setDiagResults] = useState<DiagnosticTarget[]>(inTauri ? [] : MOCK_DIAG);
  const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);
  const [updateDismissed, setUpdateDismissed] = useState(false);

  // Rules & Activity
  const [forceInput, setForceInput] = useState("");
  const [bypassInput, setBypassInput] = useState("");
  const [gameInput, setGameInput] = useState("");
  const [runningApps, setRunningApps] = useState<RunningApp[]>(inTauri ? [] : MOCK_APPS);
  const [scanningApps, setScanningApps] = useState(false);
  const [actFilter, setActFilter] = useState<ActivityFilter>("all");

  useEffect(() => {
    if (!inTauri) return;

    invoke<ServiceStatus>("get_status")
      .then((s) => {
        setStatus(s);
        wasConnectedRef.current = s.connected;
      })
      .catch((e) => setError(String(e)));

    invoke<UpdateInfo>("check_updates")
      .then((u) => {
        if (u.update_available) setUpdateInfo(u);
      })
      .catch(() => {});

    const introTimer = isReopen ? null : setTimeout(() => setShowIntro(false), 880);
    const unlistenShownPromise = listen("relay://shown", () => setIsHiding(false));
    const unlistenPromise = listen<ServiceStatus>("relay://status", (event) => {
      const next = event.payload;
      setStatus(next);
      if (next.connected && !wasConnectedRef.current) {
        setRippleKey((k) => k + 1);
      }
      if (!next.connected) {
        setPeakBps(0);
      } else if (next.telemetry && next.telemetry.bps_down > 0) {
        setPeakBps((prev) => Math.max(prev, next.telemetry!.bps_down));
      }
      wasConnectedRef.current = next.connected;
    });

    return () => {
      if (introTimer) clearTimeout(introTimer);
      unlistenPromise.then((u) => u());
      unlistenShownPromise.then((u) => u());
    };
  }, [inTauri, isReopen]);

  useEffect(() => {
    if (tab === 2 && inTauri) {
      invoke<RunningApp[]>("list_running_apps")
        .then(setRunningApps)
        .catch(() => {});
    }
  }, [tab, inTauri]);

  const cfg = status?.config;
  const lang = cfg?.language === "en" ? "en" : "tr";
  const t = STRINGS[lang];
  const isDark = cfg?.theme === "dark";
  const motion = cfg?.animations ?? true;

  useEffect(() => {
    document.documentElement.classList.toggle("dark", isDark);
  }, [isDark]);

  function switchTab(nextIdx: number) {
    if (nextIdx === tab) return;
    setTabDir(nextIdx > tab ? "right" : "left");
    setTab(nextIdx);
  }

  function requestHide() {
    if (!inTauri || isHiding) return;
    if (!motion) {
      invoke("hide_to_tray");
      return;
    }
    setIsHiding(true);
    setTimeout(() => invoke("hide_to_tray"), 225);
  }

  async function saveConfig(patch: Partial<AppConfig>) {
    if (!cfg || !status) return;
    setError(null);
    if (!inTauri) {
      setStatus({ ...status, config: { ...cfg, ...patch } });
      return;
    }
    try {
      const next = await invoke<ServiceStatus>("update_config", {
        config: { ...cfg, ...patch },
      });
      setStatus(next);
    } catch (e) {
      setError(String(e));
    }
  }

  async function toggleConnect() {
    if (busy || !status) return;
    const isDisc = status.connected;
    if (!inTauri) {
      if (!isDisc) setRippleKey((k) => k + 1);
      setStatus({
        ...status,
        connected: !isDisc,
        telemetry: status.telemetry
          ? {
              ...status.telemetry,
              bps_down: isDisc ? 0 : 14_820_000,
              uptime_sec: isDisc ? 0 : 1482,
            }
          : null,
      });
      return;
    }
    setBusy(true);
    setDisconnecting(isDisc);
    setError(null);
    try {
      const next = await invoke<ServiceStatus>(isDisc ? "disconnect" : "connect");
      if (next.connected && !isDisc) setRippleKey((k) => k + 1);
      if (!next.connected) setPeakBps(0);
      setStatus(next);
      wasConnectedRef.current = next.connected;
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
      setDisconnecting(false);
    }
  }

  async function toggleGameMode(enable: boolean) {
    if (gameBusy || !status) return;
    if (!inTauri) {
      setStatus({ ...status, game_mode_active: enable });
      return;
    }
    setGameBusy(true);
    setError(null);
    try {
      const next = await invoke<ServiceStatus>("set_game_mode", { enable });
      setStatus(next);
    } catch (e) {
      setError(String(e));
    } finally {
      setGameBusy(false);
    }
  }

  async function handleFlush() {
    if (inTauri) await invoke("flush_caches", { clearPersisted: false });
    setFlushedToast(true);
    setTimeout(() => setFlushedToast(false), 1500);
  }

  async function handleRunDiag() {
    if (!inTauri) {
      setDiagBusy(true);
      setTimeout(() => {
        setDiagResults(MOCK_DIAG);
        setDiagBusy(false);
      }, 450);
      return;
    }
    setDiagBusy(true);
    setError(null);
    try {
      const res = await invoke<DiagnosticTarget[]>("run_diagnostics");
      setDiagResults(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setDiagBusy(false);
    }
  }

  async function refreshRunningApps() {
    setScanningApps(true);
    if (inTauri) {
      const apps = await invoke<RunningApp[]>("list_running_apps").catch(() => []);
      setRunningApps(apps);
    }
    setTimeout(() => setScanningApps(false), 380);
  }

  function copyEndpoint() {
    navigator.clipboard?.writeText(endpoint).catch(() => {});
    setCopiedEndpoint(true);
    setTimeout(() => setCopiedEndpoint(false), 1400);
  }

  const tel = status?.telemetry;
  const connected = status?.connected ?? false;
  const modeIndex = Math.max(0, MODES.indexOf(cfg?.mode ?? "auto"));
  const endpoint = `127.0.0.1:${status?.port ?? 11893}`;
  const currentMode = cfg?.mode ?? "auto";

  const heroText = busy
    ? disconnecting
      ? t.heroDisconnecting
      : t.heroConnecting
    : connected
    ? t.heroActive
    : t.heroReady;

  const filteredEvents = useMemo(() => {
    const list = tel?.events ?? [];
    if (actFilter === "all") return list;
    if (actFilter === "dpi") return list.filter((e) => e.strategy === "tcp_frag" || e.strategy === "tls_record");
    if (actFilter === "tunnel") return list.filter((e) => e.strategy === "tunnel");
    if (actFilter === "direct") return list.filter((e) => e.strategy === "direct");
    return list.filter((e) => e.strategy === "failed");
  }, [tel?.events, actFilter]);

  const diagSummary = useMemo(() => {
    if (diagResults.length === 0) return null;
    const okList = diagResults.filter((d) => d.ok);
    const avg =
      okList.length > 0
        ? Math.round(okList.reduce((acc, d) => acc + d.latency_ms, 0) / okList.length)
        : 0;
    return { ok: okList.length, total: diagResults.length, avg };
  }, [diagResults]);

  const unaddedRunningApps = useMemo(() => {
    const existing = new Set((cfg?.game_apps ?? []).map((x) => x.toLowerCase()));
    return runningApps.filter((a) => !existing.has(a.exe_name.toLowerCase()));
  }, [runningApps, cfg?.game_apps]);

  return (
    <div
      className={`relative w-full h-full rounded-[20px] border flex flex-col overflow-hidden select-none ${
        isHiding ? "anim-shell-hide" : motion ? "anim-shell-open" : ""
      }`}
      style={{
        background: "linear-gradient(180deg, var(--canvas) 0%, var(--canvas-2) 100%)",
        borderColor: "var(--outer-border)",
      }}
    >
      {/* Tactile ceramic surface grain overlay */}
      <div className="pointer-events-none absolute inset-0 ceramic-grain z-0" />

      {/* Ambient warm studio light blooming softly when connected */}
      <div
        className="pointer-events-none absolute inset-0 transition-opacity duration-700 z-0"
        style={{
          opacity: connected ? 1 : 0,
          background:
            "radial-gradient(ellipse 65% 58% at 84% 8%, var(--ambient-glow), transparent 72%)",
        }}
      />

      {/* Crisp 1px top specular highlight */}
      <div
        className="pointer-events-none absolute top-0 left-5 right-5 h-[1px] z-30"
        style={{ background: "var(--top-highlight)" }}
      />

      {/* ==================== HEADER BAR (58px) ==================== */}
      <header
        data-tauri-drag-region
        className={`relative z-20 h-[58px] px-5 flex items-center justify-between shrink-0 ${
          motion && showIntro ? "anim-stagger-header" : ""
        }`}
      >
        {/* Left Brand + Live Status Dot */}
        <div data-tauri-drag-region className="flex items-center gap-2.5">
          <img
            src="/relay-icon.png"
            alt="Relay"
            draggable={false}
            data-tauri-drag-region
            className="w-[28px] h-[28px] rounded-[8px] object-cover shrink-0 transition-transform duration-200 ease-spring hover:scale-105"
            style={{
              boxShadow: isDark
                ? "0 0 0 1px rgba(255,255,255,0.12), 0 3px 10px rgba(0,0,0,0.45)"
                : "0 1px 2px rgba(21,19,17,0.22), 0 4px 10px -2px rgba(21,19,17,0.18)",
            }}
          />
          <div data-tauri-drag-region className="flex items-center gap-2">
            <span
              data-tauri-drag-region
              className="font-display text-[15.5px] font-semibold tracking-[-0.025em]"
              style={{ color: "var(--ink)" }}
            >
              Relay
            </span>
            {connected && tab !== 0 && (
              <span className="relative flex w-[6px] h-[6px]">
                {motion && (
                  <span
                    className="anim-live-breath absolute inset-0 rounded-full"
                    style={{ background: "var(--vermilion)" }}
                  />
                )}
                <span
                  className="relative inline-flex w-[6px] h-[6px] rounded-full"
                  style={{ background: "var(--vermilion)" }}
                />
              </span>
            )}
          </div>
        </div>

        {/* Center Recessed Segmented Navigation (4 Tabs w/ Icons + Spring Floating Pill) */}
        <nav
          className="relative h-[34px] p-[3px] rounded-[11px] grid grid-cols-4 w-[328px]"
          style={{
            background: "var(--recess)",
            boxShadow: "var(--recess-shadow)",
          }}
        >
          <div
            className="absolute top-[3px] bottom-[3px] left-[3px] rounded-[8px] transition-transform duration-300 ease-spring"
            style={{
              width: "calc((100% - 6px) / 4)",
              background: "var(--pill-active)",
              boxShadow: "var(--pill-shadow)",
              transform: `translateX(${tab * 100}%)`,
            }}
          />
          {t.tabs.map((label, idx) => {
            const Icon = TAB_ICONS[idx];
            const active = tab === idx;
            return (
              <button
                key={label}
                onClick={() => switchTab(idx)}
                className="relative z-10 flex items-center justify-center gap-1.5 text-[11.5px] transition-colors duration-150 cursor-pointer"
                style={{
                  fontWeight: active ? 600 : 500,
                  color: active ? "var(--ink)" : "var(--ink-soft)",
                }}
              >
                <Icon
                  size={12.5}
                  strokeWidth={active ? 2.1 : 1.75}
                  style={{ color: active ? "var(--vermilion)" : "var(--ink-muted)" }}
                />
                <span>{label}</span>
              </button>
            );
          })}
        </nav>

        {/* Right Controls: Discreet Utility & Window Buttons */}
        <div className="flex items-center gap-1">
          <button
            onClick={() => saveConfig({ language: lang === "tr" ? "en" : "tr" })}
            className="h-7 px-1.5 rounded-[8px] font-mono-tab text-[10px] font-semibold tracking-wide flex items-center justify-center transition-all duration-150 hover:bg-[var(--recess)] hover:text-[var(--ink)] active:scale-92 cursor-pointer"
            style={{ color: "var(--ink-muted)" }}
            title="TR / EN"
          >
            {lang.toUpperCase()}
          </button>
          <button
            onClick={() => saveConfig({ theme: isDark ? "light" : "dark" })}
            className="w-7 h-7 rounded-[8px] flex items-center justify-center transition-all duration-150 hover:bg-[var(--recess)] hover:text-[var(--ink)] active:scale-92 cursor-pointer"
            style={{ color: "var(--ink-muted)" }}
            title={isDark ? "Açık Tema" : "Koyu Tema"}
          >
            {isDark ? <Sun size={13.5} strokeWidth={1.9} /> : <Moon size={13.5} strokeWidth={1.9} />}
          </button>
          <div className="w-[1px] h-3.5 mx-0.5" style={{ background: "var(--hairline-strong)" }} />
          <button
            onClick={() => inTauri && invoke("minimize_window")}
            className="w-7 h-7 rounded-[8px] flex items-center justify-center transition-all duration-150 hover:bg-[var(--recess)] hover:text-[var(--ink)] active:scale-92 cursor-pointer"
            style={{ color: "var(--ink-muted)" }}
            aria-label="Küçült"
          >
            <Minus size={14} strokeWidth={1.9} />
          </button>
          <button
            onClick={requestHide}
            className="w-7 h-7 rounded-[8px] flex items-center justify-center transition-all duration-150 hover:bg-[var(--vermilion-soft)] hover:text-[var(--vermilion)] active:scale-92 cursor-pointer"
            style={{ color: "var(--ink-muted)" }}
            aria-label="Tepsiye gizle"
          >
            <X size={14} strokeWidth={1.9} />
          </button>
        </div>

        {/* Hairline bottom divider */}
        <div
          className="absolute bottom-0 left-5 right-5 h-[1px]"
          style={{ background: "var(--hairline)" }}
        />
      </header>

      {/* UPDATE BANNER */}
      {updateInfo && updateInfo.update_available && !updateDismissed && (
        <div
          className="relative z-20 mx-5 mt-2 h-[34px] px-3 rounded-[10px] border flex items-center gap-2 shrink-0 anim-row-in"
          style={{
            background: "var(--vermilion-soft)",
            borderColor: "var(--vermilion-border)",
          }}
        >
          <Sparkles size={13} style={{ color: "var(--vermilion)" }} className="shrink-0" />
          <span className="text-[11px] font-medium truncate flex-1">
            {t.updateText(updateInfo.latest_version, updateInfo.current_version)}
          </span>
          <button
            onClick={() => inTauri && invoke("open_external_url", { url: updateInfo.download_url })}
            className="px-2.5 h-[22px] rounded-[6px] text-[11px] font-semibold text-white flex items-center gap-1 cursor-pointer transition-opacity hover:opacity-90"
            style={{ background: "var(--vermilion)" }}
          >
            <span>{t.download}</span>
            <ArrowUpRight size={11} />
          </button>
          <button
            onClick={() => setUpdateDismissed(true)}
            className="w-[22px] h-[22px] rounded-[6px] flex items-center justify-center cursor-pointer hover:bg-[var(--recess)]"
            style={{ color: "var(--ink-muted)" }}
          >
            <X size={12} />
          </button>
        </div>
      )}

      {/* ==================== TAB CONTENT ==================== */}
      <main
        key={tab}
        className={`relative z-10 flex-1 overflow-hidden ${
          motion ? (tabDir === "right" ? "anim-tab-right" : "anim-tab-left") : ""
        }`}
      >
        {/* ================= TAB 0: BAĞLANTI (OVERVIEW) ================= */}
        {tab === 0 && (
          <div className="h-full px-[26px] pt-[22px] pb-[24px] flex gap-[26px]">
            {/* LEFT HERO COLUMN */}
            <div
              className={`flex-1 h-full flex flex-col ${
                motion && showIntro ? "anim-stagger-left" : ""
              }`}
            >
              {/* Status Eyebrow Pill */}
              <div className="inline-flex items-center gap-2 self-start px-2.5 py-1 rounded-full border"
                   style={{
                     background: connected ? "var(--vermilion-soft)" : "var(--card-subtle)",
                     borderColor: connected ? "var(--vermilion-border)" : "var(--hairline)",
                   }}>
                <span className="relative flex w-[7px] h-[7px]">
                  {connected && motion && (
                    <span
                      className="anim-live-breath absolute inset-0 rounded-full"
                      style={{ background: "var(--vermilion)" }}
                    />
                  )}
                  <span
                    className="relative inline-flex w-[7px] h-[7px] rounded-full transition-colors duration-250"
                    style={{
                      background:
                        error || connected
                          ? "var(--vermilion)"
                          : busy
                          ? "var(--ink)"
                          : "var(--ink-muted)",
                    }}
                  />
                </span>
                <span
                  className="text-[10px] font-semibold tracking-[0.11em] uppercase transition-colors duration-250"
                  style={{ color: connected ? "var(--vermilion)" : "var(--ink-muted)" }}
                >
                  {busy
                    ? disconnecting
                      ? t.disconnecting
                      : t.connecting
                    : connected
                    ? t.activeProtection
                    : t.offline}
                </span>
              </div>

              <div className="h-[14px]" />

              {/* Editorial Display Hero Headline */}
              <h1
                key={heroText}
                className={`font-display text-[40px] font-semibold leading-[1.03] tracking-[-0.038em] whitespace-pre-line ${
                  motion ? "anim-headline" : ""
                }`}
                style={{ color: "var(--ink)" }}
              >
                {heroText}
              </h1>

              <div className="h-[12px]" />

              <p
                className="text-[12.5px] leading-[1.48] max-w-[300px]"
                style={{ color: error ? "var(--vermilion)" : "var(--ink-soft)" }}
              >
                {error ?? (connected ? t.subActive : t.subReady)}
              </p>

              <div className="flex-1" />

              {/* Hardware-Grade 48px Primary CTA */}
              <button
                onClick={toggleConnect}
                disabled={busy}
                className={`group cta-sheen w-full h-[48px] rounded-[13px] border flex items-center justify-center gap-2.5 transition-all duration-200 ease-expo hover:-translate-y-[1px] active:translate-y-0 active:scale-[0.98] cursor-pointer disabled:opacity-70 ${
                  connected ? "hover:border-[var(--vermilion-border)]" : ""
                }`}
                style={
                  connected
                    ? {
                        background: "var(--card)",
                        borderColor: "var(--hairline-strong)",
                        color: "var(--ink)",
                        boxShadow: "var(--card-shadow)",
                      }
                    : {
                        background: isDark
                          ? "linear-gradient(180deg, var(--vermilion) 0%, var(--vermilion-deep) 100%)"
                          : "linear-gradient(180deg, #24211E 0%, #151311 100%)",
                        borderColor: isDark ? "var(--vermilion)" : "#151311",
                        color: "#FFFFFF",
                        boxShadow: "var(--cta-shadow)",
                      }
                }
              >
                {busy ? (
                  <Loader2 size={16} className="animate-spin" />
                ) : connected ? (
                  <span
                    className="w-2 h-2 rounded-full"
                    style={{ background: "var(--vermilion)", boxShadow: "0 0 8px var(--vermilion)" }}
                  />
                ) : null}
                <span className="text-[13.5px] font-semibold tracking-[-0.01em]">
                  {busy
                    ? disconnecting
                      ? t.disconnecting
                      : t.connecting
                    : connected
                    ? t.disconnect
                    : t.connect}
                </span>
                {!connected && !busy && (
                  <ArrowRight
                    size={15}
                    strokeWidth={2.2}
                    className="transition-transform duration-200 ease-expo group-hover:translate-x-1"
                  />
                )}
              </button>

              <div className="h-[11px]" />

              {/* Recessed 4-Mode Sliding Porcelain Profile Selector */}
              <div
                className="relative w-full h-[36px] p-[3px] rounded-[11px] grid grid-cols-4"
                style={{
                  background: "var(--recess)",
                  boxShadow: "var(--recess-shadow)",
                }}
              >
                <div
                  className="absolute top-[3px] bottom-[3px] left-[3px] rounded-[8px] transition-transform duration-300 ease-spring"
                  style={{
                    width: "calc((100% - 6px) / 4)",
                    background: "var(--pill-active)",
                    boxShadow: "var(--pill-shadow)",
                    transform: `translateX(${modeIndex * 100}%)`,
                  }}
                />
                {MODES.map((m) => {
                  const sel = currentMode === m;
                  return (
                    <button
                      key={m}
                      disabled={busy}
                      onClick={() => saveConfig({ mode: m })}
                      className="relative z-10 text-[12px] transition-colors duration-150 cursor-pointer flex items-center justify-center"
                      style={{
                        fontWeight: sel ? 600 : 500,
                        color: sel ? "var(--ink)" : "var(--ink-soft)",
                      }}
                    >
                      {t.modePills[m]}
                    </button>
                  );
                })}
              </div>

              <div
                key={currentMode}
                className={`mt-1.5 text-[10.5px] text-center truncate ${
                  motion ? "anim-mode-hint" : ""
                }`}
                style={{ color: "var(--ink-muted)" }}
              >
                {t.modeHints[currentMode]}
              </div>
            </div>

            {/* RIGHT COLUMN: Elevated 294px Porcelain Telemetry Card */}
            <div
              className={`relative w-[294px] h-full shrink-0 rounded-[18px] border p-[18px] flex flex-col overflow-hidden transition-all duration-350 ${
                motion && showIntro ? "anim-stagger-right" : ""
              }`}
              style={{
                background: "var(--card)",
                borderColor: connected ? "var(--connected-border)" : "var(--hairline)",
                boxShadow: "var(--card-shadow)",
              }}
            >
              {/* Top Hardware Edge Accent Glow when Connected */}
              <div
                className="pointer-events-none absolute top-0 left-6 right-6 h-[1.5px] transition-opacity duration-500"
                style={{
                  opacity: connected ? 0.55 : 0,
                  background: "linear-gradient(90deg, transparent, var(--vermilion), transparent)",
                }}
              />

              {/* Dual Sonar Connect Ripple */}
              {motion && rippleKey > 0 && (
                <div
                  key={rippleKey}
                  className="pointer-events-none absolute inset-0 flex items-center justify-center z-0"
                >
                  <span
                    className="rounded-full border-[1.5px] anim-connect-ripple"
                    style={{ borderColor: "var(--vermilion)" }}
                  />
                  <span
                    className="absolute rounded-full border anim-connect-ripple-2"
                    style={{ borderColor: "var(--vermilion)" }}
                  />
                </div>
              )}

              {/* Card Header: Click-to-Copy Endpoint + DoH Badge */}
              <div className="relative z-10 flex items-center justify-between">
                <button
                  onClick={copyEndpoint}
                  className="inline-flex items-center gap-1.5 px-2 py-0.5 -ml-2 rounded-[6px] font-mono-tab text-[11px] transition-colors hover:bg-[var(--recess)] cursor-pointer"
                  style={{ color: copiedEndpoint ? "var(--forest)" : "var(--ink-soft)" }}
                  title="Kopyala"
                >
                  <span
                    className="w-[5.5px] h-[5.5px] rounded-full shrink-0 transition-colors"
                    style={{
                      background: copiedEndpoint
                        ? "var(--forest)"
                        : connected
                        ? "var(--vermilion)"
                        : "var(--ink-muted)",
                      opacity: connected || copiedEndpoint ? 1 : 0.45,
                    }}
                  />
                  <span>{copiedEndpoint ? t.copied : endpoint}</span>
                  {copiedEndpoint ? <Check size={11} /> : <Copy size={10.5} className="opacity-55" />}
                </button>
                <span
                  className="px-2 py-0.5 rounded-[6px] font-mono-tab text-[10px] font-semibold"
                  style={
                    cfg?.doh_enabled
                      ? { background: "var(--vermilion-soft)", color: "var(--vermilion)" }
                      : { background: "var(--recess)", color: "var(--ink-muted)" }
                  }
                >
                  {cfg?.doh_enabled ? "DoH" : "DNS"}
                </span>
              </div>

              {/* Speed Display + Live Bezier Sparkline */}
              <div className="relative z-10 mt-2.5 mb-1.5">
                <div className="flex items-end justify-between">
                  <div>
                    <div
                      className="text-[9.5px] font-semibold tracking-[0.11em] uppercase"
                      style={{ color: connected ? "var(--vermilion)" : "var(--ink-muted)" }}
                    >
                      {busy ? t.connecting : connected ? t.liveDownload : t.standby}
                    </div>
                    <div
                      className="font-display font-mono-tab text-[27px] font-semibold leading-[1.15] tracking-[-0.03em] mt-0.5"
                      style={{ color: connected ? "var(--ink)" : "var(--ink-muted)" }}
                    >
                      {connected ? fmtSpeed(tel?.bps_down ?? 0) : "0 B/s"}
                    </div>
                  </div>
                  {connected && (
                    <div className="text-right pb-0.5">
                      <div
                        className="text-[9px] font-semibold tracking-[0.1em] uppercase"
                        style={{ color: "var(--ink-muted)" }}
                      >
                        {t.peak}
                      </div>
                      <div className="font-mono-tab text-[11px] font-medium" style={{ color: "var(--ink-soft)" }}>
                        {fmtSpeed(peakBps)}
                      </div>
                    </div>
                  )}
                </div>
                <div className="mt-1.5">
                  <Sparkline data={tel?.sparkline_down ?? []} active={connected} motion={motion} />
                </div>
              </div>

              {/* 4-Row Spec Table */}
              <div className="relative z-10 flex flex-col mt-0.5">
                {[
                  { k: t.specProfile, v: t.modeFull[currentMode], accent: false },
                  {
                    k: t.specDns,
                    v: cfg?.doh_enabled ? "DoH · 1.1.1.1" : t.dnsSystem,
                    accent: Boolean(cfg?.doh_enabled && connected),
                  },
                  { k: t.specScope, v: t.scopeVal, accent: false },
                  {
                    k: t.specTunnel,
                    v: status?.game_mode_active
                      ? t.gameActiveShort
                      : tel?.tunnel_ready
                      ? t.tunnelReady
                      : t.tunnelDpi,
                    accent: Boolean(status?.game_mode_active || (connected && (tel?.tunnel_count ?? 0) > 0)),
                  },
                ].map((row) => (
                  <div
                    key={row.k}
                    className="h-[26px] flex items-center justify-between border-t"
                    style={{ borderColor: "var(--hairline)" }}
                  >
                    <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                      {row.k}
                    </span>
                    <span
                      className="font-mono-tab text-[11px]"
                      style={{
                        fontWeight: row.accent ? 600 : 500,
                        color: row.accent ? "var(--vermilion)" : "var(--ink-soft)",
                      }}
                    >
                      {row.v}
                    </span>
                  </div>
                ))}
              </div>

              <div className="flex-1" />
              <div className="relative z-10 h-[1px] my-1.5" style={{ background: "var(--hairline-strong)" }} />

              {/* Bottom 2x2 Telemetry Grid */}
              <div className="relative z-10 grid grid-cols-2 gap-x-3 gap-y-2">
                <div>
                  <div className="text-[9px] font-semibold tracking-[0.1em]" style={{ color: "var(--ink-muted)" }}>
                    {t.total}
                  </div>
                  <div className="font-mono-tab text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
                    {fmtBytes((tel?.bytes_down ?? 0) + (tel?.bytes_up ?? 0))}
                  </div>
                </div>
                <div>
                  <div className="text-[9px] font-semibold tracking-[0.1em]" style={{ color: "var(--ink-muted)" }}>
                    {t.uptime}
                  </div>
                  <div className="font-mono-tab text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
                    {connected ? fmtUptime(tel?.uptime_sec ?? 0) : "00:00"}
                  </div>
                </div>
                <div>
                  <div className="text-[9px] font-semibold tracking-[0.1em]" style={{ color: "var(--ink-muted)" }}>
                    {t.session}
                  </div>
                  <div className="font-mono-tab text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    <span className="font-semibold" style={{ color: "var(--ink)" }}>
                      {tel?.active_connections ?? 0}
                    </span>{" "}
                    {t.active} ·{" "}
                    <span style={{ color: "var(--ink-soft)" }}>{tel?.total_connections ?? 0}</span>
                  </div>
                </div>
                <div>
                  <div className="text-[9px] font-semibold tracking-[0.1em]" style={{ color: "var(--ink-muted)" }}>
                    DPI · DOH
                  </div>
                  <div className="font-mono-tab text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    <span className="font-semibold" style={{ color: "var(--ink)" }}>
                      {(tel?.tcp_frag_count ?? 0) + (tel?.tls_record_count ?? 0)}
                    </span>{" "}
                    ·{" "}
                    <span className="font-semibold" style={{ color: "var(--ink-soft)" }}>
                      {tel?.doh_hits ?? 0}
                    </span>
                  </div>
                </div>
              </div>
            </div>
          </div>
        )}

        {/* ================= TAB 1: TEST (DIAGNOSTICS) ================= */}
        {tab === 1 && (
          <div className="h-full px-[26px] pt-[20px] pb-[22px] flex flex-col gap-[14px]">
            <div className="flex items-center justify-between gap-3">
              <div>
                <div className="flex items-center gap-2">
                  <h2 className="font-display text-[16px] font-semibold tracking-[-0.02em]" style={{ color: "var(--ink)" }}>
                    {t.diagTitle}
                  </h2>
                  {diagSummary && !diagBusy && (
                    <span
                      className="px-2 py-0.5 rounded-[6px] font-mono-tab text-[10px] font-semibold"
                      style={
                        diagSummary.ok === diagSummary.total
                          ? { background: "var(--forest-soft)", color: "var(--forest)" }
                          : { background: "var(--amber-soft)", color: "var(--amber)" }
                      }
                    >
                      {diagSummary.ok}/{diagSummary.total} · {t.avgShort} {diagSummary.avg} ms
                    </span>
                  )}
                </div>
                <p className="text-[12px] mt-0.5" style={{ color: "var(--ink-soft)" }}>
                  {connected ? t.diagSubOn(endpoint) : t.diagSubOff}
                </p>
              </div>
              <div className="flex items-center gap-2 shrink-0">
                {connected && (
                  <button
                    onClick={handleFlush}
                    className="h-[34px] px-3 rounded-[9px] border text-[11.5px] font-medium flex items-center gap-1.5 transition-all hover:bg-[var(--recess)] active:scale-96 cursor-pointer"
                    style={{
                      background: "var(--card)",
                      borderColor: "var(--hairline-strong)",
                      color: flushedToast ? "var(--forest)" : "var(--ink)",
                    }}
                  >
                    {flushedToast ? <Check size={13} /> : <Trash2 size={12.5} />}
                    <span>{flushedToast ? t.flushed : t.flushCache}</span>
                  </button>
                )}
                <button
                  onClick={handleRunDiag}
                  disabled={diagBusy}
                  className="cta-sheen h-[34px] px-4 rounded-[9px] text-[12px] font-semibold flex items-center gap-2 transition-all active:scale-96 cursor-pointer disabled:opacity-65"
                  style={{
                    background: isDark ? "var(--vermilion)" : "var(--ink)",
                    color: "#FFFFFF",
                    boxShadow: "var(--pill-shadow)",
                  }}
                >
                  {diagBusy ? <Loader2 size={13.5} className="animate-spin" /> : <Radar size={13.5} />}
                  <span>{diagBusy ? t.testing : t.startTest}</span>
                </button>
              </div>
            </div>

            <div
              className="flex-1 rounded-[16px] border overflow-hidden flex flex-col"
              style={{
                background: "var(--card)",
                borderColor: "var(--hairline)",
                boxShadow: "var(--card-shadow)",
              }}
            >
              {diagBusy ? (
                <div className="flex-1 flex flex-col items-center justify-center gap-2.5 text-[12px]" style={{ color: "var(--ink-soft)" }}>
                  <Loader2 size={20} className="animate-spin" style={{ color: "var(--vermilion)" }} />
                  <span>{t.diagRunning}</span>
                </div>
              ) : diagResults.length === 0 ? (
                <div
                  className="flex-1 flex flex-col items-center justify-center gap-2.5 text-center whitespace-pre-line text-[12px] px-8"
                  style={{ color: "var(--ink-muted)" }}
                >
                  <Radar size={24} strokeWidth={1.5} className="opacity-40" />
                  <span>{t.diagEmpty}</span>
                </div>
              ) : (
                <div className="px-5 py-2 divide-y flex-1 flex flex-col justify-center" style={{ borderColor: "var(--hairline)" }}>
                  {diagResults.map((d, idx) => {
                    const barPct = Math.min(100, Math.max(8, (d.latency_ms / 600) * 100));
                    const barColor = !d.ok
                      ? "var(--vermilion)"
                      : d.latency_ms < 220
                      ? "var(--forest)"
                      : d.latency_ms < 450
                      ? "var(--amber)"
                      : "var(--vermilion)";
                    return (
                      <div
                        key={d.name}
                        className={`h-[56px] flex items-center gap-3.5 px-2 -mx-2 transition-colors hover:bg-[var(--card-subtle)] ${
                          motion ? "anim-row-in" : ""
                        }`}
                        style={{
                          borderColor: "var(--hairline)",
                          animationDelay: `${idx * 55}ms`,
                        }}
                      >
                        <span
                          className="w-2.5 h-2.5 rounded-full shrink-0"
                          style={{
                            background: d.ok ? "var(--forest)" : "var(--vermilion)",
                            boxShadow: d.ok ? "0 0 8px var(--forest-border)" : "none",
                          }}
                        />
                        <div className="flex-1 min-w-0">
                          <div className="text-[13px] font-semibold truncate" style={{ color: "var(--ink)" }}>
                            {d.name}
                          </div>
                          <div
                            className="font-mono-tab text-[10.5px] truncate"
                            style={{ color: d.ok ? "var(--ink-muted)" : "var(--vermilion)" }}
                          >
                            {d.ok ? d.url.replace("https://", "") : d.detail}
                          </div>
                        </div>

                        {/* Visual Latency Bar */}
                        <div
                          className="w-[84px] h-[6px] rounded-full overflow-hidden shrink-0"
                          style={{ background: "var(--recess)", boxShadow: "var(--recess-shadow)" }}
                        >
                          <div
                            className={`h-full rounded-full ${motion ? "anim-bar-grow" : ""}`}
                            style={{
                              width: `${barPct}%`,
                              background: barColor,
                              animationDelay: `${idx * 55 + 90}ms`,
                            }}
                          />
                        </div>

                        <span
                          className="w-[64px] h-[22px] rounded-[6px] font-mono-tab text-[10px] font-semibold flex items-center justify-center shrink-0"
                          style={
                            d.ok
                              ? { background: "var(--forest-soft)", color: "var(--forest)" }
                              : { background: "var(--vermilion-soft)", color: "var(--vermilion)" }
                          }
                        >
                          {d.status_code > 0 ? `HTTP ${d.status_code}` : t.stratFail}
                        </span>
                        <span
                          className="w-[58px] text-right font-mono-tab text-[12px] font-semibold shrink-0"
                          style={{ color: "var(--ink)" }}
                        >
                          {d.latency_ms} ms
                        </span>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}

        {/* ================= TAB 2: KURALLAR (RULES & GAME MODE) ================= */}
        {tab === 2 && (
          <div className="h-full overflow-y-auto px-[26px] py-[16px] space-y-3.5">
            {error && (
              <div
                className="px-3.5 py-2 rounded-[10px] border flex items-center justify-between text-[11.5px]"
                style={{
                  background: "var(--vermilion-soft)",
                  borderColor: "var(--vermilion-border)",
                  color: "var(--vermilion)",
                }}
              >
                <span>{error}</span>
                <button onClick={() => setError(null)} className="ml-2 cursor-pointer">
                  <X size={13} />
                </button>
              </div>
            )}

            {/* Settings Card with Icon Badges + CeramicSwitch */}
            <div
              className="rounded-[16px] border p-4 space-y-3"
              style={{
                background: "var(--card)",
                borderColor: "var(--hairline)",
                boxShadow: "var(--card-shadow)",
              }}
            >
              {[
                {
                  icon: Globe,
                  title: t.dohTitle,
                  desc: t.dohDesc,
                  checked: cfg?.doh_enabled ?? true,
                  disabled: false,
                  badge: null,
                  onToggle: (v: boolean) => saveConfig({ doh_enabled: v }),
                },
                {
                  icon: Gamepad2,
                  title: t.gameTitle,
                  desc: t.gameDesc,
                  checked: status?.game_mode_active ?? false,
                  disabled: gameBusy || !status?.game_mode_available,
                  badge: status?.game_mode_active ? "AKTİF" : null,
                  onToggle: (v: boolean) => toggleGameMode(v),
                },
                {
                  icon: Sparkles,
                  title: t.animTitle,
                  desc: t.animDesc,
                  checked: cfg?.animations ?? true,
                  disabled: false,
                  badge: null,
                  onToggle: (v: boolean) => saveConfig({ animations: v }),
                },
                {
                  icon: Laptop,
                  title: t.startupTitle,
                  desc: t.startupDesc,
                  checked: cfg?.start_with_windows ?? false,
                  disabled: false,
                  badge: null,
                  onToggle: (v: boolean) => saveConfig({ start_with_windows: v }),
                },
                {
                  icon: Zap,
                  title: t.autoConnTitle,
                  desc: t.autoConnDesc,
                  checked: cfg?.auto_connect ?? false,
                  disabled: false,
                  badge: null,
                  onToggle: (v: boolean) => saveConfig({ auto_connect: v }),
                },
              ].map((row, idx) => {
                const RowIcon = row.icon;
                return (
                  <div key={row.title}>
                    {idx > 0 && <div className="h-[1px] mb-3" style={{ background: "var(--hairline)" }} />}
                    <div className="flex items-center justify-between gap-3">
                      <div className="flex items-start gap-3 flex-1 min-w-0">
                        <div
                          className="w-7 h-7 rounded-[8px] flex items-center justify-center shrink-0 mt-0.5"
                          style={{
                            background: row.checked ? "var(--vermilion-soft)" : "var(--recess)",
                            color: row.checked ? "var(--vermilion)" : "var(--ink-muted)",
                          }}
                        >
                          <RowIcon size={14} strokeWidth={1.9} />
                        </div>
                        <div className="flex-1 min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
                              {row.title}
                            </span>
                            {row.badge && (
                              <span
                                className="px-1.5 py-0.2 rounded-[4px] font-mono-tab text-[9px] font-bold"
                                style={{ background: "var(--forest-soft)", color: "var(--forest)" }}
                              >
                                {row.badge}
                              </span>
                            )}
                          </div>
                          <div className="text-[11px] leading-[1.38] mt-0.5" style={{ color: "var(--ink-muted)" }}>
                            {row.desc}
                          </div>
                        </div>
                      </div>
                      <CeramicSwitch checked={row.checked} disabled={row.disabled} onToggle={row.onToggle} />
                    </div>
                  </div>
                );
              })}
            </div>

            {/* Side-by-side Equal-Height Force DPI & Bypass Cards */}
            <div className="grid grid-cols-2 gap-3.5 items-stretch">
              {/* Force DPI */}
              <div
                className="rounded-[16px] border p-3.5 flex flex-col gap-2.5"
                style={{
                  background: "var(--card)",
                  borderColor: "var(--hairline)",
                  boxShadow: "var(--card-shadow)",
                }}
              >
                <div className="text-[12px] font-semibold" style={{ color: "var(--ink)" }}>
                  {t.forceTitle}
                </div>
                <div className="flex gap-1.5">
                  <input
                    value={forceInput}
                    onChange={(e) => setForceInput(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && cfg) {
                        const next = addUniqueCI(cfg.force_fragment_domains, cleanDomain(forceInput));
                        if (next) saveConfig({ force_fragment_domains: next });
                        setForceInput("");
                      }
                    }}
                    placeholder="discord.com"
                    className="flex-1 h-[30px] px-2.5 rounded-[8px] border font-mono-tab text-[11px] outline-none transition-colors focus:border-[var(--vermilion)]"
                    style={{
                      background: "var(--card-subtle)",
                      borderColor: "var(--hairline-strong)",
                      boxShadow: "var(--recess-shadow)",
                      color: "var(--ink)",
                    }}
                  />
                  <button
                    onClick={() => {
                      if (!cfg) return;
                      const next = addUniqueCI(cfg.force_fragment_domains, cleanDomain(forceInput));
                      if (next) saveConfig({ force_fragment_domains: next });
                      setForceInput("");
                    }}
                    className="h-[30px] px-2.5 rounded-[8px] text-[11px] font-semibold flex items-center gap-1 cursor-pointer active:scale-95 transition-transform"
                    style={{ background: "var(--ink)", color: "var(--canvas)" }}
                  >
                    <Plus size={12} />
                    <span>{t.add}</span>
                  </button>
                </div>
                <div className="flex flex-wrap gap-1.5 content-start flex-1">
                  {(cfg?.force_fragment_domains ?? []).map((d) => (
                    <button
                      key={d}
                      onClick={() =>
                        cfg && saveConfig({ force_fragment_domains: cfg.force_fragment_domains.filter((x) => x !== d) })
                      }
                      className="h-[24px] px-2 rounded-[6px] border flex items-center gap-1.5 font-mono-tab text-[10px] cursor-pointer anim-chip-pop transition-opacity hover:opacity-75"
                      style={{
                        background: "var(--vermilion-soft)",
                        borderColor: "var(--vermilion-border)",
                        color: "var(--vermilion)",
                      }}
                    >
                      <span>{d}</span>
                      <X size={10.5} />
                    </button>
                  ))}
                </div>
              </div>

              {/* Direct Bypass */}
              <div
                className="rounded-[16px] border p-3.5 flex flex-col gap-2.5"
                style={{
                  background: "var(--card)",
                  borderColor: "var(--hairline)",
                  boxShadow: "var(--card-shadow)",
                }}
              >
                <div className="text-[12px] font-semibold" style={{ color: "var(--ink)" }}>
                  {t.bypassTitle}
                </div>
                <div className="flex gap-1.5">
                  <input
                    value={bypassInput}
                    onChange={(e) => setBypassInput(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && cfg) {
                        const next = addUniqueCI(cfg.bypass_domains, cleanDomain(bypassInput));
                        if (next) saveConfig({ bypass_domains: next });
                        setBypassInput("");
                      }
                    }}
                    placeholder="banka.com.tr"
                    className="flex-1 h-[30px] px-2.5 rounded-[8px] border font-mono-tab text-[11px] outline-none transition-colors focus:border-[var(--ink)]"
                    style={{
                      background: "var(--card-subtle)",
                      borderColor: "var(--hairline-strong)",
                      boxShadow: "var(--recess-shadow)",
                      color: "var(--ink)",
                    }}
                  />
                  <button
                    onClick={() => {
                      if (!cfg) return;
                      const next = addUniqueCI(cfg.bypass_domains, cleanDomain(bypassInput));
                      if (next) saveConfig({ bypass_domains: next });
                      setBypassInput("");
                    }}
                    className="h-[30px] px-2.5 rounded-[8px] text-[11px] font-semibold flex items-center gap-1 cursor-pointer active:scale-95 transition-transform"
                    style={{ background: "var(--ink)", color: "var(--canvas)" }}
                  >
                    <Plus size={12} />
                    <span>{t.add}</span>
                  </button>
                </div>
                <div className="flex flex-wrap gap-1.5 content-start flex-1">
                  {(cfg?.bypass_domains ?? []).map((d) => (
                    <button
                      key={d}
                      onClick={() =>
                        cfg && saveConfig({ bypass_domains: cfg.bypass_domains.filter((x) => x !== d) })
                      }
                      className="h-[24px] px-2 rounded-[6px] border flex items-center gap-1.5 font-mono-tab text-[10px] cursor-pointer anim-chip-pop transition-opacity hover:opacity-75"
                      style={{
                        background: "var(--recess)",
                        borderColor: "var(--hairline-strong)",
                        color: "var(--ink-soft)",
                      }}
                    >
                      <span>{d}</span>
                      <X size={10.5} />
                    </button>
                  ))}
                </div>
              </div>
            </div>

            {/* Game Mode Split-Tunnel Apps Card */}
            <div
              className="rounded-[16px] border p-3.5 space-y-2.5 transition-colors duration-250"
              style={{
                background: "var(--card)",
                borderColor: status?.game_mode_active ? "var(--connected-border)" : "var(--hairline)",
                boxShadow: "var(--card-shadow)",
              }}
            >
              <div
                className="text-[12px] font-semibold flex items-center gap-2"
                style={{ color: status?.game_mode_active ? "var(--vermilion)" : "var(--ink)" }}
              >
                <Gamepad2 size={14} />
                <span>{status?.game_mode_active ? t.gameAppsActiveTitle : t.gameAppsTitle}</span>
              </div>
              <div className="flex gap-1.5">
                <input
                  value={gameInput}
                  onChange={(e) => setGameInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && cfg) {
                      const next = addUniqueCI(cfg.game_apps, gameInput);
                      if (next) saveConfig({ game_apps: next });
                      setGameInput("");
                    }
                  }}
                  placeholder="RobloxPlayerBeta.exe"
                  className="flex-1 h-[30px] px-2.5 rounded-[8px] border font-mono-tab text-[11px] outline-none transition-colors focus:border-[var(--forest)]"
                  style={{
                    background: "var(--card-subtle)",
                    borderColor: "var(--hairline-strong)",
                    boxShadow: "var(--recess-shadow)",
                    color: "var(--ink)",
                  }}
                />
                <button
                  onClick={() => {
                    if (!cfg) return;
                    const next = addUniqueCI(cfg.game_apps, gameInput);
                    if (next) saveConfig({ game_apps: next });
                    setGameInput("");
                  }}
                  className="h-[30px] px-3 rounded-[8px] text-[11px] font-semibold flex items-center gap-1 cursor-pointer active:scale-95 transition-transform"
                  style={{ background: "var(--ink)", color: "var(--canvas)" }}
                >
                  <Plus size={12} />
                  <span>{t.add}</span>
                </button>
              </div>

              <div className="flex flex-wrap gap-1.5">
                {(cfg?.game_apps ?? []).map((app) => (
                  <button
                    key={app}
                    onClick={() =>
                      cfg && saveConfig({ game_apps: cfg.game_apps.filter((x) => x !== app) })
                    }
                    className="h-[24px] px-2 rounded-[6px] border flex items-center gap-1.5 font-mono-tab text-[10px] cursor-pointer anim-chip-pop transition-opacity hover:opacity-75"
                    style={{
                      background: "var(--forest-soft)",
                      borderColor: "var(--forest-border)",
                      color: "var(--forest)",
                    }}
                  >
                    <span>{app}</span>
                    <X size={10.5} />
                  </button>
                ))}
              </div>

              <div className="flex items-center justify-between pt-1 border-t" style={{ borderColor: "var(--hairline)" }}>
                <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t.pickRunningLabel}
                </span>
                <button
                  onClick={refreshRunningApps}
                  className="h-[24px] px-2.5 rounded-[6px] border text-[10.5px] font-medium flex items-center gap-1.5 cursor-pointer hover:bg-[var(--recess-hover)]"
                  style={{ background: "var(--recess)", borderColor: "var(--hairline)", color: "var(--ink-soft)" }}
                >
                  <RefreshCw size={10.5} className={scanningApps ? "animate-spin" : ""} />
                  <span>{t.scan}</span>
                </button>
              </div>
              {unaddedRunningApps.length > 0 ? (
                <div className="flex flex-wrap gap-1.5">
                  {unaddedRunningApps.map((a) => (
                    <button
                      key={a.exe_name}
                      onClick={() => {
                        if (!cfg) return;
                        const next = addUniqueCI(cfg.game_apps, a.exe_name);
                        if (next) saveConfig({ game_apps: next });
                      }}
                      className="h-[24px] px-2 rounded-[6px] border flex items-center gap-1 font-mono-tab text-[10px] cursor-pointer transition-colors hover:border-[var(--ink-muted)] hover:text-[var(--ink)]"
                      style={{ background: "var(--canvas)", borderColor: "var(--hairline)", color: "var(--ink-soft)" }}
                      title={a.title}
                    >
                      <Plus size={10} />
                      <span>{a.exe_name}</span>
                    </button>
                  ))}
                </div>
              ) : runningApps.length > 0 ? (
                <div className="text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                  {t.allAppsAdded}
                </div>
              ) : null}
            </div>
          </div>
        )}

        {/* ================= TAB 3: AKIŞ (LIVE ACTIVITY) ================= */}
        {tab === 3 && (
          <div className="h-full px-[26px] pt-[18px] pb-[22px] flex flex-col gap-3">
            {/* Top Filter Pills + Data Folder */}
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 flex-wrap">
                {(
                  [
                    ["all", t.filterAll, tel?.total_connections ?? 0, null],
                    ["dpi", t.filterDpi, (tel?.tcp_frag_count ?? 0) + (tel?.tls_record_count ?? 0), "var(--forest)"],
                    ["tunnel", t.filterTunnel, tel?.tunnel_count ?? 0, "var(--amber)"],
                    ["direct", t.filterDirect, tel?.direct_count ?? 0, null],
                    ["failed", t.filterFail, tel?.failed_count ?? 0, "var(--vermilion)"],
                  ] as const
                ).map(([key, lbl, cnt, dotColor]) => {
                  const sel = actFilter === key;
                  return (
                    <button
                      key={key}
                      onClick={() => setActFilter(key)}
                      className="h-[27px] px-2.5 rounded-[8px] border text-[11px] font-medium flex items-center gap-1.5 transition-all cursor-pointer active:scale-96 hover:border-[var(--hairline-strong)]"
                      style={
                        sel
                          ? {
                              background: "var(--ink)",
                              borderColor: "var(--ink)",
                              color: "var(--canvas)",
                              boxShadow: "var(--pill-shadow)",
                            }
                          : {
                              background: "var(--card)",
                              borderColor: "var(--hairline)",
                              color: "var(--ink-soft)",
                            }
                      }
                    >
                      {!sel && dotColor && cnt > 0 && (
                        <span
                          className="w-[5.5px] h-[5.5px] rounded-full shrink-0"
                          style={{ background: dotColor }}
                        />
                      )}
                      <span>{lbl}</span>
                      <span className="font-mono-tab text-[10px] opacity-75">{cnt}</span>
                    </button>
                  );
                })}
              </div>

              <button
                onClick={() => inTauri && invoke("open_data_folder")}
                className="h-[27px] px-2.5 rounded-[8px] border text-[11px] font-medium flex items-center gap-1.5 shrink-0 transition-colors hover:bg-[var(--recess)] active:scale-96 cursor-pointer"
                style={{ background: "var(--card)", borderColor: "var(--hairline)", color: "var(--ink)" }}
              >
                <FolderOpen size={12} />
                <span>{t.logFolder}</span>
              </button>
            </div>

            <div
              className="flex-1 rounded-[16px] border overflow-hidden flex flex-col"
              style={{
                background: "var(--card)",
                borderColor: "var(--hairline)",
                boxShadow: "var(--card-shadow)",
              }}
            >
              {/* Sleek Inspector Column Header Bar */}
              <div
                className="h-[28px] px-4 border-b flex items-center gap-2.5 shrink-0"
                style={{
                  background: "var(--card-subtle)",
                  borderColor: "var(--hairline)",
                }}
              >
                <span className="font-mono-tab text-[9px] font-semibold tracking-[0.11em] w-[54px] shrink-0" style={{ color: "var(--ink-muted)" }}>
                  {t.colTime}
                </span>
                <span className="text-[9px] font-semibold tracking-[0.11em] flex-1" style={{ color: "var(--ink-muted)" }}>
                  {t.colHost}
                </span>
                {connected && (
                  <span className="inline-flex items-center gap-1.5 mr-1">
                    <span className="relative flex w-[5.5px] h-[5.5px]">
                      {motion && (
                        <span
                          className="anim-live-breath absolute inset-0 rounded-full"
                          style={{ background: "var(--forest)" }}
                        />
                      )}
                      <span
                        className="relative inline-flex w-[5.5px] h-[5.5px] rounded-full"
                        style={{ background: "var(--forest)" }}
                      />
                    </span>
                    <span className="font-mono-tab text-[9px] font-semibold tracking-[0.08em]" style={{ color: "var(--forest)" }}>
                      {t.liveTag}
                    </span>
                  </span>
                )}
                <span className="text-[9px] font-semibold tracking-[0.11em] w-[58px] text-center shrink-0" style={{ color: "var(--ink-muted)" }}>
                  {t.colRoute}
                </span>
                <span className="text-[9px] font-semibold tracking-[0.11em] w-[54px] text-right shrink-0" style={{ color: "var(--ink-muted)" }}>
                  {t.colLatency}
                </span>
              </div>

              {filteredEvents.length === 0 ? (
                <div
                  className="flex-1 flex flex-col items-center justify-center gap-2 text-[12px]"
                  style={{ color: "var(--ink-muted)" }}
                >
                  <Activity size={22} strokeWidth={1.5} className="opacity-35" />
                  <span>{connected ? t.actEmptyOn : t.actEmptyOff}</span>
                </div>
              ) : (
                <div className="flex-1 overflow-y-auto px-4 py-1 divide-y" style={{ borderColor: "var(--hairline)" }}>
                  {filteredEvents.map((ev, i) => {
                    const isFail = ev.strategy === "failed";
                    const isDirect = ev.strategy === "direct";
                    const isTunnel = ev.strategy === "tunnel";
                    const badgeText =
                      ev.strategy === "tls_record"
                        ? t.stratTls
                        : ev.strategy === "tcp_frag"
                        ? t.stratTcp
                        : isTunnel
                        ? t.stratTunnel
                        : isFail
                        ? t.stratFail
                        : t.stratDirect;
                    const latencyColor = isFail
                      ? "var(--vermilion)"
                      : ev.latency_ms >= 800
                      ? "var(--amber)"
                      : "var(--ink-soft)";
                    return (
                      <div
                        key={`${ev.timestamp}-${ev.host}-${i}`}
                        className="h-[36px] flex items-center gap-2.5 px-1.5 -mx-1.5 transition-colors hover:bg-[var(--card-subtle)]"
                        style={{ borderColor: "var(--hairline)" }}
                      >
                        <span className="font-mono-tab text-[10px] w-[54px] shrink-0" style={{ color: "var(--ink-muted)" }}>
                          {fmtClock(ev.timestamp)}
                        </span>
                        <span className="text-[12px] font-medium truncate flex-1" style={{ color: "var(--ink)" }}>
                          {ev.host}
                        </span>
                        {ev.note && (
                          <span
                            className="font-mono-tab text-[9.5px] px-1.5 py-0.5 rounded-[4px] shrink-0"
                            style={{ background: "var(--recess)", color: "var(--ink-muted)" }}
                          >
                            {ev.note}
                          </span>
                        )}
                        <span
                          className="w-[58px] h-[20px] rounded-[5px] font-mono-tab text-[9.5px] font-semibold flex items-center justify-center shrink-0"
                          style={
                            isFail
                              ? { background: "var(--vermilion-soft)", color: "var(--vermilion)" }
                              : isDirect
                              ? { background: "var(--recess)", color: "var(--ink-soft)" }
                              : isTunnel
                              ? { background: "var(--amber-soft)", color: "var(--amber)" }
                              : { background: "var(--forest-soft)", color: "var(--forest)" }
                          }
                        >
                          {badgeText}
                        </span>
                        <span
                          className="font-mono-tab text-[10.5px] font-medium w-[54px] text-right shrink-0"
                          style={{ color: latencyColor }}
                        >
                          {ev.latency_ms} ms
                        </span>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}
      </main>

      {/* CINEMATIC BRAND REVEAL INTRO OVERLAY */}
      {motion && showIntro && (
        <div
          className="absolute inset-0 rounded-[20px] z-50 flex items-center justify-center anim-intro-overlay"
          style={{ background: "var(--canvas)" }}
        >
          <span
            className="absolute w-[82px] h-[82px] rounded-full border-2 -translate-y-4 anim-intro-ring"
            style={{ borderColor: "var(--vermilion)" }}
          />
          <span
            className="absolute w-[82px] h-[82px] rounded-full border -translate-y-4 anim-intro-ring-2"
            style={{ borderColor: "var(--vermilion)" }}
          />
          <div className="flex flex-col items-center gap-3.5">
            <img
              src="/relay-icon.png"
              alt="Relay"
              className="w-[62px] h-[62px] rounded-[16px] shadow-md anim-intro-logo"
            />
            <span
              className="font-display text-[22px] font-semibold tracking-[-0.03em] anim-intro-word"
              style={{ color: "var(--ink)" }}
            >
              Relay
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
