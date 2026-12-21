import { useState, type CSSProperties } from "react";

/** Skeleton loading placeholders shaped like the real content they
 *  replace (cards, format/file rows, settings rows, thumbnails), so
 *  layout never jumps when data lands. Shimmer is a moving highlight
 *  band; reduced-motion gets a gentle pulse instead (mobile.css). */

export function Skel({ w = "100%", h = 14, r = 7, className = "" }: {
  w?: string | number; h?: number; r?: number; className?: string;
}) {
  return (
    <span
      aria-hidden="true"
      className={`m-skel ${className}`}
      style={{ width: w, height: h, borderRadius: r } as CSSProperties}
    />
  );
}

/** One download/media card placeholder: thumb tile, title, meta, bar. */
export function CardSkeleton({ index = 0 }: { index?: number }) {
  return (
    <div className="m-card m-skel-card" aria-hidden="true"
      style={{ "--m-delay": `${index * 0.08}s` } as CSSProperties}>
      <div className="m-card-top">
        <Skel w={52} h={40} r={10} />
        <div className="m-card-main m-skel-lines">
          <Skel w="72%" h={15} />
          <Skel w="44%" h={12} />
        </div>
      </div>
      <Skel h={6} r={3} className="m-skel-bar" />
      <div className="m-skel-meta">
        <Skel w={86} h={12} /><Skel w={44} h={12} /><Skel w={64} h={12} />
      </div>
    </div>
  );
}

export function CardListSkeleton({ label, count = 3 }: { label: string; count?: number }) {
  return (
    <div role="status" aria-label={label}>
      <div className="m-card-list" aria-hidden="true">
        {Array.from({ length: count }, (_, i) => <CardSkeleton key={i} index={i} />)}
      </div>
    </div>
  );
}

/** Home first-load: stats strip + section title + cards. */
export function HomeSkeleton() {
  return (
    <div role="status" aria-label="Opening your downloads">
      <div className="m-stats-strip m-skel-stats" aria-hidden="true">
        {Array.from({ length: 4 }, (_, i) => (
          <div key={i} className="m-stat-mini m-skel-lines m-skel-center">
            <Skel w={34} h={15} /><Skel w={52} h={10} />
          </div>
        ))}
      </div>
      <div className="m-skel-section" aria-hidden="true"><Skel w={92} h={16} /></div>
      <div className="m-card-list" aria-hidden="true">
        <CardSkeleton index={0} /><CardSkeleton index={1} /><CardSkeleton index={2} />
      </div>
    </div>
  );
}

/** Media probe in flight: thumbnail hero + title + format rows. */
export function ProbeSkeleton() {
  return (
    <div className="m-format-list" role="status" aria-label="Fetching formats">
      <div className="m-probe-hero" aria-hidden="true">
        <span aria-hidden="true" className="m-skel m-skel-thumb" />
        <div className="m-skel-hero-title"><Skel w="78%" h={15} /></div>
      </div>
      <p className="m-label" aria-hidden="true">Exact format</p>
      {Array.from({ length: 4 }, (_, i) => (
        <div key={i} className="m-format-row m-skel-row" aria-hidden="true"
          style={{ "--m-delay": `${i * 0.08}s` } as CSSProperties}>
          <Skel w={20} h={20} r={10} />
          <Skel w={`${62 - i * 7}%`} h={14} />
          <Skel w={52} h={12} />
        </div>
      ))}
    </div>
  );
}

/** Torrent inspect / peer file-list fetch: title + file rows. */
export function FileListSkeleton({ label }: { label: string }) {
  return (
    <div className="m-format-list" role="status" aria-label={label}>
      <div className="m-skel-lines" aria-hidden="true">
        <Skel w="66%" h={16} /><Skel w="40%" h={12} />
      </div>
      {Array.from({ length: 4 }, (_, i) => (
        <div key={i} className="m-file-row m-skel-row" aria-hidden="true"
          style={{ "--m-delay": `${i * 0.08}s` } as CSSProperties}>
          <Skel w={22} h={22} r={6} />
          <Skel w={`${58 - i * 6}%`} h={13} />
          <Skel w={48} h={12} />
        </div>
      ))}
    </div>
  );
}

/** Settings panel placeholder: title + label/switch rows. */
export function SettingsSkeleton({ label = "Loading settings", rows = 3 }: {
  label?: string; rows?: number;
}) {
  return (
    <div role="status" aria-label={label}>
      <div className="m-skel-lines" aria-hidden="true">
        <Skel w="46%" h={13} />
      </div>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="m-setting-row m-skel-setting" aria-hidden="true"
          style={{ "--m-delay": `${i * 0.08}s` } as CSSProperties}>
          <div className="m-skel-lines m-skel-grow">
            <Skel w="52%" h={14} /><Skel w="78%" h={11} />
          </div>
          <Skel w={50} h={30} r={15} />
        </div>
      ))}
    </div>
  );
}

/** Thumbnail with skeleton until the image actually paints, then a
 *  soft fade-in. Broken images fall back to the skeleton tile shape
 *  (never a broken-image glyph). */
export function Thumb({ src, className }: { src: string; className: string }) {
  const [state, setState] = useState<"loading" | "ready" | "error">("loading");
  return (
    <span className={`m-thumb-wrap ${className}`} aria-hidden="true">
      {state !== "ready" && <span className="m-skel m-skel-fill" />}
      {state !== "error" && (
        <img
          src={src} alt="" loading="lazy"
          className={state === "ready" ? "m-thumb-img m-thumb-ready" : "m-thumb-img"}
          onLoad={() => setState("ready")}
          onError={() => setState("error")}
        />
      )}
    </span>
  );
}
