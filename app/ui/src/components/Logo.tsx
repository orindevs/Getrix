// Brand mark: orange G monogram (approved logo, assets/logo.png).
import logoUrl from "../assets/logo.png";

export function LogoMark({ size = 20, bg = false }: { size?: number; bg?: boolean }) {
  // bg kept for call-site compatibility; the mark ships with its own dark tile.
  void bg;
  return (
    <img
      src={logoUrl}
      width={size}
      height={size}
      alt=""
      aria-hidden="true"
      style={{ display: "block", width: size, height: size, borderRadius: Math.max(2, Math.round(size * 0.18)) }}
    />
  );
}

export function Wordmark({ size = 20 }: { size?: number }) {
  return (
    <span className="wordmark" style={{ fontSize: Math.max(13, Math.round(size * 0.8)) }}>
      <LogoMark size={size} />
      Getrix
    </span>
  );
}
