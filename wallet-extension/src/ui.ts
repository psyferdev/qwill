// Small helpers shared by the popup and the approval window.

import { COINS, formatAmount } from '../../snap/src/qwill.ts';
export type Child = Node | string | null | undefined | false;

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, unknown> = {},
  ...children: (Child | Child[])[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (value === undefined || value === null || value === false) continue;
    if (key.startsWith('on') && typeof value === 'function') {
      el.addEventListener(key.slice(2), value as EventListener);
    } else if (key === 'class') {
      el.className = String(value);
    } else if (value === true) {
      el.setAttribute(key, '');
    } else {
      el.setAttribute(key, String(value));
    }
  }
  for (const child of children.flat()) {
    if (child === null || child === undefined || child === false) continue;
    el.append(typeof child === 'string' ? document.createTextNode(child) : child);
  }
  return el;
}

/** Asks the background worker; throws its error message. */
export async function ask<T = any>(type: string, data: Record<string, unknown> = {}): Promise<T> {
  const reply = await chrome.runtime.sendMessage({ type, ...data });
  if (!reply?.ok) throw new Error(reply?.error?.message ?? 'Qwill Wallet did not answer');
  return reply.result as T;
}

/** Runs `work` with `button` busy, showing any error in `note`. */
export async function busy(button: HTMLButtonElement, note: HTMLElement, work: () => Promise<void>): Promise<void> {
  const label = button.textContent;
  button.disabled = true;
  note.textContent = '';
  note.classList.remove('bad');
  try {
    await work();
  } catch (error) {
    note.textContent = (error as Error).message;
    note.classList.add('bad');
  } finally {
    button.disabled = false;
    button.textContent = label;
  }
}

/** Smallest units of the native coin as people write it: "1,234.5". */
export function formatCoins(smallest: string | bigint): string {
  return formatAmount(BigInt(smallest), COINS.native.decimals);
}

/** The Qwill mark: a ring with a tail, the letter Q. */
export function logo(): SVGSVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 40 40');
  svg.setAttribute('class', 'logo');
  svg.setAttribute('aria-hidden', 'true');
  svg.innerHTML =
    '<rect width="40" height="40" rx="9" fill="#1e2530"/><circle cx="19.4" cy="18.75" r="9.4" fill="none" stroke="#8ab4ff" stroke-width="3.75"/><path d="M21.9 21.9l7.5 7.5" stroke="#8ab4ff" stroke-width="3.75" stroke-linecap="round"/>';
  return svg;
}
