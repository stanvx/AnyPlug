import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import React from 'react';
import LoginDialog from '@/components/LoginDialog';
import { ServerUrlProvider, useServerUrl } from '@/contexts/ServerUrlContext';
import { getStatus } from '@/lib/api';

function App() {
  const { loggedIn } = useServerUrl();
  return loggedIn ? <p>inside</p> : <LoginDialog />;
}

function logInWith(token: string) {
  fireEvent.change(screen.getByLabelText('Token'), { target: { value: token } });
  fireEvent.click(screen.getByRole('button', { name: 'Log in' }));
}

describe('LoginDialog', () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    vi.stubGlobal(
      'fetch',
      vi.fn(async (_url: string, options: RequestInit) => {
        const { Authorization } = options.headers as Record<string, string>;
        return Authorization === 'Bearer good'
          ? new Response('{"status":"running"}')
          : new Response('{}', { status: 401 });
      }),
    );
  });

  it('logs in, and comes back when the token is no longer accepted', async () => {
    render(
      <ServerUrlProvider>
        <App />
      </ServerUrlProvider>,
    );
    logInWith('bad');
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('did not accept'));
    logInWith('good');
    await screen.findByText('inside');

    vi.mocked(fetch).mockResolvedValue(new Response('{}', { status: 401 }));
    await expect(getStatus()).rejects.toThrow();
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('no longer'));
  });
});
