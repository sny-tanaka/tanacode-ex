// スマホの会話の行の、長押しとスクロールの決まり。長押しとみなす時間と動き・メニューを出す所・行を移るキー・画面の位置が変わったのが
// 人の操作かを決める。画面には触らない。
// 待ち受けが app.js の頭につないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
const Press = (() => {
  // 長押しとみなすまでの時間（ミリ秒。iOS と Android が字を選び始める約 500 より短くして、先にメニューを出す）
  const HOLD_MS = 450;
  // 指がこれより動いたら、長押しではなくスクロールとみなす（px）
  const SLOP = 10;
  // メニューと指の間（px。指で隠れず、離した指が行に触れないように。続けて押した 2 回目とみなす Queue の 24 より広い）
  const GAP = 28;
  // 画面の端との間（px）
  const EDGE = 8;
  // OS が字を選び始めないよう止めておく時間。指を離したあとも、少しの間は選び始めることがある（ミリ秒）
  const RELEASE_MS = 300;

  // 長押しを始めてよいか。already: もう字を選んでいる（選んだ範囲を動かす・コピーするのは OS に任せる）、selecting: 「字を選ぶ」の途中、
  // control: ボタンなどの押せる物の上、again: 同じ所を続けて触った 2 回目
  const begins = ({ pointer, primary, already, selecting, control, again }) => pointer !== 'mouse' && primary && !already && !selecting && !control && !again;

  // 同じ所を続けて触った 2 回目か（ダブルタップで単語を選ぶのは、OS に任せる）。last: 前に短く触った所と離した時刻
  const DOUBLE_MS = 350;
  const DOUBLE_PX = 24;
  const again = (last, at, now) => Boolean(last) && now - last.at < DOUBLE_MS && Math.hypot(at.x - last.x, at.y - last.y) < DOUBLE_PX;

  const moved = (from, to) => Math.hypot(to.x - from.x, to.y - from.y) > SLOP;

  // 画面の位置の変化が、人が動かしたのではなく、画面の都合か。turned: 幅が変わった（回した）、resized: 高さが変わった（キーボードや
  // アドレス欄の出入り）、quiet: キーボードの出入りを待っている間、touching: 指が触れている、since: 人が最後に動かしてからの時間。
  // アドレス欄は人がスクロールしている最中にも出入りするので、触れている間と、離したあとに惰性で動いている間は、人の物とみなす
  const GLIDE_MS = 300;
  const shifted = ({ turned, resized, quiet, touching, since }) => turned || ((resized || quiet) && !touching && since >= GLIDE_MS);

  // メニューの左上の位置。at: 押した点、menu: メニューの大きさ、view: 見えている範囲 { left, top, width, height }。
  // 手で隠れないよう指の上に、入らなければ下に、どちらにも入らなければ（横向き・キーボードを出している間）指の横に出す
  const clamp = (value, low, high) => Math.max(low, Math.min(value, Math.max(low, high)));
  const placed = (at, menu, view) => {
    const [top, bottom] = [view.top + EDGE, view.top + view.height - EDGE - menu.height];
    const [left, right] = [view.left + EDGE, view.left + view.width - EDGE - menu.width];
    const above = at.y - GAP - menu.height;
    const below = at.y + GAP;
    const center = clamp(at.x - menu.width / 2, left, right);
    if (above >= top) return { left: center, top: above };
    if (below <= bottom) return { left: center, top: below };
    const aside = at.x - GAP - menu.width >= left ? at.x - GAP - menu.width : at.x + GAP;
    return { left: clamp(aside, left, right), top: clamp(at.y - menu.height / 2, top, bottom) };
  };

  // 行の操作のボタンで上下のキーを押したときの、次のボタンの番号（端では止まる）。動かないキーは null
  const step = (key, index, count) => {
    if (key === 'ArrowUp') return Math.max(0, index - 1);
    if (key === 'ArrowDown') return Math.min(count - 1, index + 1);
    if (key === 'Home') return 0;
    if (key === 'End') return count - 1;
    return null;
  };

  // 「字を選ぶ」で選んだ所の、Mac への渡し方。text: 行に出している文、from・to: その中の始まりと終わり、across: ほかの行の字も選んだか。
  // 何も選んでいなければ（空白だけも）null。{ at: 渡す所（全体の引用なら null）, all: 行の全部を選んだか }。
  // 画面には印（** など）をそのまま出しているので、Mac の画面に出る字のどこに当たるかは Mac が決める（part.rs の Spot）。字は渡さず、
  // 出している文が Mac と同じかを、文の頭から選んだ所の終わりまでの印（sum。Mac の sum_of と同じ作り方）で確かめてもらう
  const sum = (text, end) => {
    let value = 0x811c9dc5;
    for (let at = 0; at < end; at += 1) value = Math.imul(value ^ text.charCodeAt(at), 0x01000193);
    return value >>> 0;
  };
  const chosen = (text, from, to, across) => {
    const blank = (part) => !part.trim();
    if (blank(text.slice(from, to))) return null;
    const all = blank(text.slice(0, from)) && blank(text.slice(to));
    return { at: across || all ? null : { from, to, sum: sum(text, to) }, all: all && !across };
  };
  // 選んだ所 at が、行の今の文 text にもそのままあるか（後ろに伸びただけなら、ある）
  const holds = (text, at) => at.to <= text.length && sum(text, at.to) === at.sum;
  // 押したときの行の文に合わせた、選んだ所。選んでから押すまでに文が直されていたら、全体の引用にする
  const settled = (pick, text) => (pick.at && !holds(text, pick.at) ? { ...pick, at: null } : pick);

  // 選んだ所だけにできず、全体の引用になったことを人に伝えるか。全部を選んだときは、選んだとおりなので伝えない
  // 押したとき（Mac に頼む前）: ほかの行にまたがった・文が直された
  const widened = (pick) => Boolean(pick) && !pick.at && !pick.all;
  // Mac の返事 { quote, fit } を受けたとき: 当てられなかった。at: 頼んだ所。fit を知らない前の版の Mac は、選んだ所を見ないので伝える
  const unmatched = (at, value) => Boolean(at) && !value.quote.part && value.fit !== 'all';

  // 「選んだ所を引用」のボタンを 1 回押す間の覚え。押し込んだときに選んでいた所を持ち、押したと決まるまでに OS が選択を消しても（iOS。
  // 離したあとに消えてから、押した知らせが来ることもある）それを使う。
  // その 1 回の押しだけの物で、次の触れ・外で離した・取りやめ・新しい選択・キーのどれでも捨てる。どれも来ないまま時間がたった物も、
  // 時計で片付けるのではなく、使うときに離した時刻を見て使わない。だから、引用するのは押したときに選んでいた所か、今選んでいる所だけ
  const CLICK_MS = 700;
  const alike = (one, other) => one.row === other.row && one.all === other.all && JSON.stringify(one.at) === JSON.stringify(other.at);
  const aiming = () => {
    let held = null;
    return {
      // finger: 指の番号
      down: (choice, finger) => { held = choice ? { choice, finger, up: null } : null; },
      // 指を置いている途中か（その間は、選択が消えてもボタンの様子を変えない）
      pressing: () => held !== null && held.up === null,
      // 離した。inside: ボタンの上か
      up: (finger, inside, now) => {
        if (!held || held.finger !== finger || held.up !== null) return;
        if (inside) held.up = now;
        else held = null;
      },
      // 選択が変わった。消えただけなら持ち続け、別の所を選んだら捨てる
      changed: (choice) => { if (held && choice && !alike(held.choice, choice)) held = null; },
      // 押したと決まった: 押し込んだときの物か、無ければ今の物
      take: (choice, now) => {
        const fresh = held && (held.up === null || now - held.up < CLICK_MS);
        const pick = fresh ? held.choice : choice;
        held = null;
        return pick;
      },
      drop: () => { held = null; },
    };
  };
  // 点 at がボタン rect の上か（指は太いので、SLOP だけ外れてもよい）
  const on = (rect, at) => at.x >= rect.left - SLOP && at.x <= rect.right + SLOP && at.y >= rect.top - SLOP && at.y <= rect.bottom + SLOP;

  // 「字を選ぶ」を始めたときに画面を動かす量（px。正なら下へ送る）。folded: 入力欄を畳んだか（低い横向き）。畳まなければ動かさない。
  // y: 長押しした所の高さ、room: 会話の見えている範囲 { top, height }。y の行とその前後の行が見える、いちばん小さい量にする
  const AROUND = 36;
  const reveal = (folded, y, room) => {
    if (!folded) return 0;
    const around = Math.min(AROUND, room.height / 2);
    const [first, last] = [room.top + around, room.top + room.height - around];
    return y < first ? y - first : Math.max(0, y - last);
  };

  // 長押し・メニュー・「字を選ぶ」の間の、画面の場所の覚え。その間は動かさず、終わってから一番下へ動くか（latest）を決める。
  // 入力欄を畳んでいる間は会話が短くなり、少し上を読んでいても一番下を見ているように見える。だから畳んでいる間は、畳まなかったとしたら
  // どこを見ているか（一番下までの残り left）だけで決める。画面の場所はどれも { y, max: 一番下の y }
  const NEAR_END = 40;
  const nearEnd = ({ y, max }) => max - y <= NEAR_END;
  const holding = () => {
    let latest = false;
    // 畳んでいる間の覚え { y: 畳む前の場所, width: 画面の幅, moved: 人が動かしたか, left: 畳まない画面での残り, max: 畳んだ画面の
    // 一番下（前に見たとき。伸びた分だけ残りが増える）, end: 下へ動かして底に着き、そのあと上へ動かしていないか }。畳んでいなければ null
    let place = null;
    return {
      // 畳まない画面で、返事が流れた・画面の大きさが変わった。near: そのとき一番下を見ていたか
      flowed: (near) => { if (!place && near) latest = true; },
      // 人が動かした（箱から飛んだのも）。was から now へ。端より先へ引っ張った分（iOS）と、そこから戻る動きは数えない
      moved: (was, now) => {
        if (!place) { latest = false; return; }
        const by = Math.min(now.y, now.max) - Math.min(was.y, was.max, now.max);
        if (!by) return;
        // 下へ動かして畳んだ画面の底に着いたら、その先へは動かせないので、一番下を見ているとみなす。着いたあとに返事が伸び、勢いで
        // その分を下へ進んだだけなら、みなしたまま
        const end = by > 0 && (place.end || now.y >= now.max - 1);
        place = { ...place, moved: true, left: place.left + now.max - place.max - by, max: now.max, end };
        latest = place.left <= NEAR_END || end;
      },
      // 送った依頼が受け付けられた: 終わったら、どこを見ていても一番下へ
      follow: () => { latest = true; },
      // 入力欄を畳んだ。was: 畳む前の場所と幅、max: 畳んだ画面の一番下
      fold: (was, max) => {
        place = { y: was.y, width: was.width, moved: false, left: was.max - was.y, max, end: false };
        latest = latest || nearEnd(was);
      },
      folded: () => place !== null,
      // 画面の大きさが変わって、一番下が max になった（会話が伸びたのではないので、残りは変えない）
      resized: (max) => { if (place) place = { ...place, max }; },
      // 回して幅が変わった。行の折り返しが変わるので、前の残りは使わず、今の場所から測った left（畳まない画面での残り）に替える
      turned: (left) => { if (place) place = { ...place, left, end: false }; },
      // 上の件が減ったり伸びたりして、読んでいる所が by だけずれた（残りは変わらない）
      slid: (by) => { if (place) place = { ...place, y: place.y + by, max: place.max + by }; },
      // 畳むのをやめた。戻す場所を返す（人が動かしたか、回して幅が変わっていたら null で、今の場所のまま）
      unfold: (width) => {
        if (!place) return null;
        const { y, moved, width: before } = place;
        place = null;
        return moved || width !== before ? null : y;
      },
      latest: () => latest,
    };
  };

  return { begins, again, moved, shifted, placed, step, chosen, holds, settled, widened, unmatched, aiming, on, reveal, nearEnd, holding, HOLD_MS, RELEASE_MS, SLOP, GAP, EDGE };
})();
