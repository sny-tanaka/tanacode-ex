// 人の回答を待っているカード（確認・質問・MCP サーバーの質問・ブラウザの操作）の、回答を送ってから Mac が受け取るまでの決まり。
// 画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
//
// 入力した文と選んだ選択肢は、Mac が受け取ったと返すまで捨てない。
// 様子: { key: カードを出している会話, busy: 押せなくしているか, done: Mac が受け取ったか, reason: 失敗の理由,
//         offline: 接続が無くて失敗したか, problems: 項目ごとの誤り, rev: 作り直すフラグ }
const Answer = (() => {
  // Mac が受け取ったのにカードが残っているとき、また押せるようにするまでの時間。同じ中身の確認が続けて届くと ID も同じになり、
  // 前のカードと見分けられない
  const REOPEN_MS = 3000;

  const create = (key) => ({ key, busy: false, done: false, reason: '', offline: false, problems: [], rev: 0 });
  const change = (state, next) => Object.assign(state, next, { rev: state.rev + 1 });

  // 送り始める。送っている途中なら偽
  const begin = (state) => {
    if (state.busy) return false;
    change(state, { busy: true, reason: '', offline: false, problems: [] });
    return true;
  };
  // Mac の返事を当てる。受け取られたら真（カードは、消えた知らせが届くまで押せないまま出しておく）
  const settled = (state, value, gone) => {
    const done = value.state === 'done';
    change(state, { busy: done, done, problems: value.state === 'invalid' ? value.problems : [], reason: done || value.state === 'invalid' ? '' : value.reason || gone });
    return done;
  };
  const failed = (state, reason, offline) => change(state, { busy: false, reason, offline });
  // 接続できたら「接続していません」を消す
  const joined = (state) => { if (state.offline) change(state, { reason: '', offline: false }); };
  // 受け取られたのに残っているカードを、また押せるようにする。変えたら真
  const reopen = (state) => {
    if (!state.done) return false;
    change(state, { busy: false, done: false });
    return true;
  };

  // 開いている会話が人の回答を待っているか。agent: 一覧の中のそのエージェント（チャンネルやスレッドなら無い）
  const awaited = (agent, conversation) => {
    if (agent) return Boolean(agent.waiting);
    if (!conversation) return false;
    return (conversation.asks || []).length > 0 || (conversation.items || []).some(({ card }) => Boolean(card) && ['permission', 'question'].includes(card.state));
  };

  return { REOPEN_MS, create, begin, settled, failed, joined, reopen, awaited };
})();
