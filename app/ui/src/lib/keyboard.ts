/** Global shortcuts must not act underneath an open dialog, menu or listbox. */
export function shortcutBlocked(event: Event): boolean {
  if (event.defaultPrevented) return true;
  // Query open state instead of the focus ancestry: a closing menu keeps its
  // node in the DOM through the exit animation, and shortcuts must work again
  // the moment the menu starts closing (not only after focus is restored).
  if (
    document.querySelector(
      '[role="dialog"][data-state="open"], [role="alertdialog"][data-state="open"], [role="menu"][data-state="open"], [role="listbox"][data-state="open"]',
    )
  ) {
    return true;
  }
  const target = event.target;
  if (target instanceof Element && target.closest('[role="dialog"], [role="alertdialog"]')) return true;
  return false;
}
