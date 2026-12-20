import { toast } from "sonner";
import { useStore } from "../lib/store";
import { errText } from "../lib/transport";
import { Button } from "./Button";
import { PlusIcon, SearchIcon } from "./icons";
import { Wordmark } from "./Logo";
import { useTranslation } from "react-i18next";

export function TopBar() {
  const { t } = useTranslation();
  const searchQuery = useStore((s) => s.searchQuery);
  const setSearchQuery = useStore((s) => s.setSearchQuery);
  const savedFilters = useStore((s) => s.savedFilters);
  const saveFilter = useStore((s) => s.saveFilter);
  const openAdd = useStore((s) => s.openAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);

  const trimmedQuery = searchQuery.trim();
  const querySaved = trimmedQuery !== "" && savedFilters.some((f) => f.query === trimmedQuery);

  return (
    <header className="topbar">
      <Wordmark />
      <div className="search-wrap topbar-search">
        <SearchIcon />
        <input
          id="topbar-search"
          className="input"
          type="search"
          placeholder={t("toolbar.search_hint")}
          aria-label={t("toolbar.search")}
          title={t("toolbar.search_help")}
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              setSearchQuery("");
              (e.target as HTMLInputElement).blur();
            }
          }}
        />
      </div>
      {trimmedQuery !== "" && !querySaved ? (
        <Button
          size="sm"
          title="Save this search under Saved views in the sidebar"
          onClick={() => { void saveFilter(trimmedQuery).then(() => toast.success("Filter saved")).catch((e) => toast.error(errText(e))); }}
        >
          Save filter
        </Button>
      ) : null}
      <div className="spacer" />
      <Button variant="primary" aria-label={t("toolbar.add_download")} onClick={() => openAdd(clipboardUrl ?? undefined, { deferProbe: Boolean(clipboardUrl) })}>
        <PlusIcon width={15} height={15} /> <span className="topbar-add-label">{t("toolbar.add_download")}</span><span className="topbar-add-short" aria-hidden="true">{t("toolbar.add")}</span>
      </Button>
    </header>
  );
}
