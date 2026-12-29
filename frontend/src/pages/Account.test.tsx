import { describe, expect, it, vi, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router-dom';

const { mockGet, mockPut } = vi.hoisted(() => ({ mockGet: vi.fn(), mockPut: vi.fn() }));
const { mockRefresh, mockLogout } = vi.hoisted(() => ({ mockRefresh: vi.fn(), mockLogout: vi.fn() }));

vi.mock('../api/client', () => ({ default: { get: mockGet, put: mockPut } }));
vi.mock('../auth/useAuth', () => ({
  useAuth: () => ({ logout: mockLogout, refreshCurrentUser: mockRefresh }),
}));
vi.mock('../hooks/useSiteNotice', () => ({ useSiteNotice: () => ({ contact: '' }) }));
vi.mock('../components/TrafficChart', () => ({ default: () => <div data-testid="traffic-chart" /> }));

import Account from './Account';

const me = (over: Record<string, unknown> = {}) => ({
  id: 1,
  username: 'root',
  admin: true,
  max_rules: 0,
  current_rules: 2,
  traffic_used: 0,
  traffic_limit: 0,
  registered_at: '2026-01-01 00:00:00',
  must_change_password: false,
  suspended: false,
  all_groups: true,
  available_groups: [],
  ...over,
});

beforeEach(() => {
  mockGet.mockReset();
  mockPut.mockReset();
  mockRefresh.mockReset();
  mockLogout.mockReset();
  mockGet.mockResolvedValue({ code: 0, message: 'ok', data: me() });
  mockPut.mockResolvedValue({ code: 0, message: 'ok', data: null });
  mockRefresh.mockResolvedValue(undefined);
});

describe('Account username change', () => {
  it('updates the signed-in user through PUT /user/username', async () => {
    const user = userEvent.setup();
    render(<MemoryRouter><Account /></MemoryRouter>);

    expect(await screen.findByText('root')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /changeUsername/ }));

    const input = await screen.findByLabelText('newUsername');
    await user.clear(input);
    await user.type(input, 'root_new');
    await user.click(screen.getByRole('button', { name: 'save' }));

    await waitFor(() => expect(mockPut).toHaveBeenCalledWith('/user/username', { username: 'root_new' }));
    await waitFor(() => expect(mockRefresh).toHaveBeenCalledTimes(1));
    expect(await screen.findByText('root_new')).toBeInTheDocument();
  });
});
