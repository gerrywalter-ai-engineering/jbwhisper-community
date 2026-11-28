/**
 * Section tabs.
 *
 * The main window had grown to fifteen cards in one column: the control you
 * need thirty seconds before a call sat below model routing and retrieval
 * budgets. Sections put the live controls first and the settings behind a
 * click.
 *
 * Tabs create their own hazard, though — anything hidden is anything you cannot
 * check at a glance — so the state that matters during an interview lives in
 * the transport strip above these, never inside a panel.
 *
 * Keyboard behaviour follows the WAI-ARIA pattern: arrows move between tabs,
 * Home and End jump to the ends, and only the selected tab is in the tab order,
 * so Tab moves out to the content rather than through every section.
 */

import { useCallback, useRef, type JSX, type KeyboardEvent, type ReactNode } from 'react';

export interface TabDefinition {
  id: string;
  label: string;
  /** A short count or state shown beside the label, when there is one worth showing. */
  badge?: string | undefined;
}

interface TabsProps {
  tabs: readonly TabDefinition[];
  active: string;
  onChange: (id: string) => void;
}

export function Tabs({ tabs, active, onChange }: TabsProps): JSX.Element {
  const listRef = useRef<HTMLDivElement | null>(null);

  const move = useCallback(
    (event: KeyboardEvent<HTMLDivElement>) => {
      const index = tabs.findIndex((tab) => tab.id === active);
      if (index < 0) return;

      let next: number | null = null;
      if (event.key === 'ArrowRight') next = (index + 1) % tabs.length;
      if (event.key === 'ArrowLeft') next = (index - 1 + tabs.length) % tabs.length;
      if (event.key === 'Home') next = 0;
      if (event.key === 'End') next = tabs.length - 1;
      if (next === null) return;

      event.preventDefault();
      const target = tabs[next];
      if (!target) return;

      onChange(target.id);
      // Focus follows selection, so the arrow keys move the visible focus ring
      // rather than leaving it behind on the old tab.
      listRef.current?.querySelector<HTMLButtonElement>(`#tab-${target.id}`)?.focus();
    },
    [tabs, active, onChange],
  );

  return (
    <div className="tabs" role="tablist" aria-label="Sections" ref={listRef} onKeyDown={move}>
      {tabs.map((tab) => {
        const selected = tab.id === active;
        return (
          <button
            key={tab.id}
            id={`tab-${tab.id}`}
            type="button"
            role="tab"
            className={`tabs__tab ${selected ? 'tabs__tab--active' : ''}`}
            aria-selected={selected}
            aria-controls={`panel-${tab.id}`}
            tabIndex={selected ? 0 : -1}
            onClick={() => onChange(tab.id)}
          >
            <span className="tabs__label">{tab.label}</span>
            {tab.badge ? <span className="tabs__badge">{tab.badge}</span> : null}
          </button>
        );
      })}
    </div>
  );
}

export function TabPanel({
  id,
  active,
  children,
}: {
  id: string;
  active: string;
  children: ReactNode;
}): JSX.Element | null {
  if (id !== active) return null;

  return (
    <section
      id={`panel-${id}`}
      role="tabpanel"
      aria-labelledby={`tab-${id}`}
      className="grid"
      tabIndex={-1}
    >
      {children}
    </section>
  );
}
