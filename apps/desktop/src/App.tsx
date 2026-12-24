import { useState } from 'react';
import { Activity, Cpu } from 'lucide-react';
import { APP_NAME } from './appInfo';
import { AppShell, Sidebar, TopBar } from './shell';
import type { SidebarGroup } from './shell';
import { ThemeProvider } from './theme';
import { FlowView } from './flow/FlowView';
import { AgentsScreen } from './agents/AgentsScreen';

type View = 'flow' | 'agents';

const NAV: SidebarGroup[] = [
  {
    id: 'nav',
    items: [
      { id: 'flow', label: 'Flow', icon: <Activity size={15} /> },
      { id: 'agents', label: 'Agents', icon: <Cpu size={15} /> },
    ],
  },
];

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
        {view === 'flow' ? <FlowView /> : <AgentsScreen />}
      </AppShell>
    </ThemeProvider>
  );
}
