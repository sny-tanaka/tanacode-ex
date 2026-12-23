// スマホの画面の上のバーの割り当て。どのボタンをバーに出し、どれを「…」のメニューに入れるかと、メニューの中の動き方を決める。
// 画面には触らない。待ち受けが app.js の頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
const Bar = (() => {
  // この幅までなら狭い画面とみなし、ボタンをアイコンだけにする（tanacode の MOBILE_MAX_WIDTH と同じ）
  const NARROW = 760;
  // 押せる大きさ（px。CSS の `.bar.narrow` の --tap と同じ）
  const TAP = 44;
  // 題に必ず残す幅（px）
  const TITLE = 132;
  // メニューの行の並びの中の、区切り線の印
  const LINE = 'line';

  const narrow = (viewport) => viewport <= NARROW;

  // 通知が使えない様子（許可されていない・この画面では使えない）。押せないので、わけの文を読める所に出す
  const pushBlocked = (state) => state === 'denied' || state === 'unsupported';

  // inner: バーの中の幅。back: 戻るボタンがあるか。ids: 出すボタン（よく使う順）。メニューにはいつもログアウトが入るので、
  // 「…」の場所はいつも取る。入りきらない物は、後ろからメニューへ。push（通知の様子）が使えないなら、ベルは幅が余っていても
  // メニューへ（アイコンだけのバーでは、わけの文が読めない）
  const split = (inner, back, ids, push) => {
    const room = inner - TITLE - TAP * (back ? 2 : 1);
    const fits = ids.filter((id) => !(id === 'push' && pushBlocked(push)));
    const count = Math.max(0, Math.min(fits.length, Math.floor(room / TAP)));
    const bar = fits.slice(0, count);
    return { bar, menu: ids.filter((id) => !bar.includes(id)) };
  };

  // メニューの行の並び。ログアウトは、ほかの行の押し間違いで押さないよう、線で分ける
  const rows = (menu) => (menu.length ? [...menu, LINE, 'logout'] : ['logout']);

  // 行を作り直したあとのフォーカスの行き先。同じ行が残っていればそこ、消えていたら「…」のボタン（別の行に移すと、続けた一押しで
  // 思わぬ物を押す）
  const focusAfter = (list, focused) => (focused !== LINE && list.includes(focused) ? focused : 'more');

  // メニューでキーを押したときの、次の行の番号（count 行のうち。index は今の行で、無ければ -1）。動かないキーは null
  const step = (key, index, count) => {
    if (!count) return null;
    if (key === 'Home') return 0;
    if (key === 'End') return count - 1;
    if (key === 'ArrowDown') return (index + 1) % count;
    if (key === 'ArrowUp') return index <= 0 ? count - 1 : index - 1;
    return null;
  };

  return { narrow, pushBlocked, split, rows, focusAfter, step, LINE, TAP, TITLE };
})();
