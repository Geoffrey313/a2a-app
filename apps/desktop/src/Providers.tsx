// Providers view, restricted to the local specification source. Composes the
// shell's design-system primitives: the source list/form in the content column
// and the resolution detail in the inspector.

import { Badge, Button, Card, Input, StatusIndicator, type Status } from './primitives';
import type { SpecPhase, SpecSource } from './useSpecSource';

const STATUS_BY_PHASE: Record<SpecPhase, Status> = {
  idle: 'idle',
  loading: 'waiting',
  resolved: 'verified',
  error: 'error',
};

const STATUS_LABEL: Record<SpecPhase, string> = {
  idle: 'No specification resolved',
  loading: 'Resolving…',
  resolved: 'Specification resolved',
  error: 'Resolution failed',
};

/** Content column: the local source path and the resolve action. */
export function SpecSourcePanel({ spec }: { spec: SpecSource }) {
  const status: Status = spec.stale ? 'waiting' : STATUS_BY_PHASE[spec.phase];
  const label = spec.stale ? 'Input changed, resolve again' : STATUS_LABEL[spec.phase];
  return (
    <Card header={<strong>Local specification source</strong>}>
      <div className="stack">
        <Input
          label="Markdown file or folder path"
          placeholder="/path/to/spec.md"
          value={spec.source}
          onChange={(event) => spec.setSource(event.target.value)}
          loading={spec.phase === 'loading'}
          data-testid="spec-source-input"
        />
        <div className="row">
          <Button
            variant="primary"
            loading={spec.phase === 'loading'}
            disabled={!spec.canResolve}
            onClick={() => void spec.resolve()}
          >
            Resolve
          </Button>
          <StatusIndicator status={status} label={label} loading={spec.phase === 'loading'} />
        </div>
      </div>
    </Card>
  );
}

/** The resolved preview, a stale note, the resolution error, or a hint. */
function PreviewSection({ spec }: { spec: SpecSource }) {
  if (spec.phase === 'error') {
    return (
      <div className="stack" role="alert" data-testid="spec-error">
        <StatusIndicator status="error" label="Resolution failed" />
        <p className="muted">{spec.error}</p>
      </div>
    );
  }

  if (spec.phase === 'resolved' && spec.resolved) {
    if (spec.stale) {
      return (
        <p className="muted" data-testid="spec-stale">
          The path changed since the last resolve. Resolve again to preview and attach it.
        </p>
      );
    }
    const { title, source, preview } = spec.resolved;
    return (
      <div className="stack" data-testid="spec-preview">
        <h3>{title}</h3>
        <p className="muted">{source}</p>
        <div className="row">
          <Badge tone="accent">{preview.line_count} lines</Badge>
          <Badge tone="neutral">{preview.byte_len} bytes</Badge>
          {preview.truncated && <Badge tone="amber">truncated</Badge>}
        </div>
        <pre className="excerpt">{preview.excerpt}</pre>
        <Button
          variant="primary"
          disabled={!spec.canAttach}
          loading={spec.attaching}
          onClick={() => void spec.attach()}
        >
          Attach to flow
        </Button>
      </div>
    );
  }

  return <p className="muted">Resolve a local Markdown specification to preview it here.</p>;
}

/** Inspector body: current attachment, any attachment error, and the preview. */
export function SpecInspectorBody({ spec }: { spec: SpecSource }) {
  return (
    <div className="stack">
      {spec.attached && (
        <div className="stack" data-testid="spec-attached">
          <StatusIndicator status="verified" label="Attached to flow" />
          <p>{spec.attached.title}</p>
          <p className="muted">{spec.attached.source}</p>
        </div>
      )}
      {spec.attachError && (
        <div className="stack" role="alert" data-testid="spec-attach-error">
          <StatusIndicator status="error" label="Attachment error" />
          <p className="muted">{spec.attachError}</p>
        </div>
      )}
      <PreviewSection spec={spec} />
    </div>
  );
}
