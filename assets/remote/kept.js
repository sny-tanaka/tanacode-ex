// スマホの端末に残す書きかけ（依頼の文・保存していないファイルの編集とコミットメッセージ・取り消して戻す途中の依頼）の保存先。どれも
// 暗号化していないので、ログアウトしたとき・登録が解除されたとわかったとき・端末を登録し直したときに消す。待ち受けが login.js と app.js の
// 頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
const Kept = (() => {
  const DRAFTS = 'tanacode-ex-drafts';
  const EDITS = 'tanacode-ex-edits';
  const BACKS = 'tanacode-ex-backs';
  const ALL = [DRAFTS, EDITS, BACKS];
  const each = (act) => { try { return ALL.map(act); } catch { return []; /* 使えない */ } };
  return {
    DRAFTS, EDITS, BACKS,
    any: (store) => each((name) => store.getItem(name) !== null).includes(true),
    forget: (store) => { each((name) => store.removeItem(name)); },
  };
})();
