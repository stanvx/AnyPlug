import { describe, it, expect, beforeEach, vi } from 'vitest';
import {
  UNAUTHORIZED_EVENT,
  UnauthorizedError,
  connectEventsWebSocket,
  getApiBase,
  getApiToken,
  getStatus,
  setApiBase,
  setApiToken,
} from '@/lib/api';

const LS_KEY = 'anyplug_api_url';

describe('getApiBase', () => {
  beforeEach(() => {
    localStorage.clear();
    delete process.env.NEXT_PUBLIC_API_BASE;
  });

  it('returns env var when set', () => {
    process.env.NEXT_PUBLIC_API_BASE = 'http://env:3241';
    expect(getApiBase()).toBe('http://env:3241');
  });

  it('falls back to localStorage when no env var', () => {
    localStorage.setItem(LS_KEY, 'http://stored:3241');
    expect(getApiBase()).toBe('http://stored:3241');
  });

  it('returns empty string when nothing is set', () => {
    expect(getApiBase()).toBe('');
  });

  it('prefers env var over localStorage', () => {
    process.env.NEXT_PUBLIC_API_BASE = 'http://env:3241';
    localStorage.setItem(LS_KEY, 'http://stored:3241');
    expect(getApiBase()).toBe('http://env:3241');
  });
});

describe('setApiBase', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('persists to localStorage', () => {
    setApiBase('http://server:3241');
    expect(localStorage.getItem(LS_KEY)).toBe('http://server:3241');
  });
});

describe('authentication', () => {
  beforeEach(() => {
    delete process.env.NEXT_PUBLIC_API_BASE;
    localStorage.clear();
    sessionStorage.clear();
    setApiBase('http://server:3241');
  });

  it('sends the token in a header and not in the URL', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response('{"status":"running"}'));
    vi.stubGlobal('fetch', fetchMock);
    setApiToken('secret');
    await getStatus();
    const [url, options] = fetchMock.mock.calls[0];
    expect(url).toBe('http://server:3241/api/status');
    expect(options.headers.Authorization).toBe('Bearer secret');
    expect(localStorage.getItem('anyplug_api_token')).toBeNull();
  });

  it('forgets a token the server refuses and asks for another one', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('{}', { status: 401 })));
    const listener = vi.fn();
    window.addEventListener(UNAUTHORIZED_EVENT, listener);
    setApiToken('old');
    await expect(getStatus()).rejects.toBeInstanceOf(UnauthorizedError);
    expect(getApiToken()).toBe('');
    expect(listener).toHaveBeenCalledOnce();
    window.removeEventListener(UNAUTHORIZED_EVENT, listener);
  });

  it('passes the token to the WebSocket as a subprotocol', () => {
    const socket = vi.fn();
    vi.stubGlobal('WebSocket', socket);
    setApiToken('secret');
    connectEventsWebSocket();
    expect(socket).toHaveBeenCalledWith('ws://server:3241/api/events', [
      'anyplug.events',
      'anyplug.token.secret',
    ]);
  });
});
