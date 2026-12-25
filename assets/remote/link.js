// Mac との接続が生きているかを見分ける決まり。画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`
// （remote_server.rs）が rquickjs で動かして確かめる。
//
// Mac は 20 秒ごとに `beat` を送る。電波の届かない所へ入ると、ブラウザが切断に気づくまで接続は開いたままになるので、しばらく何も
// 届かなければ切ってつなぎ直す。
const Link = (() => {
  const TICK_MS = 5000;
  const QUIET_MS = 50000;
  // 画面が前に出たときは、短く待つ（次の `beat` は 20 秒以内に届く）
  const RESUME_MS = 25000;

  const create = (now) => ({ heardAt: now, tickAt: now, parts: [] });
  const heard = (link, now) => { link.heardAt = now; };
  // Mac は長い伝文を分けて送る。頭の `+` は続きがあること、`=` は最後を示す（remote_server.rs の Wire::send）。そろったら全文、
  // まだなら null。分けていない伝文はそのまま返す
  const join = (link, text) => {
    if (text[0] !== '+' && text[0] !== '=') return text;
    link.parts.push(text.slice(1));
    return text[0] === '=' ? link.parts.splice(0).join('') : null;
  };
  const resumed = (link, now) => { link.heardAt = now - QUIET_MS + RESUME_MS; };
  // TICK_MS ごとに呼ぶ。切れているとみなすなら真
  const lost = (link, now) => {
    // 端末が眠っていた間は、届いた物も処理していない
    if (now - link.tickAt > TICK_MS * 3) resumed(link, now);
    link.tickAt = now;
    return now - link.heardAt >= QUIET_MS;
  };

  return { TICK_MS, create, heard, join, resumed, lost };
})();
