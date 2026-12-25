// 人の回答を待っているカード（確認・質問・MCP サーバーの質問・ブラウザの操作）の、回答を送ってから Mac が受け取るまでの決まり。
// 画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
//
// 入力した文と選んだ選択肢は、Mac が受け取ったと返すまで捨てない。
// カード: { key: 出している会話, id: カードの ID, post: 投稿のカードか,
//           busy: 押せなくしているか, done: Mac が受け取ったか, reason: 失敗の理由, offline: 接続が無くて失敗したか,
//           problems: 項目ごとの誤り, rev: 作り直すフラグ,
//           whole: 切って届いた確認の全文（まだなら null）, loading: 全文を頼んでいるか, missed: 全文をもらえなかった理由,
//           answers: 質問の答えかけ, values: MCP サーバーの質問の項目の値, note: 拒否する・できない理由の書きかけ }
// ID は確認や質問の中身から作られるので、会話が違っても同じになる。必ず会話の鍵と組にして見分ける
const Answer = (() => {
  // Mac が受け取ったのにカードが残っているとき、また押せるようにするまでの時間。同じ中身の確認が続けて届くと ID も同じになり、
  // 前のカードと見分けられない
  const REOPEN_MS = 3000;

  // カードが画面に出てから、ボタンを受け付けるまでの時間。前のカードや別のボタンへ続けて押した 2 回目で、読まずに許可しないため
  const SHOWN_MS = 800;

  // 書きかけの、何も入力していない形（answers と values は、カードを作るときに画面が中身に合わせて作る）
  const blank = () => ({ answers: null, values: null, note: '' });
  const create = (key, id, post = false) => ({ key, id, post, busy: false, done: false, reason: '', offline: false, problems: [], rev: 0, whole: null, loading: false, missed: '', ...blank() });
  const change = (state, next) => Object.assign(state, next, { rev: state.rev + 1 });

  // 送り始める。送っている途中なら偽
  const begin = (state) => {
    if (state.busy) return false;
    change(state, { busy: true, reason: '', offline: false, problems: [] });
    return true;
  };
  // Mac の返事を当てる。受け取られたら真（カードは、消えた知らせが届くまで押せないまま出しておく）。書きかけも捨てるので、
  // 同じ中身の質問が続いても前の回答は残らない
  const settled = (state, value, gone) => {
    const done = value.state === 'done';
    change(state, { busy: done, done, problems: value.state === 'invalid' ? value.problems : [], reason: done || value.state === 'invalid' ? '' : value.reason || gone, ...(done ? blank() : {}) });
    return done;
  };
  const failed = (state, reason, offline) => change(state, { busy: false, reason, offline });
  // 接続できたら「接続していません」を消す
  const joined = (state) => {
    if (state.offline) change(state, { reason: '', offline: false });
    // もらえなかった全文は、頼み直す
    if (state.missed) change(state, { missed: '' });
  };
  // 受け取られたのに残っているカードを、また押せるようにする。変えたら真
  const reopen = (state) => {
    if (!state.done) return false;
    change(state, { busy: false, done: false });
    return true;
  };

  // 切って届いた確認（p.cut）は、全文を画面に出すまで許可させない（Mac も受けない。phone_channels.rs の accepts）
  const allowable = (p, card) => !p.cut || (!p.too_long && Boolean(card.whole));
  // 全文を頼む。頼まなくてよいなら偽
  const fetch = (p, card) => {
    if (!p.cut || p.too_long || card.whole || card.loading || card.missed) return false;
    card.loading = true;
    return true;
  };
  const fetched = (card, whole, missed = '') => change(card, { loading: false, whole, missed });
  const refetch = (card) => change(card, { missed: '' });

  // 画面のカードの一覧
  const cards = () => {
    const all = new Map();
    // 今の画面に出ているカードと、出た時刻
    const shown = new Map();
    const name = ({ key, id }) => JSON.stringify([key, id]);
    return {
      of(key, id, post = false) {
        const at = name({ key, id });
        if (!all.has(at)) all.set(at, create(key, id, post));
        return all.get(at);
      },
      // 会話の画面を作り直した（別の会話を開いた・一覧やほかの画面から戻った）。カードは、もう一度出た物として数える
      opened: () => shown.clear(),
      // カードの部品を作った。選び直して作り直しただけなら、出た時刻は変えない
      show(card, now) { if (!shown.has(name(card))) shown.set(name(card), now); },
      // ボタンを受け付けてよいか（at: 押した時刻）
      ready: (card, at) => at - shown.get(name(card)) >= SHOWN_MS,
      // 会話 key が届いた。live: 会話に出ているカードの ID、posts: 投稿のうち回答を待っているカードの ID。
      // 消えたカードは捨てる。投稿のカードは、古い投稿を読み足すまで出ないだけのこともあるので、受け取られた物だけを捨てる
      follow(key, live, posts) {
        const left = new Set([...live, ...posts].map((id) => name({ key, id })));
        for (const at of [...shown.keys()]) if (!left.has(at)) shown.delete(at);
        for (const [at, card] of all) if (card.key === key && !left.has(at) && (!card.post || card.done)) all.delete(at);
      },
      joined() { for (const card of all.values()) joined(card); },
      // 受け取られたのに残っているカードを、新しく出た物としてまた押せるようにする。変えたら真
      again(card) {
        if (all.get(name(card)) !== card || !reopen(card)) return false;
        shown.delete(name(card));
        return true;
      },
    };
  };

  // 開いている会話が人の回答を待っているか。agent: 一覧の中のそのエージェント（チャンネルやスレッドなら無い）
  const awaited = (agent, conversation) => {
    if (agent) return Boolean(agent.waiting);
    if (!conversation) return false;
    return (conversation.asks || []).length > 0 || (conversation.items || []).some(({ card }) => Boolean(card) && ['permission', 'question'].includes(card.state));
  };

  // Mac が受け取るまで待つ上限。過ぎたら理由を出し、もう一度押せるようにする（受け取っていれば、次は「終了しています」と返る）
  const REPLY_MS = 30000;

  return { REOPEN_MS, REPLY_MS, cards, allowable, fetch, fetched, refetch, begin, settled, failed, awaited };
})();
