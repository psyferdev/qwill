// The bridge between a page's `window.qwill` (inpage.ts) and the extension.
// Runs in the isolated world: it can talk to both, and holds nothing.

const CHANNEL = 'qwill-wallet';

window.addEventListener('message', (event) => {
  if (event.source !== window || event.data?.channel !== CHANNEL || event.data.to !== 'extension') return;
  const { id, method, params } = event.data;
  chrome.runtime
    .sendMessage({ type: 'provider', method, params })
    .then((reply) => window.postMessage({ channel: CHANNEL, to: 'page', id, ...reply }, window.location.origin))
    .catch((error) =>
      window.postMessage(
        { channel: CHANNEL, to: 'page', id, ok: false, error: { code: -32603, message: String(error?.message ?? error) } },
        window.location.origin,
      ),
    );
});

// Tell the page when its account changes: a different account chosen, or
// this site connected or disconnected.
chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== 'local' || !(changes.selected || changes.connections)) return;
  chrome.runtime
    .sendMessage({ type: 'provider', method: 'qwill_accounts' })
    .then((reply) => {
      if (reply?.ok) window.postMessage({ channel: CHANNEL, to: 'page', event: 'accountsChanged', data: reply.result }, window.location.origin);
    })
    .catch(() => {});
});

export {};
