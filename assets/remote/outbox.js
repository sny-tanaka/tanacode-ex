// スマホから送る依頼 1 つの、ためる・送る・聞く・やめるの順の決まり。画面にも通信にも触らない（時刻とつながりは受け取る）。
// 画面のスクリプト（app.js）は、何か起きるたびに step を聞き、その答えどおりにだけ動く。待ち受けが app.js の頭につないで渡し、
// `cargo test`（remote_server.rs）がアプリに入っている JS の部品（rquickjs）で動かして確かめる。
//
// 依頼: { token: 送る物ごとの印, text, downAt: つながらなくなった時刻（つながっていれば null）, sent: Mac に向けて送ったか, flying: 返事を待っているか,
//         flownAt: 返事を待ち始めた時刻 }
const Outbox = (() => {
  // つながらないまま待つ上限（tanacode の QUEUE_MS と同じ。長く切れていたあとに、古い依頼を走らせない）。つながっている間は
  // 数えないので、大きな添付を送るのに時間がかかっても、短く切れただけなら続きから送る
  const QUEUE_MS = 30000;

  // 返事がこれだけ来なければ、待たずに手放せるようにする（つながったまま Mac が応答しないことがある）
  const REPLY_MS = 15000;

  // 押したときにもう切れていれば、押した時刻から数える
  const create = (token, text, now, connected) => ({ token, text, downAt: connected ? null : now, sent: false, flying: false, flownAt: 0 });

  const old = (request, now) => request.downAt !== null && now - request.downAt >= QUEUE_MS;

  // 次にすること:
  // - 'wait': 待つ（返事・つながり・添付のどれか）
  // - 'ask': 前に送りかけたので、Mac が受け取っていたかだけを聞く（始めさせない。どんなに古くても・新しくても、必ずここを通る）
  // - 'expire': つながらないまま時間がたった。送らずに入力欄へ戻す
  // - 'send': 送る
  const step = (request, { now, connected, uploaded }) => {
    if (request.flying) return 'wait';
    if (request.sent) return connected ? 'ask' : 'wait';
    if (old(request, now)) return 'expire';
    return connected && uploaded ? 'send' : 'wait';
  };

  // 'expire' になるか、待っている返事を手放せるようになるまでの時間（ミリ秒。時間では変わらない依頼なら null）
  const timeLeft = (request, now) => {
    if (request.flying) return now - request.flownAt < REPLY_MS ? REPLY_MS - (now - request.flownAt) : null;
    return request.downAt !== null && !request.sent ? Math.max(0, QUEUE_MS - (now - request.downAt)) : null;
  };

  // Mac に向けて送った（聞いた）
  const transmitted = (request, now) => { Object.assign(request, { sent: true, flying: true, flownAt: now }); };

  // つながりが切れた。返事を待っていた物は、受け取られたか分からない
  const cut = (request, now) => {
    request.downAt ??= now;
    request.flying = false;
  };

  // つながった。上限までなら数え直す。過ぎていれば時刻を残す（step が 'expire' にする。送りかけた物は、聞いたあとに）
  const joined = (request, now) => { if (!old(request, now)) request.downAt = null; };

  // Mac が「受け取っていない」と答えた。Mac は聞かれた印を始めないと覚えるので、新しい印で、まだ送っていない依頼に戻す
  // （次の step が古さを見る）
  const unknown = (request, token) => { Object.assign(request, { token, sent: false, flying: false }); };

  // 入力欄に出す様子: 'replying'（返事待ち）・'checking'（送りかけて切れた）・'waiting'（つながるのを待つ）・'uploading'（添付を待つ）
  const phase = (request, connected) => {
    if (request.flying) return 'replying';
    if (request.sent) return 'checking';
    return connected ? 'uploading' : 'waiting';
  };

  // 人がやめられるか: 'cancel'（まだ送っていない）・'let_go'（送りかけたので、断ってから手放す）・null（返事を待ち始めたばかり）
  const release = (request, now) => {
    if (request.flying && now - request.flownAt < REPLY_MS) return null;
    return request.sent ? 'let_go' : 'cancel';
  };

  return { create, step, timeLeft, transmitted, cut, joined, unknown, phase, release };
})();
