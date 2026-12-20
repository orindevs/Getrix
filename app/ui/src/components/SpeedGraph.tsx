import { useEffect, useRef, useState } from "react";
import { formatSpeed } from "../lib/format";
import { useStore } from "../lib/store";

/** Canvas speed graph: retained observations, not a fixed time window. */
export function SpeedGraph({ data, label }: { data: number[]; label: string }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const [hover, setHover] = useState<number | null>(null);
  const [width, setWidth] = useState(0);
  const theme = useStore((s) => s.theme);

  useEffect(() => {
    const el = wrapRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setWidth(el.clientWidth));
    ro.observe(el);
    setWidth(el.clientWidth);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || width === 0) return;
    const dpr = window.devicePixelRatio || 1;
    const h = 120;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(h * dpr);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.scale(dpr, dpr);
    const root = document.documentElement;
    const cs = getComputedStyle(root);
    const rule = cs.getPropertyValue("--color-rule-2").trim() || "#444";
    const sky = cs.getPropertyValue("--color-accent-2").trim() || "#6ea8e0";
    const ink = cs.getPropertyValue("--color-ink").trim() || "#eee";
    const muted = cs.getPropertyValue("--color-muted").trim() || "#999";

    ctx.clearRect(0, 0, width, h);
    ctx.strokeStyle = rule;
    ctx.lineWidth = 1;
    for (let i = 1; i <= 3; i++) {
      const y = Math.round((h / 4) * i) + 0.5;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(width, y);
      ctx.stroke();
    }

    const pts = data.slice(-600);
    if (pts.length < 2) {
      ctx.fillStyle = muted;
      ctx.font = "11px Geist Mono, monospace";
      ctx.fillText("Collecting speed samples…", 8, 18);
      return;
    }
    const max = Math.max(1, ...pts) * 1.15;
    const x = (i: number) => (i / (pts.length - 1)) * (width - 1);
    const y = (v: number) => h - 4 - (v / max) * (h - 12);

    ctx.strokeStyle = sky;
    ctx.lineWidth = 1;
    ctx.beginPath();
    pts.forEach((v, i) => {
      if (i === 0) ctx.moveTo(x(i), y(v));
      else ctx.lineTo(x(i), y(v));
    });
    ctx.stroke();

    if (hover !== null && pts[hover] !== undefined) {
      const v = pts[hover] ?? 0;
      ctx.strokeStyle = muted;
      ctx.beginPath();
      ctx.moveTo(Math.round(x(hover)) + 0.5, 0);
      ctx.lineTo(Math.round(x(hover)) + 0.5, h);
      ctx.stroke();
      ctx.fillStyle = ink;
      ctx.font = "11px Geist Mono, monospace";
      const text = formatSpeed(v);
      const tx = Math.min(width - 90, Math.max(4, x(hover) + 6));
      ctx.fillText(text, tx, 16);
    }
  }, [data, hover, width, theme]);

  const onMove = (e: React.MouseEvent) => {
    const rect = canvasRef.current?.getBoundingClientRect();
    if (!rect || data.length < 2) return;
    const rel = (e.clientX - rect.left) / rect.width;
    const idx = Math.round(rel * (Math.min(data.length, 600) - 1));
    setHover(Math.max(0, Math.min(data.length - 1, idx)));
  };

  return (
    <div ref={wrapRef}>
      <canvas
        ref={canvasRef}
        className="speed-graph"
        style={{ height: 120 }}
        role="img"
        aria-label={label}
        onMouseMove={onMove}
        onMouseLeave={() => setHover(null)}
      />
      <p className="muted-note">Samples may be irregularly spaced in time.</p>
    </div>
  );
}
