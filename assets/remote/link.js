// Mac との接続が生きているかを見分ける決まり。画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`
// （remote_server.rs）が rquickjs で動かして確かめる。
//
// Mac は 20 秒ごとに `beat` を送る。電波の届かない所へ入ると、ブラウザが切断に気づくまで接続は開いたままになるので、しばらく何も
// 届かなければ切ってつなぎ直す。
const Link = (() => {
  const TICK_MS = 5000;
  const QUIET_MS = 50000;
  // 大きなファイルは 1 つの伝文で届き、届き終わるまでほかの物は届かない
  const BULK_QUIET_MS = 180000;
  // 画面が前に出たときは、Mac がすぐ一覧を送り直すので、短く待つ
  const RESUME_MS = 10000;
  const BULK = new Set(['read_file', 'download_file', 'pdf_page', 'tool_detail', 'git_diff', 'talk_export', 'code_diagram']);

  const create = (now) => ({ heardAt: now, tickAt: now });
  const heard = (link, now) => { link.heardAt = now; };
  const resumed = (link, now) => { link.heardAt = now - QUIET_MS + RESUME_MS; };
  // TICK_MS ごとに呼ぶ。kinds: 返事を待っている頼みの種類。切れているとみなすなら真
  const lost = (link, now, kinds) => {
    // 端末が眠っていた間は、届いた物も処理していない
    if (now - link.tickAt > TICK_MS * 3) resumed(link, now);
    link.tickAt = now;
    return now - link.heardAt >= (kinds.some((kind) => BULK.has(kind)) ? BULK_QUIET_MS : QUIET_MS);
  };

  return { TICK_MS, create, heard, resumed, lost };
})();
