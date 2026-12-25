// Mac との接続が生きているかを見分ける決まり。画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`
// （remote_server.rs）が rquickjs で動かして確かめる。
//
// Mac は 20 秒ごとに `beat` を送る。電波の届かない所へ入ると、ブラウザが切断に気づくまで接続は開いたままになるので、しばらく何も
// 届かなければ切ってつなぎ直す。
const Link = (() => {
  const TICK_MS = 5000;
  const QUIET_MS = 50000;
  // 大きな伝文は届き終わるまで画面に渡らず、`beat` も後ろに並ぶ。Mac が前もって知らせる大きさ（`bulk`）と、遅い回線の速さ
  // （1 ミリ秒あたりのバイト数。remote_server.rs の SLOW_BYTES_PER_SEC）から、待つ時間を延ばす
  const SLOW_BYTES_PER_MS = 8.192;
  // 画面が前に出たときは、短く待つ（次の `beat` は 20 秒以内に届く）
  const RESUME_MS = 25000;

  const create = (now) => ({ heardAt: now, tickAt: now, busyUntil: 0 });
  const heard = (link, now) => { Object.assign(link, { heardAt: now, busyUntil: 0 }); };
  // 次に届く伝文の大きさがわかった
  const bulk = (link, now, size) => { link.busyUntil = now + size / SLOW_BYTES_PER_MS; };
  const resumed = (link, now) => { link.heardAt = now - QUIET_MS + RESUME_MS; };
  // TICK_MS ごとに呼ぶ。切れているとみなすなら真
  const lost = (link, now) => {
    // 端末が眠っていた間は、届いた物も処理していない
    if (now - link.tickAt > TICK_MS * 3) resumed(link, now);
    link.tickAt = now;
    return now - Math.max(link.heardAt, link.busyUntil) >= QUIET_MS;
  };

  return { TICK_MS, create, heard, bulk, resumed, lost };
})();
