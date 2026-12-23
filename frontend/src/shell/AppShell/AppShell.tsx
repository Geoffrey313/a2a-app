import type { ReactNode } from "react";
import styles from "./AppShell.module.css";

export interface AppShellProps {
  sidebar: ReactNode;
  topBar: ReactNode;
  children: ReactNode;
  inspector?: ReactNode;
}

/**
 * Desktop layout frame: fixed navigation rail, top bar, a bounded main content
 * column and an optional right inspector. Composes the other shell parts.
 */
export function AppShell({ sidebar, topBar, children, inspector }: AppShellProps) {
  return (
    <div className={styles.shell} data-expect-token="base">
      {sidebar}
      <div className={styles.main}>
        {topBar}
        <div className={styles.body}>
          <main className={styles.content}>{children}</main>
          {inspector}
        </div>
      </div>
    </div>
  );
}
