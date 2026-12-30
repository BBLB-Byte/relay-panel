import { describe, expect, it, vi, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';

const { mockGet, mockPost } = vi.hoisted(() => ({ mockGet: vi.fn(), mockPost: vi.fn() }));
vi.mock('../api/client', () => ({ default: { get: mockGet, post: mockPost } }));
vi.mock('../auth/useAuth', () => ({ useAuth: () => ({ login: vi.fn() }) }));
vi.mock('../hooks/useSite', () => ({ useSite: () => ({ site_name: 'RelayPanel', subtitle: '' }) }));

import Login from './Login';

beforeEach(() => {
  mockGet.mockReset();
  mockPost.mockReset();
  mockGet.mockResolvedValue({
    code: 0,
    message: 'ok',
    data: { default_password_change_required: false },
  });
});

describe('Login', () => {
  it('checks /auth/status and has no registration entry', async () => {
    const { container } = render(<MemoryRouter><Login /></MemoryRouter>);

    await waitFor(() => expect(mockGet).toHaveBeenCalledWith('/auth/status'));
    expect(container.querySelector('a[href="/register"]')).toBeNull();
    expect(screen.queryByRole('link', { name: /register|create account|注册/i })).toBeNull();
    expect(screen.getByRole('button', { name: 'login' })).toBeInTheDocument();
  });

  it('shows the TOTP field when two-factor authentication is enabled', async () => {
    mockGet.mockResolvedValue({
      code: 0,
      message: 'ok',
      data: { default_password_change_required: false, totp_enabled: true },
    });
    render(<MemoryRouter><Login /></MemoryRouter>);
    await waitFor(() => expect(mockGet).toHaveBeenCalledWith('/auth/status'));
    expect(await screen.findByLabelText('totpCode')).toBeInTheDocument();
  });
});
