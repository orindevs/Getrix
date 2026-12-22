// Background scroll lock for modal layers (sheets, notification
// panel, onboarding). The mobile shell scrolls the document root, so
// without this a swipe on a panel chains through to the page behind
// it (Qasim, 2026-12-22: scrolling notifications scrolled Home).
// Reference-counted: nested layers (confirm over detail) unlock only
// when the last layer closes, restoring the exact scroll position.
let locks = 0;
let savedScrollY = 0;
let prevHtmlOverflow = "";
let prevBodyOverflow = "";
let prevHtmlOverscroll = "";
let touchStartY: number | null = null;
let touchStartX: number | null = null;

const ALLOW_SELECTOR =
  '[data-scrollable="true"], .m-sheet, .m-notif-panel, .notif-panel, .m-onboard, textarea, select, input[type="range"]';

function scrollableAncestor(target: EventTarget | null, horizontal: boolean): HTMLElement | null {
  let el = target instanceof HTMLElement ? target : null;
  while (el && el !== document.body) {
    const style = getComputedStyle(el);
    if (horizontal) {
      if ((style.overflowX === "auto" || style.overflowX === "scroll")
        && el.scrollWidth > el.clientWidth) return el;
    } else if ((style.overflowY === "auto" || style.overflowY === "scroll")
      && el.scrollHeight > el.clientHeight) return el;
    el = el.parentElement;
  }
  return null;
}

function onTouchStart(e: TouchEvent) {
  touchStartY = e.touches[0]?.clientY ?? null;
  touchStartX = e.touches[0]?.clientX ?? null;
}

function onTouchMove(e: TouchEvent) {
  const target = e.target;
  // Touches outside any modal scroller never scroll the background.
  if (!(target instanceof HTMLElement) || !target.closest(ALLOW_SELECTOR)) {
    e.preventDefault();
    return;
  }
  const y = e.touches[0]?.clientY;
  const x = e.touches[0]?.clientX;
  if (y === undefined || x === undefined || touchStartY === null || touchStartX === null) return;
  const dy = y - touchStartY;
  const dx = x - touchStartX;
  if (Math.abs(dx) > Math.abs(dy)) {
    if (!scrollableAncestor(target, true)) e.preventDefault();
    return;
  }
  const scroller = scrollableAncestor(target, false);
  // Panel content fits (nothing to scroll) or the swipe would chain
  // past the panel's top/bottom edge into the page behind: block it.
  if (!scroller) { e.preventDefault(); return; }
  const atTop = scroller.scrollTop <= 0;
  const atBottom = scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 1;
  if ((atTop && dy > 0) || (atBottom && dy < 0)) e.preventDefault();
}

function onWheel(e: WheelEvent) {
  const target = e.target;
  if (!(target instanceof HTMLElement) || !target.closest(ALLOW_SELECTOR)) {
    e.preventDefault();
    return;
  }
  const scroller = scrollableAncestor(target, false);
  if (!scroller) { e.preventDefault(); return; }
  const atTop = scroller.scrollTop <= 0;
  const atBottom = scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 1;
  if ((atTop && e.deltaY < 0) || (atBottom && e.deltaY > 0)) e.preventDefault();
}

/** Lock background scrolling; returns the unlock function. */
export function lockScroll(): () => void {
  locks += 1;
  if (locks === 1) {
    savedScrollY = window.scrollY;
    const html = document.documentElement;
    prevHtmlOverflow = html.style.overflow;
    prevBodyOverflow = document.body.style.overflow;
    prevHtmlOverscroll = html.style.overscrollBehavior;
    html.style.overflow = "hidden";
    document.body.style.overflow = "hidden";
    html.style.overscrollBehavior = "none";
    html.classList.add("getrix-scroll-locked");
    document.addEventListener("touchstart", onTouchStart, { passive: true });
    document.addEventListener("touchmove", onTouchMove, { passive: false });
    document.addEventListener("wheel", onWheel, { passive: false });
  }
  let released = false;
  return () => {
    if (released) return;
    released = true;
    locks = Math.max(0, locks - 1);
    if (locks > 0) return;
    const html = document.documentElement;
    html.style.overflow = prevHtmlOverflow;
    document.body.style.overflow = prevBodyOverflow;
    html.style.overscrollBehavior = prevHtmlOverscroll;
    html.classList.remove("getrix-scroll-locked");
    document.removeEventListener("touchstart", onTouchStart);
    document.removeEventListener("touchmove", onTouchMove);
    document.removeEventListener("wheel", onWheel);
    touchStartY = null;
    touchStartX = null;
    if (window.scrollY !== savedScrollY) window.scrollTo(0, savedScrollY);
  };
}
