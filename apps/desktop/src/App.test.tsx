import { render, screen } from '@testing-library/react';
import { describe, it, expect } from 'vitest';
import App from './App';
import { APP_NAME } from './appInfo';

describe('App', () => {
  it('renders the application name as a heading', () => {
    render(<App />);
    expect(screen.getByRole('heading', { name: `${APP_NAME} MISMATCH` })).toBeInTheDocument();
  });
});
