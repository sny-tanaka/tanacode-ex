// スマホから順番待ちの依頼を取り消して入力欄に戻す順の決まりと、一覧に出す行。画面にも通信にも触らない。待ち受けが app.js の頭に
// つないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
//
// 取り消しは 2 段（Mac の側は phone_queue.rs）: 'ask'（queue_take。文と添付を受け取る。Mac は、依頼を始めない形で残しておく）→
// 'confirm'（queue_taken。受け取ったと返し、Mac が外す）。入力欄に戻すのは、外したと返ってから。つながりが切れたら、つながった
// ときに同じ印で同じ段から頼み直すので、間のどこで切れても、文は Mac の順番待ちか、ここのどちらかに必ずある
//
// 取り消し: { id: 依頼の ID, token: 取り消すごとの印, phase, flying: 返事を待っているか, text, files, lost,
//            quote: 引用した行（Mac が渡す形。id と、札に出す中身。無ければ null）,
//            inserted: 文のうち人が打っていない部分（Mac が渡した形のまま。送り直すときに Mac へ返す。分けられない文なら null） }
const Queue = (() => {
  const create = (id, token) => ({ id, token, phase: 'ask', flying: false, text: '', files: [], lost: [], quote: null, inserted: null });

  // 次にすること: 'wait'（返事かつながりを待つ）・'ask'・'confirm'
  const step = (back, connected) => (back.flying || !connected ? 'wait' : back.phase);

  const sent = (back) => { back.flying = true; };
  // つながりが切れた。Mac が受けたかは分からないが、どちらの段も、もう一度頼んでよい
  const cut = (back) => { back.flying = false; };

  // 返事を当てる（value: Mac の返事。失敗なら null）。まだ続くなら null。終わりなら { restore: 入力欄に戻すか, note: 知らせ（文言の鍵の
  // 後ろ。無ければ null） }
  const answered = (back, value) => {
    back.flying = false;
    const state = value ? value.state : 'failed';
    if (back.phase === 'ask') {
      if (state !== 'returning') return { restore: false, note: state === 'returned' ? 'gone' : state };
      Object.assign(back, { phase: 'confirm', text: value.text, files: value.files, lost: value.lost, quote: value.quote || null, inserted: value.inserted || null });
      return null;
    }
    // ほかの画面が先に取り消したときだけ捨てる。わけの分からない失敗では、文を失うより 2 か所に出る方を選ぶ
    return state === 'gone' ? { restore: false, note: 'gone' } : { restore: true, note: null };
  };

  // 書きかけの後ろに、戻した文を足す（Mac の入力欄と同じ形）
  const merge = (current, text) => (current.trim() ? `${current}\n${text}` : text);

  // 書きかけ current に入っている、人が打っていない部分 before に、戻した文の分 more を足す（分けられない文が混ざれば null）
  const carry = (current, before, more) => {
    const kept = current.trim() ? before : [];
    return kept && more ? [...kept, ...more] : null;
  };

  // 端末に控える書きかけ 1 件 [会話, 文, 人が打っていない部分]。文と 1 つの値で書くので、片方だけが残ることは無い。部分を読めない
  // 控え（以前のバージョンの物も）は、分けられない文（null）とする。控えそのものを読めなければ null を返す
  const drafted = (entry) => {
    if (!Array.isArray(entry) || typeof entry[0] !== 'string' || typeof entry[1] !== 'string') return null;
    return { key: entry[0], text: entry[1], inserted: Array.isArray(entry[2]) ? entry[2] : null };
  };

  // 送った依頼の行のうち、まだ Mac の一覧に届いていない物（seq: 会話の queue_seq。ここまでに積んだ物は、もう一覧に入っている）
  const unseen = (locals, seq) => locals.filter((row) => row.seq > seq);

  // 押したことで画面が動く操作（送る・×）のすぐあと、同じ場所をもう一度押したか（押した物が動いて、別の物に当たる）。ほかの場所の
  // ボタンはすぐ押せるので、急いで止める・続けて別の行を取り消す妨げにならない。押した場所と時刻: { x, y, at }
  const REPEAT_MS = 800;
  const REPEAT_PX = 24;
  const repeated = (last, tap) => Boolean(last) && tap.at - last.at < REPEAT_MS && Math.hypot(tap.x - last.x, tap.y - last.y) < REPEAT_PX;

  // 止めた作業のあとに次が始まった直後の「止める」は、前の作業へ続けて押した 2 回目なので受けない（Mac の stop_from_composer と
  // 同じ決め）。次の「止める」が出るまでの長さは通信で変わるので、押してからでなく、この画面に次の作業が出てから数える。
  // 止めた作業の覚え: { run: 止めた作業, next: そのあとに出た作業（まだなら null）, at: 出た時刻 }
  const stopping = (run) => ({ run, next: null, at: 0 });
  // 会話が届くたびに、今の作業を当てる
  const follow = (stop, run, at) => {
    if (stop && run && !stop.next && run !== stop.run) Object.assign(stop, { next: run, at });
  };
  const justBegan = (stop, run, at) => Boolean(stop) && stop.next === run && at - stop.at < REPEAT_MS;

  // 引用のうち、控えに書く物（行の名前と、一部だけの引用ならその所）。引用した字は控えに残さず、開き直したら Mac からもらい直す
  const named = (quote) => (quote && typeof quote.id === 'string' ? { id: quote.id, part: quote.part || null } : null);

  // 受け取ったが、まだ欄に戻していない取り消しの控え（ページが消えても、開き直したら 2 段目から続ける）。読めない控えは捨てる
  const keep = (backs) => JSON.stringify(backs.map(({ key, id, token, text, files, lost, quote, inserted }) => ({ key, id, token, text, files, lost, quote: named(quote), inserted: inserted || null })));
  const kept = (stored) => {
    try {
      const list = JSON.parse(stored) || [];
      return list.filter((back) => [back.key, back.id, back.token, back.text].every((value) => typeof value === 'string') && Array.isArray(back.files) && Array.isArray(back.lost))
        .map((back) => ({ ...back, quote: named(back.quote), inserted: Array.isArray(back.inserted) ? back.inserted : null, phase: 'confirm', flying: false }));
    } catch {
      return [];
    }
  };
  // 控えを置き場 store（localStorage の形）に書く。無ければ消す
  const write = (store, name, backs) => (backs.length ? store.setItem(name, keep(backs)) : store.removeItem(name));
  // 控えを読み、すぐ今の形で書き直す（前の版の控えには引用した字も入っているので、読んだあとまで残さない）
  const read = (store, name) => {
    const backs = kept(store.getItem(name));
    write(store, name, backs);
    return backs;
  };

  // 入力欄に戻す引用。開き直したあとの控えには札の中身（text）が無いので、Mac からもらい直す（pinned: 偽）
  const restored = (quote) => ({ ...quote, at: null, pinned: Boolean(quote.text), flying: false });
  // 引用した行を Mac に確かめてもらう頼みの欄。at: 「字を選ぶ」で選んだ所、part: 前に Mac が渡した所
  const asking = (quote) => ({ row: quote.id, picked: quote.at || null, part: quote.part || null });

  return { create, step, sent, cut, answered, merge, carry, drafted, unseen, repeated, stopping, follow, justBegan, keep, kept, write, read, restored, asking };
})();
