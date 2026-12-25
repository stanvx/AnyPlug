'use client';

import { createContext, useContext, useState, useEffect, useCallback, type ReactNode } from 'react';
import {
  UNAUTHORIZED_EVENT,
  getApiBase,
  getApiToken,
  getStatus,
  setApiBase,
  setApiToken,
} from '@/lib/api';

interface ServerUrlContextValue {
  serverUrl: string;
  loggedIn: boolean;
  /** The server refused the token that was in use. */
  sessionExpired: boolean;
  /** Check the token with the server and keep both. Throws if that fails. */
  logIn: (url: string, token: string) => Promise<void>;
  logOut: () => void;
}

const ServerUrlContext = createContext<ServerUrlContextValue | null>(null);

export function ServerUrlProvider({ children }: { children: ReactNode }) {
  const [serverUrl, setServerUrlState] = useState('');
  const [loggedIn, setLoggedIn] = useState(false);
  const [sessionExpired, setSessionExpired] = useState(false);
  const [ready, setReady] = useState(false);

  useEffect(() => {
    setServerUrlState(getApiBase());
    setLoggedIn(getApiToken() !== '');
    setReady(true);

    const onUnauthorized = () => {
      setLoggedIn((was) => {
        if (was) setSessionExpired(true);
        return false;
      });
    };
    window.addEventListener(UNAUTHORIZED_EVENT, onUnauthorized);
    return () => window.removeEventListener(UNAUTHORIZED_EVENT, onUnauthorized);
  }, []);

  const logIn = useCallback(async (url: string, token: string) => {
    setApiBase(url);
    setApiToken(token);
    setServerUrlState(url);
    try {
      await getStatus();
    } catch (e) {
      setApiToken('');
      throw e;
    }
    setSessionExpired(false);
    setLoggedIn(true);
  }, []);

  const logOut = useCallback(() => {
    setApiToken('');
    setSessionExpired(false);
    setLoggedIn(false);
  }, []);

  return (
    <ServerUrlContext.Provider value={{ serverUrl, loggedIn, sessionExpired, logIn, logOut }}>
      {ready ? children : null}
    </ServerUrlContext.Provider>
  );
}

export function useServerUrl(): ServerUrlContextValue {
  const ctx = useContext(ServerUrlContext);
  if (!ctx) throw new Error('useServerUrl must be used within ServerUrlProvider');
  return ctx;
}
