import { describe, expect, it } from 'vitest';
import { INSTALL_SCRIPT_URL, INSTALL_TRUSTED_PREFIXES, buildInstallCommand } from './installCommand';

describe('buildInstallCommand', () => {
  const cmd = buildInstallCommand('tok-123', 'https://panel.example.com');

  it('is a single line', () => {
    expect(cmd).not.toContain('\n');
  });

  it('uses direct GitHub only', () => {
    expect(INSTALL_TRUSTED_PREFIXES).toEqual([]);
    expect(INSTALL_SCRIPT_URL).toBe(
      'https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh',
    );
    expect(cmd).toContain(INSTALL_SCRIPT_URL);
    expect(cmd).not.toContain('gh-proxy.com');
    expect(cmd).not.toContain('ghfast.top');
  });

  it('gives the download 5 s to connect, 20 s in all and 2 MB at most', () => {
    expect(cmd).toContain(
      'curl -fsSL --connect-timeout 5 --max-time 20 --max-filesize 2097152 -o "$f"',
    );
  });

  it('only runs the installer after a successful download', () => {
    expect(cmd).toContain('&& bash "$f" -t tok-123 -u https://panel.example.com;');
    expect(cmd.endsWith('rm -f "$f"')).toBe(true);
  });

  it('does not pipe a possibly truncated download straight into bash', () => {
    expect(cmd).not.toContain('<(');
    expect(cmd).not.toMatch(/curl[^;]*\|\s*bash/);
  });
});
