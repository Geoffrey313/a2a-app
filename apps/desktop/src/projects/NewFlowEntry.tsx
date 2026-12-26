// The New Flow entry relay: the observable result of "Validate and launch" on
// the Projects screen. It shows the fields a flow start needs, pre-filled from
// the validated launch intent. The full New Flow assistant is another screen
// (out of this story's scope); this entry is where a validated project hands
// off to it.

import { Badge, Button, Card } from '../primitives';
import styles from './ProjectsView.module.css';
import type { LaunchIntent } from './types';

export interface NewFlowEntryProps {
  intent: LaunchIntent | null;
  onDismiss?: () => void;
}

export function NewFlowEntry({ intent, onDismiss }: NewFlowEntryProps) {
  if (!intent) {
    return null;
  }
  return (
    <Card>
      <section className={styles.inspector} aria-label="New flow entry">
        <div>
          <h2 className={styles.heading}>New flow</h2>
          <Badge tone="accent">Pre-filled from project</Badge>
        </div>
        <dl className={styles.meta}>
          <dt>Project</dt>
          <dd className={styles.mono}>{intent.project_id}</dd>
          <dt>Repository</dt>
          <dd className={styles.mono}>{intent.repository}</dd>
          <dt>Base branch</dt>
          <dd className={styles.mono}>{intent.base_branch}</dd>
        </dl>
        {onDismiss && (
          <div className={styles.detailActions}>
            <Button variant="ghost" onClick={onDismiss}>
              Dismiss
            </Button>
          </div>
        )}
      </section>
    </Card>
  );
}
