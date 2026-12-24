import { useState, type ReactNode } from 'react';
import { Activity, BookOpen, Cpu } from 'lucide-react';
import { APP_NAME } from './appInfo';
import { AppShell, Sidebar, TopBar } from './shell';
import type { SidebarGroup } from './shell';
import { ThemeProvider } from './theme';
import { FlowView } from './flow/FlowView';
import { AgentsScreen } from './agents/AgentsScreen';
import { SkillsScreen } from './skills/SkillsScreen';

type View = 'flow' | 'agents' | 'skills';

const NAV: SidebarGroup[] = [
  {
    id: 'nav',
    items: [
      { id: 'flow', label: 'Flow', icon: <Activity size={15} /> },
      { id: 'agents', label: 'Agents', icon: <Cpu size={15} /> },
      { id: 'skills', label: 'Skills', icon: <BookOpen size={15} /> },
    ],
  },
];

const VIEWS: Record<View, ReactNode> = {
  flow: <FlowView />,
  agents: <AgentsScreen />,
  skills: <SkillsScreen />,
};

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
        {VIEWS[view]}
      </AppShell>
    </ThemeProvider>
  );
}
