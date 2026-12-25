import { describe, it, expect } from 'vitest';
import { settings } from '@/components/ConfigEditor';

const config = { bind_address: '::', port: 3240, api_port: 3241, encryption_enabled: true };

describe('Configuration page', () => {
  it('says who can connect', () => {
    expect(settings(config)[0].value).toBe('Only paired computers');
    const open = settings({ ...config, encryption_enabled: false })[0];
    expect(open.value).toBe('Anybody who can reach the port');
    expect(open.option).toBe('remove --allow-unpaired');
  });

  it('shows the address and both ports', () => {
    expect(settings(config).slice(1).map((s) => s.value)).toEqual(['::', '3240', '3241']);
  });
});
