// Lucide icon set (24 viewBox, stroke 2, round caps/joins — lucide.dev
// geometry). Default 18px (--icon-md). No emoji, no filled glyphs.
import type { ReactNode, SVGProps } from "react";

type P = SVGProps<SVGSVGElement>;
const base = (p: P) => ({
  viewBox: "0 0 24 24",
  fill: "none",
  stroke: "currentColor",
  width: 18,
  height: 18,
  strokeWidth: 2,
  strokeLinecap: "round" as const,
  strokeLinejoin: "round" as const,
  ...p,
});

export const PlusIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 5v14M5 12h14" /></svg>);
export const MenuIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M4 6h16M4 12h16M4 18h16" /></svg>);
export const SearchIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><circle cx="11" cy="11" r="7" /><path d="M21 21l-4.5-4.5" /></svg>);
export const PauseIcon = (p: P) => (<svg aria-hidden="true" {...base(p)} strokeWidth={2.8}><path d="M9 5v14M15 5v14" /></svg>);
export const PlayIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 4l14 8-14 8V4z" /></svg>);
export const DotsIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><circle cx="5" cy="12" r="1" /><circle cx="12" cy="12" r="1" /><circle cx="19" cy="12" r="1" /></svg>);
export const FolderIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /></svg>);
export const OpenIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M14 4h6v6" /><path d="M20 4L11 13" /><path d="M19 13v6a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1h6" /></svg>);
export const XIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 6l12 12M18 6L6 18" /></svg>);
export const ChevronDownIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 9l6 6 6-6" /></svg>);
export const ChevronLeftIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M15 6l-6 6 6 6" /></svg>);
export const ChevronRightIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M9 6l6 6-6 6" /></svg>);
export const CheckIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>);
export const CopyIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="9" y="9" width="11" height="11" /><path d="M5 15H4V4h11v1" /></svg>);
export const TrashIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M4 7h16" /><path d="M9 7V4h6v3" /><path d="M6 7l1 13h10l1-13" /><path d="M10 11v6M14 11v6" /></svg>);
export const RetryIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M20 12a8 8 0 1 1-2.34-5.66" /><path d="M20 3v5h-5" /></svg>);
export const DownloadIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 4v10" /><path d="M7 10l5 5 5-5" /><path d="M4 20h16" /></svg>);
export const GaugeIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M4 15a8 8 0 1 1 16 0" /><path d="M12 15l3.5-3.5" /><path d="M3 19h18" /></svg>);
export const LinkIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M10 14a5 5 0 0 0 7.07 0l2.83-2.83a5 5 0 0 0-7.07-7.07L11.5 5.4" /><path d="M14 10a5 5 0 0 0-7.07 0L4.1 12.83a5 5 0 0 0 7.07 7.07l1.33-1.3" /></svg>);
export const ClockIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><circle cx="12" cy="12" r="8.5" /><path d="M12 7.5V12l3 2" /></svg>);
export const CircleDashedIcon = (p: P) => (<svg aria-hidden="true" {...base(p)} strokeDasharray="4.5 3.5"><circle cx="12" cy="12" r="8.5" /></svg>);
export const LayersIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 3l9 5-9 5-9-5 9-5z" /><path d="M3 13l9 5 9-5" /></svg>);
export const ListIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M9 6h12M9 12h12M9 18h12" /><path d="M4 6h.01M4 12h.01M4 18h.01" strokeWidth={2.6} /></svg>);
export const HomeIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M4 11.5L12 4l8 7.5" /><path d="M6.5 9.5V20h11V9.5" /><path d="M10 20v-5h4v5" /></svg>);
export const HistoryIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M3.5 12a8.5 8.5 0 1 0 2.5-6L3.5 8.5" /><path d="M3.5 3.5v5h5" /><path d="M12 7.5V12l3 2" /></svg>);
export const FilmIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="3" y="4" width="18" height="16" /><path d="M7.5 4v16M16.5 4v16M3 8.5h4.5M3 15.5h4.5M16.5 8.5H21M16.5 15.5H21" /></svg>);
export const MagnetIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 4v7a6 6 0 0 0 12 0V4" /><path d="M6 4h5v5H6zM13 4h5v5h-5z" /></svg>);
export const CalendarIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="3" y="5" width="18" height="16" /><path d="M3 10h18M8 3v4M16 3v4" /></svg>);
export const GlobeIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><circle cx="12" cy="12" r="8.5" /><path d="M3.5 12h17" /><path d="M12 3.5c2.4 2.3 3.6 5.2 3.6 8.5s-1.2 6.2-3.6 8.5c-2.4-2.3-3.6-5.2-3.6-8.5s1.2-6.2 3.6-8.5z" /></svg>);
export const SlidersIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M4 7h9M17 7h3M4 12h3M11 12h9M4 17h11M19 17h1" /><circle cx="15" cy="7" r="2" /><circle cx="9" cy="12" r="2" /><circle cx="17" cy="17" r="2" /></svg>);
export const AlertIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 4l9.5 16h-19z" /><path d="M12 10v4.5M12 17.2h.01" strokeWidth={2.2} /></svg>);
export const BellIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 16v-5a6 6 0 0 1 12 0v5l1.5 3h-15z" /><path d="M10 21a2.2 2.2 0 0 0 4 0" /></svg>);
export const GridIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="4" y="4" width="7" height="7" rx="1.5" /><rect x="13" y="4" width="7" height="7" rx="1.5" /><rect x="4" y="13" width="7" height="7" rx="1.5" /><rect x="13" y="13" width="7" height="7" rx="1.5" /></svg>);
export const StarIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 4l2.3 4.9 5.4.7-4 3.8 1 5.3L12 16.2 7.3 18.7l1-5.3-4-3.8 5.4-.7z" /></svg>);
export const CheckCircleIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><circle cx="12" cy="12" r="8.5" /><path d="M8.5 12.5l2.5 2.5 4.5-5" /></svg>);
export const MusicIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M9 18V5l12-2v13" /><circle cx="6" cy="18" r="3" /><circle cx="18" cy="16" r="3" /></svg>);
export const ImageIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="3" y="3" width="18" height="18" rx="2" /><circle cx="9" cy="9" r="2" /><path d="M21 15l-5-5L5 21" /></svg>);
export const ArchiveIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><rect x="2" y="3" width="20" height="5" /><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8" /><path d="M10 12h4" /></svg>);
export const FileTextIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" /><path d="M14 2v6h6M16 13H8M16 17H8M10 9H8" /></svg>);
export const CodeIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M16 18l6-6-6-6M8 6l-6 6 6 6" /></svg>);
export const PackageIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M21 8l-9-5-9 5v8l9 5 9-5V8z" /><path d="M3 8l9 5 9-5M12 13v9" /></svg>);
export const FileIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M6 3h8l4 4v14H6z" /><path d="M14 3v4h4" /></svg>);

/** Browser glyphs for Settings → Browsers (P0): simplified stroke marks
 *  in the Rim icon language — recognisable shapes, no brand artwork. */
export function BrowserIcon({ browser, ...p }: { browser: string } & P) {
  const paths: Record<string, ReactNode> = {
    // Chrome/Chromium: ring + centre hub + three spokes.
    chrome: (<><circle cx="12" cy="12" r="8.5" /><circle cx="12" cy="12" r="3.2" /><path d="M12 3.5h8M20 17l-5.5-3M5 18.5L8.8 12" /></>),
    chromium: (<><circle cx="12" cy="12" r="8.5" /><circle cx="12" cy="12" r="3.2" /><path d="M12 3.5h8M20 17l-5.5-3M5 18.5L8.8 12" /></>),
    // Firefox: swirl around a globe.
    firefox: (<><circle cx="12" cy="13" r="5" /><path d="M20.5 9a9 9 0 1 0 .5 5M17 4.5c1.8 1 3 2.6 3.5 4.5-1.6-.4-3-.2-4.3.6" /></>),
    // Brave: shield.
    brave: (<><path d="M12 3l7 2.5V11c0 5-3 8.4-7 10-4-1.6-7-5-7-10V5.5z" /><path d="M9 9.5l3 2 3-2M12 11.5V16" /></>),
    // Edge: wave swirl.
    edge: (<><path d="M20 15.5A8.5 8.5 0 1 1 12 3.5c4 0 7.5 2.8 8.3 6.7H9.5a3.8 3.8 0 0 0 7.4 1.3" /></>),
    // Opera: bold O.
    opera: (<><ellipse cx="12" cy="12" rx="6.5" ry="8.5" /><ellipse cx="12" cy="12" rx="2.6" ry="5" /></>),
    // Vivaldi: V.
    vivaldi: (<><path d="M4 4l8 16L20 4" /><path d="M8.5 4L12 11l3.5-7" /></>),
  };
  const key = browser.startsWith("firefox") ? "firefox" : browser.startsWith("chrome") ? "chrome" : browser;
  return (
    <span className="browser-icon" aria-hidden="true">
      <svg {...base(p)}>{paths[key] ?? paths["chromium"]}</svg>
    </span>
  );
}
export const MicIcon = (p: P) => (<svg aria-hidden="true" {...base(p)}><path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" /><path d="M19 10v2a7 7 0 0 1-14 0v-2" /><path d="M12 19v3" /></svg>);
