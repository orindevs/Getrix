/** Shown outside the desktop shell; never substitutes simulated application data. */
import { useTranslation } from "react-i18next";
export function BackendRequired() {
  const { t } = useTranslation();
  return (
    <main className="backend-required" aria-labelledby="backend-required-title">
      <h1 id="backend-required-title">Desktop app required</h1>
      <p>Getrix needs its desktop application and backend to show downloads and perform actions.</p>
      <p>Open Getrix from the desktop application. No download data is available in this browser view.</p>
    </main>
  );
}
