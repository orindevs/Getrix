// Shared amber-glass toaster for every window (main, mobile,
// dialog, finish, tray). One place owns position/duration/icons so
// no surface falls back to Sonner's raw numbered black box.
import { Toaster } from "sonner";
import { AlertIcon, BellIcon, CheckCircleIcon } from "./icons";

export function GetrixToaster({
  position = "bottom-center",
  theme,
  aboveBottomNav = false,
}: {
  position?: "top-center" | "bottom-center" | "bottom-right";
  theme?: "light" | "dark" | "system";
  /** Mobile: sit above the floating bottom nav + FAB. */
  aboveBottomNav?: boolean;
}) {
  const offset = aboveBottomNav
    ? "calc(var(--m-nav-h, 72px) + 24px + env(safe-area-inset-bottom))"
    : undefined;
  return (
    <Toaster
      position={position}
      theme={theme}
      duration={3200}
      visibleToasts={3}
      expand={false}
      offset={offset}
      mobileOffset={offset}
      icons={{
        success: <CheckCircleIcon width={17} height={17} />,
        error: <AlertIcon width={17} height={17} />,
        info: <BellIcon width={17} height={17} />,
        warning: <AlertIcon width={17} height={17} />,
      }}
      toastOptions={{ duration: 3200 }}
    />
  );
}
