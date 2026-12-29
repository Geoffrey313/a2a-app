import { useEffect, useState } from 'react';
import {
  Activity,
  BookOpen,
  Cpu,
  FileText,
  FolderGit2,
  GitPullRequestArrow,
  LayoutDashboard,
  PlusCircle,
  Radio,
  Rocket,
  Server,
  Settings,
  TicketCheck,
  Workflow,
} from 'lucide-react';
import { APP_NAME } from './appInfo';
import { AppShell, Sidebar, TopBar, InspectorPanel } from './shell';
import type { SidebarGroup } from './shell';
import { ThemeProvider } from './theme';
import { FlowView } from './flow/FlowView';
import { AgentsScreen } from './agents/AgentsScreen';
import { SkillsScreen } from './skills/SkillsScreen';
import { WorkflowsScreen } from './workflows/WorkflowsScreen';
import { TicketsScreen } from './tickets/TicketsScreen';
import { ExecutionScreen } from './execution/ExecutionScreen';
import { ProjectsView } from './projects/ProjectsView';
import { NewFlowEntry } from './projects/NewFlowEntry';
import { NewFlowScreen } from './newflow/NewFlowScreen';
import { ActiveFlowsScreen } from './activeflows/ActiveFlowsScreen';
import { OverviewScreen } from './overview/OverviewScreen';
import { SingleReviewScreen, RunContextBody } from './singlereview/SingleReviewScreen';
import { useSingleReview } from './singlereview/useSingleReview';
import { useFlowReviews } from './reviews/useFlowReviews';
import { useRunLifecycle } from './singlereview/useRunLifecycle';
import { useProjects } from './projects/useProjects';
import { ipcGateway } from './projects/gateway';
import type { LaunchIntent } from './projects/types';
import { OnboardingView } from './onboarding/OnboardingView';
import { ipcGateway as onboardingGateway } from './onboarding/gateway';
import { SettingsScreen } from './settings/SettingsScreen';
import { AppearanceSync } from './settings/AppearanceSync';
import { SpecSourcePanel, SpecInspectorBody } from './Providers';
import { useSpecSource } from './useSpecSource';
import { openSession } from './api/ipc';

type View =
  | 'overview'
  | 'flow'
  | 'newflow'
  | 'activeflows'
  | 'single-review'
  | 'agents'
  | 'skills'
  | 'projects'
  | 'providers'
  | 'workflows'
  | 'tickets'
  | 'execution'
  | 'settings'
  | 'onboarding';

const NAV: SidebarGroup[] = [
  {
    id: 'nav',
    items: [
      { id: 'overview', label: 'Overview', icon: <LayoutDashboard size={15} /> },
      { id: 'flow', label: 'Flow', icon: <Activity size={15} /> },
      { id: 'newflow', label: 'New flow', icon: <PlusCircle size={15} /> },
      { id: 'activeflows', label: 'Active flows', icon: <Radio size={15} /> },
      { id: 'single-review', label: 'Single review', icon: <GitPullRequestArrow size={15} /> },
      { id: 'agents', label: 'Agents', icon: <Cpu size={15} /> },
      { id: 'skills', label: 'Skills', icon: <BookOpen size={15} /> },
      { id: 'workflows', label: 'Workflows', icon: <Workflow size={15} /> },
      { id: 'tickets', label: 'Tickets', icon: <TicketCheck size={15} /> },
      { id: 'projects', label: 'Projects', icon: <FolderGit2 size={15} /> },
      { id: 'execution', label: 'Execution', icon: <Server size={15} /> },
      { id: 'providers', label: 'Providers', icon: <FileText size={15} /> },
      { id: 'settings', label: 'Settings', icon: <Settings size={15} /> },
      { id: 'onboarding', label: 'Setup', icon: <Rocket size={15} /> },
    ],
  },
];

export default function App() {
  const [view, setView] = useState<View>('overview');
  // The run opened in Run details, selected from Active Flows.
  const [selectedRun, setSelectedRun] = useState<string | null>(null);
  // The single-review cycle is owned here so the shell inspector and the Run
  // details screen share one derived state (DD9). Empty id keeps it idle.
  const review = useSingleReview(selectedRun ?? '');
  const reviews = useFlowReviews(selectedRun ?? '');
  // The run's lifecycle and recovery, owned here alongside the review cycle so
  // the Run details screen drives pause/resume/cancel over one state. Empty id
  // keeps it idle.
  const lifecycle = useRunLifecycle(selectedRun ?? '');

  // The Projects screen, wired to the daemon through the Tauri IPC gateway.
  // "Validate and launch" relays a prepared New Flow entry, shown beside the
  // list until dismissed.
  const [launchIntent, setLaunchIntent] = useState<LaunchIntent | null>(null);
  const projects = useProjects(ipcGateway);
  const reloadProjects = projects.reload;
  // The entry is shown only while its project is still listed: a launch
  // response that arrives after the project was deleted cannot bring it back.
  // Project ids are random UUIDs and are never reused.
  const shownIntent =
    launchIntent && projects.projects.some((p) => p.id === launchIntent.project_id)
      ? launchIntent
      : null;

  // Reload the project list each time the Projects view opens, so a list that
  // failed to load (for example a daemon started after the app) recovers on the
  // next visit instead of staying stuck on the first error.
  useEffect(() => {
    if (view === 'projects') {
      void reloadProjects();
    }
  }, [view, reloadProjects]);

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
      <AppearanceSync />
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
          ) : view === 'single-review' && selectedRun ? (
            <InspectorPanel title="Run context">
              <RunContextBody cycle={review.cycle} audit={reviews.audit} />
            </InspectorPanel>
          ) : undefined
        }
      >
        {view === 'overview' && (
          <OverviewScreen
            onOpenRun={(runId) => {
              setSelectedRun(runId);
              setView('single-review');
            }}
          />
        )}
        {view === 'flow' && <FlowView />}
        {view === 'newflow' && (
          <NewFlowScreen intent={shownIntent} onLaunched={() => setView('activeflows')} />
        )}
        {view === 'activeflows' && (
          <ActiveFlowsScreen
            onOpenRun={(runId) => {
              setSelectedRun(runId);
              setView('single-review');
            }}
          />
        )}
        {view === 'single-review' &&
          (selectedRun ? (
            <SingleReviewScreen
              key={selectedRun}
              runId={selectedRun}
              review={review}
              reviews={reviews}
              lifecycle={lifecycle}
              onClose={() => setView('activeflows')}
            />
          ) : (
            <ActiveFlowsScreen
              onOpenRun={(runId) => {
                setSelectedRun(runId);
                setView('single-review');
              }}
            />
          ))}
        {view === 'agents' && <AgentsScreen />}
        {view === 'skills' && <SkillsScreen />}
        {view === 'workflows' && <WorkflowsScreen />}
        {view === 'tickets' && <TicketsScreen />}
        {view === 'execution' && <ExecutionScreen />}
        {view === 'settings' && <SettingsScreen onOpenSetup={() => setView('onboarding')} />}
        {view === 'projects' && (
          <>
            <ProjectsView
              projects={projects.projects}
              error={projects.error}
              busy={projects.busy}
              onCreate={projects.create}
              onImport={projects.importRepo}
              onUpdate={projects.update}
              onValidate={projects.validate}
              onLaunch={projects.launch}
              onAddWorktree={projects.addWorktree}
              onRemoveWorktree={projects.removeWorktree}
              onDelete={async (id) => {
                try {
                  await projects.remove(id);
                  // Drop a prepared launch intent that pointed at the removed
                  // project, so the New Flow entry does not keep a dangling id.
                  setLaunchIntent((cur) => (cur && cur.project_id === id ? null : cur));
                } catch {
                  // The failure is already surfaced through projects.error; a
                  // refused delete (for example a still-attached worktree) must
                  // not surface as an unhandled rejection from the click.
                }
              }}
              onLaunchIntent={setLaunchIntent}
            />
            <NewFlowEntry intent={shownIntent} onDismiss={() => setLaunchIntent(null)} />
          </>
        )}
        {view === 'providers' && (
          <section aria-label="Providers" className="view">
            <SpecSourcePanel spec={spec} />
          </section>
        )}
        {view === 'onboarding' && <OnboardingView gateway={onboardingGateway} />}
      </AppShell>
    </ThemeProvider>
  );
}
