// スマホで画像を全画面で見るときの、拡大と移動の計算。画面にも通信にも触らない。待ち受けが app.js の頭につないで渡し、`cargo test`
// （remote_server.rs）が rquickjs で動かして確かめる。
//
// 位置はどれも、画面の中心から測る（px）。at: { s: 倍率（1 で全体が収まる）, x, y: 画像の中心の位置 }
const Zoom = (() => {
  const WHOLE = { s: 1, x: 0, y: 0 };
  // ダブルタップで拡大する倍率と、2 本指で拡大できる倍率の下限
  const DOUBLE = 2.5;
  const MOST = 4;
  // 端を越えて動かした分を減らす割合
  const SOFT = 0.35;
  // 前後の画像へ移る・閉じるとみなす、指の動き（画面に対する割合）と速さ（1 ミリ秒あたりの px）
  const FAR = 0.25;
  const FAST = 0.5;
  // 指を離したあとに滑る時間（ミリ秒）
  const GLIDE_MS = 160;

  const between = (value, low, high) => Math.max(low, Math.min(value, high));

  // 倍率 1 の大きさ。画面に収める（小さい画像は元の大きさのまま）
  const fit = (image, view) => {
    const ratio = Math.min(1, view.width / image.width, view.height / image.height);
    return { width: image.width * ratio, height: image.height * ratio };
  };
  // いちばん大きい倍率。細かい画像は、画像の 1 画素が端末の 1 画素になるまで拡大できる
  const most = (image, size, density) => Math.max(MOST, image.width / (size.width * density));

  // 画像が画面より大きい分だけ動かせる
  const inside = (at, size, view) => {
    const x = Math.max(0, (size.width * at.s - view.width) / 2);
    const y = Math.max(0, (size.height * at.s - view.height) / 2);
    // `|| 0` は -0 を出さないため
    return { s: at.s, x: between(at.x, -x, x) || 0, y: between(at.y, -y, y) || 0 };
  };
  // 点 from の下にある所を点 to へ運びながら、倍率を s にする
  const scaled = (at, s, from, to) => ({ s, x: to.x - ((from.x - at.x) * s) / at.s, y: to.y - ((from.y - at.y) * s) / at.s });

  // 2 本指。from・to: 始めと今の { x, y, gap }（指の中心と間）。上限と下限の外は重くする
  const pinched = (at, from, to, limit) => {
    const wanted = (at.s * to.gap) / Math.max(1, from.gap);
    const s = wanted < 1 ? 1 - (1 - wanted) * SOFT : wanted > limit ? limit * (1 + (wanted / limit - 1) * SOFT) : wanted;
    return scaled(at, s, from, to);
  };
  // 指を離したときに落ち着く所。point: 倍率を上限へ戻すときの中心
  const settled = (at, size, view, limit, point = WHOLE) => {
    if (at.s <= 1) return WHOLE;
    return inside(at.s > limit ? scaled(at, limit, point, point) : at, size, view);
  };
  const doubled = (at, point, size, view, limit) => (at.s > 1 ? WHOLE : inside(scaled(at, Math.min(DOUBLE, limit), point, point), size, view));
  // 拡大中に 1 本指で動かす。端の先は重くする
  const dragged = (at, move, size, view) => {
    const free = { s: at.s, x: at.x + move.x, y: at.y + move.y };
    const held = inside(free, size, view);
    return { s: at.s, x: held.x + (free.x - held.x) * SOFT, y: held.y + (free.y - held.y) * SOFT };
  };
  const glided = (at, speed, size, view) => inside({ s: at.s, x: at.x + speed.x * GLIDE_MS, y: at.y + speed.y * GLIDE_MS }, size, view);

  // 1 本指の動きの意味。pan: 拡大中の移動、turn: 前後の画像へ、drop: 下へ引いて閉じる、none: 上へ動かした
  const meaning = (at, move) => {
    if (at.s > 1) return 'pan';
    if (Math.abs(move.x) > Math.abs(move.y)) return 'turn';
    return move.y > 0 ? 'drop' : 'none';
  };
  // 前後の画像が無い方へは重くする
  const turning = (x, before, after) => ((x > 0 ? before : after) ? x : x * SOFT);
  // 離したときに移る向き（-1 は前、1 は次、0 は移らない）。戻す向きに払ったら移らない
  const turned = (x, speed, width, before, after) => {
    const goes = Math.abs(speed) >= FAST ? speed : Math.abs(x) >= width * FAR ? x : 0;
    if (goes * x <= 0) return 0;
    if (goes > 0) return before ? -1 : 0;
    return after ? 1 : 0;
  };
  const dropped = (y, speed, height) => y > 0 && speed > -FAST && (speed >= FAST || y >= height * FAR);

  return { WHOLE, fit, most, inside, pinched, settled, doubled, dragged, glided, meaning, turning, turned, dropped };
})();
