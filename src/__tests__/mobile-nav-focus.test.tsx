import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import App from '../App';
import { SLOW_UI_TEST_MS } from './timeouts';

beforeEach(() => {
  localStorage.clear();
  window.history.replaceState(null, '', '/');
  vi.stubGlobal('innerWidth', 390);
  vi.stubGlobal('fetch', vi.fn(() => new Promise(() => {})));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('mobile workflow navigation focus', () => {
  it('enters the workflow and moves focus to the destination after navigation', async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.keyboard('{Control>}n{/Control}');

    // jsdom uses the desktop stylesheet; it does not evaluate the mobile media query.
    const toggle = document.querySelector<HTMLButtonElement>('.top-bar-nav-toggle')!;
    expect(toggle).toHaveAttribute('aria-label', 'Workflow steps');
    fireEvent.click(toggle);
    const navigation = screen.getByRole('navigation', { name: 'Workflow steps' });
    const project = within(navigation).getByRole('button', { name: /^Project/ });
    expect(project).toHaveFocus();
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(document.getElementById('main-content')).toHaveAttribute('inert');

    await user.click(within(navigation).getByRole('button', { name: /^Check/ }));
    await waitFor(() => expect(document.getElementById('page-title')).toHaveFocus());
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(document.getElementById('main-content')).not.toHaveAttribute('inert');
  }, SLOW_UI_TEST_MS);

  it('returns focus to the toggle when the backdrop closes the workflow', async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.keyboard('{Control>}n{/Control}');

    const toggle = document.querySelector<HTMLButtonElement>('.top-bar-nav-toggle')!;
    fireEvent.click(toggle);
    const backdrop = document.querySelector<HTMLButtonElement>('.mobile-nav-backdrop')!;
    expect(backdrop).toHaveAttribute('aria-label', 'Close workflow steps');
    fireEvent.click(backdrop);
    expect(toggle).toHaveFocus();
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
  }, SLOW_UI_TEST_MS);

  it('unblocks the work area when the window grows beyond the drawer breakpoint', async () => {
    const user = userEvent.setup();
    render(<App />);
    await user.keyboard('{Control>}n{/Control}');

    const toggle = document.querySelector<HTMLButtonElement>('.top-bar-nav-toggle')!;
    fireEvent.click(toggle);
    expect(document.getElementById('main-content')).toHaveAttribute('inert');

    vi.stubGlobal('innerWidth', 701);
    fireEvent(window, new Event('resize'));
    await waitFor(() => expect(toggle).toHaveAttribute('aria-expanded', 'false'));
    expect(document.getElementById('main-content')).not.toHaveAttribute('inert');
  }, SLOW_UI_TEST_MS);
});
