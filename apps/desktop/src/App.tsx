import { APP_NAME } from './appInfo';
import { useFlow } from './useFlow';
import type { Command, FlowState } from './api/types';

const COMMANDS: Record<FlowState, Command[]> = {
  idle: ['start'],
  running: ['pause', 'stop'],
  paused: ['resume', 'stop'],
  stopped: [],
};

const LABELS: Record<Command, string> = {
  start: 'Start',
  pause: 'Pause',
  resume: 'Resume',
  stop: 'Stop',
};

export default function App() {
  const { state, cursor, error, submit } = useFlow();

  return (
    <main>
      <h1>{APP_NAME}</h1>
      <p>
        Flow state: <strong data-testid="flow-state">{state}</strong> (seq {cursor})
      </p>
      <div>
        {COMMANDS[state].map((command) => (
          <button key={command} type="button" onClick={() => void submit(command)}>
            {LABELS[command]}
          </button>
        ))}
      </div>
      {error && <p role="alert">{error}</p>}
    </main>
  );
}
