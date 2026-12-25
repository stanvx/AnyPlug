'use client';

import { useEffect, useState, useCallback } from 'react';
import { getConfig } from '@/lib/api';
import type { ServerConfig } from '@/lib/types';
import { RefreshCw } from 'lucide-react';

interface Setting {
  label: string;
  value: string;
  description: string;
  option: string;
}

export function settings(config: ServerConfig): Setting[] {
  return [
    {
      label: 'Who can connect',
      value: config.encryption_enabled ? 'Only paired computers' : 'Anybody who can reach the port',
      description: config.encryption_enabled
        ? 'Computers that are not paired are refused.'
        : 'Computers that are not paired can use the devices, without encryption.',
      option: config.encryption_enabled ? '--allow-unpaired' : 'remove --allow-unpaired',
    },
    {
      label: 'Address',
      value: config.bind_address,
      description: 'Where the server shares devices. :: and 0.0.0.0 mean every network.',
      option: '--bind ADDRESS or --tailscale',
    },
    {
      label: 'Device port',
      value: String(config.port),
      description: 'Other computers connect to this port to use devices.',
      option: '--port PORT',
    },
    {
      label: 'Console port',
      value: String(config.api_port),
      description: 'This console connects to this port.',
      option: '--api-port PORT',
    },
  ];
}

/** Who may connect is decided on the server's command line, so this only shows it. */
export default function ConfigEditor() {
  const [config, setConfig] = useState<ServerConfig | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const fetchConfig = useCallback(async () => {
    try {
      setError(null);
      const data = await getConfig();
      setConfig(data);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    fetchConfig();
  }, [fetchConfig]);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="animate-spin w-8 h-8 border-2 border-anyplug-500 border-t-transparent rounded-full" />
      </div>
    );
  }

  return (
    <div className="animate-fade-in max-w-2xl">
      <div className="flex items-center justify-between mb-6">
        <div>
          <h1 className="text-xl font-bold text-white">Configuration</h1>
          <p className="text-sm text-[#8b8fa3] mt-1">
            These settings are part of the command that starts the server
          </p>
        </div>
        <button
          onClick={fetchConfig}
          className="flex items-center gap-2 px-4 py-2 rounded-lg bg-[#1a1d28] border border-[#2a2e3a] text-sm text-[#8b8fa3] hover:text-white transition-colors"
        >
          <RefreshCw size={14} />
          Reload
        </button>
      </div>

      {error && (
        <div className="mb-4 p-4 rounded-lg bg-[#dc2626]/10 border border-[#dc2626]/20 text-sm text-[#dc2626]">
          {error}
        </div>
      )}

      {config && (
        <dl className="space-y-6">
          {settings(config).map((setting) => (
            <div key={setting.label} className="bg-[#1a1d28] border border-[#2a2e3a] rounded-xl p-5">
              <dt className="text-sm font-medium text-white mb-2">{setting.label}</dt>
              <dd className="text-sm text-white break-all">{setting.value}</dd>
              <dd className="text-xs text-[#8b8fa3] mt-1.5">
                {setting.description} To change it: <code>{setting.option}</code>
              </dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
}
