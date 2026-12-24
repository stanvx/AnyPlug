'use client';

import { useState, type FormEvent } from 'react';
import { useServerUrl } from '@/contexts/ServerUrlContext';
import { UnauthorizedError } from '@/lib/api';
import { Server } from 'lucide-react';

const INPUT_CLASS =
  'w-full px-4 py-3 rounded-xl bg-[#0f1117] border border-[#2a2e3a] text-white text-sm focus:outline-none focus:border-anyplug-500 transition-colors';

export default function LoginDialog() {
  const { serverUrl, sessionExpired, logIn } = useServerUrl();
  const [url, setUrl] = useState(
    () => serverUrl || `http://${window.location.hostname || 'localhost'}:3241`,
  );
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(
    sessionExpired ? 'The server no longer accepts the token. Enter the current one.' : '',
  );

  async function handleSubmit(event: FormEvent) {
    event.preventDefault();
    let base = url.trim().replace(/\/+$/, '');
    if (!/^https?:\/\//.test(base)) base = `http://${base}`;
    if (!URL.canParse(base)) {
      setError('Enter an address such as http://localhost:3241.');
      return;
    }
    if (!token.trim()) {
      setError('Enter the token that "usbip-server token" prints on the server.');
      return;
    }
    setBusy(true);
    setError('');
    try {
      await logIn(base, token.trim());
    } catch (e) {
      setBusy(false);
      setError(
        e instanceof UnauthorizedError
          ? 'The server did not accept this token. "usbip-server token" prints the right one.'
          : `Cannot use ${base}. Check that the server runs with --api-port, and with ` +
              `--api-allow-origin ${window.location.origin} for this web page.`,
      );
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-[#0f1117]">
      <form
        onSubmit={handleSubmit}
        className="bg-[#1a1d28] border border-[#2a2e3a] rounded-2xl p-8 w-full max-w-md mx-4"
      >
        <div className="flex items-center gap-3 mb-6">
          <div className="w-10 h-10 rounded-xl bg-anyplug-600/20 flex items-center justify-center">
            <Server size={22} className="text-anyplug-400" />
          </div>
          <div>
            <h1 className="text-lg font-bold text-white">Log in to the server</h1>
            <p className="text-sm text-[#8b8fa3]">AnyPlug web console</p>
          </div>
        </div>

        <label htmlFor="server-url" className="block text-sm font-medium text-white mb-2">
          Server address
        </label>
        <input
          id="server-url"
          type="text"
          value={url}
          onChange={(e) => setUrl(e.target.value)}
          className={INPUT_CLASS}
        />

        <label htmlFor="api-token" className="block text-sm font-medium text-white mt-4 mb-2">
          Token
        </label>
        <input
          id="api-token"
          type="password"
          value={token}
          onChange={(e) => setToken(e.target.value)}
          autoComplete="off"
          spellCheck={false}
          className={INPUT_CLASS}
          autoFocus
        />
        <p className="mt-2 text-xs text-[#8b8fa3]">
          Run <code>usbip-server token</code> on the server to see it. It is kept until you close
          this tab.
        </p>

        {error && (
          <p role="alert" className="mt-4 text-sm text-[#f87171]">
            {error}
          </p>
        )}

        <button
          type="submit"
          disabled={busy}
          className="mt-6 w-full px-6 py-3 rounded-xl bg-anyplug-600 text-white text-sm font-medium hover:bg-anyplug-500 transition-colors disabled:opacity-50"
        >
          {busy ? 'Logging in' : 'Log in'}
        </button>
      </form>
    </div>
  );
}
