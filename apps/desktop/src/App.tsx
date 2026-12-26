import { useEffect, useState } from 'react';
import { Activity, BookOpen, Cpu, FileText, Workflow } from 'lucide-react';
import { APP_NAME } from './appInfo';
import { AppShell, Sidebar, TopBar, InspectorPanel } from './shell';
import type { SidebarGroup } from './shell';
import { ThemeProvider } from './theme';
import { FlowView } from './flow/FlowView';
import { AgentsScreen } from './agents/AgentsScreen';
import { SkillsScreen } from './skills/SkillsScreen';
import { WorkflowsScreen } from './workflows/WorkflowsScreen';
import { SpecSourcePanel, SpecInspectorBody } from './Providers';
import { useSpecSource } from './useSpecSource';
import { openSession } from './api/ipc';

type View = 'flow' | 'agents' | 'skills' | 'providers' | 'workflows';

const NAV: SidebarGroup[] = [
  {
    id: 'nav',
    items: [
      { id: 'flow', label: 'Flow', icon: <Activity size={15} /> },
      { id: 'agents', label: 'Agents', icon: <Cpu size={15} /> },
      { id: 'skills', label: 'Skills', icon: <BookOpen size={15} /> },
      { id: 'workflows', label: 'Workflows', icon: <Workflow size={15} /> },
      { id: 'providers', label: 'Providers', icon: <FileText size={15} /> },
    ],
  },
];

export default function App() {
  const [view, setView] = useState<View>('flow');

  // A session dedicated to the local specification source, opened lazily the
  // first time the Providers view is shown. Attachment is session-scoped on the
  // daemon, so the view needs an open session before it can attach; previewing
  // a path does not.
  const [specSessionId, setSpecSessionId] = useState<string | null>(null);
  useEffect(() => {
    if (view !== 'providers' || specSessionId) {
      return;
    }
    let cancelled = false;
    openSession()
      .then((handshake) => {
        if (!cancelled) {
          setSpecSessionId(handshake.session_id);
        }
      })
      .catch(() => {
        // Best effort: without a session the view still previews; only
        // attachment stays disabled.
      });
    return () => {
      cancelled = true;
    };
  }, [view, specSessionId]);

  const spec = useSpecSource(specSessionId);

  return (
    <ThemeProvider>
      <AppShell
        sidebar={
          <Sidebar
            groups={NAV}
            activeId={view}
            onSelect={(id) => setView(id as View)}
            ariaLabel="Primary"
          />
        }
        topBar={<TopBar title={<h1>{APP_NAME}</h1>} />}
        inspector={
          view === 'providers' ? (
            <InspectorPanel title="Specification">
              <SpecInspectorBody spec={spec} />
            </InspectorPanel>
          ) : undefined
        }
      >
        {view === 'flow' && <FlowView />}
        {view === 'agents' && <AgentsScreen />}
        {view === 'skills' && <SkillsScreen />}
        {view === 'workflows' && <WorkflowsScreen />}
        {view === 'providers' && (
          <section aria-label="Providers" className="view">
            <SpecSourcePanel spec={spec} />
          </section>
        )}
      </AppShell>
    </ThemeProvider>
  );
}
