// ログインの画面とスマホの画面の行き来で、開いていた場所（URL のフラグメント。#a=<鍵> など）を引き継ぐ決まり。待ち受けが login.js と
// app.js の頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
const Place = (() => {
  // 登録のコード（#pair=<コード>）は、ログインしたあとの画面の URL に残さない
  const kept = (hash) => (hash.length < 2 || /[#&]pair=/.test(hash) ? '' : hash);
  // 会話 agent の通知を押したとき、会話へ移るか。key: 開いている会話、panel: その会話のターミナルなどの画面を出しているか
  const leads = ({ key, panel }, agent) => key !== agent || panel;
  return { leads, login: (hash) => `/${kept(hash)}`, app: (hash) => `/app/${kept(hash)}` };
})();
