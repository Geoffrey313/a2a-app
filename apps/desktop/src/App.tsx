import { useState } from 'react';
import { Activity, Cpu, Workflow } from 'lucide-react';
import { APP_NAME } from './appInfo';
import { AppShell, Sidebar, TopBar } from './shell';
import type { SidebarGroup } from './shell';
import { ThemeProvider } from './theme';
import { FlowView } from './flow/FlowView';
import { AgentsScreen } from './agents/AgentsScreen';
import { WorkflowsScreen } from './workflows/WorkflowsScreen';

type View = 'flow' | 'agents' | 'workflows';

const NAV: SidebarGroup[] = [
  {
    id: 'nav',
    items: [
      { id: 'flow', label: 'Flow', icon: <Activity size={15} /> },
      { id: 'agents', label: 'Agents', icon: <Cpu size={15} /> },
      { id: 'workflows', label: 'Workflows', icon: <Workflow size={15} /> },
    ],
  },
];

function screenFor(view: View) {
  switch (view) {
    case 'agents':
      return <AgentsScreen />;
    case 'workflows':
      return <WorkflowsScreen />;
    default:
      return <FlowView />;
  }
}

export default function App() {
  const [view, setView] = useState<View>('flow');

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
      >
        {screenFor(view)}
      </AppShell>
    </ThemeProvider>
  );
}
