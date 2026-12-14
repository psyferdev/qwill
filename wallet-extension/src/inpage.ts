// `window.qwill`: what a page sees of Qwill Wallet. Runs in the page itself
// (a MAIN-world content script), so it holds nothing secret: every request
// goes to the extension, which asks the person.
//
//   const [account] = await window.qwill.request({ method: 'qwill_requestAccounts' });
//   const { id } = await window.qwill.request({
//     method: 'qwill_sendTransaction',
//     params: { kind: 'call', contract: '0x…', input: '0x01…', value: [{ amount: '1500000' }] },
//   });
//   window.qwill.on('accountsChanged', (accounts) => …);

type Listener = (data: unknown) => void;

const CHANNEL = 'qwill-wallet';
let next = 0;
const waiting = new Map<number, { resolve: (v: unknown) => void; reject: (e: unknown) => void }>();
const listeners = new Map<string, Set<Listener>>();

window.addEventListener('message', (event) => {
  if (event.source !== window || event.data?.channel !== CHANNEL || event.data.to !== 'page') return;
  const data = event.data;
  if (data.event) {
    for (const fn of listeners.get(data.event) ?? []) {
      try {
        fn(data.data);
      } catch (error) {
        console.error(error);
      }
    }
    return;
  }
  const entry = waiting.get(data.id);
  if (!entry) return;
  waiting.delete(data.id);
  if (data.ok) entry.resolve(data.result);
  else entry.reject(Object.assign(new Error(data.error?.message ?? 'Qwill Wallet failed'), { code: data.error?.code }));
});

const provider = Object.freeze({
  isQwill: true,
  request({ method, params }: { method: string; params?: unknown }): Promise<unknown> {
    if (typeof method !== 'string') return Promise.reject(new Error('request({ method, params })'));
    const id = (next += 1);
    return new Promise((resolve, reject) => {
      waiting.set(id, { resolve, reject });
      window.postMessage({ channel: CHANNEL, to: 'extension', id, method, params }, window.location.origin);
    });
  },
  on(event: string, fn: Listener): void {
    if (!listeners.has(event)) listeners.set(event, new Set());
    listeners.get(event)!.add(fn);
  },
  removeListener(event: string, fn: Listener): void {
    listeners.get(event)?.delete(fn);
  },
});

if (!('qwill' in window)) {
  Object.defineProperty(window, 'qwill', { value: provider, writable: false, configurable: false });
  window.dispatchEvent(new Event('qwill#initialized'));
}

export {};
