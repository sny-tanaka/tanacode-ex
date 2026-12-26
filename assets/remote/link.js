// Mac との接続が生きているかを見分ける決まり。画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`
// （remote_server.rs）が rquickjs で動かして確かめる。
//
// Mac は 20 秒ごとに `beat` を送る。電波の届かない所へ入ると、ブラウザが切断に気づくまで接続は開いたままになるので、しばらく何も
// 届かなければ切ってつなぎ直す。画面が前に出たときと画面を開いたときは、こちらから `check` を送り、数秒のうちに何か届くかを見る。
// Mac は `check` にすぐ `alive` を返す。以前のバージョンの Mac は返さないので、つないだ直後の `check` に `alive` が返った接続だけで使う。
const Link = (() => {
  const TICK_MS = 5000;
  const QUIET_MS = 50000;
  // `check` に答えない Mac で画面が前に出たときに待つ長さ（次の `beat` は 20 秒以内に届く）
  const RESUME_MS = 25000;
  const CHECK_MS = 4000;

  // before: 前の接続。misses（`check` に何も届かずに切った回数）を引き継ぎ、回線が遅いだけのときに切断を繰り返さないよう、
  // 切るたびに待つ長さを倍にする。`alive` が CHECK_MS 以内に返ったら戻す
  const create = (now, before) => ({ until: now + QUIET_MS, tickAt: now, parts: [], answers: false, asked: false, sentAt: now, misses: before ? before.misses : 0 });
  // 何か届いた。`check` の返事を待っている間なら、端末にたまっていた古い伝文かもしれないので、次は長く待たない
  const heard = (link, now) => { link.until = now + (link.asked ? RESUME_MS : QUIET_MS); };
  // `alive` が届いた
  const answered = (link, now) => {
    if (now - link.sentAt <= CHECK_MS) link.misses = 0;
    link.answers = true;
    link.asked = false;
    link.until = now + QUIET_MS;
  };
  // Mac は長い伝文を分けて送る。頭の `+` は続きがあること、`=` は最後を示す（remote_server.rs の Wire::send）。そろったら全文、
  // まだなら null。分けていない伝文はそのまま返す
  const join = (link, text) => {
    if (text[0] !== '+' && text[0] !== '=') return text;
    link.parts.push(text.slice(1));
    return text[0] === '=' ? link.parts.splice(0).join('') : null;
  };
  const resumed = (link, now) => { link.until = now + RESUME_MS; };
  // `check` を送るなら、何か届くのを待つ長さを返す。送らないなら 0。resuming: 画面が前に出た（裏にいた間の待ち時間は数えない）。
  // 画面を続けて開いても、返事を待っている間は送り直さず、期限も延ばさない
  const check = (link, now, resuming) => {
    if (!link.answers) {
      if (resuming) resumed(link, now);
      return 0;
    }
    if (link.asked && !resuming) return 0;
    const wait = Math.min(RESUME_MS, CHECK_MS * 2 ** link.misses);
    link.until = resuming ? now + wait : Math.min(link.until, now + wait);
    Object.assign(link, { asked: true, sentAt: now, tickAt: now });
    return wait;
  };
  // TICK_MS ごとと、`check` の期限に呼ぶ。切れているとみなすなら真
  const lost = (link, now) => {
    // 端末が眠っていた間は、届いた物も処理していない
    if (now - link.tickAt > TICK_MS * 3) resumed(link, now);
    link.tickAt = now;
    if (now < link.until) return false;
    if (link.asked) link.misses += 1;
    return true;
  };

  return { TICK_MS, create, heard, answered, join, resumed, check, lost };
})();
