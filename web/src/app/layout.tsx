'use client';

import { ReactNode } from 'react';
import './globals.css';
import AppLayout from '@/components/Layout';
import LoginDialog from '@/components/LoginDialog';
import { useWebSocket } from '@/hooks/useWebSocket';
import { ServerUrlProvider, useServerUrl } from '@/contexts/ServerUrlContext';

function Console({ children }: { children: ReactNode }) {
  const { isConnected } = useWebSocket();
  return <AppLayout wsConnected={isConnected}>{children}</AppLayout>;
}

function LayoutInner({ children }: { children: ReactNode }) {
  const { loggedIn } = useServerUrl();
  return (
    <html lang="en">
      <body>{loggedIn ? <Console>{children}</Console> : <LoginDialog />}</body>
    </html>
  );
}

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <ServerUrlProvider>
      <LayoutInner>{children}</LayoutInner>
    </ServerUrlProvider>
  );
}
