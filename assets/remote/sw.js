// スマホの画面の Service Worker。待ち受けが /app/sw.js で配る（キャッシュさせない。
// 受け持つのは /app/ の下）。tanacode の remote-service-worker.ts の通知の所に当たる（画面のファイルを端末に取っておく所は持たない）。
// - push: Mac の tanacode-ex が送った通知（暗号化はブラウザが解く。中身は {title, body, agent}）を出す。
//   同じ会話の通知は 1 つにまとめる（tag）。中身が読めなくても、必ず通知を出す（userVisibleOnly の約束。出さないと購読を取り消されることがある）
// - notificationclick: 開いている画面があれば前に出して、その会話を開かせる。無ければ、その会話を開く URL で開く
'use strict';
const APP_PATH = '/app/';
const DEFAULT_TITLE = 'tanacode-ex';
const OPEN_AGENT = 'tanacode-ex:open-agent';

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

self.addEventListener('push', (event) => {
  let data = {};
  try {
    data = event.data ? event.data.json() : {};
  } catch {
    data = {};
  }
  const title = typeof data.title === 'string' && data.title ? data.title : DEFAULT_TITLE;
  const body = typeof data.body === 'string' ? data.body : '';
  const agent = typeof data.agent === 'string' ? data.agent : '';
  event.waitUntil(self.registration.showNotification(title, { body, tag: agent || undefined, data: { agent } }));
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const agent = (event.notification.data && event.notification.data.agent) || '';
  // 会話は URL のフラグメント（#a=<鍵>）で選ぶ（app.js と同じ）
  const url = APP_PATH + (agent ? '#' + new URLSearchParams({ a: agent }).toString() : '');
  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((list) => {
      for (const client of list) {
        if (!new URL(client.url).pathname.startsWith('/app')) continue;
        client.postMessage({ type: OPEN_AGENT, agent: agent || null });
        return client.focus();
      }
      return self.clients.openWindow(url);
    }),
  );
});
