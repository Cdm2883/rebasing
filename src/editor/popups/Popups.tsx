/** React popups for the editor, rendered as a workbench overlay. */
import { useMemo, useState, type CSSProperties, type KeyboardEvent } from "react";
import clsx from "clsx";
import { HighlightedText, Icon, List, Popup, Spinner, T, firstSelectable, fuzzyMatch } from "@/ui";
import { useFileColors } from "@/workbench/fileColors";

import { useRowHeight } from "@/ui/density";
import { closePopup, useLspPopup, type ListPopupItem, type LspPopup } from "./popupStore";
import styles from "./Popups.module.css";
import { FilePreviewPopup } from "./FilePreviewPopup";

function ItemIcon({ item }: { item: ListPopupItem }) {
  if (item.icon) return <Icon name={item.icon} size={14} className={styles.itemIcon} />;
  return <span className={styles.iconSpacer} />;
}

type ListPopupRow =
  | { kind: "action"; item: ListPopupItem; match: number[] | null }
  | { kind: "section"; key: string; label?: string };

const isListSection = (row: ListPopupRow) => row.kind === "section";
const dividerHeight = (row: ListPopupRow) => (row.kind === "section" && !row.label ? 9 : undefined);
const MAX_LIST_ROWS = 12;

function listPopupRows(items: ListPopupItem[], query: string): ListPopupRow[] {
  const rows: ListPopupRow[] = [];
  let previous: string | undefined;
  for (const item of items) {
    const match = query ? fuzzyMatch(item.label, query) : null;
    if (query && match === null) continue;
    const { section } = item;
    if (section?.id !== previous && (section?.label || rows.length)) {
      rows.push({ kind: "section", key: `section:${rows.length}`, label: section?.label });
    }
    rows.push({ kind: "action", item, match });
    previous = section?.id;
  }
  return rows;
}

function ListPopup({ popup }: { popup: Extract<LspPopup, { kind: "list" }> }) {
  const copyPath = popup.layout === "copyPath";
  const [query, setQuery] = useState("");
  const rows = useMemo(() => listPopupRows(popup.items, query), [popup.items, query]);
  const firstEnabled = rows.findIndex((row) => row.kind === "action" && !row.item.disabled);
  const [activeId, setActiveId] = useState<string | null>(null);
  const selected = rows.findIndex((row) => row.kind === "action" && row.item.id === activeId);
  const activeIndex = selected >= 0 ? selected : firstEnabled >= 0 ? firstEnabled : firstSelectable(rows, isListSection);
  const activeItem = rows[activeIndex]?.kind === "action" ? rows[activeIndex].item : undefined;
  const showIcons = !popup.compact || popup.items.some((item) => item.icon || item.symbol);
  const fileColors = useFileColors("navigation");

  const activate = (item: ListPopupItem) => {
    if (item.disabled) return;
    closePopup();
    void item.run();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    if (popup.numbered && !query && /^[1-9]$/.test(e.key)) {
      const item = popup.items[Number(e.key) - 1];
      e.preventDefault();
      if (item) activate(item);
    } else if (e.key === "Backspace" && query) {
      setQuery(query.slice(0, -1));
      setActiveId(null);
      e.preventDefault();
    } else if (e.key.length === 1 && !(e.key === " " && !query)) {
      setQuery(query + e.key);
      setActiveId(null);
      e.preventDefault();
    }
  };

  const rowHeight = useRowHeight();
  const height = Math.min(
    MAX_LIST_ROWS * rowHeight,
    rows.reduce((sum, row) => sum + (dividerHeight(row) ?? rowHeight), 0) || rowHeight,
  );
  const width = useMemo(() => {
    const chars = Math.max(
      popup.title.length + (popup.pin ? 4 : 0),
      ...popup.items.map(
        (i) => i.label.length + (i.leadingDetail?.length ?? 0) + (i.preview?.length ?? 0) + (i.detail?.length ?? 0) + (i.shortcut?.length ?? 0),
      ),
    );
    const padding = popup.compact ? 44 + (showIcons ? 20 : 0) : 90;
    return Math.min(720, Math.max(popup.compact ? 272 : 320, chars * 7 + padding + (popup.numbered ? 16 : 0)));
  }, [popup, showIcons]);
  const leadingDetailChars = Math.max(0, ...popup.items.map((item) => item.leadingDetail?.length ?? 0));
  const popupSize = {
    ...(!copyPath && { width }),
    "--list-leading-detail-width": `${leadingDetailChars + 1}ch`,
  } as CSSProperties;
  const indexOf = (item: ListPopupItem) => popup.items.indexOf(item);
  return (
    <Popup
      open
      anchor={popup.anchor}
      onClose={closePopup}
      aria-label={popup.title}
      resizable={copyPath ? "both" : undefined}
      className={clsx(styles.listPopup, copyPath && styles.copyPathPopup, popup.compact && styles.compactListPopup, popup.anchor === "center" && styles.centeredList)}
      style={popupSize}
    >
      <div className={styles.listMain} data-testid="list-popup" aria-busy={popup.busy || undefined}>
        {(popup.title || popup.busy || query || popup.pin) && (
          <div className={styles.listHeader}>
            <span className={styles.listTitle}>{popup.title}</span>
            {popup.busy && <Spinner size={12} />}
            {query && <span className={styles.query}>{query}</span>}
          </div>
        )}
        <div onKeyDown={onKeyDown} className={styles.listBody} style={{ height }}>
          <List
            items={rows}
            getKey={(row) => (row.kind === "section" ? row.key : row.item.id)}
            isSection={isListSection}
            sectionHeightOf={dividerHeight}
            renderSection={(row) => (row.kind === "section" && row.label ? <T>{row.label}</T> : <span className={styles.listDivider} />)}
            activeIndex={activeIndex}
            onActiveChange={(index) => {
              const row = rows[index];
              setActiveId(row?.kind === "action" ? row.item.id : null);
            }}
            hoverSelects
            autoFocus
            aria-label={popup.title}
            rowTint={(row) => (fileColors && row.kind === "action" && row.item.location ? fileColors(row.item.location.path) : undefined)}
            onActivate={(row) => row.kind === "action" && activate(row.item)}
            empty={
              popup.busy ? (
                <span className={styles.empty}><T>Computing…</T></span>
              ) : (
                <span className={styles.empty}><T>Nothing matches</T></span>
              )
            }
            renderItem={(row) => {
              if (row.kind !== "action") return null;
              const { item, match } = row;
              const n = popup.numbered && !query ? indexOf(item) + 1 : 0;
              const name = <HighlightedText className={styles.label} text={item.label} indices={match} tone="accent" />;
              const shortcut = item.shortcut && <span className={styles.shortcut}>{item.shortcut}</span>;
              return (
                <div
                  className={clsx(styles.item, item.disabled && styles.disabled, item.emphasis && styles.emphasis)}
                  title={item.disabled ?? undefined}
                  data-testid="list-popup-item"
                  data-path={item.location?.path}
                  data-line={item.location?.line}
                >
                  {leadingDetailChars > 0 && (
                    <span className={styles.leadingDetail} title={item.leadingDetail}>{item.leadingDetail}</span>
                  )}
                  {popup.numbered && <span className={styles.mnemonic}>{n > 0 && n <= 9 ? n : ""}</span>}
                  {showIcons && <ItemIcon item={item} />}
                  {name}
                  {copyPath && shortcut}
                  {item.preview && <span className={styles.preview} title={item.preview}>{copyPath ? <bdi>{item.preview}</bdi> : item.preview}</span>}
                  {!copyPath && <span className={styles.spacer} />}
                  {item.detail && <span className={styles.detail}>{item.detail}</span>}
                  {!copyPath && shortcut}
                </div>
              );
            }}
          />
        </div>
      </div>
    </Popup>
  );
}

/** Overlay host: renders the current editor popup, if any. */
export function Popups() {
  const popup = useLspPopup((s) => s.popup);
  const seq = useLspPopup((s) => s.seq);
  if (!popup) return null;
  switch (popup.kind) {
    case "list":
      return <ListPopup key={seq} popup={popup} />;
    case "filePreview":
      return <FilePreviewPopup key={seq} popup={popup} />;
  }
}


