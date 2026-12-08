import { useMemo } from "react";

interface SparklineProps {
  data: number[];
  active: boolean;
  motion?: boolean;
}

export function Sparkline({ data, active, motion = true }: SparklineProps) {
  const { line, area, lastPt } = useMemo(() => {
    const w = 256;
    const h = 38;
    const padY = 5;
    const baseY = h - padY;

    if (!active) {
      const flat = `M 0 ${baseY} L ${w} ${baseY}`;
      return {
        line: flat,
        area: `${flat} L ${w} ${h} L 0 ${h} Z`,
        lastPt: { x: w, y: baseY },
      };
    }

    const pts = data.length >= 2 ? data : [0, 0, 0, 0];
    const max = Math.max(8192, ...pts) * 1.12;
    const step = w / (pts.length - 1);

    const coords = pts.map((v, i) => ({
      x: i * step,
      y: baseY - (v / max) * (h - padY * 2),
    }));

    // Smooth quadratic midpoint Bezier curve
    let d = `M ${coords[0].x.toFixed(1)} ${coords[0].y.toFixed(1)}`;
    for (let i = 1; i < coords.length - 1; i++) {
      const xc = (coords[i].x + coords[i + 1].x) / 2;
      const yc = (coords[i].y + coords[i + 1].y) / 2;
      d += ` Q ${coords[i].x.toFixed(1)} ${coords[i].y.toFixed(1)}, ${xc.toFixed(1)} ${yc.toFixed(1)}`;
    }
    const last = coords[coords.length - 1];
    d += ` L ${last.x.toFixed(1)} ${last.y.toFixed(1)}`;

    const areaPath = `${d} L ${w} ${h} L 0 ${h} Z`;
    return { line: d, area: areaPath, lastPt: last };
  }, [data, active]);

  return (
    <svg
      viewBox="0 0 256 38"
      className="w-full h-[38px] overflow-visible transition-opacity duration-350"
      style={{ opacity: active ? 1 : 0.45 }}
    >
      <defs>
        <linearGradient id="relaySparkGrad" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor="var(--vermilion)" stopOpacity="0.26" />
          <stop offset="85%" stopColor="var(--vermilion)" stopOpacity="0.03" />
          <stop offset="100%" stopColor="var(--vermilion)" stopOpacity="0.0" />
        </linearGradient>
      </defs>

      {/* Subtle studio guide rails */}
      <line
        x1="0"
        y1="19"
        x2="256"
        y2="19"
        stroke="var(--hairline)"
        strokeWidth="1"
        strokeDasharray="2 4"
        opacity="0.6"
      />
      <line
        x1="0"
        y1="33"
        x2="256"
        y2="33"
        stroke="var(--hairline)"
        strokeWidth="1"
        strokeDasharray="2 3"
      />

      {active && <path d={area} fill="url(#relaySparkGrad)" />}
      <path
        d={line}
        fill="none"
        stroke={active ? "var(--vermilion)" : "var(--ink-muted)"}
        strokeWidth={active ? "1.9" : "1.2"}
        strokeLinecap="round"
        strokeLinejoin="round"
      />

      {/* Glowing pulsing tracking bead on leading edge */}
      {active && (
        <g>
          <circle
            cx={lastPt.x}
            cy={lastPt.y}
            r="6"
            fill="var(--vermilion)"
            className={motion ? "anim-bead-pulse" : ""}
            opacity={motion ? undefined : 0.22}
          />
          <circle
            cx={lastPt.x}
            cy={lastPt.y}
            r="2.7"
            fill="var(--vermilion)"
            stroke="var(--card)"
            strokeWidth="1.3"
          />
        </g>
      )}
    </svg>
  );
}
