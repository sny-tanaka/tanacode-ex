// 保存していないファイルの編集とコミットメッセージを、この端末に残す決まり。画面には触らない。待ち受けが app.js の頭につないで渡し、
// `cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
//
// セッションが切れたりアプリが閉じたりしても、開き直したら続きから編集できる。保存・破棄・ログアウトで消す。
const Edits = (() => {
  // store: localStorage の形、name: 保存先の鍵
  const open = (store, name) => {
    let all = new Map();
    try {
      const kept = JSON.parse(store.getItem(name)) || [];
      all = new Map(kept.filter(([id, edit]) => typeof id === 'string' && edit && typeof edit.text === 'string'));
    } catch { /* 使えない・読めない */ }
    // 端末に書く。書けなければ（いっぱい・使えない）偽
    const write = () => {
      try {
        if (all.size) store.setItem(name, JSON.stringify([...all]));
        else store.removeItem(name);
        return true;
      } catch {
        return false;
      }
    };
    return {
      write,
      get: (id) => all.get(id) || null,
      put(id, edit) { all.set(id, edit); },
      drop(id) { if (all.delete(id)) write(); },
      clear() { all.clear(); write(); },
    };
  };
  const file = (key, path) => JSON.stringify(['file', key, path]);
  const commit = (key) => JSON.stringify(['commit', key]);

  // 改行の形は比べない（入力欄が LF に直すため）
  const lf = (text) => text.replace(/\r\n?/g, '\n');
  // 残した編集を、読み込んだファイル（data）に戻す。戻す物が無ければ null。残したあとに Mac でファイルが変わっていたら、編集を始めた
  // ときのバージョン（version）のまま戻し、保存するときに上書きするかを確認させる（stale: 今の中身）
  const restore = (data, edit) => {
    if (!edit || data.kind !== 'text' || data.readonly || lf(edit.text) === lf(data.text)) return null;
    const moved = edit.version !== data.version;
    return { editing: true, draft: edit.text, data: moved ? { ...data, version: edit.version } : data, stale: moved ? data : null };
  };

  return { open, file, commit, lf, restore };
})();
