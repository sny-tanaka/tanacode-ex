// 遠隔操作の、ログインしたあとのスマホの画面（チャンネルの一覧・投稿・スレッド・エージェントとの会話・依頼・確認と質問）。
// - 画面の組み立ては Slack のスマホ版に寄せる: 下のタブ（チャンネル・エージェント・受信箱・検索。呼び名は Mac の一覧と同じ）→ チャンネル・スレッド・会話
// - チャンネルとスレッド、集めた一覧（スレッド・受信箱・後で見る）は、エージェントの会話と同じ道（開く・全部か差分で受ける・
//   送る）で開く。会話の鍵の代わりに、場所の鍵（channel:<ID>・thread:<ID>:<根>・view:<名前>。Mac の `PhonePlace`）を使う
// - Mac とは WebSocket（/ws）でつなぐ。つなぐたびに券（1 回限り・30 秒）を取る: /api/ticket/begin の乱数に束縛の鍵で署名して /api/ticket に送る
// - Cookie のセッションが切れていたら（401）、ログインの画面へ戻す。切れたら少しずつ間をあけてつなぎ直す
// - 画面はすべて textContent で組む（会話の文を HTML として読まない）。例外はアイコンだけで、待ち受けがページに入れた決まった絵
//   （`icons.rs` の線画）を innerHTML で入れる。会話やファイルの中身は、決して innerHTML に入れない
// - どの会話・場所を開いているかは URL のフラグメント（#a=<鍵>）に置く（エージェントの一覧は #v=agents、エージェント定義の一覧は #v=defs、
//   その編集は #v=def&id=<ID>（新しい定義は空。&c=<チャンネル> があれば、終えたらそのチャンネルにエージェントを追加する画面へ戻る）、
//   チャンネルのメンバーは &i=、エージェントを追加する画面は &i=add、飛ぶ先の投稿は &m=<ID>）。ファイルの木は #a=<鍵>&d=<フォルダ>、ファイルは #a=<鍵>&f=<パス>
//   （会話のツールの行から開いたときは &l=<行> を足し、その行に印を付けて送る）
// - ファイルなどの中身は、開いたときに頼む（{type:'call', id, kind, …} に {type:'reply', id, ok, value|error} が返る）。
//   本人確認を通ったスマホは本人と同じに扱う（tanacode と同じ）。ファイルは読むだけの状態で開き、「編集」で書ける
// - 開いているファイルやフォルダは、待ち受けに見張ってもらう（{type:'watch', agent, path}。Mac やエージェントが変えたら
//   {type:'changed', path} が届き、読み直す。tanacode の WatchOpenFiles に当たる）
// - 変更（ソース管理）は Mac のソース管理と同じ物を出し、同じ操作ができる（tanacode と同じ）。出している間は Mac と同じ間隔で
//   読み直し、変わったときだけ描き直す。つなぎ直したとき・裏から戻ったときも読み直す
// - 欄（textarea）は改行を LF に直すので、読んだときの改行の形（eol。多い方の形）を書くときに送り、待ち受けがその形にそろえる
// - 画面の中の移動は pushState で、履歴に何番目かを持たせる。書きかけを聞いて「やめる」なら、ブラウザの戻る・進むを同じ数だけ打ち消す
(() => {
  const M = JSON.parse(document.getElementById('messages').textContent);
  const ICONS = JSON.parse(document.getElementById('icons').textContent);
  // Mac と同じ決まった数（変更の一覧を読み直す間隔など）
  const CONFIG = JSON.parse(document.getElementById('config').textContent);
  const $ = (id) => document.getElementById(id);
  const b64u = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  const RETRY_MS = [500, 1000, 2000, 5000, 10000];
  let socket = null;
  let retries = 0;
  let list = null;
  let userIcon = '';
  // エージェントの顔（鍵ごと）とスタンプ（{ name, label, meaning, image, auto }。name は識別子で、画面には label を出す）。自分のアイコンと同じく、変わったときだけ届く
  let faces = { members: {}, stamps: [] };
  let conversation = null;
  // 手元の会話の番号（待ち受けが会話を送るたびに進める、接続ごとの通し番号）と、全部を取り直している途中か
  let conversationSeq = null;
  let resyncing = false;
  // 回答を待つカード（書きかけと、送った回答の様子）・書きかけの依頼（会話ごと）・開いているツールのまとまり（会話の中の位置）
  const cards = Answer.cards();
  // 書きかけの文に入っている、人が打っていない部分（取り消して戻した依頼の物。会話ごとの配列で、分けられない文なら null。無ければ
  // 持たない）。送るときに Mac へ返す。書きかけと一緒に控え、書きかけが空になったら捨てる
  const carried = new Map();
  const carriedOf = (key) => (carried.has(key) ? carried.get(key) : []);
  // 書きかけは、アプリを閉じても残るよう端末に控える（ログアウトしたら消す）。空になった物は持たない
  let draftsTimer = null;
  function keepDrafts() {
    clearTimeout(draftsTimer);
    draftsTimer = null;
    try {
      if (composing.size) localStorage.setItem(Kept.DRAFTS, JSON.stringify([...composing].map(([key, text]) => [key, text, carriedOf(key)])));
      else localStorage.removeItem(Kept.DRAFTS);
    } catch { /* 使えない・いっぱい */ }
  }
  class Drafts extends Map {
    set(key, text) {
      if (!text) { this.delete(key); return this; }
      super.set(key, text);
      this.later();
      return this;
    }
    delete(key) {
      const had = super.delete(key);
      carried.delete(key);
      if (had) this.later();
      return had;
    }
    later() { if (draftsTimer === null) draftsTimer = setTimeout(keepDrafts, 400); }
    read() {
      try {
        for (const entry of JSON.parse(localStorage.getItem(Kept.DRAFTS)) || []) {
          const draft = Queue.drafted(entry);
          if (!draft) continue;
          super.set(draft.key, draft.text);
          carried.set(draft.key, draft.inserted);
        }
      } catch { /* 使えない・読めない */ }
    }
  }
  const composing = new Drafts();
  composing.read();
  window.addEventListener('pagehide', () => { if (draftsTimer !== null) keepDrafts(); });
  // 保存していないファイルの編集とコミットメッセージ（edits.js）
  const edits = Edits.open(localStorage, Kept.EDITS);
  let editsTimer = null;
  const keepEdits = () => { clearTimeout(editsTimer); editsTimer = null; edits.write(); };
  const keepEdit = (id, edit) => {
    if (edit) edits.put(id, edit);
    else edits.drop(id);
    if (editsTimer === null) editsTimer = setTimeout(keepEdits, 400);
  };
  window.addEventListener('pagehide', () => { if (editsTimer !== null) keepEdits(); });
  const openTools = new Set();
  // 中身を開いているツールの行（呼び出しの ID ごとに、頼んだ中身か失敗の文と、頼んだときの行の様子。会話を移ると捨てる）
  const toolDetails = new Map();
  // 返事を待っている頼み（番号ごと）
  const calls = new Map();
  let nextCall = 1;
  // ファイルの木（開いているフォルダ）とファイル（読んだ中身と、編集の様子）
  let folder = null;
  let file = null;

  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };
  const button = (className, text, onClick) => {
    const node = el('button', className, text);
    node.type = 'button';
    node.addEventListener('click', onClick);
    return node;
  };
  // Mac と同じ線画のアイコン（中身は待ち受けが渡す決まった絵で、会話の文ではない）
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const icon = (name) => {
    const svg = document.createElementNS(SVG_NS, 'svg');
    for (const [key, value] of Object.entries({ viewBox: '0 0 24 24', class: 'icon', fill: 'none', stroke: 'currentColor', 'stroke-width': ICONS.stroke, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(key, value);
    svg.innerHTML = ICONS.paths[name] || '';
    return svg;
  };
  // アイコンと文字を並べたボタン
  const iconButton = (className, name, text, onClick) => {
    const node = button(className, undefined, onClick);
    node.append(icon(name), el('span', '', text));
    return node;
  };

  function bindingKey() {
    return new Promise((resolve, reject) => {
      const open = indexedDB.open('tanacode-ex-remote', 1);
      open.onupgradeneeded = () => open.result.createObjectStore('keys');
      open.onerror = () => reject(open.error);
      open.onsuccess = () => {
        const req = open.result.transaction('keys', 'readonly').objectStore('keys').get('binding');
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => reject(req.error);
      };
    });
  }

  async function post(path, body) {
    const res = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), credentials: 'same-origin' });
    if (res.status === 401) {
      const { error } = await res.json().catch(() => ({}));
      throw new Error(error === 'unregistered' ? error : 'signed-out');
    }
    if (!res.ok) throw new Error(String(res.status));
    return res.json();
  }

  // ログインの画面へ移る。hash: ログインしたあとに開く場所
  const signedOut = (hash = location.hash) => {
    // 編集を端末に残せなければ、移る前に確認する
    if (hash && unsaved() && !edits.write() && !window.confirm(M.file_unsaved)) return;
    location.replace(Place.login(hash));
  };

  async function ticket() {
    const key = await bindingKey();
    if (!key) throw new Error('signed-out');
    const begun = await post('/api/ticket/begin', {});
    const signature = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key.privateKey, new TextEncoder().encode(begun.challenge));
    const issued = await post('/api/ticket', { challenge: begun.challenge, bindingSignature: b64u(signature) });
    return issued.ticket;
  }

  // つながりの様子の帯。出入りで会話が上下にずれるので、一番下を見ていたら付いたままにし、ずれた分を人の操作と数えない
  function connection(text) {
    if ($('connection').textContent === text) return;
    resizeTop(() => { $('connection').textContent = text; });
    countLoading();
  }
  // 上のバーの下の帯の高さを変える。スクロールしているときは、読んでいる所と押そうとしている所を動かさない
  function resizeTop(change) {
    noticeScroll();
    const following = shell && !readsDown() && seen.near && !parked && !holding;
    const scrolled = window.scrollY > 0;
    const { top } = $('view').getBoundingClientRect();
    change();
    if (following) return toBottom();
    if (scrolled) window.scrollBy(0, $('view').getBoundingClientRect().top - top);
    return keepPlace();
  }
  // ファイルやターミナルなどの画面を開いている間に、その会話が人の回答を待っていることを知らせる帯。押すと会話へ戻る
  function drawAwaiting() {
    const row = list && agentsOf().find(({ agent }) => agent.key === opened());
    const waiting = Boolean(opened()) && Answer.awaited(row && row.agent, conversation);
    const shown = inPanel() && waiting;
    if ($('awaiting').hidden === shown) resizeTop(() => { $('awaiting').hidden = !shown; });
    if (viewer) viewer.await(waiting);
  }

  // 券をもらうのを待つ上限（切れた回線に出した頼みは、ブラウザがなかなか失敗にしない）
  const TICKET_MS = 15000;
  let connecting = false;
  async function connect() {
    if (socket || connecting) return;
    connecting = true;
    connection(M.connecting);
    let issued;
    try {
      issued = await Promise.race([ticket(), new Promise((_, reject) => { setTimeout(() => reject(new Error('timeout')), TICKET_MS); })]);
    } catch (failure) {
      connecting = false;
      if (failure.message === 'signed-out') return signedOut();
      // Mac で端末の登録が解除された。編集の続きもできないので、書きかけは確認せずに消す
      if (failure.message === 'unregistered') {
        forgetTexts();
        if (file) file.editing = false;
        return signedOut('');
      }
      return retry();
    }
    connecting = false;
    const ws = new WebSocket(`wss://${location.host}/ws`);
    socket = ws;
    link = Link.create(performance.now(), link);
    ws.onopen = () => {
      // patch: 会話の差分（conversation_patch）を当てられる（示さない以前のバージョンの画面には、待ち受けは毎回全部を送る）。
      // parts: 分けた伝文をつなげる（link.js）
      ws.send(JSON.stringify({ type: 'hello', ticket: issued, patch: true, parts: true }));
      // Mac が確認に答えるかを見る（link.js）
      link.sentAt = performance.now();
      send({ type: 'check' });
      sendVisible();
      sendOpen();
      cards.joined();
      if (viewer) viewer.joined();
      // つなぎ直したら、見張りを頼み直し（見張りは接続ごと）、切れていた間の変更を読み直す
      if (inFiles()) resync();
      // 変更の一覧は、つなぎ直したら見張りを頼み直し（見張りは接続ごと）、読み直す（切れていた間の変更も出す）
      if (inScm()) { scmWatching = false; watchScm(true); refreshScm(); }
      // ターミナルは、見るのを頼み直す（見ているのは接続ごと。頼み直すと中身を全部送り直す）
      if (inTerm()) enterTerm();
      // ブラウザの映しは、映すのを頼み直す（映しているのは接続ごと）
      if (inWeb()) enterWeb();
      // エージェント定義は、切れて届かなかった物を頼み直す（書きかけはそのまま）
      if (inDefs()) enterDefs();
      if (inMe()) enterMe();
      if (inUsage()) enterUsage();
      if (inSettings()) enterSettings();
      if (inImport() && !(taking && (taking.busy || taking.rows))) enterImport();
      if (inAdd()) enterAdd();
      if (inArchived() || inRoomArchive()) enterArchived();
      if (inRoomForm()) enterRoom();
      if (inAddFolder()) enterAddFolder();
      if (inMemo()) enterMemo();
      if (inTools()) enterTools();
      if (inFind()) enterFind();
      if (inWalk()) enterWalk();
      if (inAgentInfo()) enterAgentInfo();
      // プッシュ通知の購読を Mac に送り直す（画面を開いたあと、はじめてつながったとき）
      syncPush();
      // 切れている間にためた依頼と、送り終えていない添付を送る
      resumeRequests();
    };
    ws.onmessage = (event) => {
      retries = 0;
      Link.heard(link, performance.now());
      connection('');
      const text = Link.join(link, event.data);
      if (text === null) return;
      let message;
      try { message = JSON.parse(text); } catch { return; }
      if (message.type === 'alive') { Link.answered(link, performance.now()); return; }
      if (message.type === 'reply') return settle(message);
      if (message.type === 'changed') { if (inFiles()) changed(message.path); return; }
      if (message.type === 'scm_changed') { if (inScm()) refreshScm(); return; }
      if (message.type === 'term_screen') return termScreen(message);
      if (message.type === 'term_closed') return termClosed(message);
      if (message.type === 'mirror_frame') return mirrorFrame(message);
      if (message.type === 'mirror_stopped') return mirrorStopped();
      if (message.type === 'mirror_busy') return mirrorBusy();
      // 自分のアイコン（つないだときと変わったときだけ届く。一覧を描いた後に届いたら、一覧の画面だけ描き直す）
      if (message.type === 'user_icon') {
        userIcon = message.data;
        dress(document);
        return;
      }
      if (message.type === 'faces') {
        faces = message.data;
        // スタンプは名前で引くので、描いてある画像を差し替えるだけでよい
        dress(document);
        return;
      }
      // ファイルを見ている間は、一覧と会話が変わっても描き直さない（読んでいる所と書きかけを動かさない）
      // 一覧は、一覧の画面と、会話がまだ無い（無い会話の知らせを出す）ときだけ描き直す（ほかのエージェントの様子が
      // 変わっても、開いている会話を描き直さない）
      if (message.type === 'list') { list = message.data; if ((!inPanel() && (!opened() || !conversation)) || inInfo()) render(); else { drawTabs(); drawAwaiting(); } }
      if (message.type === 'conversation' && message.agent === opened()) {
        conversation = message.data;
        missing = !message.data;
        conversationSeq = message.seq;
        resyncing = false;
        if (inPanel()) drawAwaiting();
        else render();
      }
      if (message.type === 'conversation_patch' && message.agent === opened() && !resyncing) {
        const next = applyPatch(conversation, conversationSeq, message);
        // 当てられない（番号が合わない・手元に無い件がある）なら、全部を取り直す（届くまでは次の差分も当てない）
        if (!next) return askResync();
        conversation = next;
        conversationSeq = message.seq;
        if (inPanel()) drawAwaiting();
        else render();
      }
    };
    ws.onclose = () => closed(ws);
  }
  // 接続が切れた（ブラウザが知らせたか、応答が無いので切った）
  function closed(ws) {
    if (socket !== ws) return;
    socket = null;
    // 番号は接続ごと。つなぎ直すと待ち受けが全部を送る
    conversationSeq = null;
    resyncing = false;
    for (const pending of calls.values()) pending.reject(new Error('offline'));
    calls.clear();
    cutRequests();
    connection(M.disconnected);
    retry();
  }
  // 応答の無い接続は、ブラウザが切断に気づくのを待たずに切ってつなぎ直す（決まりは link.js）
  let link = Link.create(performance.now());
  function dropLost() {
    const ws = socket;
    if (!ws || document.visibilityState !== 'visible') return;
    if (!Link.lost(link, performance.now())) return;
    ws.onmessage = null;
    ws.close();
    closed(ws);
  }
  setInterval(dropLost, Link.TICK_MS);
  // 画面が前に出たとき（resuming）と画面を開いたときに、接続が生きているかを Mac に確かめる
  function checkLink(resuming) {
    if (!socket || socket.readyState !== WebSocket.OPEN) {
      if (resuming) Link.resumed(link, performance.now());
      return;
    }
    const wait = Link.check(link, performance.now(), resuming);
    if (!wait) return;
    send({ type: 'check' });
    setTimeout(dropLost, wait);
  }

  // 会話の差分を当てる（届いた差分の元の番号 base が、手元の会話の番号と同じときだけ）。件の位置は会話の中の位置
  // （省いた数＋窓の中の位置）で、差分に無い件は手元の同じ位置の件を使う。伸びた文（append）は手元の文に足す。
  // 当てられなければ null（全部を取り直す）
  function applyPatch(current, seq, patch) {
    if (!current || current.load_failed || seq === null || patch.base !== seq || current.key !== patch.agent) return null;
    const changed = new Map(patch.items.map((entry) => [entry.at, entry]));
    const items = [];
    for (let at = patch.omitted; at < patch.omitted + patch.count; at += 1) {
      const entry = changed.get(at);
      const before = current.items[at - current.omitted];
      if (entry && 'item' in entry) items.push(entry.item);
      else if (entry && before && typeof before.text === 'string') items.push({ ...before, text: before.text + entry.append });
      else if (!entry && before && at >= current.omitted) items.push(before);
      else return null;
    }
    const head = patch.head || current;
    return { ...head, items, omitted: patch.omitted };
  }
  // 全部を取り直す（1 回だけ頼み、届くかつなぎ直すまでは頼み直さない）
  function askResync() {
    if (resyncing) return;
    resyncing = true;
    send({ type: 'resync' });
  }

  function retry() {
    if (document.visibilityState !== 'visible') return;
    const wait = RETRY_MS[Math.min(retries, RETRY_MS.length - 1)];
    retries += 1;
    setTimeout(connect, wait);
  }

  const send = (message) => {
    if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
  };
  const route = () => new URLSearchParams(location.hash.slice(1));
  const opened = () => route().get('a');
  // depth: 出してほしい投稿の数（チャンネルなどの場所だけ。上へ送ると増やす）
  const depths = new Map();
  // panel: 会話の代わりにファイルなどの画面や画像を出しているか（その間は確認が見えないので、この端末にもプッシュ通知を送ってもらう）
  let sentPanel = false;
  const covered = () => inPanel() || Boolean(viewer);
  const sendOpen = () => {
    sentPanel = covered();
    send({ type: 'open', agent: opened(), depth: depths.get(opened()) || 0, panel: sentPanel });
  };
  // 開いている物の種類。チャンネルなどの場所（投稿が並ぶ）と、集めた一覧（上から読む）
  const isView = (key) => Boolean(key) && /^(view:|search[+:])/.test(key);
  const isPosts = (key) => Boolean(key) && /^(channel|thread):/.test(key);
  // 画面が前に出ているかを知らせる（裏に回っても接続が残ることがあるため。前に出て見ている会話の知らせは、この端末へプッシュ通知を送らない）
  const sendVisible = () => send({ type: 'visible', visible: document.visibilityState === 'visible' });
  const inFiles = () => route().has('d') || route().has('f');
  // 作業フォルダが 2 つ以上あるチャンネルで、変更と検索の画面が見ているフォルダ（&r=<絶対パス>。無ければ 1 つ目）
  const rootOf = () => route().get('r') || '';
  const withRoot = (root) => (root ? { r: root } : {});
  // 場所（チャンネル・スレッド・エージェント）の、2 つ目以降の作業フォルダ { name, path }
  function moreFolders(key) {
    if (!list || !key) return [];
    const room = isPosts(key) && list.channels.find((other) => other.id === key.split(':')[1]);
    const row = !isPosts(key) && agentsOf().find(({ agent }) => agent.key === key);
    return (room ? room.folders : row ? row.agent.folders : null) || [];
  }
  // `path` を含む、2 つ目以降の作業フォルダ（無ければ空）
  const workRootOf = (key, path) => (moreFolders(key).find((folder) => path === folder.path || path.startsWith(`${folder.path}/`)) || { path: '' }).path;
  const isWorkFolder = (key, path) => !path || moreFolders(key).some((folder) => folder.path === path);
  // 変更（ソース管理）の画面。#a=<鍵>&g= が一覧、&p=<パス>&s=<側>&b=<基点> を足すと差分
  const inScm = () => route().has('g');
  // ターミナルの画面。#a=<鍵>&t= がタブの一覧、&t=<ID> がそのターミナル
  const inTerm = () => route().has('t');
  // ファイル・変更・ターミナルの画面（一覧や会話が届いても描き直さない）
  // ブラウザの画面。#a=<鍵>&w= がタブの一覧、&w=<持ち主>&x=<タブ> がそのタブの映し
  const inWeb = () => route().has('w');
  // チャンネルのメンバーの画面。#a=<場所の鍵>&i=（エージェントの鍵なら、そのエージェントの画面）
  const inInfo = () => route().has('i');
  // チャンネルにエージェントを追加する画面。#a=<場所の鍵>&i=add
  const inAdd = () => route().get('i') === 'add';
  // アーカイブしたエージェントの画面。#a=<場所の鍵>&i=archived
  const inArchived = () => route().get('i') === 'archived';
  // チャンネルの作成（#v=channel）と編集（#a=<場所の鍵>&i=edit）の画面。&at= があれば、作業フォルダを選ぶ一覧
  // エージェントの追加フォルダを選ぶ画面。#a=<エージェントの鍵>&i=folders
  const inAddFolder = () => route().get('i') === 'folders';
  const inRoomForm = () => route().get('v') === 'channel' || route().get('i') === 'edit';
  // アーカイブしたチャンネルの画面。#v=archived
  const inRoomArchive = () => route().get('v') === 'archived';
  // 作業フォルダの検索。#a=<場所の鍵>&find=
  const inFind = () => route().has('find');
  // ウォークスルー。#a=<エージェントの鍵>&i=walk
  const inWalk = () => route().get('i') === 'walk';
  // チャンネルの概要・エージェントのメモ（&i=memo）と、コンテキストの内訳（&i=context）
  const inMemo = () => ['memo', 'context'].includes(route().get('i'));
  const inTools = () => inInfo() && route().get('i') === 'tools' && Boolean(opened()) && !isPosts(opened());
  const inAgentInfo = () => inInfo() && !inTools() && !inAddFolder() && !inMemo() && !inWalk() && Boolean(opened()) && !isPosts(opened());
  // エージェント定義の一覧と編集の画面（&of=agent なら、チャンネルのエージェントの編集）
  const inDefs = () => ['defs', 'def'].includes(route().get('v'));
  // 自分の画面（ステータス・名前とアイコン・スタンプ）。#v=me
  const inMe = () => route().get('v') === 'me';
  // 残高の画面（接続ごとの利用枠）。#v=usage
  const inUsage = () => route().get('v') === 'usage';
  const inSettings = () => route().get('v') === 'settings';
  const inPanel = () => inMe() || inUsage() || inSettings() || inImport() || inFind() || inFiles() || inScm() || inTerm() || inWeb() || inInfo() || inDefs() || inRoomForm() || inRoomArchive();
  // 上から読む画面（一覧）か。会話と違い、一番下に付けず、戻ったら前に見ていた所を出す
  const readsDown = () => !opened() || isView(opened());
  // 画面の中の移動は pushState で行い、履歴に何番目かを持たせる（書きかけを聞いて「やめる」を選んだとき、
  // ブラウザの戻る・進むを、履歴を崩さずに打ち消すため）
  let place = history.state && Number.isInteger(history.state.i) ? history.state.i : 0;
  if (!history.state || !Number.isInteger(history.state.i)) history.replaceState({ i: place, trail: [] }, '');
  // 開いて来た道（戻るボタンで戻る先。会話・場所を移るごとに、前にいた所の URL を足す。同じ会話の中の画面の行き来では変えない）
  // 開いている画像か動画（viewerFrame）と、今の履歴がそのために増やした物か
  let viewer = null;
  let onViewer = Boolean(history.state.viewer);
  const trailNow = () => (history.state && Array.isArray(history.state.trail) ? history.state.trail : []);
  // stay: 履歴を増やさずに、今の URL を替える。way: 画面の動き（'forward' は開く、'back' は戻る、空なら動かさない）
  const go = (params, trail = null, stay = false, way = 'forward') => {
    const hash = new URLSearchParams(params).toString();
    // 続けて押した 2 回目で、同じ画面を 2 つ重ねない
    if (landSlide() && hash === location.hash.slice(1)) return;
    // 後ろの画面へ移るなら、画像や動画を閉じるだけでよい
    if (viewer && hash === route().toString()) { viewer.leave(); return; }
    if (!leaving(hash)) return;
    slide(stay ? '' : way, () => move(hash, params, trail, stay));
  };
  const move = (hash, params, trail, stay) => {
    const from = route();
    const moved = (params.a || null) !== from.get('a');
    const next = trail || (moved ? [...trailNow(), from.has('a') ? `a=${encodeURIComponent(from.get('a'))}` : from.toString()].slice(-20) : trailNow());
    scrolls.set(location.hash.slice(1), window.scrollY);
    // 画像を開いたまま移るときは、画像のために増やした履歴を移る先に替える
    const over = stay || onViewer;
    if (viewer) viewer.remove();
    onViewer = false;
    if (!over) place += 1;
    history[over ? 'replaceState' : 'pushState']({ i: place, trail: next }, '', hash ? `#${hash}` : location.pathname);
    routed();
  };
  // ---- 読み込み中 ----
  // 中身が届くのを待っている間の表示（形は app.css の .loading。Mac の status_ui::loading と同じ）。LOADING_MS より短い待ちでは出さず、
  // 同じ画面を描き直しても数え直さない。Mac とつながっていない間は上の帯が様子を伝えるので出さず、つながったら数え直す
  const LOADING_MS = 1000;
  let loader = null;
  function showLoading(view, label = M.loading) {
    const at = location.hash;
    if (!loader || loader.at !== at || loader.label !== label) {
      stopLoading();
      loader = { at, label, node: el('div', 'loading'), timer: null };
      loader.node.setAttribute('role', 'status');
    }
    view.append(loader.node);
    countLoading();
  }
  function countLoading() {
    if (!loader) return;
    if ($('connection').textContent) {
      clearTimeout(loader.timer);
      loader.timer = null;
      loader.node.replaceChildren();
    } else if (loader.timer === null) loader.timer = setTimeout(fillLoading, LOADING_MS, loader);
  }
  function fillLoading({ node, label }) {
    const head = el('div', 'loading-head');
    head.append(el('span', 'spinner'), el('span', '', label));
    node.replaceChildren(head, ...[0, 1, 2].map(() => el('div', 'loading-bar')));
  }
  function stopLoading() {
    if (!loader) return;
    clearTimeout(loader.timer);
    loader.node.remove();
    loader = null;
  }
  // ---- 画面の動き ----
  // 開くと右から重なり、戻ると右へ抜ける（形と時間は app.css の「動き」）。前の画面の絵を残せるブラウザ（iOS 18 から）では
  // View Transitions で両方を動かし、無ければ新しい画面をふわっと出す。下のタブの切り替え・ブラウザの戻ると進む（iPhone は、端から
  // なぞる間に自分で画面を動かすので、重ねない）・「視差効果を減らす」では動かさない
  const still = window.matchMedia('(prefers-reduced-motion: reduce)');
  const motion = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  const timing = () => ({ duration: parseFloat(motion('--dur-slow')), easing: motion('--ease-out') });
  // 開く物が届くのを、動かし始める前に待つ長さ（届かなければ、空のまま動かす）
  const SLIDE_WAIT_MS = 120;
  // まだ替えていない画面の替え方（前の画面の絵を撮り終わるまでの間だけある）と、開いた物が出たら呼ぶ口
  let sliding = null;
  let onFilled = null;
  // 待っている替え方があれば、すぐに替える。替えたか
  function landSlide() {
    if (!sliding) return false;
    const change = sliding;
    sliding = null;
    change();
    return true;
  }
  const filled = () => (opened() && !inPanel() ? Boolean(conversation) || missing : [...$('view').childNodes].some((node) => !loader || node !== loader.node));
  function slide(way, change) {
    if (!way || still.matches || document.visibilityState !== 'visible') return change();
    if (!document.startViewTransition) {
      change();
      // 横へ動かすと、ページが横へ伸びて、画面に留めた入力欄とタブがずれるので、薄い所から出すだけにする
      const fade = () => $('view').animate([{ opacity: 0 }, { opacity: 1 }], timing());
      onFilled = null;
      if (filled()) fade();
      else onFilled = fade;
      return undefined;
    }
    const page = document.documentElement;
    sliding = change;
    page.dataset.slide = way;
    const moving = document.startViewTransition(() => {
      landSlide();
      if (filled()) return undefined;
      return new Promise((resolve) => { onFilled = resolve; setTimeout(resolve, SLIDE_WAIT_MS); });
    });
    page.sliding = moving;
    const done = () => { if (page.sliding === moving) delete page.dataset.slide; };
    moving.ready.catch(() => {});
    return moving.finished.then(done, done);
  }

  // 上から読む画面の、前に見ていた所（URL ごと）と、これから戻す所（中身が届いて描いたら戻す）
  const scrolls = new Map();
  let comeBack = null;
  const parentOf = (path) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
  const join = (dir, name) => (dir ? `${dir}/${name}` : name);

  const IDLE_MS = 60000;
  let touchedAt = performance.now();
  for (const name of ['pointerdown', 'click', 'keydown', 'input']) document.addEventListener(name, () => { touchedAt = performance.now(); }, { passive: true, capture: true });

  // 頼みを送り、返事を待つ。失敗は理由の id を持つ Error で返す。limit: 待つ上限（ミリ秒。無ければ、つながっている間は待つ）
  // idle: 人がしばらく触っていない（画面がひとりでに送る頼みは、Mac が使わない時間を数え直さない）
  function call(kind, args, limit = 0) {
    if (!socket || socket.readyState !== WebSocket.OPEN) return Promise.reject(new Error('offline'));
    const id = nextCall++;
    return new Promise((resolve, reject) => {
      calls.set(id, { resolve, reject });
      if (limit) setTimeout(() => { if (calls.delete(id)) reject(new Error('timeout')); }, limit);
      socket.send(JSON.stringify({ type: 'call', id, kind, agent: opened(), idle: performance.now() - touchedAt > IDLE_MS, ...args }));
    });
  }
  function settle(message) {
    const pending = calls.get(message.id);
    if (!pending) return;
    calls.delete(message.id);
    if (message.ok) return pending.resolve(message.value);
    // git の失敗などは、Mac の画面と同じ文（detail）を添えて返ってくる
    const error = new Error(message.error);
    error.detail = message.detail;
    pending.reject(error);
  }
  const failure = (error) => error.detail || M[`error_${error.message}`] || M.error_failed;

  // ---- 一覧（チャンネル・エージェント） ----
  // 顔と名前の絵。届いた絵で描き、まだなら名前の頭の字を出す（届いたら dress が入れる）
  function face(key, name, className = 'face') {
    const node = el('span', `${className}${key === 'user' ? ' person' : ''}`, (name || '').replace(/^@/, '').slice(0, 1));
    node.dataset.face = key || '';
    node.setAttribute('aria-hidden', 'true');
    paint(node, faceOf(key));
    return node;
  }
  const faceOf = (key) => (key === 'user' ? userIcon : faces.members[key]) || '';
  // 絵は背景でなく要素で入れる（CSP で、スタイルを文字列で足せないため）
  function paint(node, url) {
    const image = node.querySelector('img');
    if ((image ? image.src : '') === url) return;
    if (image) image.remove();
    if (!url) return;
    const fresh = el('img');
    fresh.alt = '';
    fresh.src = url;
    node.append(fresh);
  }
  const stampOf = (name) => faces.stamps.find((stamp) => stamp.name === name);
  // 今は無いスタンプは、投稿に残る名前のまま出す
  const stampLabel = (name) => (stampOf(name) || {}).label || name;
  function stampMark(name) {
    const node = el('span', 'stamp', [...stampLabel(name)][0] || '');
    node.dataset.stamp = name;
    node.setAttribute('aria-hidden', 'true');
    paint(node, (stampOf(name) || {}).image || '');
    return node;
  }
  function dress(root) {
    for (const node of root.querySelectorAll('[data-face]')) paint(node, faceOf(node.dataset.face));
    for (const node of root.querySelectorAll('[data-stamp]')) paint(node, (stampOf(node.dataset.stamp) || {}).image || '');
  }

  // 一覧の 1 行。lead: 頭の絵、sub: 下の小さい字、strong: 未読（太字）、count: 数の印（tone: warn なら待っている色）、tag: 右の札
  function listRow({ lead, name, sub, strong, count, tone, tag, to, className = '' }) {
    const node = el('a', `row ${className}${strong ? ' strong' : ''}`);
    node.href = `#${new URLSearchParams(to)}`;
    node.addEventListener('click', (event) => { event.preventDefault(); go(to); });
    const text = el('span', 'row-text');
    text.append(el('span', 'row-name', name));
    if (sub) text.append(el('span', 'row-sub', sub));
    node.append(lead, text);
    if (tag) node.append(tag);
    if (count) node.append(el('span', `count ${tone || ''}`, String(count > 99 ? '99+' : count)));
    else if (strong) {
      const dot = el('span', 'sr-only', M.unread);
      node.append(dot);
    }
    return node;
  }
  function channelRow(channel) {
    return listRow({ lead: icon('hash'), name: channel.name, strong: channel.unread, count: channel.mentions, tag: channelFaces(channel), to: { a: channel.key }, className: 'channel-row' });
  }
  // チャンネルの行の右の、エージェントの小さな顔。返事待ち（点を付ける）、作業中、バックグラウンドのコマンドの終了待ち（ターミナルのマークを付ける）の順
  const CHANNEL_FACES = 3;
  function channelFaces(channel) {
    const waiting = channel.agents.filter((agent) => agent.waiting);
    const busy = channel.agents.filter((agent) => agent.busy && !agent.waiting);
    const background = channel.agents.filter((agent) => agent.background && !agent.busy && !agent.waiting);
    const lively = [...waiting, ...busy, ...background];
    if (!lively.length) return null;
    const node = el('span', 'channel-faces');
    node.append(...lively.slice(0, CHANNEL_FACES).map((agent) => {
      const inBackground = background.includes(agent);
      const wrap = el('span', `lively${agent.waiting ? ' awaits' : inBackground ? ' background' : ''}`);
      wrap.append(face(agent.key, agent.name, 'face tiny'));
      if (inBackground) {
        const mark = el('span', 'lively-mark');
        mark.append(icon('terminal'));
        wrap.append(mark);
      }
      return wrap;
    }));
    if (lively.length > CHANNEL_FACES) node.append(el('span', 'lively-more', `+${lively.length - CHANNEL_FACES}`));
    const said = [[M.waiting, waiting], [M.busy, busy], [M.background, background]].filter(([, agents]) => agents.length);
    node.append(el('span', 'sr-only', said.map(([state, agents]) => `${state}: ${agents.map((agent) => agent.name).join(', ')}`).join(' ')));
    return node;
  }
  // nested: チャンネルの見出しの下に並べる（チャンネルの名前を繰り返さない）。gathered: 待っている物の見出しの下に並べる（札を繰り返さない）
  function agentRow({ agent, channel }, { nested = false, gathered = false } = {}) {
    const tag = gathered ? null : agent.waiting ? el('span', 'badge warn', M.waiting) : agent.busy ? el('span', 'badge busy', M.busy) : agent.background ? backgroundBadge() : agent.unread ? el('span', 'badge new', M.unread) : null;
    const sub = [nested ? '' : channel.name ? `#${channel.name}` : M.other_channel, agent.title].filter(Boolean).join(' · ');
    return listRow({ lead: face(agent.key, agent.name, 'face small'), name: agent.name, sub, strong: agent.unread || agent.waiting, tag, to: { a: agent.key }, className: 'agent-row' });
  }
  function backgroundBadge() {
    const node = el('span', 'badge background');
    node.append(icon('terminal'), el('span', '', M.background));
    return node;
  }
  const agentsOf = () => list.channels.flatMap((channel) => channel.agents.map((agent) => ({ agent, channel })));
  const channelsOf = () => list.channels.filter((channel) => channel.key);
  // チャンネルのエージェント（チャンネルマスターが先。ほかは Mac の並び）
  const membersOf = (channel) => [...channel.agents].sort((a, b) => (b.key === channel.master) - (a.key === channel.master));

  // 畳んだ見出し（この端末に覚える）
  const FOLDED_KEY = 'tanacode-ex-folded';
  const foldedNow = () => { try { return JSON.parse(localStorage.getItem(FOLDED_KEY)) || []; } catch { return []; } };
  function section(view, id, lead, title, rows) {
    // 開け閉めは組み名だけを替え、行の高さは app.css の .fold が動かす（描き直すと動きが途切れる）
    const show = (folded) => {
      head.classList.toggle('folded', folded);
      head.setAttribute('aria-expanded', String(!folded));
    };
    const head = button('section-head', undefined, () => {
      const folded = !head.classList.contains('folded');
      const next = foldedNow().filter((other) => other !== id);
      try { localStorage.setItem(FOLDED_KEY, JSON.stringify(folded ? [...next, id] : next)); } catch { /* 使えない */ }
      show(folded);
    });
    show(foldedNow().includes(id));
    const mark = el('span', 'section-mark');
    mark.append(icon('chevron'));
    head.append(icon(lead), el('span', 'section-name', title), mark);
    view.append(head);
    // 畳んでいても、未読のある行は残す（Slack と同じ）
    const box = el('div', 'rows');
    box.append(...rows.map(({ node }) => {
      if (node.classList.contains('strong')) return node;
      const fold = el('div', 'fold');
      fold.append(el('div'));
      fold.firstChild.append(node);
      return fold;
    }));
    view.append(box);
  }

  // 絞り込みの語（画面を移ると消す）
  let wanted = '';
  function finder(view) {
    const wrap = el('label', 'finder');
    const input = el('input', 'finder-input');
    input.type = 'search';
    input.placeholder = M.find;
    input.setAttribute('aria-label', M.find);
    input.value = wanted;
    input.addEventListener('input', () => { wanted = input.value; if (!converting) render(); });
    wrap.append(icon('search'), input);
    view.append(wrap);
  }
  const found = (text) => text.toLowerCase().includes(wanted.trim().toLowerCase());

  function setTitle(text, sub = '', to = null) {
    const node = $('bar-title');
    const sig = JSON.stringify([text, sub, to]);
    if (node.dataset.sig === sig) return;
    node.dataset.sig = sig;
    if (!sub && !to) return node.replaceChildren(el('span', 'title-main', text));
    const head = to ? button('title-button', undefined, () => go(to)) : el('div', 'title-lines');
    head.append(el('span', 'title-main', text));
    if (sub) head.append(el('span', 'title-sub', sub));
    node.replaceChildren(head);
  }

  // 「チャンネル」の画面の見出し。読み直しで消えないよう、ページに最初からある画像を使い回す。読み込めなければ文字にする
  let logo = $('title-logo');
  function setLogo() {
    const node = $('bar-title');
    if (node.dataset.sig !== 'logo') node.replaceChildren(logo);
    node.dataset.sig = 'logo';
  }
  function logoFailed() {
    // 失敗していたと分かった後に、その知らせも届くことがある
    if (logo.localName !== 'img') return;
    const text = el('span', 'title-main', logo.alt);
    logo.replaceWith(text);
    logo = text;
  }
  logo.addEventListener('error', logoFailed);
  // このスクリプトが動く前に失敗していた
  if (logo.complete && !logo.naturalWidth) logoFailed();

  // ホームの上に横に並ぶ、集めた一覧への入口
  // waiting: 答えを待つ物がある（対応待ちの色）
  function quick(name, title, note, strong, to, waiting = false) {
    const node = el('a', `quick${strong ? ' strong' : ''}${waiting ? ' awaits' : ''}`);
    node.href = `#${new URLSearchParams(to)}`;
    node.addEventListener('click', (event) => { event.preventDefault(); go(to); });
    node.append(icon(name), el('span', 'quick-name', title), el('span', 'quick-note', note));
    return node;
  }
  function renderHome(view) {
    setLogo();
    if (!list) return showLoading(view);
    const { threads, awaits, later } = list.unread;
    const some = (count) => M.quick_count.replace('{n}', count);
    const fresh = threads.new || threads.mentions > 0;
    const cards = el('div', 'quicks');
    cards.append(
      quick('thread', M.threads, fresh ? M.quick_new : M.quick_none, fresh, { a: 'view:threads' }),
      quick('warning', M.inbox_kind_await, some(awaits), awaits > 0, { a: 'view:inbox' }, awaits > 0),
      quick('bookmark', M.saved_kind, some(later), false, { a: 'view:later' }),
    );
    view.append(cards);
    const left = draftPlaces().length;
    if (left) view.append(listRow({ lead: icon('edit'), name: M.drafts, count: left, tone: 'quiet', to: { v: 'drafts' }, className: 'channel-row quiet' }));
    const channels = channelsOf();
    section(view, 'channels', 'hash', M.channels, [...channels.map((channel) => ({ node: channelRow(channel) })), { node: listRow({ lead: icon('add'), name: M.new_channel, to: { v: 'channel' }, className: 'channel-row quiet' }) }]);
    if (!channels.length) view.append(el('p', 'lead empty', M.channels_empty));
    if (list.archived) view.append(listRow({ lead: icon('archive'), name: M.archived_channels, count: list.archived, tone: 'quiet', to: { v: 'archived' }, className: 'channel-row quiet' }));
  }
  // 書きかけのある場所（この端末で打った物。一覧に無い場所の物は出さない）
  function draftPlaces() {
    return [...composing].filter(([, text]) => text.trim()).map(([key, text]) => {
      const [kind, id] = key.split(':');
      const channel = isPosts(key) && list.channels.find((other) => other.id === id);
      const row = !isPosts(key) && agentsOf().find(({ agent }) => agent.key === key);
      if (!channel && !row) return null;
      return { key, text: text.trim().split('\n')[0], agent: row && row.agent, name: row ? row.agent.name : `#${channel.name}${kind === 'thread' ? ` › ${M.tab_thread}` : ''}`, thread: kind === 'thread' };
    }).filter(Boolean);
  }
  function renderDrafts(view) {
    setTitle(M.drafts);
    if (!list) return showLoading(view);
    const places = draftPlaces();
    view.append(el('p', 'lead defs-lead', places.length ? M.drafts_lead : M.drafts_empty));
    const box = el('div', 'rows');
    for (const place of places) {
      const wrap = el('div', 'draft-row');
      const lead = place.agent ? face(place.agent.key, place.agent.name, 'face small') : icon(place.thread ? 'thread' : 'hash');
      const remove = button('queue-remove', undefined, () => {
        if (!window.confirm(M.drafts_confirm)) return;
        composing.delete(place.key);
        render();
      });
      remove.append(icon('trash'));
      remove.title = M.drafts_discard;
      remove.setAttribute('aria-label', `${M.drafts_discard}: ${place.name}`);
      wrap.append(listRow({ lead, name: place.name, sub: place.text, to: { a: place.key }, className: 'agent-row' }), remove);
      box.append(wrap);
    }
    view.append(box);
  }
  // チャンネルごとの見出しに分けて並べる。返事を待っている相手だけは、どのチャンネルの物も一番上に集める
  function renderAgents(view) {
    setTitle(M.agents);
    if (!list) return showLoading(view);
    finder(view);
    const seeking = wanted.trim();
    if (!seeking) view.append(listRow({ lead: icon('user'), name: M.defs, to: { v: 'defs' }, tag: icon('chevron'), className: 'channel-row defs-row' }), listRow({ lead: icon('download'), name: M.import_title, to: { v: 'import' }, tag: icon('chevron'), className: 'channel-row defs-row' }));
    const fits = ({ agent, channel }) => found(`${agent.name} ${agent.title} ${channel.name}`);
    // 絞り込んでいる間は、畳んだ見出しの中の物も出す
    const group = (id, lead, title, rows) => {
      if (!rows.length) return 0;
      if (seeking) {
        const box = el('div', 'rows');
        box.append(...rows);
        view.append(el('h3', 'section-title', title), box);
      } else section(view, id, lead, title, rows.map((node) => ({ node })));
      return rows.length;
    };
    const waiting = agentsOf().filter((row) => row.agent.waiting && fits(row));
    let count = group('agents:waiting', 'question', M.card_waiting, waiting.map((row) => agentRow(row, { gathered: true })));
    for (const channel of list.channels) {
      const rows = membersOf(channel).map((agent) => ({ agent, channel })).filter((row) => !row.agent.waiting && fits(row));
      count += group(`agents:${channel.id}`, channel.key ? 'hash' : 'chat', channel.key ? `${seeking ? '# ' : ''}${channel.name}` : M.other_channel, rows.map((row) => agentRow(row, { nested: true })));
    }
    if (!count) view.append(el('p', 'lead empty', seeking ? M.find_none : M.empty));
  }

  // 検索のタブ。欄は上のバーに置く（中身を作り直しても、打っている欄とキーボードがそのまま残る）。語はチャンネルとエージェントの名前を
  // その場で絞り、投稿は、打つのが止まったら Mac に探してもらう（場所 `search:<語>` を開く）
  const SEARCH_WAIT_MS = 350;
  const SEARCH_MAX = 100;
  let searchBox = null;
  let searchTimer = 0;
  const isSearch = (key) => /^search[+:]/.test(key || '');
  // 絞り込み（チャンネルの ID・投稿した人の鍵・アーカイブも探すか）。鍵の形は remote_app.rs の SearchFor
  const narrow = { channel: '', author: '', archived: false };
  const searchKey = (word) => (narrow.channel || narrow.author || narrow.archived ? `search+${narrow.channel}+${narrow.author}+${narrow.archived ? 1 : ''}:${word}` : `search:${word}`);
  const searchText = (key) => (isSearch(key) ? key.slice(key.indexOf(':') + 1) : '');
  const searchWord = () => (searchBox ? searchBox.value : '').trim().replace(/\s+/g, ' ').slice(0, SEARCH_MAX);
  function lookUp() {
    clearTimeout(searchTimer);
    const word = searchWord();
    const to = word ? { a: searchKey(word) } : { v: 'search' };
    if (location.hash.slice(1) !== new URLSearchParams(to).toString()) go(to, trailNow(), true);
  }
  function searchTitle() {
    const node = $('bar-title');
    const word = searchText(opened());
    if (!searchBox) {
      searchBox = el('input', 'finder-input');
      searchBox.type = 'search';
      searchBox.enterKeyHint = 'search';
      searchBox.placeholder = M.search_hint;
      searchBox.setAttribute('aria-label', M.search_hint);
      searchBox.addEventListener('input', () => {
        clearTimeout(searchTimer);
        searchTimer = setTimeout(lookUp, SEARCH_WAIT_MS);
        if (!converting) render();
      });
      searchBox.addEventListener('keydown', (event) => { if (event.key === 'Enter' && !event.isComposing) { searchBox.blur(); lookUp(); } });
    }
    if (isSearch(opened())) {
      const [, channel = '', author = '', archived = ''] = opened().slice(0, opened().indexOf(':')).split('+');
      Object.assign(narrow, { channel, author, archived: archived === '1' });
    }
    if (node.dataset.sig === 'search' && node.contains(searchBox)) return;
    node.dataset.sig = 'search';
    searchBox.value = word;
    const wrap = el('label', 'finder');
    wrap.append(icon('search'), searchBox);
    node.replaceChildren(wrap);
  }
  // 語に合うチャンネルとエージェント（語が無ければ、チャンネルを全部）
  function searchNames() {
    const word = searchWord().toLowerCase();
    const has = (text) => text.toLowerCase().includes(word);
    const box = el('div', 'rows');
    if (!list) return box;
    box.append(...channelsOf().filter((channel) => has(channel.name)).map(channelRow));
    if (word) box.append(...agentsOf().filter(({ agent }) => has(`${agent.name} ${agent.title}`)).map((row) => agentRow(row)));
    return box;
  }
  function renderSearch(view) {
    searchTitle();
    if (list) view.append(searchNames(), el('h3', 'section-title', M.search_found), searchFilters());
  }
  // 投稿の絞り込み
  function searchFilters() {
    const box = el('div', 'search-filters');
    if (!list) return box;
    const set = (key) => (value) => { narrow[key] = value; lookUp(); render(); };
    const choice = (label, key, items) => {
      const node = picker(items, narrow[key], set(key));
      node.firstChild.setAttribute('aria-label', label);
      return node;
    };
    box.append(
      choice(M.channels, 'channel', [{ id: '', label: M.post_search_all_channels }, ...channelsOf().filter((channel) => channel.key).map((channel) => ({ id: channel.id, label: `#${channel.name}` }))]),
      choice(M.search_author, 'author', [{ id: '', label: M.post_search_anyone }, { id: 'user', label: `@${list.me.name}` }, ...agentsOf().filter(({ channel }) => channel.key).map(({ agent }) => ({ id: agent.key, label: `@${agent.name}` }))]),
    );
    const archivedToo = filters([[M.post_search_include_archived, narrow.archived, () => set('archived')(!narrow.archived)]]);
    box.append(archivedToo);
    return box;
  }

  // 下のタブ。チャンネルやスレッドを開いている間も出し、作業フォルダなどの画面では出さない（字を打っている間は app.css が隠す）
  const TABS = [['channels', {}], ['agents', { v: 'agents' }], ['inbox', { a: 'view:inbox' }], ['search', { v: 'search' }]];
  const TAB_NAMES = { channels: M.channels, agents: M.agents, inbox: M.inbox, search: M.search };
  const tabOf = (params) => {
    const key = params.get('a') || '';
    if (isSearch(key) || params.get('v') === 'search') return 'search';
    if (key === 'view:inbox') return 'inbox';
    return ['agents', 'defs', 'def'].includes(params.get('v')) || (key && !isPosts(key) && !isView(key)) ? 'agents' : 'channels';
  };
  // 開いて来た道の、はじめのタブ（道が無ければ、開いている物から決める）
  const tabNow = () => { const [first] = trailNow(); return tabOf(first === undefined ? route() : new URLSearchParams(first)); };
  // タブの一番上の画面か（戻るを出さない）
  const atRoot = () => route().get('v') !== 'drafts' && (!opened() || opened() === 'view:inbox' || isSearch(opened()));
  function drawTabs() {
    // 「…」の顔に、取り込み中と離席の印を付ける
    $('more').dataset.status = list ? list.me.status || '' : '';
    const now = atRoot() ? tabOf(route()) : tabNow();
    const shown = !inPanel();
    $('tabs').hidden = !shown;
    document.body.classList.toggle('tabbed', shown);
    document.body.classList.toggle('root', shown && atRoot());
    for (const [id] of TABS) {
      const node = $(`tab-${id}`);
      if (id === now) node.setAttribute('aria-current', 'page');
      else node.removeAttribute('aria-current');
      if (!list) continue;
      const agents = agentsOf().filter(({ agent }) => agent.waiting || agent.unread).length;
      const { awaits, mentions, threads } = list.unread;
      const mark = { channels: channelsOf().some((channel) => channel.unread) || threads.new, agents, inbox: awaits + mentions, search: 0 }[id];
      const badge = node.querySelector('.tab-mark');
      badge.hidden = !mark;
      // チャンネルは点だけ、ほかは数
      badge.textContent = typeof mark === 'number' && mark ? String(Math.min(mark, 99)) : '';
      badge.classList.toggle('some', mark === true);
      badge.classList.toggle('warn', id === 'inbox' && awaits > 0);
      const label = TAB_NAMES[id];
      node.setAttribute('aria-label', mark ? `${label}（${mark === true ? M.unread : mark}）` : label);
    }
  }

  // チャンネルのメンバー（上の題を押すと開く。押すとそのエージェントとの会話へ）と、チャンネルの作業フォルダの画面への入口
  function renderInfo(view) {
    const key = opened().split(':')[1];
    const channel = list && list.channels.find((other) => other.id === key);
    setTitle(channel ? `# ${channel.name}` : '');
    if (!channel) return list ? undefined : showLoading(view);
    const people = [listRow({ lead: face('user', list.me.name, 'face small'), name: list.me.name, sub: M.you, to: { a: channel.key }, className: 'agent-row' })];
    const master = channel.agents.find((agent) => agent.key === channel.master);
    const agents = membersOf(channel);
    view.append(el('h3', 'section-title', `${M.members_others} ${agents.length + 1}`));
    const box = el('div', 'rows');
    box.append(listRow({ lead: iconFace('user_add'), name: M.invite, to: { a: opened(), i: 'add' }, tag: icon('chevron'), className: 'agent-row' }));
    box.append(...agents.map((agent) => {
      const row = agentRow({ agent, channel });
      if (agent === master) row.querySelector('.row-sub').textContent = [M.member_master, agent.title].filter(Boolean).join(' · ');
      return row;
    }), ...people);
    if (channel.archived) box.append(listRow({ lead: iconFace('archive'), name: M.archived_agents, count: channel.archived, tone: 'quiet', to: { a: opened(), i: 'archived' }, className: 'agent-row' }));
    view.append(box);
    const notes = el('div', 'rows');
    notes.append(listRow({ lead: iconFace('overview'), name: M.tab_overview, sub: M.memo_overview_note, to: { a: channel.key, i: 'memo' }, tag: icon('chevron'), className: 'agent-row' }));
    view.append(el('h3', 'section-title', M.memo_section), notes);
    workRows(view, channel.key);
    roomRows(view, channel);
  }
  // チャンネルの設定。roomNote: 直前の操作の結果 { key, reason }
  let roomNote = null;
  async function roomAct(channel, kind, args, done = render) {
    roomNote = null;
    let reason = '';
    try {
      const value = await call(`channel_${kind}`, { channel: channel.id, ...args });
      if (value.state !== 'done') reason = value.reason || M.error_not_found;
    } catch (error) {
      reason = failure(error);
    }
    if (reason) roomNote = { key: channel.id, reason };
    if (reason) render();
    else done();
  }
  function roomRows(view, channel) {
    view.append(el('h3', 'section-title', M.room_settings));
    const box = el('div', 'rows');
    box.append(listRow({ lead: iconFace('edit'), name: M.channel_edit, to: { a: opened(), i: 'edit' }, tag: icon('chevron'), className: 'agent-row' }));
    const hears = el('label', 'row agent-row switch-row');
    const text = el('span', 'row-text');
    text.append(el('span', 'row-name', M.master_hears_all_toggle), el('span', 'row-sub', M.master_hears_all_hint));
    const input = el('input', 'switch');
    input.type = 'checkbox';
    input.setAttribute('role', 'switch');
    input.checked = channel.hears_all;
    input.addEventListener('change', () => { channel.hears_all = input.checked; roomAct(channel, 'hears_all', { on: input.checked }); });
    hears.append(iconFace('crown'), text, input);
    const busy = channel.agents.some((agent) => agent.busy);
    box.append(hears, actRow({
      name: 'archive', label: M.archive, sub: busy ? M.archive_busy : M.room_archive_note, disabled: busy,
      onClick: () => { if (window.confirm(M.room_archive_confirm.replace('{name}', channel.name))) roomAct(channel, 'archive', {}, () => go({}, [], false, 'back')); },
    }));
    view.append(box);
    if (roomNote && roomNote.key === channel.id) view.append(el('p', 'field-error add-note', roomNote.reason));
  }
  // 作業フォルダの画面への入口
  function workRows(view, key, title = M.workspace) {
    view.append(el('h3', 'section-title', title));
    const tools = el('div', 'rows');
    for (const [name, label, param] of [['terminal', M.terminal, 't'], ['folder', M.files, 'd'], ['branch', M.changes, 'g'], ['globe', M.browser, 'w']]) {
      tools.append(listRow({ lead: icon(name), name: label, to: { a: key, [param]: '' }, className: 'channel-row quiet' }));
    }
    view.append(tools);
    // 2 つ目以降の作業フォルダは、ファイルと変更だけを出す（ターミナルの場所は、ターミナルの一覧で選ぶ）
    for (const { name, path } of moreFolders(key)) {
      const rows = el('div', 'rows');
      rows.append(
        listRow({ lead: icon('folder'), name: M.files, to: { a: key, d: path }, className: 'channel-row quiet' }),
        listRow({ lead: icon('branch'), name: M.changes, to: { a: key, g: '', r: path }, className: 'channel-row quiet' }),
      );
      view.append(el('h3', 'section-title', `${title}: ${name}`), rows);
    }
  }
  // 顔の代わりのアイコン
  function iconFace(name) {
    const node = el('span', 'face small add-face');
    node.append(icon(name));
    return node;
  }
  // 押すと何かをする行（ほかの画面へ移る行は listRow）
  function actRow({ name, label, sub, onClick, disabled = false, danger = false }) {
    const node = button(`row agent-row act-row${danger ? ' danger' : ''}`, undefined, onClick);
    const text = el('span', 'row-text');
    text.append(el('span', 'row-name', label));
    if (sub) text.append(el('span', 'row-sub', sub));
    node.append(iconFace(name), text);
    node.disabled = disabled;
    return node;
  }

  // ---- エージェントの画面（編集・マスターの交代・定義として保存・アーカイブ） ----
  // できるかどうかは Mac が決め、できない理由は文で届く（core/phone/agents.rs）。
  // agentInfo: { key, value: 届いた中身（まだなら null）, error, busy: 頼んでいる操作, note, failed }
  let agentInfo = null;
  async function enterAgentInfo() {
    const key = opened();
    if (!agentInfo || agentInfo.key !== key) agentInfo = { key, value: null, error: '', busy: '', note: '', failed: '' };
    const mine = agentInfo;
    render();
    try {
      const value = await call('agent_info', { agent: key });
      Object.assign(mine, value.state === 'ready' ? { value, error: '' } : { error: M.error_not_found });
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (agentInfo === mine) render();
  }
  async function agentAct(kind, done) {
    const mine = agentInfo;
    if (mine.busy) return;
    Object.assign(mine, { busy: kind, note: '', failed: '' });
    render();
    let ok = false;
    try {
      const value = await call(`agent_${kind}`, { agent: mine.key });
      ok = value.state === 'done';
      if (!ok) mine.failed = value.reason || M.error_not_found;
    } catch (error) {
      mine.failed = failure(error);
    }
    mine.busy = '';
    if (agentInfo !== mine) return;
    if (ok) done(mine);
    else render();
  }
  function renderAgentInfo(view) {
    const key = opened();
    const row = list && agentsOf().find(({ agent }) => agent.key === key);
    if (!row) {
      setTitle('');
      return list ? undefined : showLoading(view);
    }
    const { agent, channel } = row;
    setTitle(agent.name, channel.name ? `#${channel.name}` : '');
    const info = agentInfo && agentInfo.value;
    const top = el('div', 'agent-top');
    const about = el('div', 'agent-about');
    about.append(el('h2', '', `@${agent.name}`));
    if (info) about.append(el('p', 'row-sub', [info.master ? M.member_master : '', info.uses].filter(Boolean).join(' · ')));
    top.append(face(key, agent.name, 'face large'), about);
    view.append(top);
    if (agentInfo && agentInfo.error) return view.append(el('p', 'lead', agentInfo.error));
    if (!info) return showLoading(view);
    if (agentInfo.note) {
      const note = el('p', 'field-note add-note', agentInfo.note);
      note.setAttribute('role', 'status');
      view.append(note);
    }
    if (agentInfo.failed) view.append(el('p', 'field-error add-note', agentInfo.failed));
    const busy = Boolean(agentInfo.busy);
    const box = el('div', 'rows');
    const stay = (note) => (mine) => { mine.note = note; enterAgentInfo(); };
    box.append(listRow({ lead: iconFace('edit'), name: M.agent_edit, to: { v: 'def', id: key, of: 'agent' }, tag: icon('chevron'), className: 'agent-row' }));
    if (info.swap !== null) {
      box.append(actRow({
        name: 'crown', label: M.master_swap, sub: info.swap, disabled: busy || Boolean(info.swap),
        onClick: () => { if (window.confirm(M.agent_master_confirm.replace('{name}', agent.name).replace('{channel}', channel.name))) agentAct('master', stay(M.agent_master_done)); },
      }));
    }
    box.append(
      actRow({
        name: 'copy', label: M.save_as_template, disabled: busy,
        onClick: () => { if (!info.overwrites || window.confirm(M.agent_overwrite_confirm.replace('{name}', info.definition))) agentAct('definition', stay(M.agent_definition_saved.replace('{name}', info.definition))); },
      }),
      actRow({
        name: 'archive', label: M.archive, sub: info.archive || M.agent_archive_note, disabled: busy || Boolean(info.archive),
        // 閉じた会話には戻らない（開いて来た道も捨てる）
        onClick: () => { if (window.confirm(M.agent_archive_confirm.replace('{name}', agent.name))) agentAct('archive', () => go(channel.key ? { a: channel.key, i: '' } : { v: 'agents' }, [], false, 'back')); },
      }),
    );
    view.append(box);
    talkRows(view, key, info.talk);
    workRows(view, key, M.agent_workspace);
    return undefined;
  }

  // エージェントの画面の、会話の操作（圧縮・オンライン・書き出し）と、タスク・追加フォルダ
  function talkRows(view, key, info) {
    const again = (value) => { if (value) enterAgentInfo(); };
    view.append(el('h3', 'section-title', M.talk_title));
    const box = el('div', 'rows');
    box.append(actRow({
      name: 'reload', label: M.talk_compact, sub: [info.context, info.compact].filter(Boolean).join(' '), disabled: info.compact === null || Boolean(info.compact),
      onClick: async () => { if (window.confirm(M.talk_compact_confirm) && await talk(key, 'compact')) go({ a: key }, null, false, 'back'); },
    }));
    if (info.online) {
      const row = el('label', 'row agent-row switch-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', M.talk_online), el('span', 'row-sub', info.online.note || M.talk_online_note));
      const input = el('input', 'switch');
      input.type = 'checkbox';
      input.setAttribute('role', 'switch');
      input.checked = info.online.on;
      input.disabled = Boolean(info.online.note);
      input.addEventListener('change', async () => {
        input.disabled = true;
        await talk(key, 'online', { on: input.checked });
        // 起動し終えるまで少しかかるので、様子を読み直す
        enterAgentInfo();
        setTimeout(() => { if (inAgentInfo() && opened() === key) enterAgentInfo(); }, 4000);
      });
      row.append(iconFace('chat'), text, input);
      box.append(row);
    }
    box.append(actRow({ name: 'download', label: M.export_title, sub: M.talk_export_note, disabled: !info.exports, onClick: () => exportSheet(key) }));
    box.append(listRow({ lead: iconFace('mcp'), name: M.tools_title, sub: M.tools_note, to: { a: key, i: 'tools' }, tag: icon('chevron'), className: 'agent-row' }));
    view.append(box);
    const notes = el('div', 'rows');
    notes.append(
      listRow({ lead: iconFace('memo'), name: M.tab_memo, sub: M.memo_agent_note, to: { a: key, i: 'memo' }, tag: icon('chevron'), className: 'agent-row' }),
      listRow({ lead: iconFace('context'), name: M.tab_context, sub: info.context, to: { a: key, i: 'context' }, tag: icon('chevron'), className: 'agent-row' }),
    );
    if (info.walk) notes.append(listRow({ lead: iconFace('play'), name: M.walk_title, sub: info.walk.title || info.walk.place, to: { a: key, i: 'walk' }, tag: icon('chevron'), className: 'agent-row' }));
    view.append(el('h3', 'section-title', M.memo_section), notes);
    if (info.tasks.length) {
      view.append(el('h3', 'section-title', M.task_tray_title));
      const tasks = el('div', 'rows tasks');
      tasks.append(...info.tasks.map((task) => taskRow(key, task)));
      view.append(tasks);
    }
    view.append(el('h3', 'section-title', M.added_folders), el('p', 'field-note add-note', M.added_folders_help));
    const folders = el('div', 'rows');
    for (const folder of info.folders) {
      const row = el('div', 'row agent-row add-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', nameOf(folder)), el('span', 'row-sub', folder));
      const remove = iconButton('tool-button', 'close', M.added_folder_remove, async () => { if (window.confirm(M.talk_folder_confirm.replace('{name}', nameOf(folder)))) again(await talk(key, 'remove_folder', { folder })); });
      remove.setAttribute('aria-label', `${M.added_folder_remove}: ${nameOf(folder)}`);
      row.append(iconFace('folder'), text, remove);
      folders.append(row);
    }
    folders.append(actRow({ name: 'add', label: M.talk_folder_add, onClick: () => go({ a: key, i: 'folders', at: '' }) }));
    view.append(folders);
  }
  // 追加フォルダを選ぶ画面（#a=<エージェントの鍵>&i=folders&at=<見ているフォルダ>）。一覧は、チャンネルの作業フォルダを選ぶ物と同じ
  function enterAddFolder() {
    const agent = opened();
    const key = `folders:${agent}`;
    if (!room || room.key !== key) {
      room = {
        key, form: null, draft: null, base: '', error: '', refused: null, saving: false, picking: null,
        pick: async (folder) => { if (await talk(agent, 'add_folder', { folder })) go({ a: agent, i: '' }, trailNow(), false, 'back'); },
      };
    }
    return enterFolders(route().get('at'));
  }

  // ---- チャンネルの作成と編集の画面 ----
  // 検証は Mac が行う（core/phone/channels.rs）。作業フォルダは、Mac のフォルダの一覧から選ぶ（remote_folders.rs）。
  // room: { key: 編集するチャンネルの ID（作成なら空）, form: 届いた中身, draft: { name, folder, folders: 2 つ目以降, master, members }, base, error, refused, saving, picking: 見ているフォルダの一覧, more: 選んでいるのが 2 つ目以降か }
  let room = null;
  const roomId = () => (opened() ? opened().split(':')[1] : '');
  const roomUnsaved = () => Boolean(room && room.draft && JSON.stringify(room.draft) !== room.base);
  function enterRoom() {
    const key = roomId();
    if (!room || room.key !== key) room = { key, form: null, draft: null, base: '', error: '', refused: null, saving: false, picking: null };
    if (route().has('at')) return enterFolders(route().get('at'));
    room.picking = null;
    if (!room.form) return loadRoom();
    return render();
  }
  async function loadRoom() {
    const mine = room;
    render();
    try {
      const form = await call('channel_open', { channel: mine.key || null });
      if (room !== mine || mine.form) return;
      if (form.state === 'gone') mine.error = M.error_not_found;
      else {
        const draft = { name: form.name, folder: form.folder, folders: form.folders || [], ...(mine.key ? {} : { master: form.master, members: {} }) };
        Object.assign(mine, { form, draft, base: JSON.stringify(draft), error: '' });
      }
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (room === mine) render();
  }
  // 編集なら編集の画面、作成なら作成の画面の URL
  const roomRoute = (more = {}) => (room.pick ? { a: opened(), i: 'folders', at: '', ...more } : room.key ? { a: opened(), i: 'edit', ...more } : { v: 'channel', ...more });
  async function saveRoom() {
    const mine = room;
    Object.assign(mine, { saving: true, refused: null });
    render();
    const { name, folder, folders, master, members } = mine.draft;
    let value;
    try {
      value = mine.key
        ? await call('channel_save', { channel: mine.key, name, folder, folders })
        : await call('channel_create', { name, folder, folders, master, members: Object.entries(members).map(([definition, count]) => ({ definition, count })) });
    } catch (error) {
      // 切れたときは、Mac が作り終えていることがある（もう一度押すと、同じ名前なので断られる）
      value = { state: 'refused', field: '', reason: error.message === 'offline' && !mine.key ? M.room_unsure : failure(error) };
    }
    if (room !== mine) return undefined;
    mine.saving = false;
    if (value.state !== 'done') {
      mine.refused = value.state === 'refused' ? value : { field: '', reason: M.error_not_found };
      render();
      const spot = $('view').querySelector('.field-error');
      if (spot) spot.scrollIntoView({ block: 'center' });
      return undefined;
    }
    mine.base = JSON.stringify(mine.draft);
    if (mine.key) return go({ a: opened(), i: '' }, trailNow(), false, 'back');
    if (value.note) window.alert(value.note);
    return go({ a: value.key }, [], false);
  }
  function setRoom(name, value) {
    room.draft[name] = value;
    if (room.refused && (room.refused.field === name || !room.refused.field)) {
      room.refused = null;
      render();
    } else drawRoomSave();
  }
  function drawRoomSave() {
    const node = $('view').querySelector('.room-save');
    const { name, folder, master } = room.draft;
    if (node) node.disabled = room.saving || !name.trim() || (room.key ? !roomUnsaved() : !folder || !master);
  }
  function renderRoom(view) {
    if (!room) return;
    if (route().has('at')) return renderFolders(view);
    setTitle(room.key ? M.channel_edit : M.channel_create_title);
    if (room.error) return view.append(el('p', 'lead', room.error));
    if (!room.draft) return showLoading(view);
    const { draft, form, refused } = room;
    const box = el('div', 'def-form');
    view.append(box);
    const why = (name) => { if (refused && refused.field === name) box.append(el('p', 'field-error', refused.reason)); };

    const name = el('input', 'room-name');
    Object.assign(name, { type: 'text', value: draft.name, autocapitalize: 'off', autocomplete: 'off', spellcheck: false });
    name.setAttribute('autocorrect', 'off');
    name.addEventListener('input', () => setRoom('name', name.value));
    const named = el('span', 'name-box');
    named.append(el('span', 'name-at', '#'), name);
    const label = el('label', 'field');
    label.append(el('span', 'field-name', M.channel_create_name), named);
    box.append(label);
    why('name');

    const folder = el('div', 'field');
    const row = el('div', 'folder-row');
    row.append(el('span', `folder-path${draft.folder ? '' : ' none'}`, draft.folder || M.agent_workspace_none), iconButton('tool-button', 'folder', M.room_pick_folder, () => { room.more = false; go(roomRoute({ at: draft.folder || '' }), trailNow()); }));
    folder.append(el('span', 'field-name', M.room_folder), row);
    draft.folders.forEach((path, at) => {
      const more = el('div', 'folder-row');
      const drop = iconButton('tool-button', 'close', M.added_folder_remove, () => { setRoom('folders', draft.folders.filter((_, other) => other !== at)); room.refused = null; render(); });
      drop.setAttribute('aria-label', `${M.added_folder_remove}: ${path}`);
      more.append(el('span', 'folder-path', path), drop);
      folder.append(more);
    });
    if (draft.folder) folder.append(iconButton('secondary', 'add', M.channel_folders_add, () => { room.more = true; go(roomRoute({ at: parentOf(draft.folder) }), trailNow()); }));
    box.append(folder);
    why('folder');
    box.append(el('p', 'field-note', room.key ? M.channel_folder_note : M.room_folder_note));

    if (!room.key) {
      const { definitions, faces: looks } = form;
      if (definitions.length) {
        const master = el('label', 'field');
        const items = [...(draft.master ? [] : [{ id: null, label: M.channel_master_pick }]), ...definitions.map((one) => ({ id: one.id, label: `@${one.name}` }))];
        master.append(el('span', 'field-name', M.channel_create_master), picker(items, draft.master, (id) => { setRoom('master', id); render(); }));
        box.append(master);
      } else {
        box.append(el('p', 'field-note', M.member_no_definitions), listRow({ lead: iconFace('add'), name: M.def_add, to: { v: 'def', id: '' }, tag: icon('chevron'), className: 'agent-row' }));
      }
      why('master');
      if (definitions.length) {
        box.append(el('span', 'field-name room-label', M.room_members));
        const rows = el('div', 'rows');
        for (const one of definitions) {
          const count = draft.members[one.id] || 0;
          const line = el('div', 'row agent-row add-row');
          const text = el('span', 'row-text');
          text.append(el('span', 'row-name', `@${one.name}`), el('span', 'row-sub', one.uses));
          const step = (by) => () => {
            const next = count + by;
            if (next) draft.members[one.id] = next;
            else delete draft.members[one.id];
            render();
          };
          const less = button('row-action', undefined, step(-1));
          less.append(icon('minus'));
          less.setAttribute('aria-label', `@${one.name} ${M.channel_create_remove}`);
          less.disabled = !count;
          const more = button('row-action', undefined, step(1));
          more.append(icon('add'));
          more.setAttribute('aria-label', `@${one.name} ${M.channel_create_add}`);
          more.disabled = Object.values(draft.members).reduce((sum, each) => sum + each, 0) >= 50;
          const number = el('span', 'step-count', String(count));
          line.append(lookFace(one.face, looks, one.name, 'face small'), text, less, number, more);
          rows.append(line);
        }
        box.append(rows);
      }
    }

    const foot = el('div', 'def-foot');
    if (refused && !refused.field) foot.append(el('p', 'field-error', refused.reason));
    foot.append(button('primary room-save', room.saving ? M.file_saving : room.key ? M.save : M.channel_create_submit, saveRoom));
    box.append(foot);
    drawRoomSave();
  }

  // 作業フォルダを選ぶ一覧。picking: { path: 頼んだ場所, value: 届いた一覧, error }
  async function enterFolders(path) {
    const mine = room;
    const picking = { path, value: null, error: '' };
    mine.picking = picking;
    render();
    try {
      picking.value = await call('folder_list', { folder: path || null });
    } catch (error) {
      if (error.message !== 'offline') picking.error = failure(error);
      // 前に選んだフォルダが無い・開けないときは、ホームから選び直す
      if (path && ['not_found', 'outside'].includes(error.message) && room === mine && mine.picking === picking) {
        return go(roomRoute({ at: '' }), trailNow(), true, '');
      }
    }
    if (room === mine && mine.picking === picking) render();
    return undefined;
  }
  async function makeFolder() {
    const { picking } = room;
    const name = window.prompt(M.file_new_folder);
    if (!name || !name.trim()) return;
    try {
      const made = await call('folder_make', { folder: picking.value.path, name });
      if (room && room.picking === picking) go(roomRoute({ at: made.path }), trailNow());
    } catch (error) {
      picking.error = failure(error);
      if (room && room.picking === picking) render();
    }
  }
  function renderFolders(view) {
    if (!room) return;
    const { picking } = room;
    setTitle((picking && picking.value && picking.value.name) || M.room_folder);
    if (!picking) return;
    if (picking.error) view.append(el('p', 'field-error add-note', picking.error));
    if (!picking.value) return picking.error ? undefined : showLoading(view);
    const { path, up, folders, roots, more } = picking.value;
    const to = (at) => roomRoute({ at });
    view.append(el('p', 'lead folder-here', path));
    const rows = el('div', 'rows');
    const row = (lead, name, at) => {
      const node = button('row channel-row act-row', undefined, () => go(to(at), trailNow(), false, at === up ? 'back' : 'forward'));
      node.append(icon(lead), el('span', 'row-text', name), icon('chevron'));
      return node;
    };
    if (up) rows.append(row('back', M.room_folder_up, up));
    else for (const root of roots.filter((root) => root !== path)) rows.append(row('folder', root, root));
    rows.append(...folders.map((name) => row('folder', name, join(path === '/' ? '' : path, name))));
    view.append(rows);
    if (!folders.length) view.append(el('p', 'lead defs-lead', M.room_folder_empty));
    if (more) view.append(el('p', 'field-note add-note', M.room_folder_more));
    const foot = el('div', 'def-foot room-foot');
    foot.append(
      iconButton('secondary', 'add', M.file_new_folder, makeFolder),
      button('primary', M.room_use_folder, () => { if (room.pick) { room.pick(path); return; } if (room.more) room.draft.folders = [...room.draft.folders, path]; else room.draft.folder = path; room.refused = null; go(roomRoute(), trailNow(), false, 'back'); }),
    );
    view.append(foot);
  }

  // ---- アーカイブしたエージェント・チャンネルの画面 ----
  // archived: { key: 場所の鍵（チャンネルの一覧なら空）, value: 一覧（届くまで null）, error, stale: 前の一覧のまま読み直せなかった理由, busy: 復元している物の鍵, failed: { key, reason }, note }
  let archived = null;
  async function enterArchived() {
    const key = opened() || '';
    if (!archived || archived.key !== key) archived = { key, value: null, error: '', stale: '', busy: '', failed: null, note: '' };
    const mine = archived;
    render();
    try {
      const value = await call(key ? 'member_archived' : 'channel_archived');
      const failed = value.reason || M.error_not_found;
      // 読めなかった（refused）ときだけ、前に届いた一覧を残して知らせる
      if (value.state === 'ready') Object.assign(mine, { value, error: '', stale: '' });
      else Object.assign(mine, value.state === 'refused' && mine.value ? { stale: failed } : { error: failed });
      // 残した一覧に削除中の物があるときも、終わるまで読み直す
      if (!mine.error && ((mine.value && mine.value.agents) || []).some((agent) => agent.cleaning)) setTimeout(() => { if (archived === mine && (inArchived() || inRoomArchive())) enterArchived(); }, CLEAN_POLL_MS);
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (archived === mine) render();
  }
  // アーカイブしたエージェントの worktree を削除する。終わるまで一覧を読み直す
  const CLEAN_POLL_MS = 1500;
  async function cleanWorktree({ key, name }) {
    const mine = archived;
    if (mine.busy || !window.confirm(`${name}: ${M.worktree_cleanup}\n${M.worktree_cleanup_tip}`)) return;
    Object.assign(mine, { busy: key, failed: null, note: '' });
    render();
    try {
      const value = await call('member_worktree', { member: key });
      if (value.state !== 'done') mine.failed = { key, reason: value.reason || M.error_not_found };
    } catch (error) {
      mine.failed = { key, reason: failure(error) };
    }
    mine.busy = '';
    if (archived === mine) enterArchived();
  }
  async function restoreArchived({ key, name }) {
    const mine = archived;
    if (mine.busy) return;
    Object.assign(mine, { busy: key, failed: null, note: '' });
    render();
    try {
      const value = await (mine.key ? call('member_restore', { member: key }) : call('channel_restore', { channel: key }));
      if (value.state === 'done') mine.note = M.agent_restored.replace('{name}', name);
      else mine.failed = { key, reason: value.reason || M.error_not_found };
    } catch (error) {
      mine.failed = { key, reason: failure(error) };
    }
    mine.busy = '';
    if (archived === mine) enterArchived();
  }
  function renderArchived(view) {
    const key = opened();
    const channel = key && list && list.channels.find((other) => other.id === key.split(':')[1]);
    setTitle(key ? M.archived_agents : M.archived_channels, channel ? `#${channel.name}` : '');
    if (!archived) return;
    if (archived.error) return view.append(el('p', 'lead', archived.error));
    if (archived.note) {
      const note = el('p', 'field-note add-note', archived.note);
      note.setAttribute('role', 'status');
      view.append(note);
    }
    if (archived.stale) view.append(el('p', 'field-error add-note', archived.stale));
    if (!archived.value) return showLoading(view);
    const { agents, channels, faces: looks } = archived.value;
    const items = agents
      ? agents.map((agent) => ({ worktree: agent.worktree, cleaning: agent.cleaning, failed: agent.failed, key: agent.key, name: `@${agent.name}`, lead: lookFace(agent.face, looks, agent.name, 'face small') }))
      : channels.map((one) => ({ key: one.id, name: `#${one.name}`, lead: iconFace('hash') }));
    if (!items.length) return view.append(el('p', 'lead defs-lead', M.archived_none));
    const box = el('div', 'rows');
    for (const one of items) {
      const row = el('div', 'row agent-row add-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', one.name));
      const press = iconButton('tool-button', 'unarchive', M.restore, () => restoreArchived(one));
      press.disabled = Boolean(archived.busy);
      press.setAttribute('aria-label', `${one.name} ${M.restore}`);
      if (one.worktree) {
        const clean = iconButton('tool-button', 'trash', one.cleaning ? M.worktree_cleaning : M.worktree_cleanup, () => cleanWorktree(one));
        clean.disabled = one.cleaning || Boolean(archived.busy);
        row.append(one.lead, text, clean, press);
        row.classList.add('wraps');
      } else row.append(one.lead, text, press);
      box.append(row);
      if (one.failed) box.append(el('p', 'field-error add-note', one.failed));
      if (archived.failed && archived.failed.key === one.key) box.append(el('p', 'field-error add-note', archived.failed.reason));
    }
    view.append(box);
  }

  // ---- チャンネルにエージェントを追加する画面 ----
  // 選べる物と、作れるかの確かめは Mac が決める（core/phone/members.rs）。追加した相手は、一覧の伝文で届く。
  // adding: { key, value: 選べる物（届くまで null）, error, busy: 追加している行, added: 行ごとの追加した名前, failed: { id, reason }, notes }
  let adding = null;
  async function enterAdd() {
    const key = opened();
    if (!adding || adding.key !== key) adding = { key, value: null, error: '', busy: null, added: new Map(), failed: null, notes: new Map() };
    const mine = adding;
    render();
    try {
      const value = await call('member_choices');
      Object.assign(mine, value.state === 'ready' ? { value, error: '' } : { error: M.error_not_found });
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (adding === mine) render();
  }
  async function addAgent(id, source) {
    const mine = adding;
    if (mine.busy) return;
    Object.assign(mine, { busy: id, failed: null });
    render();
    try {
      const value = await call('member_add', source);
      if (value.state === 'added') {
        mine.added.set(id, [...(mine.added.get(id) || []), value.name]);
        if (value.note) mine.notes.set(id, value.note);
      } else mine.failed = { id, reason: value.reason || M.error_not_found };
    } catch (error) {
      // 切れたときは、Mac が作り終えていることがある（もう一度押すと 2 人になるので、確かめてもらう）
      mine.failed = { id, reason: error.message === 'offline' ? M.member_add_unsure : failure(error) };
    }
    mine.busy = null;
    if (adding === mine) render();
  }
  function addRow(box, id, lead, name, note, source) {
    const row = el('div', 'row agent-row add-row');
    const text = el('span', 'row-text');
    const names = adding.added.get(id);
    text.append(el('span', 'row-name', name));
    if (names) {
      const done = el('span', 'row-sub added', M.member_added.replace('{names}', names.map((added) => `@${added}`).join(' ')));
      done.setAttribute('role', 'status');
      text.append(done);
    } else if (note) text.append(el('span', 'row-sub', note));
    const busy = adding.busy === id;
    const press = iconButton('tool-button', 'add', busy ? M.member_adding : M.add_agents_add, () => addAgent(id, source));
    press.disabled = Boolean(adding.busy) || !adding.value.folder;
    press.setAttribute('aria-label', `${name} ${busy ? M.member_adding : M.add_agents_add}`);
    row.append(lead, text, press);
    box.append(row);
    if (adding.failed && adding.failed.id === id) box.append(el('p', 'field-error add-note', adding.failed.reason));
    else if (adding.notes.has(id)) box.append(el('p', 'field-note add-note', adding.notes.get(id)));
  }
  function renderAdd(view) {
    const channel = list && list.channels.find((other) => other.id === opened().split(':')[1]);
    setTitle(M.invite, channel ? `#${channel.name}` : '');
    if (!adding) return;
    if (adding.error) return view.append(el('p', 'lead', adding.error));
    if (!adding.value) return showLoading(view);
    const { definitions, personas, faces: looks, folder: ready } = adding.value;
    view.append(el('p', 'lead defs-lead', M.member_add_lead.replace('{name}', channel ? channel.name : '')));
    if (!ready) view.append(el('p', 'field-error add-note', M.member_no_folder));
    if (!definitions.length) view.append(el('p', 'lead defs-lead', M.member_no_definitions));
    const box = el('div', 'rows');
    for (const row of definitions) addRow(box, `d:${row.id}`, lookFace(row.face, looks, row.name, 'face small'), row.name, row.uses, { definition: row.id });
    box.append(listRow({ lead: iconFace('add'), name: M.def_add, to: { v: 'def', id: '', c: opened() }, tag: icon('chevron'), className: 'agent-row' }));
    view.append(box);
    if (!personas.length) return;
    view.append(el('h3', 'section-title', M.member_files));
    const files = el('div', 'rows');
    for (const row of personas) addRow(files, `p:${row.name}`, iconFace('file'), row.name, row.note, { persona: row.name });
    view.append(files);
  }

  // ---- 概要・メモ・コンテキストの画面 ----
  // 中身も変更も Mac が持つ（core/phone/memo.rs）。
  // memo: { key, page: 'memo'|'context', closed, bySize, value, error, busy, note, cards: 開いたカードの中身, editing: { id, title, body }, drafts: 区切りごとの書きかけ }
  let memo = null;
  const MEMO_POLL_MS = 5000;
  const SECTIONS = { purpose: ['info', M.overview_purpose], remember: ['pin', M.overview_remember], progress: ['flow', M.overview_progress], remaining: ['tasks', M.overview_remaining], for_user: ['user', M.overview_for_user] };
  const CONTEXT_KINDS = { request: ['user', M.context_kind_request], reply: ['chat', M.context_kind_reply], call: ['code', M.context_kind_call], result: ['result', M.context_kind_result] };
  function enterMemo() {
    const [key, page] = [opened(), route().get('i')];
    if (!memo || memo.key !== key || memo.page !== page) memo = { key, page, closed: false, bySize: true, value: null, error: '', busy: false, note: '', cards: new Map(), editing: null, drafts: {} };
    render();
    return readMemo();
  }
  async function readMemo() {
    const mine = memo;
    let error = '';
    let { value } = mine;
    const { closed, bySize } = mine;
    try {
      const got = mine.page === 'context' ? await call('memo_context', { agent: mine.key, by_size: bySize }) : await call('memo_open', { agent: mine.key, closed });
      if (got.state === 'ready') value = got;
      else error = M.error_not_found;
      for (const id of mine.cards.keys()) {
        const card = await call('memo_card', { agent: mine.key, card: id });
        if (card.state === 'ready') mine.cards.set(id, card);
        else mine.cards.delete(id);
      }
    } catch (failed) {
      if (failed.message !== 'offline') error = failure(failed);
    }
    // 読んでいる間に並びや表示を変えたら、その読み直しに任せる
    if (memo !== mine || !inMemo() || mine.closed !== closed || mine.bySize !== bySize) return;
    const shown = JSON.stringify([value, error, [...mine.cards]]);
    if (mine.shown === shown) return;
    Object.assign(mine, { value, error, shown });
    render();
  }
  // エージェントが書き換えるので、見ている間は読み直す（中身が同じなら描き直さない）
  setInterval(() => { if (inMemo() && memo && memo.value && !memo.busy && !memo.editing && !document.hidden) readMemo(); }, MEMO_POLL_MS);
  async function memoAct(kind, args, done = () => {}) {
    const mine = memo;
    if (mine.busy) return;
    Object.assign(mine, { busy: true, note: '' });
    try {
      const value = await call(`memo_${kind}`, { agent: mine.key, ...args });
      if (value.state === 'done') done();
      else mine.note = value.reason || M.error_not_found;
    } catch (error) {
      mine.note = failure(error);
    }
    mine.busy = false;
    mine.shown = '';
    if (memo === mine && inMemo()) readMemo();
  }
  const memoSet = (change) => { Object.assign(memo, change, { shown: '' }); render(); readMemo(); };
  function filters(choices) {
    const box = el('div', 'filters');
    box.append(...choices.map(([name, on, run]) => {
      const node = button('filter-chip', name, run);
      node.setAttribute('aria-pressed', String(on));
      return node;
    }));
    return box;
  }
  function renderMemo(view) {
    if (!memo) return;
    const { key } = memo;
    const posts = isPosts(key);
    const owner = posts ? list.channels.find((channel) => channel.key === key) : agentsOf().find(({ agent }) => agent.key === key);
    const of = !owner ? '' : posts ? `#${owner.name}` : `@${owner.agent.name}`;
    setTitle(memo.page === 'context' ? M.tab_context : posts ? M.tab_overview : M.tab_memo, of);
    if (memo.error) return view.append(el('p', 'lead', memo.error));
    const { value } = memo;
    if (!value) return showLoading(view);
    if (memo.page === 'context') return renderContext(view, value);
    view.append(filters([[M.memo_show_closed, memo.closed, () => memoSet({ closed: !memo.closed })]]));
    if (memo.note) {
      const note = el('p', 'field-error add-note', memo.note);
      note.setAttribute('role', 'alert');
      view.append(note);
    }
    if (posts) for (const section of value.sections) memoSection(view, section);
    else {
      if (!value.lists.length) view.append(el('p', 'lead', M.memo_empty));
      for (const list of value.lists) memoList(view, list);
    }
  }
  function memoSection(view, section) {
    const [name, label] = SECTIONS[section.id];
    const waiting = section.cards.filter((card) => !card.closed && !card.checked).length;
    const head = el('h3', 'section-title memo-head');
    head.append(icon(name), el('span', '', section.checkable ? `${label} ${waiting}` : label));
    view.append(head);
    const box = el('div', 'rows memo-cards');
    for (const card of section.cards) box.append(memoCard(card, section));
    if (!section.cards.length) box.append(el('p', 'row-sub memo-none', section.id === 'progress' ? M.overview_progress_empty : M.memo_no_cards));
    view.append(box);
    if (!section.writable) return;
    const form = el('form', 'memo-add');
    const input = el('input', `when-input memo-new-${section.id}`);
    input.placeholder = M.overview_add_hint;
    input.setAttribute('aria-label', `${label}: ${M.overview_add_hint}`);
    input.value = memo.drafts[section.id] || '';
    input.autocomplete = 'off';
    input.enterKeyHint = 'done';
    const send = iconButton('tool-button', 'add', M.overview_add);
    send.type = 'submit';
    const ready = () => { send.disabled = !input.value.trim(); };
    input.addEventListener('input', () => { memo.drafts[section.id] = input.value; ready(); });
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      if (input.value.trim()) memoAct('add', { section: section.id, title: input.value.trim() }, () => { memo.drafts[section.id] = ''; });
    });
    ready();
    form.append(input, send);
    view.append(form);
  }
  function memoTool(name, label, run) {
    const node = button('icon-button memo-tool', undefined, run);
    node.append(icon(name));
    node.setAttribute('aria-label', label);
    return node;
  }
  function memoList(view, list) {
    const head = el('h3', 'section-title memo-head');
    const name = el('span', list.closed ? 'memo-closed' : '', list.name);
    head.append(name);
    if (list.kind) head.append(el('span', 'memo-kind', list.kind));
    if (list.removable) {
      const label = list.closed ? M.memo_restore : M.memo_remove_list;
      head.append(memoTool(list.closed ? 'unarchive' : 'trash', `${label}: ${list.name}`, () => {
        if (list.closed || window.confirm(M.memo_remove_list_confirm.replace('{name}', list.name))) memoAct('remove_list', { list: list.id, on: !list.closed });
      }));
    }
    view.append(head);
    if (list.note) view.append(el('p', 'field-note add-note', list.note));
    const box = el('div', 'rows memo-cards');
    for (const card of list.cards) box.append(memoCard(card, null, list));
    if (!list.cards.length) box.append(el('p', 'row-sub memo-none', M.memo_no_cards));
    view.append(box);
  }
  // カード 1 枚。section はチャンネルの概要の区切り、list はエージェントのメモのリスト（チェックは見せるだけ）
  function memoCard(card, section, list) {
    const node = el('div', `memo-card${card.closed ? ' closed' : card.checked ? ' done' : ''}`);
    const row = el('div', 'memo-row');
    if (section ? section.checkable : list.todo) {
      const check = el('input', 'memo-check');
      check.type = 'checkbox';
      check.checked = card.checked;
      check.disabled = !section || card.closed;
      check.setAttribute('aria-label', card.title);
      check.addEventListener('change', () => memoAct('check', { card: card.id, on: check.checked }));
      row.append(check);
    } else row.append(el('span', 'memo-dot'));
    const open = memo.cards.get(card.id);
    const title = button('memo-title', undefined, async () => {
      if (memo.cards.delete(card.id)) return memoSet({ editing: null });
      try {
        const got = await call('memo_card', { agent: memo.key, card: card.id });
        if (got.state === 'ready') memo.cards.set(card.id, got);
      } catch (error) { memo.note = failure(error); }
      return memoSet({});
    });
    title.setAttribute('aria-expanded', String(Boolean(open)));
    title.append(el('span', 'memo-name', card.owner ? `${card.owner}: ${card.title}` : `#${card.number} ${card.title}`));
    if (card.assignee) title.append(el('span', 'row-sub', `${M.overview_assignee}: ${card.assignee}`));
    row.append(title);
    const tool = (name, label, run) => memoTool(name, `${label}: ${card.title}`, run);
    if (card.thread) row.append(tool('thread', M.overview_open_thread, () => go({ a: card.thread })));
    row.append(card.closed ? tool('unarchive', M.memo_restore, () => memoAct('remove', { card: card.id, on: false })) : tool('close', M.memo_remove_card, () => memoAct('remove', { card: card.id, on: true })));
    node.append(row);
    if (memo.editing && memo.editing.id === card.id) node.append(memoForm());
    else if (open) node.append(memoDetail(card, open, section && section.writable && !card.closed));
    return node;
  }
  function memoDetail(card, open, writable) {
    const node = el('div', 'memo-detail');
    node.append(el('p', 'memo-full', open.title));
    if (open.body.trim()) node.append(markdown(open.body, whoNow()));
    for (const note of open.notes) node.append(el('p', 'row-sub', `${note.who}: ${note.text}`));
    if (writable) node.append(iconButton('tool-button', 'edit', M.overview_edit, () => { memo.editing = { id: card.id, title: open.title, body: open.body }; render(); }));
    return node;
  }
  function memoForm() {
    const { editing } = memo;
    const node = el('form', 'memo-detail');
    const title = el('input', 'when-input memo-edit-title');
    title.value = editing.title;
    title.placeholder = M.overview_title_hint;
    title.setAttribute('aria-label', M.overview_title_hint);
    const body = el('textarea', 'when-input memo-edit-body');
    body.value = editing.body;
    body.rows = 5;
    body.placeholder = M.overview_body_hint;
    body.setAttribute('aria-label', M.overview_body_hint);
    const save = iconButton('tool-button primary-tool', 'check', M.save);
    save.type = 'submit';
    const ready = () => { save.disabled = !title.value.trim(); };
    title.addEventListener('input', () => { editing.title = title.value; ready(); });
    body.addEventListener('input', () => { editing.body = body.value; });
    node.addEventListener('submit', (event) => {
      event.preventDefault();
      memoAct('edit', { card: editing.id, title: editing.title, body: editing.body }, () => { memo.editing = null; });
    });
    const tools = el('div', 'me-tools');
    tools.append(save, iconButton('tool-button', 'close', M.file_cancel, () => { memo.editing = null; render(); }));
    ready();
    node.append(title, body, tools);
    return node;
  }
  function renderContext(view, value) {
    view.append(el('p', 'field-note add-note', value.total), meterOf(value.percent, M.tab_context));
    if (!value.items.length) return view.append(el('p', 'lead', M.context_empty));
    view.append(filters([[M.context_sort_size, memo.bySize, () => memoSet({ bySize: true })], [M.context_sort_order, !memo.bySize, () => memoSet({ bySize: false })]]));
    const box = el('div', 'rows');
    for (const item of value.items) {
      const [name, kind] = CONTEXT_KINDS[item.kind];
      const row = el('div', `context-row ${item.kind}`);
      const text = el('span', 'context-text', item.label);
      const mark = icon(name);
      const bar = el('span', 'context-bar');
      const fill = el('span');
      fill.style.width = `${item.share}%`;
      bar.append(fill);
      const spoken = el('span', 'context-kind', kind);
      row.append(mark, spoken, text, el('span', 'context-size', item.size), bar);
      box.append(row);
    }
    view.append(box);
    if (value.more) view.append(el('p', 'field-note add-note', M.memo_context_more.replace('{n}', value.more)));
    return undefined;
  }
  // 使った割合の棒
  function meterOf(percent, label) {
    const meter = el('div', `usage-meter${percent >= 100 ? ' full' : percent >= 80 ? ' high' : ''}`);
    meter.setAttribute('role', 'meter');
    meter.setAttribute('aria-label', label);
    meter.setAttribute('aria-valuenow', percent);
    meter.setAttribute('aria-valuemin', 0);
    meter.setAttribute('aria-valuemax', 100);
    const fill = el('span');
    fill.style.width = `${Math.min(100, percent)}%`;
    meter.append(fill);
    return meter;
  }

  // ---- 自分の画面 ----
  // 検証と保存は Mac が行う（core/phone/me.rs）。
  // me: { value: 届いた中身（まだなら null）, error, busy, name: 打っている名前, note, refused: { field, reason }, stamp: { data, url, name, meaning } }
  let me = null;
  const newStamp = () => ({ data: '', url: '', name: '', meaning: '' });
  async function enterMe() {
    if (!me) me = { value: null, error: '', busy: false, name: null, note: '', refused: null, stamp: newStamp() };
    const mine = me;
    render();
    try {
      mine.value = await call('me_open');
      mine.error = '';
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (inMe()) render();
  }
  async function meAct(kind, args, note, done = () => {}) {
    if (me.busy) return;
    Object.assign(me, { busy: true, note: '', refused: null });
    render();
    try {
      const value = await call(`me_${kind}`, args);
      if (value.state === 'done') { me.note = note; done(); }
      else me.refused = { field: value.field || '', reason: value.reason || M.error_not_found };
    } catch (error) {
      me.refused = { field: '', reason: failure(error) };
    }
    me.busy = false;
    if (inMe()) enterMe();
  }
  // 選んだ画像を、真ん中の正方形に切り抜いて小さくする（送る大きさを抑える。Mac の側でも同じ形に取り込み直す）
  const PICTURE_PX = 256;
  function pickPicture(use) {
    const input = el('input');
    input.type = 'file';
    input.accept = 'image/*';
    input.addEventListener('change', async () => {
      const [chosen] = input.files;
      if (!chosen) return;
      const url = URL.createObjectURL(chosen);
      try {
        const image = new Image();
        image.src = url;
        await image.decode();
        const side = Math.min(image.naturalWidth, image.naturalHeight);
        const canvas = el('canvas');
        canvas.width = canvas.height = PICTURE_PX;
        canvas.getContext('2d').drawImage(image, (image.naturalWidth - side) / 2, (image.naturalHeight - side) / 2, side, side, 0, 0, PICTURE_PX, PICTURE_PX);
        const made = canvas.toDataURL('image/png');
        use(made.slice(made.indexOf(',') + 1), made);
      } catch { window.alert(M.me_picture_failed); }
      URL.revokeObjectURL(url);
    });
    input.click();
  }
  const meError = (view, field) => {
    if (me.refused && me.refused.field === field) {
      const node = el('p', 'field-error', me.refused.reason);
      node.setAttribute('role', 'alert');
      view.append(node);
    }
  };
  function pickStatus(status) {
    if (status !== 'busy') return meAct('status', { status, until: null }, '');
    const now = Date.now();
    const tomorrow = new Date(new Date(now).setHours(24, 0, 0, 0));
    const ends = [[M.status_for_30m, new Date(now + 30 * 60000)], [M.status_for_1h, new Date(now + 60 * 60000)], [M.status_for_today, tomorrow], [M.status_no_end, null]];
    return openSheet(M.status_busy, ends.map(([name, end]) => sheetRow('clock', name, () => meAct('status', { status, until: end && secsOf(end) }, ''))));
  }
  function renderMe(view) {
    setTitle(M.me_title);
    if (!me) return;
    if (me.error) return view.append(el('p', 'lead', me.error));
    if (!me.value) return showLoading(view);
    const { value } = me;
    const top = el('div', 'agent-top');
    const about = el('div', 'agent-about');
    const current = value.statuses.find(({ id }) => id === value.status);
    about.append(el('h2', '', `@${value.name}`), el('p', 'row-sub', value.until ? M.status_until.replace('{status}', current.name).replace('{time}', momentText(value.until)) : current.name));
    top.append(face('user', value.name, 'face large'), about);
    view.append(top);
    if (me.note) {
      const note = el('p', 'field-note add-note', me.note);
      note.setAttribute('role', 'status');
      view.append(note);
    }
    meError(view, '');
    meError(view, 'status');

    view.append(el('h3', 'section-title', M.me_status));
    const statuses = el('div', 'rows');
    statuses.setAttribute('role', 'radiogroup');
    statuses.setAttribute('aria-label', M.me_status);
    for (const { id, name, hint } of value.statuses) {
      const row = button('row agent-row act-row status-row', undefined, () => pickStatus(id));
      row.setAttribute('role', 'radio');
      row.setAttribute('aria-checked', String(id === value.status));
      row.disabled = me.busy;
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', name), el('span', 'row-sub', hint));
      row.append(el('span', `status-dot ${id}`), text);
      if (id === value.status) row.append(icon('check'));
      statuses.append(row);
    }
    view.append(statuses);

    view.append(el('h3', 'section-title', M.me_profile));
    const form = el('div', 'def-form');
    const name = el('input', 'when-input me-name');
    name.value = me.name === null ? value.name : me.name;
    name.placeholder = value.default;
    name.autocomplete = 'off';
    name.autocapitalize = 'off';
    name.spellcheck = false;
    const save = iconButton('secondary', 'check', M.save, () => meAct('rename', { name: name.value }, M.me_saved, () => { me.name = null; }));
    save.disabled = me.busy || name.value === value.name;
    name.addEventListener('input', () => { me.name = name.value; save.disabled = me.busy || name.value === value.name; });
    const wrap = el('label', 'field');
    wrap.append(el('span', 'field-name', M.profile_name), name);
    form.append(wrap);
    if (me.refused && me.refused.field === 'name' && !me.stamp.data) meErrorAt(form);
    form.append(el('p', 'field-note', M.profile_name_note_user.replace('{name}', value.default)), save);
    const icons = el('div', 'field');
    icons.append(el('span', 'field-name', M.profile_icon));
    const grid = el('div', 'look-grid');
    grid.setAttribute('role', 'group');
    grid.setAttribute('aria-label', M.profile_icon);
    grid.append(...value.icons.map(({ id, face: look }, index) => {
      const node = button(`look${value.icon === id ? ' chosen' : ''}`, undefined, () => meAct('icon', { icon: id }, ''));
      node.disabled = me.busy;
      node.setAttribute('aria-pressed', String(value.icon === id));
      node.setAttribute('aria-label', M.avatar_template.replace('{n}', index + 1));
      const shown = el('span', 'face');
      paint(shown, look || '');
      node.append(shown);
      return node;
    }));
    const tools = el('div', 'me-tools');
    tools.append(
      iconButton('tool-button', 'image', M.stamp_image, () => pickPicture((data) => meAct('picture', { data }, ''))),
      iconButton('tool-button', 'undo', M.avatar_reset, () => meAct('icon', { icon: null }, '')),
    );
    icons.append(grid, tools);
    form.append(icons);
    meError(form, 'icon');
    view.append(form);

    stampSection(view, value);
    const more = el('div', 'rows');
    more.append(listRow({ lead: iconFace('settings'), name: M.settings, sub: M.settings_lead, to: { v: 'settings' }, tag: icon('chevron'), className: 'agent-row' }));
    view.append(el('h3', 'section-title', M.settings), more);
    return undefined;
  }

  // ---- 残高の画面 ----
  // usage: { accounts: 接続ごとの利用枠（まだなら null）, error }
  let usage = null;
  async function enterUsage() {
    if (!usage) usage = { accounts: null, error: '' };
    const mine = usage;
    render();
    try {
      mine.accounts = (await call('me_usage')).accounts;
      mine.error = '';
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (inUsage()) render();
  }
  // Mac の左下と同じ輪（usage_cards.rs）。色（hue）・段階（level）・短い名前・日時は Mac が決めた値をそのまま使う
  const USAGE_ICONS = { near: 'warning', full: 'error_circle' };
  function ringOf({ percent, level }) {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('viewBox', '0 0 44 44');
    const arc = (name, share) => {
      const circle = document.createElementNS(SVG_NS, 'circle');
      // 1 周を 100 として、真上から時計回りに描く
      for (const [key, value] of Object.entries({ class: name, cx: 22, cy: 22, r: 20, pathLength: 100, 'stroke-dasharray': `${share} 100`, transform: 'rotate(-90 22 22)' })) circle.setAttribute(key, value);
      svg.append(circle);
    };
    arc('usage-track', 100);
    const ring = el('div', 'usage-ring');
    ring.append(svg);
    if (percent > 0 && level === 'normal') {
      // SVG には弧に沿うグラデーションが無いので、CSS の conic-gradient で描く
      const fill = el('div', 'usage-fill');
      fill.style.setProperty('--used', String(percent));
      ring.append(fill);
    } else if (percent > 0) arc('usage-arc', Math.min(100, percent));
    ring.append(el('span', 'usage-percent', `${percent}%`));
    return ring;
  }
  function usageCell(limit) {
    const cell = el('div', `usage-cell ${limit.level}`);
    cell.setAttribute('role', 'img');
    cell.setAttribute('aria-label', [limit.name, M.usage_used.replace('{n}', limit.percent), limit.reset].filter(Boolean).join(' · '));
    const name = el('div', 'usage-short');
    if (USAGE_ICONS[limit.level]) name.append(icon(USAGE_ICONS[limit.level]));
    name.append(el('span', '', limit.short));
    cell.append(ringOf(limit), name, el('div', 'usage-time', limit.time));
    return cell;
  }
  function renderUsage(view) {
    setTitle(M.usage_title);
    if (!usage) return undefined;
    if (usage.error) return view.append(el('p', 'lead', usage.error));
    if (!usage.accounts) return showLoading(view);
    if (!usage.accounts.length) return view.append(el('p', 'lead empty', M.usage_empty));
    // 残りの割合と読み違えないよう、輪の数字が何かを書く
    view.append(el('p', 'lead usage-lead', M.usage_lead));
    for (const account of usage.accounts) {
      const card = el('section', 'card usage-card');
      card.append(el('div', 'usage-name', account.name));
      if (account.limits.length) {
        const rings = el('div', 'usage-rings');
        const [from, mid, to] = account.hue.stops;
        for (const [key, color] of Object.entries({ from, mid, to, text: account.hue.text })) rings.style.setProperty(`--ring-${key}`, color);
        rings.append(...account.limits.map(usageCell));
        card.append(rings);
      }
      card.append(el('div', 'usage-note', account.note));
      view.append(card);
    }
    return undefined;
  }

  // ---- エージェントが使うツール（プロバイダーのツールと MCP サーバー） ----
  // キーの入力とログインは Mac だけで行う（core/phone/tools.rs）。
  let tools = null;
  async function enterTools() {
    const key = opened();
    if (!tools || tools.key !== key) tools = { key, value: null, error: '', busy: false };
    const mine = tools;
    render();
    try {
      const value = await call('talk_tools');
      Object.assign(mine, value.state === 'ready' ? { value, error: '' } : { error: M.error_not_found });
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    mine.busy = false;
    if (tools === mine && inTools()) render();
  }
  async function toolAct(kind, args) {
    const mine = tools;
    if (mine.busy) return;
    mine.busy = true;
    render();
    await talk(mine.key, kind, args);
    mine.busy = false;
    if (tools === mine && inTools()) enterTools();
  }
  function toolSwitch(label, note, on, change) {
    const wrap = el('label', 'row agent-row switch-row');
    const text = el('span', 'row-text');
    text.append(el('span', 'row-name', label));
    if (note) text.append(el('span', 'row-sub', note));
    const input = el('input', 'switch');
    input.type = 'checkbox';
    input.setAttribute('role', 'switch');
    input.checked = on;
    input.disabled = tools.busy;
    input.addEventListener('change', () => change(input.checked));
    wrap.append(text, input);
    return wrap;
  }
  function renderTools(view) {
    const row = list && agentsOf().find(({ agent }) => agent.key === opened());
    setTitle(M.tools_title, row ? `@${row.agent.name}` : '');
    if (!tools) return;
    if (tools.error) return view.append(el('p', 'lead', tools.error));
    if (!tools.value) return showLoading(view);
    const { builtins, servers, empty, warnings } = tools.value;
    const page = el('div', 'def-form settings-form');
    page.append(el('h3', 'section-title', M.agent_builtins));
    page.append(...builtins.map((one) => toolSwitch(one.label, '', one.on, (on) => { one.on = on; toolAct('builtin', { name: one.id, on }); })), el('p', 'field-note setting-note', M.agent_builtins_help));
    page.append(el('h3', 'section-title', M.mcp_servers));
    page.append(...warnings.map((text) => el('p', 'field-note setting-note', text)));
    if (!servers.length) page.append(el('p', 'field-note setting-note', empty));
    for (const server of servers) page.append(serverCard(server));
    page.append(el('p', 'field-note setting-note', M.mcp_help));
    const again = iconButton('secondary', 'reload', M.mcp_reload, () => enterTools());
    again.disabled = tools.busy;
    page.append(again);
    view.append(page);
    return undefined;
  }
  // 開いているサーバーのツールの一覧（描き直しても開いたままにする）
  const openServers = new Set();
  function serverCard(server) {
    const card = el('section', 'card server-card');
    const head = el('div', 'server-head');
    head.append(el('span', 'usage-name', server.name), el('span', 'row-sub', server.transport));
    card.append(head, el('p', `server-state ${server.tone}`, server.state));
    if (server.on_mac) card.append(el('p', 'field-note first', M.tools_on_mac));
    if (server.act) {
      const act = iconButton('tool-button', server.act === 'stop' ? 'stop' : 'reload', server.act === 'stop' ? M.mcp_stop : M.mcp_retry, () => toolAct('server', { server: server.name, act: server.act }));
      act.disabled = tools.busy;
      card.append(act);
    }
    if (!server.tools.length) return card;
    const id = `${tools.key} ${server.name}`;
    const more = el('details', 'server-tools');
    more.open = openServers.has(id);
    more.addEventListener('toggle', () => { if (more.open) openServers.add(id); else openServers.delete(id); });
    const summary = el('summary');
    summary.append(icon('chevron'), el('span', '', M.tools_list.replace('{n}', server.tools.length)));
    more.append(summary);
    for (const tool of server.tools) {
      const send = (act, key) => (on) => { tool[key] = on; toolAct('server', { server: server.name, act, tool: tool.name, on }); };
      const box = el('div', 'server-tool');
      box.append(el('div', 'server-tool-name', tool.name));
      if (tool.note) box.append(el('div', 'row-sub', tool.note));
      box.append(toolSwitch(M.mcp_tool_offered, '', tool.offered, send('offer', 'offered')), toolSwitch(M.mcp_always_allow, '', tool.allowed, send('allow', 'allowed')));
      more.append(box);
    }
    card.append(more);
    return card;
  }

  // ---- 既存の会話の取り込み ----
  // 探すのと読むのは Mac が裏で行い、終わるまで聞き直す（core/phone/imports.rs）。
  // taking: { form: 選べる接続とチャンネル, connection, channel, query, rows: 見つかった会話（探している間は null）, more, picked, busy, error }
  let taking = null;
  const inImport = () => route().get('v') === 'import';
  const IMPORT_WAIT_MS = 500;
  const pause = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });
  async function enterImport(connection = null) {
    const mine = { form: null, connection: '', channel: taking ? taking.channel : '', query: taking ? taking.query : '', rows: null, more: 0, picked: '', busy: false, error: '' };
    taking = mine;
    render();
    try {
      const form = await call('import_open', { connection });
      if (taking !== mine) return;
      const channel = form.channels.some(({ id }) => id === mine.channel) ? mine.channel : (form.channels[0] || {}).id || '';
      Object.assign(mine, { form, connection: form.connection, channel });
      render();
      if (form.connection) await findImports(mine);
    } catch (error) {
      if (taking === mine && error.message !== 'offline') { mine.error = failure(error); render(); }
    }
  }
  async function findImports(mine) {
    const { query } = mine;
    const live = () => taking === mine && inImport() && mine.query === query;
    while (live()) {
      const value = await call('import_list', { query });
      if (!live()) return;
      if (value.state !== 'loading') {
        Object.assign(mine, { rows: value.rows || [], more: value.more || 0 });
        if (!mine.rows.some(({ id }) => id === mine.picked)) mine.picked = '';
        return void render();
      }
      await pause(IMPORT_WAIT_MS);
    }
  }
  async function takeImport() {
    const mine = taking;
    Object.assign(mine, { busy: true, error: '' });
    render();
    let value;
    try {
      value = await call('import_take', { conversation: mine.picked, channel: mine.channel });
      while (value.state === 'loading') {
        await pause(IMPORT_WAIT_MS);
        value = await call('import_wait');
      }
    } catch (error) { value = { reason: failure(error) }; }
    if (taking !== mine) return;
    mine.busy = false;
    if (value.state === 'done') {
      taking = null;
      if (inImport()) go({ a: value.agent }, [], true);
      return;
    }
    mine.error = value.reason || M.error_not_found;
    render();
  }
  let importTimer = 0;
  function renderImport(view) {
    setTitle(M.import_title);
    if (!taking) return;
    const page = el('div', 'def-form');
    view.append(page);
    const { form } = taking;
    if (form && !form.connection) return void page.append(el('p', 'field-note setting-note', M.import_no_connection));
    if (form) {
      if (form.connections.length > 1) settingField(page, M.import_connection, picker(form.connections, taking.connection, (id) => enterImport(id), taking.busy));
      settingField(page, M.import_channel, picker(form.channels, taking.channel, (id) => { taking.channel = id; }, taking.busy));
      const wrap = el('label', 'finder');
      const input = el('input', 'finder-input import-find');
      input.type = 'search';
      input.placeholder = M.import_find;
      input.setAttribute('aria-label', M.import_find);
      input.value = taking.query;
      input.addEventListener('input', () => {
        taking.query = input.value;
        const mine = taking;
        clearTimeout(importTimer);
        importTimer = setTimeout(() => findImports(mine).catch(() => {}), SEARCH_WAIT_MS);
      });
      wrap.append(icon('search'), input);
      page.append(wrap);
      if (!taking.rows) page.append(el('p', 'field-note setting-note', M.import_searching));
      else if (!taking.rows.length) page.append(el('p', 'field-note setting-note', M.import_none));
      else {
        const box = el('div', 'rows');
        box.setAttribute('role', 'radiogroup');
        for (const one of taking.rows) {
          const row = button('row agent-row act-row', undefined, () => { taking.picked = one.id; render(); });
          const text = el('span', 'row-text');
          text.append(el('span', 'row-name', one.title), el('span', 'row-sub', one.note));
          row.setAttribute('role', 'radio');
          row.setAttribute('aria-checked', String(one.id === taking.picked));
          row.disabled = taking.busy;
          row.append(text);
          if (one.id === taking.picked) row.append(icon('check'));
          box.append(row);
        }
        page.append(box);
        if (taking.more) page.append(el('p', 'field-note setting-note', M.import_more.replace('{n}', taking.more)));
      }
    }
    if (taking.error) page.append(el('p', 'field-error', taking.error));
    else if (!form) showLoading(page);
    if (!form || !taking.rows || !taking.rows.length) return undefined;
    const foot = el('div', 'import-foot');
    const take = iconButton('primary', 'download', taking.busy ? M.import_reading : M.import_confirm, takeImport);
    take.disabled = taking.busy || !taking.picked || !taking.channel;
    foot.append(take);
    page.append(foot);
    return undefined;
  }

  // ---- 設定 ----
  // 出す行と、選べる値かの確かめは Mac が決める（core/phone/settings.rs）。ここは行の種類（switch・choice・number・model・hosts など）を描くだけ。
  // settings: { sections: 届いた区切り（まだなら null）, error, busy, saved: 保存した区切り, refused: { row, reason }, typed: 打っている字（行ごと）,
  // picks: 接続とモデルの書きかけ（既定と判定） }
  let settings = null;
  const SETTINGS_ICONS = { model: 'chat', language: 'globe', notifications: 'bell', usage: 'clock', translate: 'at', compact: 'context', archive: 'archive', judge: 'question', tool_groups: 'mcp', always_allow: 'check_circle', browser_hosts: 'globe', plugins: 'warning' };
  const pickName = (row) => (row.judge ? 'judge' : 'model');
  async function enterSettings() {
    if (!settings) settings = { sections: null, error: '', busy: false, saved: '', refused: null, typed: {}, picks: {} };
    const mine = settings;
    render();
    try {
      mine.sections = (await call('settings_open')).sections;
      mine.error = '';
      for (const row of mine.sections.flatMap(({ rows }) => rows)) {
        if (row.type !== 'model') continue;
        const { connections, connection, model, effort } = row;
        const now = { connection, model, effort };
        const held = mine.picks[pickName(row)];
        // 書きかけがあれば残し、比べる元だけを新しくする
        const draft = held && JSON.stringify(held.draft) !== held.base ? held.draft : now;
        mine.picks[pickName(row)] = Object.assign(held || { models: new Map() }, { form: { connections }, draft, base: JSON.stringify(now) });
      }
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (!inSettings()) return;
    render();
    loadSettingModels();
  }
  // 開いている区切りに出る、接続のモデルの一覧を読む
  function loadSettingModels() {
    const pick = settings.picks[route().get('s')];
    if (pick && pick.draft.connection && !pick.models.has(pick.draft.connection)) loadModels(pick.draft.connection, false, pick);
  }
  async function setSetting(kind, args, row, done = () => {}) {
    if (settings.busy) return;
    Object.assign(settings, { busy: true, saved: '', refused: null });
    render();
    try {
      const value = await call(`settings_${kind}`, args);
      if (value.state === 'done') done();
      else settings.refused = { row, reason: value.reason || M.error_not_found };
    } catch (error) {
      settings.refused = { row, reason: failure(error) };
    }
    settings.busy = false;
    if (inSettings()) enterSettings();
  }
  // 一覧で名前の下に出す、今の値
  function settingNow({ rows: [first] }) {
    if (first.type === 'choice') return (first.options.find(({ id }) => id === first.value) || {}).label || '';
    if (first.type !== 'model') return '';
    const { label = '' } = first.connections.find(({ id }) => id === first.connection) || {};
    return [label, first.model].filter(Boolean).join(' · ');
  }
  function renderSettings(view) {
    const at = route().get('s');
    const shown = settings && settings.sections && settings.sections.find(({ id }) => id === at);
    setTitle(shown ? shown.title : M.settings);
    if (!settings) return;
    if (settings.error) return view.append(el('p', 'lead', settings.error));
    if (!settings.sections) return showLoading(view);
    if (!shown) {
      settings.saved = '';
      const box = el('div', 'rows');
      box.append(...settings.sections.map((part) => listRow({ lead: iconFace(SETTINGS_ICONS[part.id] || 'settings'), name: part.title, sub: settingNow(part), to: { v: 'settings', s: part.id }, tag: icon('chevron'), className: 'agent-row' })));
      view.append(box, el('p', 'field-note add-note settings-mac', M.settings_on_mac));
      return;
    }
    if (settings.saved === at) {
      const note = el('p', 'field-note add-note', M.settings_saved);
      note.setAttribute('role', 'status');
      view.append(note);
    }
    const form = el('div', 'def-form settings-form');
    for (const row of shown.rows) settingRow(form, row);
    view.append(form);
    return undefined;
  }
  function settingError(view, id) {
    if (!settings.refused || settings.refused.row !== id) return;
    const node = el('p', 'field-error', settings.refused.reason);
    node.setAttribute('role', 'alert');
    view.append(node);
  }
  function settingField(view, label, control) {
    const wrap = el('label', 'field');
    wrap.append(el('span', 'field-name', label), control);
    view.append(wrap);
  }
  function settingRow(view, row) {
    const set = (value) => setSetting('set', { row: row.id, value }, row.id, () => { if (row.id === 'language') window.location.reload(); });
    if (row.type === 'note') view.append(el('p', 'field-note setting-note', row.text));
    else if (row.type === 'place') view.append(el('h3', 'section-title', row.text));
    else if (row.type === 'switch') {
      const wrap = el('label', 'row agent-row switch-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', row.label));
      if (row.note) text.append(el('span', 'row-sub', row.note));
      const input = el('input', 'switch');
      input.type = 'checkbox';
      input.setAttribute('role', 'switch');
      input.checked = row.on;
      input.disabled = row.disabled || settings.busy;
      input.addEventListener('change', () => { row.on = input.checked; set(input.checked); });
      wrap.append(text, input);
      view.append(wrap);
      settingError(view, row.id);
    } else if (row.type === 'choice') {
      settingField(view, row.label, picker(row.options, row.value, (value) => { row.value = value; set(value); }, settings.busy));
      settingError(view, row.id);
    } else if (row.type === 'number') {
      const saved = row.value === null ? '' : String(row.value);
      const input = el('input', `when-input setting-${row.id}`);
      Object.assign(input, { type: 'text', inputMode: 'numeric', autocomplete: 'off', placeholder: row.hint, value: row.id in settings.typed ? settings.typed[row.id] : saved });
      const save = iconButton('secondary', 'check', M.save, () => setSetting('set', { row: row.id, value: input.value ? Number(input.value) : null }, row.id, () => { delete settings.typed[row.id]; settings.saved = route().get('s'); }));
      const ready = () => { save.disabled = settings.busy || input.value === saved; };
      input.addEventListener('input', () => {
        const digits = input.value.replace(/[^0-9]/g, '').slice(0, 12);
        if (digits !== input.value) input.value = digits;
        settings.typed[row.id] = digits;
        ready();
      });
      settingField(view, row.label, input);
      settingError(view, row.id);
      ready();
      view.append(save);
    } else if (row.type === 'model') {
      const name = pickName(row);
      const pick = settings.picks[name];
      if (!pick.form.connections.length) return void view.append(el('p', 'field-note setting-note', M.def_no_connection));
      const save = iconButton('secondary', 'check', M.save, () => setSetting('model', { judge: row.judge, ...pick.draft }, name, () => { pick.base = JSON.stringify(pick.draft); settings.saved = route().get('s'); }));
      const ready = () => { save.disabled = settings.busy || JSON.stringify(pick.draft) === pick.base || Boolean(pick.draft.connection && !pick.draft.model); };
      connectionFields(view, pick, pick, (key, value) => { pick.draft[key] = value; ready(); });
      settingError(view, name);
      ready();
      view.append(save);
    } else if (row.type === 'hosts') hostRows(view, row);
    else if (row.type === 'check_plugins') {
      const again = iconButton('secondary', 'reload', row.busy ? M.plugins_checking : M.plugins_reload, () => setSetting('plugins', {}, 'plugins'));
      again.disabled = row.busy || settings.busy;
      settingError(view, 'plugins');
      view.append(again);
      // 読み終わるまで、少しずつ待って読み直す
      if (row.busy && !settings.waiting) settings.waiting = setTimeout(() => { settings.waiting = 0; if (inSettings()) enterSettings(); }, MODELS_WAIT_MS);
    } else if (row.type === 'problem') {
      const card = el('section', 'card setting-problem');
      card.append(el('div', 'usage-name', row.text), ...row.lines.map((line) => el('p', line.error ? 'field-error' : 'field-note', line.text)));
      view.append(card);
    }
    return undefined;
  }
  function hostRows(view, row) {
    const rows = el('div', 'rows');
    const line = (host, tail) => {
      const node = el('div', 'row agent-row add-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', host));
      node.append(text, tail);
      return node;
    };
    rows.append(...row.fixed.map((host) => line(host, el('span', 'badge', M.browser_hosts_default))), ...row.hosts.map((host) => {
      const remove = iconButton('tool-button', 'trash', M.browser_hosts_remove, () => setSetting('host', { host, on: false }, 'hosts'));
      remove.setAttribute('aria-label', `${M.browser_hosts_remove}: ${host}`);
      remove.disabled = settings.busy;
      return line(host, remove);
    }));
    view.append(rows);
    const input = el('input', 'when-input setting-host');
    Object.assign(input, { type: 'text', inputMode: 'url', autocapitalize: 'off', autocomplete: 'off', spellcheck: false, placeholder: M.browser_hosts_placeholder, value: settings.typed.host || '' });
    input.setAttribute('aria-label', M.browser_hosts_placeholder);
    const add = iconButton('secondary', 'add', M.browser_hosts_add, () => setSetting('host', { host: input.value.trim(), on: true }, 'hosts', () => { settings.typed.host = ''; }));
    const ready = () => { add.disabled = settings.busy || !input.value.trim(); };
    input.addEventListener('input', () => { settings.typed.host = input.value; ready(); });
    ready();
    const box = el('div', 'field');
    box.append(input);
    view.append(box);
    settingError(view, 'hosts');
    view.append(add);
  }
  function meErrorAt(view) {
    const node = el('p', 'field-error', me.refused.reason);
    node.setAttribute('role', 'alert');
    view.append(node);
  }
  function stampSection(view, value) {
    view.append(el('h3', 'section-title', M.stamps_title), el('p', 'field-note add-note', M.stamps_note));
    const rows = el('div', 'rows');
    for (const stamp of value.stamps) {
      const row = el('div', 'row agent-row add-row');
      const text = el('span', 'row-text');
      text.append(el('span', 'row-name', stamp.name), el('span', 'row-sub', stamp.meaning));
      const remove = iconButton('tool-button', 'trash', M.stamp_delete, () => { if (window.confirm(M.me_stamp_confirm.replace('{name}', stamp.name))) meAct('remove_stamp', { name: stamp.name }, ''); });
      remove.disabled = me.busy;
      remove.setAttribute('aria-label', `${M.stamp_delete}: ${stamp.name}`);
      row.append(stampMark(stamp.name), text, remove);
      rows.append(row);
    }
    view.append(rows);
    const { stamp } = me;
    const form = el('div', 'def-form');
    form.append(el('span', 'field-name me-add-title', M.me_stamp_add));
    const pick = iconButton('tool-button', 'image', M.stamp_image, () => pickPicture((data, url) => { Object.assign(stamp, { data, url }); if (inMe()) render(); }));
    const shown = el('div', 'me-tools');
    if (stamp.url) {
      const image = el('span', 'stamp me-stamp');
      paint(image, stamp.url);
      shown.append(image);
    }
    shown.append(pick);
    form.append(shown);
    const add = iconButton('secondary', 'add', M.stamp_add_button, () => meAct('add_stamp', { name: stamp.name.trim(), meaning: stamp.meaning.trim(), data: stamp.data }, M.stamp_added.replace('{name}', stamp.name.trim()), () => { me.stamp = newStamp(); }));
    const ready = () => { add.disabled = me.busy || !stamp.data || !stamp.name.trim(); };
    for (const [key, label] of [['name', M.stamp_name], ['meaning', M.stamp_meaning]]) {
      const input = el('input', `when-input me-stamp-${key}`);
      input.value = stamp[key];
      input.autocomplete = 'off';
      input.addEventListener('input', () => { stamp[key] = input.value; ready(); });
      const wrap = el('label', 'field');
      wrap.append(el('span', 'field-name', label), input);
      form.append(wrap);
    }
    if (me.refused && (me.refused.field === 'image' || (me.refused.field === 'name' && stamp.data))) meErrorAt(form);
    ready();
    form.append(add);
    view.append(form);
  }

  // ---- 投稿 ----
  const LANG = M.lang;
  const clockText = (secs) => new Date(secs * 1000).toLocaleTimeString(LANG, { hour: '2-digit', minute: '2-digit' });
  const dayMark = (secs) => new Date(secs * 1000).toDateString();
  function dayText(secs) {
    const date = new Date(secs * 1000);
    const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(date).setHours(0, 0, 0, 0)) / 86400000);
    if (days === 0) return M.today;
    if (days === 1) return M.yesterday;
    const year = date.getFullYear() === new Date().getFullYear() ? {} : { year: 'numeric' };
    return date.toLocaleDateString(LANG, { ...year, month: 'long', day: 'numeric', weekday: 'short' });
  }
  // 一覧の行の時刻（今日なら時刻、ほかの日は日付）
  function whenText(secs) {
    if (!secs) return '';
    if (dayMark(secs) === dayMark(Date.now() / 1000)) return clockText(secs);
    const old = new Date(secs * 1000).getFullYear() !== new Date().getFullYear();
    return new Date(secs * 1000).toLocaleDateString(LANG, old ? { year: 'numeric', month: 'numeric', day: 'numeric' } : { month: 'numeric', day: 'numeric' });
  }

  // 日付の線が無い所の時刻（今日でなければ日付も添える）
  const momentText = (secs) => (!secs || dayMark(secs) === dayMark(Date.now() / 1000) ? clockText(secs) : `${whenText(secs)} ${clockText(secs)}`);
  const inThread = () => Boolean(conversation) && conversation.kind === 'thread';

  // Markdown の部品（chat.js の Chat.blocks）を要素にする。字はすべて textContent で入れる
  const MARKS = { bold: 'strong', italic: 'em', strike: 's' };
  // 本文の中のファイルのパス。パスらしい字の並びを Mac に渡し、実在すると分かった物だけを押せるようにする（Mac の本文のリンクと
  // 同じ決まり）。答えはフォルダの持ち主と字の並びごとに持ち、無かった物は少しあとに聞き直す（エージェントがあとで作ることがある）
  const PATH = /(?:~?\/)?[\p{L}\p{N}\p{M}_@+%~.-]+(?:\/[\p{L}\p{N}\p{M}_@+%~.-]+)*\.[A-Za-z][A-Za-z0-9]{0,9}(?::\d+(?::\d+)?|#L\d+(?:-L?\d+)?)?(?![A-Za-z0-9])/gu;
  const PATH_AGAIN_MS = 10000;
  const paths = new Map();
  const askingPaths = new Map();
  let pathOwner = null;
  function pathNode(node, text) {
    const owner = pathOwner;
    if (!owner) return node;
    const known = paths.get(`${owner} ${text}`);
    if (known && known.hit) return openPath(node, owner, known.hit);
    if (known && performance.now() - known.at < PATH_AGAIN_MS) return node;
    if (!askingPaths.size) setTimeout(askPaths, 0);
    if (!askingPaths.has(owner)) askingPaths.set(owner, new Map());
    const waiting = askingPaths.get(owner);
    waiting.set(text, [...(waiting.get(text) || []), node]);
    return node;
  }
  function openPath(node, owner, hit) {
    node.classList.add('md-path');
    node.setAttribute('role', 'link');
    node.tabIndex = 0;
    const open = () => go(hit.line ? { a: owner, f: hit.path, l: hit.line } : { a: owner, f: hit.path });
    node.addEventListener('click', open);
    node.addEventListener('keydown', (event) => { if (event.key === 'Enter') open(); });
    return node;
  }
  const PATHS_AT_ONCE = 100;
  async function askPaths() {
    const asked = [...askingPaths];
    askingPaths.clear();
    if (!connected()) return;
    for (const [owner, waiting] of asked) {
      const texts = [...waiting.keys()].slice(0, PATHS_AT_ONCE);
      let found = [];
      try { ({ found } = await call('find_files', { agent: owner, paths: texts })); } catch { continue; }
      for (const text of texts) {
        const hit = found.find((one) => one.text === text) || null;
        paths.set(`${owner} ${text}`, { hit, at: performance.now() });
        if (hit) for (const node of waiting.get(text)) openPath(node, owner, hit);
      }
    }
  }
  // 地の文の中のパスらしい所を分ける（URL の途中や、区切りの無い名前だけの物は拾わない）
  function textNodes(text) {
    if (!pathOwner || !text.includes('/')) return [document.createTextNode(text)];
    const nodes = [];
    let from = 0;
    for (const match of text.matchAll(PATH)) {
      if (!match[0].includes('/') || /[A-Za-z0-9_@+%~.:/\\-]/.test(text[match.index - 1] || '')) continue;
      if (match.index > from) nodes.push(document.createTextNode(text.slice(from, match.index)));
      nodes.push(pathNode(el('span', '', match[0]), match[0]));
      from = match.index + match[0].length;
    }
    if (from < text.length || !nodes.length) nodes.push(document.createTextNode(text.slice(from)));
    return nodes;
  }
  // メンションした相手がエージェントなら、押すと会話を開く
  function atNode(part) {
    const member = !part.me && conversation && (conversation.members || []).find(({ name }) => `@${name}` === part.text);
    if (!member || !list || !agentsOf().some(({ agent }) => agent.key === member.key)) return el('span', part.me ? 'md-at me' : 'md-at', part.text);
    return button('md-at opens', part.text, () => go({ a: member.key }));
  }
  function inlineNodes(parts) {
    return parts.flatMap((part) => {
      if (part.t === 'text') return textNodes(part.text);
      if (part.t === 'code') return /[./]/.test(part.text) && part.text.length < 1000 ? pathNode(el('code', 'md-code', part.text), part.text) : el('code', 'md-code', part.text);
      if (part.t === 'at') return atNode(part);
      if (part.t === 'link') {
        const link = el('a', 'md-link');
        link.href = part.href;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        link.append(...inlineNodes(part.in));
        return link;
      }
      const node = el(MARKS[part.t]);
      node.append(...inlineNodes(part.in));
      return node;
    });
  }
  // Markdown の段 1 つの要素
  function blockNode(block) {
    if (block.t === 'pre') return el('pre', 'md-pre', block.text);
    if (block.t === 'rule') return el('hr', 'md-rule');
    if (block.t === 'table') {
      const wrap = el('div', 'md-table');
      const table = el('table');
      block.rows.forEach((row, index) => {
        const line = el('tr');
        for (const cell of row) {
          const node = el(index ? 'td' : 'th');
          node.append(...inlineNodes(cell));
          line.append(node);
        }
        table.append(line);
      });
      wrap.append(table);
      return wrap;
    }
    const node = el('div', `md-${block.t}`);
    if (block.t === 'item') {
      node.classList.add(`deep-${block.depth}`);
      const mark = el('span', 'md-mark', 'done' in block ? (block.done ? '☑' : '☐') : block.mark);
      const inner = el('span', 'md-in');
      inner.append(...inlineNodes(block.in));
      node.append(mark, inner);
    } else node.append(...inlineNodes(block.in));
    return node;
  }
  function markdown(text, who) {
    const body = el('div', 'msg-text md');
    body.append(...Chat.blocks(text, who).map(blockNode));
    return body;
  }
  // 書いている途中の返事: 変わった段から後ろだけを作り直す（読み終えた段の、選んでいる字と押している所が消えない）
  function growMarkdown(body, before, after, who) {
    const old = Chat.blocks(before, who).map((block) => JSON.stringify(block));
    const blocks = Chat.blocks(after, who);
    let same = 0;
    while (same < old.length && same < blocks.length && old[same] === JSON.stringify(blocks[same])) same += 1;
    while (body.childNodes.length > same) body.lastChild.remove();
    body.append(...blocks.slice(same).map(blockNode));
  }

  // 投稿に添えた画像。見える所に来たら 1 枚ずつ頼む（伝文の数の上限に当たらないよう、間をあける）。高さは先に決めておく
  const IMAGE_GAP_MS = 250;
  const IMAGES_KEPT = 60;
  const pictures = new Map();
  const wantedPictures = [];
  let loadingPicture = false;
  const watcher = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      watcher.unobserve(entry.target);
      wantedPictures.push(entry.target);
    }
    loadPictures();
  }, { rootMargin: '300px' });
  // 覚える鍵。中身が変わると version も変わるので、撮り直した画像と、あとからできた画像を読み直す
  const pictureKey = ({ path, version }) => `${version || ''} ${path}`;
  function keepPicture(path, key, url) {
    // 同じファイルの前の中身は、もう使わない
    for (const old of [...pictures.keys()]) if (old.slice(old.indexOf(' ') + 1) === path) pictures.delete(old);
    pictures.set(key, url);
  }
  async function fetchPicture(path, key) {
    const data = await call('read_file', { path });
    const url = data.kind === 'image' ? `data:${data.mime};base64,${data.data}` : '';
    keepPicture(path, key, url);
    if (pictures.size > IMAGES_KEPT) pictures.delete(pictures.keys().next().value);
    return url;
  }
  async function loadPictures() {
    if (loadingPicture) return;
    loadingPicture = true;
    for (let node; connected() && (node = wantedPictures.shift());) {
      const { path, picture } = node.dataset;
      if (!node.isConnected || !isPosts(opened())) continue;
      if (!pictures.has(picture)) {
        try {
          await fetchPicture(path, picture);
        } catch (error) {
          if (error.message === 'offline') { wantedPictures.unshift(node); break; }
          keepPicture(path, picture, '');
        }
        await new Promise((resolve) => { setTimeout(resolve, IMAGE_GAP_MS); });
      }
      showPicture(node);
    }
    loadingPicture = false;
  }
  function showPicture(node) {
    const url = pictures.get(node.dataset.picture);
    if (url === undefined) return watcher.observe(node);
    if (!url) return node.replaceChildren(el('span', 'picture-note', M.post_image_missing));
    const image = el('img');
    image.alt = '';
    image.src = url;
    return node.replaceChildren(image);
  }
  function postFiles(files) {
    const box = el('div', 'post-files');
    const images = files.filter((shown) => shown.image);
    if (images.length) {
      const row = el('div', 'pictures');
      const items = images.map((shown) => {
        const key = pictureKey(shown);
        return { name: shown.name, path: shown.path, shown: () => pictures.get(key) || '', load: () => fetchPicture(shown.path, key) };
      });
      for (const [index, shown] of images.entries()) {
        shownNames.set(shown.path, shown.name);
        // 出せない画像は、理由が出るファイルの画面で開く
        const node = button('picture', undefined, () => (pictures.get(node.dataset.picture) === '' ? go({ a: opened(), f: shown.path }) : openViewer(items, index)));
        node.setAttribute('aria-label', M.image_open);
        node.dataset.path = shown.path;
        node.dataset.picture = pictureKey(shown);
        node.append(icon('image'));
        // Mac がファイルを確かめ終えると、version の付いた行が届く
        if (!shown.checking) showPicture(node);
        row.append(node);
      }
      box.append(row);
    }
    for (const shown of files.filter((other) => !other.image)) box.append(fileCard(shown));
    return box;
  }

  // 投稿への操作を頼む。断られたら、わけを入力欄の下に出す。済んだら真
  const postCall = (kind, args) => placeCall(kind, args);
  async function placeCall(kind, args) {
    const key = opened();
    let reason = M.post_gone;
    try {
      const value = await call(`post_${kind}`, { agent: key, ...args }, args.card ? Answer.REPLY_MS : 0);
      if (value.state === 'done' || value.state === 'text') return value;
      if (value.state === 'refused') reason = value.reason;
    } catch (error) {
      reason = failure(error);
    }
    // 集めた一覧には入力欄が無いので、ダイアログで知らせる
    if (isView(key)) window.alert(reason);
    notices.set(key, reason);
    drawComposer();
    return null;
  }
  // 付けたスタンプ { row, name }。Mac から届いて描くときに 1 度だけ弾ませる
  let popping = null;
  const react = (entry, name) => {
    const mine = (entry.stamps || []).some((stamp) => stamp.name === name && stamp.mine);
    popping = mine ? null : { row: entry.row, name };
    return postCall('react', { post: entry.row, stamp: name, on: !mine }).then((done) => { if (!done) popping = null; });
  };

  // 投稿に付いた、答えを待つカード・答えたカード・記録
  function postCard(entry) {
    const { card } = entry;
    if (card.state === 'permission' || card.state === 'question') {
      const one = cards.of(opened(), card.id, true);
      const reply = async (kind, args) => {
        if (!Answer.begin(one)) return;
        redraw();
        // 印は card で送る（id は頼みの番号の欄で、上書きすると Mac に届かない）
        const value = await postCall(kind, { post: entry.row, card: card.id, ...args });
        // 失敗の理由は、投稿へのほかの操作と同じく入力欄の下に出る
        if (value) Answer.settled(one, value, '');
        else Answer.failed(one, '', false);
        redraw();
      };
      const node = card.state === 'permission'
        ? permissionCard(card, one, (answer) => reply('permission', answer), () => call('post_card_text', { agent: opened(), post: entry.row, card: card.id }, Answer.REPLY_MS))
        : questionCard(card, one, (answers) => reply('question', { answers }));
      return showAnswer(node, one);
    }
    const node = el('div', `card-done${card.undelivered ? ' undelivered' : card.declined ? ' declined' : ''}`);
    const head = el('div', 'card-done-head');
    head.append(icon(card.state === 'log' ? 'crown' : card.undelivered ? 'warning' : card.declined ? 'error_circle' : 'check_circle'), el('span', '', card.title));
    node.append(head);
    if (card.text) node.append(el('div', 'card-done-text', card.text));
    for (const row of card.rows || []) node.append(el('div', 'card-done-row', row));
    return node;
  }

  // 開いているチャンネルの名前（本文のメンションの見分け）
  const whoNow = () => ({ names: ((conversation && conversation.members) || []).map((member) => member.name), me: list ? list.me.name : '' });
  function postRow(entry) {
    // スレッドの根の投稿は、本文を幅いっぱいに出す
    const node = el('div', `msg post${entry.joined ? ' joined' : ''}${entry.root ? ' first' : ''}`);
    const { from } = entry;
    const side = el('div', 'post-side');
    if (entry.joined) side.append(el('span', 'post-hour', clockText(entry.time)));
    else if (entry.deleted) side.append(icon('trash'));
    else if (from.key === 'user' || !agentsOf().some(({ agent }) => agent.key === from.key)) side.append(face(from.key, from.name));
    else {
      const open = button('face-button', undefined, () => go({ a: from.key }));
      open.setAttribute('aria-label', from.name);
      open.append(face(from.key, from.name));
      side.append(open);
    }
    const main = el('div', 'post-main');
    if (!entry.joined && !entry.deleted) {
      const head = el('div', 'post-head');
      head.append(el('span', 'post-name', from.name), el('span', 'post-time', inThread() ? momentText(entry.time) : clockText(entry.time)));
      main.append(head);
    }
    if (entry.deleted) main.append(el('div', 'post-deleted', M.post_deleted));
    if (entry.quote) main.append(quoteBox(entry.quote));
    if (entry.text) {
      // ファイルのパスは、書いたエージェントの作業フォルダ（人の投稿はチャンネルのフォルダ）で探す
      pathOwner = from.key !== 'user' && agentsOf().some(({ agent }) => agent.key === from.key) ? from.key : opened();
      const body = markdown(entry.text, whoNow());
      pathOwner = null;
      if (entry.edited) body.append(el('span', 'post-edited', M.post_edited));
      main.append(body);
      if (entry.cut) {
        const more = button('post-more', M.post_more, async () => {
          const value = await postCall('text', { post: entry.row });
          if (value) wholes.set(entry.row, value.text);
          render();
        });
        main.append(more);
      }
    }
    if (entry.translation) main.append(translationBox(entry));
    if (entry.files) main.append(postFiles(entry.files));
    if (entry.card) main.append(postCard(entry));
    if (entry.saved) {
      const mark = el('div', 'post-saved');
      mark.append(icon('bookmark'), el('span', '', [M.saved_kind, entry.remind ? remindText(entry.remind) : ''].filter(Boolean).join(' · ')));
      main.prepend(mark);
    }
    if (entry.stamps) {
      const row = el('div', 'stamps');
      for (const stamp of entry.stamps) {
        const chip = button(stamp.mine ? 'stamp-chip mine' : 'stamp-chip', undefined, (event) => { markTap(event); react(entry, stamp.name); });
        if (stamp.mine && popping && popping.row === entry.row && popping.name === stamp.name) {
          chip.classList.add('pop');
          popping = null;
        }
        chip.setAttribute('aria-pressed', String(stamp.mine));
        chip.setAttribute('aria-label', `${stampLabel(stamp.name)} ${stamp.count}（${stamp.by}）`);
        chip.append(stampMark(stamp.name), el('span', '', String(stamp.count)));
        row.append(chip);
      }
      const add = button('stamp-chip add', undefined, () => openRowMenu(entry.row, null, add));
      add.setAttribute('aria-label', M.stamp_add);
      add.append(icon('add_stamp'));
      row.append(add);
      main.append(row);
    }
    if (entry.replies) {
      const thread = button(`replies${entry.replies.unread ? ' unread' : ''}`, undefined, () => openThread(entry.row));
      thread.append(...entry.replies.faces.map((key) => face(key, '', 'face tiny')), ...(entry.thread_name ? [el('span', 'replies-name', entry.thread_name)] : []), el('span', 'replies-count', repliesText(entry.replies.count)), el('span', 'replies-time', momentText(entry.replies.last)));
      if (entry.replies.unread) thread.append(el('span', 'sr-only', M.unread));
      main.append(thread);
    }
    for (const line of entry.quiet || []) main.append(el('div', 'post-quiet', line));
    node.append(side, main);
    if (!entry.deleted) main.append(rowButton(entry));
    return node;
  }
  // 「すべて表示」でもらった全文（投稿の ID ごと。会話を移ると捨てる）
  const wholes = new Map();
  const repliesText = (count) => (count === 1 ? M.replies_one : M.replies.replace('{n}', count));
  const openThread = (root) => go({ a: `thread:${opened().split(':')[1]}:${root}` });

  function dividerRow(entry) {
    const text = { day: () => dayText(entry.time), fresh: () => M.unread_line, split: () => (entry.count ? repliesText(entry.count) : '') }[entry.kind]();
    const node = el('div', `divider ${entry.kind}`);
    node.append(el('span', '', entry.skipped ? `${text}（${M.omitted.replace('{n}', entry.skipped)}）` : text));
    return node;
  }

  // 集めた一覧の 1 行（スレッド・自分に向いた物・後で見る）
  function viewRow(entry) {
    const { from } = entry;
    const kinds = { await: ['warning', M.inbox_kind_await], mention: ['at', M.inbox_kind_mention], stamp: ['add_stamp', M.inbox_kind_stamp], later: ['bookmark', M.saved_kind], search: [null, ''] };
    const to = entry.post ? { a: entry.open, m: entry.post } : { a: entry.open };
    // 開く所の無い行（アーカイブしたチャンネルの投稿）は、見せるだけ
    const node = el(entry.open ? 'a' : 'div', `news${entry.unread ? ' strong' : ''}`);
    if (entry.open) {
      node.href = `#${new URLSearchParams(to)}`;
      node.addEventListener('click', (event) => { event.preventDefault(); go(to); });
    }
    const lead = el('div', 'news-lead');
    if (entry.kind === 'news') {
      const [name] = kinds[entry.what];
      lead.append(from ? face(from.key, from.name) : el('span', 'face'));
      if (name) {
        const mark = el('span', `news-kind ${entry.what}`);
        mark.append(entry.stamp ? stampMark(entry.stamp) : icon(name));
        lead.append(mark);
      }
    } else lead.append(from ? face(from.key, from.name) : el('span', 'face'));
    const text = el('div', 'news-text');
    const head = el('div', 'news-head');
    const place = entry.kind === 'news' ? [kinds[entry.what][1], entry.where].filter(Boolean).join(' · ') : entry.where;
    head.append(el('span', 'news-where', place), el('span', 'news-time', whenText(entry.time)));
    text.append(head);
    if (entry.kind === 'thread') {
      text.append(el('div', 'news-title', entry.title));
      if (from) text.append(el('div', 'news-body', `${from.name}: ${entry.text}`));
      text.append(el('div', 'news-foot', repliesText(entry.count)));
    } else {
      if (from) text.append(el('div', 'news-title', from.name));
      text.append(el('div', 'news-body', entry.text || kinds[entry.what][1]));
    }
    node.append(lead, text);
    if (entry.what === 'later') {
      if (entry.done) node.classList.add('done');
      const state = entry.done ? M.saved_done_note : entry.remind ? remindText(entry.remind) : '';
      if (state) text.append(el('div', 'news-foot', state));
      const more = button('queue-remove', undefined, (event) => { event.preventDefault(); event.stopPropagation(); markTap(event); laterSheet(entry); });
      more.append(icon('more'));
      more.setAttribute('aria-label', M.saved_menu);
      node.append(more);
    } else if (entry.mentions) node.append(el('span', 'count', String(entry.mentions)));
    else if (entry.unread) {
      const dot = el('span', 'news-dot');
      dot.append(el('span', 'sr-only', M.unread));
      node.append(dot);
    }
    return node;
  }

  const remindText = (at) => M.saved_remind_note.replace('{time}', momentText(at));
  // 「後で見る」の行の操作
  const laterCall = (entry, kind, args = {}) => placeCall(kind, { agent: entry.open, post: entry.post, ...args });
  function laterSheet(entry) {
    openSheet(entry.from ? entry.from.name : M.saved_kind, [
      sheetRow('check', entry.done ? M.saved_undo : M.saved_done, () => laterCall(entry, 'done', { on: !entry.done })),
      sheetRow('bell', M.saved_remind, () => remindSheet((at) => laterCall(entry, 'remind', { at }))),
      ...(entry.remind ? [sheetRow('close', M.saved_remind_cancel.replace('{time}', momentText(entry.remind)), () => laterCall(entry, 'remind', { at: null }))] : []),
      sheetRow('trash', M.saved_remove, () => laterCall(entry, 'save', { on: false })),
    ]);
  }
  const remindSheet = (pick) => timeSheet(M.saved_remind, M.saved_remind_custom_set, pick);

  // 受信箱の「すべて」と「未読のみ」
  const UNREAD_KEY = 'tanacode-ex-inbox-unread';
  let unreadOnly = false;
  try { unreadOnly = localStorage.getItem(UNREAD_KEY) === '1'; } catch { /* 使えない */ }
  function inboxFilter() {
    const box = el('div', 'filters');
    box.append(...[[false, M.inbox_all], [true, M.inbox_unread]].map(([only, name]) => {
      const node = button('filter-chip', name, () => {
        unreadOnly = only;
        try { localStorage.setItem(UNREAD_KEY, only ? '1' : ''); } catch { /* 使えない */ }
        render();
      });
      node.setAttribute('aria-pressed', String(unreadOnly === only));
      return node;
    }));
    return box;
  }

  // ---- 翻訳 ----
  // 訳した文（行の名前ごと。{ text, error, loading }）。訳すのは Mac で、終わるまで聞き直す
  const translations = new Map();
  const TRANSLATE_POLL_MS = 700;
  const translated = (entry) => (entry.row && translations.has(entry.row) ? { ...entry, translation: translations.get(entry.row) } : entry);
  // かなの無い文だけに出す（日本語の文は訳さない）
  const translates = (entry) => Boolean(conversation && conversation.translates && entry.text && !/[\u3040-\u30ff]/.test(entry.text));
  async function translate(row, retry = false) {
    const key = opened();
    translations.set(row, { loading: true });
    render();
    let shown = null;
    for (let first = true; !shown; first = false) {
      if (!first) await new Promise((resolve) => { setTimeout(resolve, TRANSLATE_POLL_MS); });
      if (opened() !== key) { translations.delete(row); return; }
      try {
        const value = await call('talk_translate', { agent: key, row, retry: retry && first });
        if (value.state === 'ready') shown = { text: value.text };
        else if (value.state !== 'loading') shown = { error: value.reason || M.error_not_found };
      } catch (error) { shown = { error: failure(error) }; }
    }
    translations.set(row, shown);
    render();
  }
  function translationBox(entry) {
    const { loading, text, error } = entry.translation;
    const box = el('div', 'translation');
    const head = el('div', 'translation-head');
    head.append(el('span', '', M.translate_label));
    if (error) head.append(button('tool-button', M.translate_retry, () => translate(entry.row, true)));
    if (!loading) head.append(button('tool-button', M.close, () => { translations.delete(entry.row); render(); }));
    box.append(head, el('div', loading || error ? 'translation-note' : 'translation-text', loading ? M.translate_loading : error || text));
    return box;
  }

  // 「ここから未読」の線（開いたときの最初の未読に引き、離れるまで動かさない）と、読んだと知らせた最後の投稿
  let freshLine = null;
  let seenUpTo = null;
  function arranged(c) {
    if (!c.kind) {
      // 「字を選ぶ」の間の返事は、選んだ所を文の位置で引用できるように、Markdown を解かずに出す
      const items = c.items.map((entry) => translated(picking && entry.kind === 'assistant' && entry.row === pickedFrom ? { ...entry, raw: true } : entry));
      // 返事を書いている途中の行は、書き終えたら作り直す（図を描くため）
      const last = items[items.length - 1];
      if (c.busy && last && last.kind === 'assistant') items[items.length - 1] = { ...last, live: true };
      return Chat.arrangeDirect(items);
    }
    if (c.kind === 'view') return c.key === 'view:inbox' && unreadOnly ? c.items.filter((entry) => entry.unread) : c.items;
    if (!freshLine || freshLine.key !== c.key) freshLine = { key: c.key, id: c.unread };
    const items = c.items.map((entry) => translated(wholes.has(entry.row) ? { ...entry, text: wholes.get(entry.row), cut: false } : entry));
    const thread = c.kind === 'thread' ? { count: c.replies, skipped: c.skipped } : null;
    if (thread && items.length) items[0] = { ...items[0], root: true };
    return Chat.arrange(items, { day: dayMark, fresh: freshLine.id, thread });
  }
  // 一番下まで見えていて、画面が前に出ていれば、最後の投稿まで読んだと知らせる（Mac の画面と同じ決まり）
  function markSeen() {
    const c = conversation;
    if (!c || !shell || shell.key !== c.key || inPanel() || !isPosts(c.key) || !c.unread || !c.last) return;
    if (document.visibilityState !== 'visible' || !nearBottom() || seenUpTo === c.last || !connected()) return;
    seenUpTo = c.last;
    call('post_read', { agent: c.key, post: c.last }).catch(() => { seenUpTo = null; });
  }
  // 端の近くまで送ったら、続きを頼む（件が増えて届くまでは、頼み直さない）
  const MORE_STEP = 50;
  let asked = null;
  function askMore() {
    const c = conversation;
    if (!c || !c.more || !shell || shell.key !== c.key || inPanel() || !connected() || holding) return;
    const near = c.kind === 'view' ? pageEnd() - window.scrollY < 600 : window.scrollY < 600;
    if (!near || (asked && asked.key === c.key && asked.count === c.items.length)) return;
    asked = { key: c.key, count: c.items.length };
    depths.set(c.key, c.items.length + MORE_STEP);
    sendOpen();
  }

  // ---- 会話 ----
  // エージェントとの会話の発言（投稿と同じ見た目。label は接続とモデル）
  function said(entry, key, name, label) {
    const node = el('div', `msg post ${entry.kind}${entry.joined ? ' joined' : ''}`);
    const side = el('div', 'post-side');
    const main = el('div', 'post-main');
    if (!entry.joined) {
      side.append(face(key, name));
      const head = el('div', 'post-head');
      head.append(el('span', 'post-name', name));
      if (label) head.append(el('span', 'post-tag', label));
      main.append(head);
    }
    node.append(side, main);
    return { node, main };
  }
  function item(entry, index) {
    switch (entry.kind) {
      case 'post': return postRow(entry);
      case 'day':
      case 'fresh':
      case 'split': return dividerRow(entry);
      case 'thread':
      case 'news': return viewRow(entry);
      case 'user': {
        const { node, main } = said(entry, 'user', list ? list.me.name : '');
        if (entry.quote) main.append(quoteBox(entry.quote));
        // 文を書かずにファイルだけを添えた依頼は、引用の箱だけを出す
        if (entry.text) main.append(el('div', 'msg-text', entry.text));
        if (entry.row) main.append(rowButton(entry));
        return node;
      }
      case 'assistant': {
        const { node, main } = said(entry, conversation.key, conversation.name, entry.label);
        // ファイルのパスは、押すと開ける
        pathOwner = conversation.key;
        let text;
        if (entry.raw) {
          text = el('div', 'msg-text');
          text.append(...textNodes(entry.text));
        // 書いている途中の返事の図は、書き終えてから描く
        } else text = entry.live ? markdown(entry.text, whoNow()) : previewOf(entry.text, conversation.key);
        pathOwner = null;
        main.append(text);
        if (entry.translation) main.append(translationBox(entry));
        if (entry.row) main.append(rowButton(entry));
        return node;
      }
      case 'thinking': {
        const node = el('details', 'tools thinking');
        node.open = openTools.has(index);
        node.addEventListener('toggle', () => { if (node.open) openTools.add(index); else openTools.delete(index); });
        const head = el('summary');
        head.append(icon('chevron'), el('span', '', M.thinking_done));
        node.append(head, el('div', 'tools-rows thinking-text', entry.text));
        return node;
      }
      case 'mention': {
        const node = el('div', 'msg mention');
        node.append(el('div', 'msg-label', entry.header), el('div', 'msg-text', entry.text));
        return node;
      }
      case 'files': return filesCard(entry);
      case 'notice': return el('div', entry.danger ? 'msg notice danger' : 'msg notice', entry.text);
      case 'tools': {
        const node = el('details', 'tools');
        node.open = openTools.has(index);
        node.addEventListener('toggle', () => { if (node.open) openTools.add(index); else openTools.delete(index); });
        const head = el('summary');
        head.append(icon('chevron'), el('span', '', M.operations.replace('{n}', entry.count)));
        const rows = el('div', 'tools-rows');
        rows.append(...entry.rows.map(toolRow));
        node.append(head, rows);
        return node;
      }
      default: return el('div');
    }
  }

  // ツールの 1 行（tanacode のツールのカードと同じ）。読んだ・書いたファイルは、行を押すとそのファイルを開く
  // （書いた物は最初に変わった行へ）。中身のある行は、右の山形で入力・差分・出力を開く（中身は開いたときに頼む）
  function toolRow(row) {
    const wrap = el('div', 'tool-row');
    const head = row.file
      ? button(`tool ${row.state} opens`, undefined, () => go(row.line ? { a: opened(), f: row.file, l: row.line } : { a: opened(), f: row.file }))
      : el('div', `tool ${row.state}`);
    head.append(el('span', 'tool-name', row.name), el('span', 'tool-summary', row.summary));
    if (row.file) head.title = `${M.tool_open}: ${row.file}`;
    wrap.append(head);
    if (!row.detail) return wrap;
    const shown = toolDetails.get(row.key);
    const toggle = button(shown ? 'tool-detail-toggle open' : 'tool-detail-toggle', undefined, () => toggleToolDetail(row.key, row.state));
    toggle.append(icon('chevron'));
    toggle.title = M.tool_detail;
    toggle.setAttribute('aria-label', M.tool_detail);
    toggle.setAttribute('aria-expanded', String(Boolean(shown)));
    wrap.append(toggle);
    if (!shown) return wrap;
    const body = el('div', 'tool-detail');
    if (shown.error) body.append(el('p', 'file-note', shown.error));
    else if (!shown.data) body.append(el('p', 'file-note', M.scm_loading));
    else appendToolDetail(body, shown.data);
    wrap.append(body);
    return wrap;
  }

  // ツールの行の中身（tanacode の ToolDetail と同じ並び: 入力（子エージェントへの委譲は「プロンプト」）・差分・結果
  // （失敗したら「エラー」で赤））。待ち受けが切った字は、tanacode と同じく改行のあとに「…（N 文字省略）」を足す
  function appendToolDetail(body, data) {
    const section = (label) => body.append(el('div', 'tool-section', label));
    const shown = (text, omitted) => (omitted ? `${text}\n${M.chars_omitted.replace('{n}', omitted)}` : text);
    if (data.input) {
      section(data.prompt ? M.tool_prompt : M.tool_input);
      body.append(el('pre', 'tool-pre', shown(data.input, data.input_omitted)));
    }
    if (data.diff && data.diff.lines.length) {
      section(M.tool_diff);
      appendDiff(body, data.diff);
    }
    if (data.output) {
      section(data.failed ? M.tool_error_output : M.tool_output);
      body.append(el('pre', data.failed ? 'tool-pre error' : 'tool-pre', shown(data.output, data.output_omitted)));
    }
  }

  // ツールの行の中身を頼む（key は行ごとに重ならない印、state は頼んだときの行の様子）。待つ間に閉じた・ほかの会話へ移ったら描かない
  async function loadToolDetail(key, state, shown) {
    shown.state = state;
    try {
      shown.data = await call('tool_detail', { row: key });
      shown.error = null;
    } catch (error) {
      shown.error = failure(error);
    }
    // 読み直した中身を描くよう、印を変える（会話の画面は、印の変わったまとまりだけを作り直す）
    shown.rev = (shown.rev || 0) + 1;
    if (toolDetails.get(key) === shown && !inPanel()) render();
  }

  // ツールの行の中身を開く・閉じる。開くときに頼み、開いている間は会話を描き直しても開いたまま。
  // 呼び出しの ID が会話の中で重なっても、押した行の中身が出るよう、行の印（key）で引く。
  // 頼みが失敗して理由を出しているときは、閉じずに 1 回押せば頼み直す
  function toggleToolDetail(key, state) {
    const current = toolDetails.get(key);
    if (current && !current.error) {
      toolDetails.delete(key);
      return render();
    }
    const shown = { data: null, error: null, state };
    toolDetails.set(key, shown);
    render();
    loadToolDetail(key, state, shown);
  }

  // 答えを待つカードの見出し: 種類のアイコンと題、下の段に脈打つ点と「返事を待っています」（Mac のカードと同じ）
  function askHead(name, title) {
    const head = el('div', 'ask-head');
    head.append(icon(name), el('h2', '', title), el('span', 'ask-dot'), el('span', 'ask-state', M.card_waiting));
    return head;
  }
  // 断る理由の書きかけ（カードの印ごと。カードを作り直しても残す）
  function reasonField(one, hint) {
    // 末尾の名前は、描き直したあとに打っていた欄へ戻る目印（render）
    const node = el('input', `other reason-${one.id}`);
    node.placeholder = hint;
    node.setAttribute('aria-label', hint);
    node.maxLength = 500;
    node.value = one.note;
    node.addEventListener('input', () => { one.note = node.value; });
    return node;
  }
  // 書いた理由（捨てるのは、Mac が受け取ってから）
  const reasonOf = (one) => one.note.trim() || undefined;

  // ファイルなどの画面へ移っていたら、その画面は描き直さない
  const redraw = () => { if (!inPanel()) render(); };
  // 回答を待つカード。出た直後（answer.js）と、同じ場所を続けて押した 2 回目（queue.js）は、ボタンに届けない
  function askSection(one) {
    const card = el('section', 'card ask');
    cards.show(one, performance.now());
    card.addEventListener('click', (event) => {
      if (!event.target.closest('button')) return;
      if (!cards.ready(one, event.timeStamp)) {
        event.preventDefault();
        event.stopPropagation();
      } else if (event.target.closest('.actions')) markTap(event);
    }, true);
    return card;
  }
  // 会話のカードに、送った回答の様子（失敗の理由・送っている間は押せない）を出す
  function showAnswer(card, state) {
    if (state.reason) card.insertBefore(el('p', 'field-error first', state.reason), card.querySelector('.actions'));
    if (state.busy) for (const control of card.querySelectorAll('button, input, textarea, select')) control.disabled = true;
    return card;
  }
  // 切って届いた確認の全文をもらう
  async function loadWhole(p, one, ask) {
    if (!Answer.fetch(p, one)) return;
    try {
      const value = await ask();
      if (value.state === 'text') Answer.fetched(one, value);
      else Answer.fetched(one, null, M.ask_gone);
    } catch (error) {
      Answer.fetched(one, null, failure(error));
    }
    redraw();
  }
  // ask: 全文を Mac に頼む
  function permissionCard(p, one, reply, ask) {
    const card = askSection(one);
    loadWhole(p, one, ask);
    const shown = one.whole || p;
    card.append(askHead('lock', p.title), el('div', 'ask-agent', p.agent));
    if (shown.description) card.append(el('p', 'lead', shown.description));
    card.append(el('pre', 'ask-body', shown.body));
    if (one.whole) card.append(el('p', 'ask-long', M.permission_long.replace('{n}', [...one.whole.body].length.toLocaleString())));
    else if (p.too_long) card.append(el('p', 'ask-long', M.permission_too_long));
    else if (one.missed) card.append(el('p', 'field-error first', M.permission_missed.replace('{reason}', one.missed)), iconButton('secondary ask-again', 'reload', M.permission_reload, () => { Answer.refetch(one); redraw(); }));
    else if (p.cut) card.append(el('p', 'ask-long', M.permission_loading));
    card.append(reasonField(one, M.deny_reason));
    const row = el('div', 'actions');
    const answer = (value) => reply({ reply: value, whole: Boolean(one.whole) });
    const allows = [iconButton('primary', 'check', M.allow, () => answer('allow'))];
    if (p.session) allows.push(iconButton('secondary', 'check', p.session, () => answer('session')));
    for (const node of allows) node.disabled = !Answer.allowable(p, one);
    row.append(...allows, iconButton('secondary quiet', 'close', M.deny, () => reply({ reply: 'deny', reason: reasonOf(one) })));
    card.append(row);
    return card;
  }

  // 質問の答えかけ（無ければ空で作る。カードも印も、この 1 つを見る）
  function draftOf(q, one) {
    one.answers ??= q.questions.map(() => ({ picked: [], text: '' }));
    return one.answers;
  }

  // 選択肢のボタン。選んだ物は、枠の色と、左のチェックで示す（複数選べる物は四角、1 つだけの物は丸）。名前は最後の要素に入れる
  function choiceButton(chosen, multi, onClick) {
    const choice = button(chosen ? 'choice chosen' : 'choice', undefined, onClick);
    choice.setAttribute('aria-pressed', String(chosen));
    const mark = el('span', multi ? 'choice-mark multi' : 'choice-mark');
    if (chosen) mark.append(icon('check'));
    choice.append(mark, el('span', 'choice-text'));
    return choice;
  }

  function questionCard(q, one, reply) {
    const answers = draftOf(q, one);
    const card = askSection(one);
    card.append(askHead('question', M.question), el('div', 'ask-agent', q.agent));
    const row = el('div', 'actions');
    const submit = iconButton('primary', 'send', M.question_send, () => reply(answers));
    const update = () => { submit.disabled = !answers.every((a) => a.picked.length || a.text.trim()); };
    q.questions.forEach((question, index) => {
      const answer = answers[index];
      const block = el('div', 'question');
      block.append(el('div', 'question-header', question.header), el('p', 'question-text', question.question));
      for (const option of question.options) {
        const chosen = answer.picked.includes(option.label);
        const choice = choiceButton(chosen, question.multi, () => {
          if (question.multi) answer.picked = chosen ? answer.picked.filter((label) => label !== option.label) : [...answer.picked, option.label];
          else answer.picked = chosen ? [] : [option.label];
          render();
        });
        choice.lastChild.append(el('span', 'choice-label', option.label));
        if (option.description) choice.lastChild.append(el('span', 'choice-description', option.description));
        block.append(choice);
      }
      const other = el('textarea', `other other-${index}`);
      other.rows = 1;
      // 文に合わせて伸ばす
      const fit = () => {
        if (!other.offsetHeight) return;
        other.style.height = 'auto';
        other.style.height = `${other.scrollHeight + 2}px`;
      };
      requestAnimationFrame(fit);
      other.placeholder = M.question_other;
      other.value = answer.text;
      other.addEventListener('input', () => { answer.text = other.value; update(); fit(); });
      block.append(other);
      card.append(block);
    });
    update();
    row.append(submit, iconButton('secondary quiet', 'close', M.question_cancel, () => reply(null)));
    card.append(row);
    return card;
  }

  // 会話の画面は、届くたびに作り直さず、変わった所だけを直す（返している間も、前の文を選んでコピーでき、
  // 開いている中身・書きかけ・読んでいる位置が動かない）。shell は今の会話の画面の部品と、件ごとの印と要素
  // （件の位置 → { sig: 中身の印, entry, node }）。会話の画面でないとき・別の会話・読めなかった会話では null
  let shell = null;

  // 見た目に出る中身。行の名前（row）と文を切ったか（cut）は、あるかどうかだけを見る（Mac を起動し直して名前が替わっても、要素を
  // 作り直さず、選んでいる字が消えない）
  const shownPart = ({ row, cut, ...rest }) => ({ ...rest, named: Boolean(row) });
  // 会話の件の印（中身が同じなら要素を残す）。ツールのまとまりは、開いている行の中身の様子も入れる
  function itemSig(entry) {
    const text = JSON.stringify(shownPart(entry));
    // 投稿の質問のカードは、選んだ選択肢が変わったときも作り直す
    if (entry.card && ['permission', 'question'].includes(entry.card.state)) {
      const one = cards.of(opened(), entry.card.id, true);
      const picked = entry.card.state === 'question' ? draftOf(entry.card, one).map((answer) => answer.picked) : null;
      return `${text}|${one.rev}|${JSON.stringify(picked)}`;
    }
    if (entry.kind !== 'tools') return text;
    return `${text}|${entry.rows.map((row) => detailSig(row.key)).join(',')}`;
  }
  const detailSig = (key) => {
    const shown = toolDetails.get(key);
    return shown ? `${shown.state}:${shown.data ? 1 : 0}:${shown.error || ''}:${shown.rev || 0}` : '';
  };

  // 伸びただけの文（返している間の返事）は、伸びた分の字を足す（作り直さないので、選んでいる所が消えない）
  const TEXT_KINDS = new Set(['user', 'assistant', 'notice', 'mention']);
  function grow(prev, entry) {
    if (prev.entry.kind !== entry.kind || !TEXT_KINDS.has(entry.kind)) return false;
    const { text: before, ...restBefore } = shownPart(prev.entry);
    const { text: after, ...restAfter } = shownPart(entry);
    if (JSON.stringify(restBefore) !== JSON.stringify(restAfter) || !after.startsWith(before)) return false;
    // 知らせのほかは、文の欄に足す
    const holder = entry.kind === 'notice' ? prev.node : prev.node.querySelector('.msg-text');
    if (!holder) return false;
    const last = holder.lastChild;
    const added = after.slice(before.length);
    if (holder.classList.contains('md')) {
      pathOwner = conversation.key;
      growMarkdown(holder, before, after, whoNow());
      pathOwner = null;
    } else if (last && last.nodeType === Node.TEXT_NODE) last.appendData(added);
    else holder.append(added);
    // 行の操作のボタンの名前は、名前に使う長さに届くまで、伸びた文に合わせる
    const menu = prev.node.querySelector('.row-button');
    if (menu && before.trim().length < ROW_LABEL) menu.setAttribute('aria-label', rowLabel(after));
    return true;
  }

  // 会話の画面の部品を作る（会話を開いたとき・ほかの画面から戻ったときだけ）
  function buildShell(view, c) {
    cards.opened();
    const items = el('div', c.kind ? `items ${c.kind}` : 'items direct');
    const omitted = el('p', 'omitted');
    items.append(omitted);
    const form = el('div', 'composer');
    const input = el('textarea', 'request');
    input.rows = 1;
    input.value = composing.get(c.key) || '';
    const submit = iconButton('tool-button send', 'send', M.send, (event) => {
      if (!sendable(conversation)) return;
      markTap(event);
      if (editing) return saveEdit();
      submitRequest(c.key, input.value.trim());
    });
    const stop = iconButton('stop-run', 'stop', M.stop, (event) => stopRun(event));
    input.addEventListener('input', () => {
      if (!editing) composing.set(c.key, input.value);
      stayLow(() => { fitInput(); drawSuggest(); });
      if (refusals.delete(c.key) || notices.delete(c.key)) drawComposer();
      drawButtons();
      slimComposer();
    });
    // どんな種類のファイルも選べる（iPhone では、写真・撮る・ファイルから選ぶ一覧が出る）
    const picker = el('input', 'attach-picker');
    picker.type = 'file';
    picker.multiple = true;
    picker.hidden = true;
    picker.addEventListener('change', () => {
      const files = [...picker.files];
      picker.value = '';
      attachFiles(c.key, files);
    });
    const chips = el('div', 'attached');
    // 引用の札と、「字を選ぶ」の間の知らせ
    const quote = el('div', 'quote-strip');
    quote.id = 'quote-strip';
    quote.setAttribute('role', 'group');
    const picking = el('div', 'composer-note picking');
    picking.setAttribute('role', 'status');
    const row = el('div', 'composer-row');
    const attach = iconButton('tool-button', 'add', M.attach, () => picker.click());
    // 書きかけのメンションの候補（入力欄の上）と、`@` を打つボタン（チャンネルとスレッドだけ）
    const suggest = el('div', 'suggest');
    suggest.setAttribute('role', 'listbox');
    suggest.setAttribute('aria-label', M.mention_pick);
    suggest.hidden = true;
    const at = iconButton('tool-button at', 'at', M.mention_pick, () => typeAt());
    if (!isPosts(c.key)) at.title = M.suggest_files;
    if (!isPosts(c.key)) at.setAttribute('aria-label', M.suggest_files);
    for (const name of ['keyup', 'click', 'focus']) input.addEventListener(name, () => stayLow(drawSuggest));
    // 直している投稿の帯
    const edit = el('div', 'composer-note edit-strip');
    edit.hidden = true;
    // 作業しているエージェント（チャンネルとスレッド）
    const working = el('div', 'working');
    working.setAttribute('role', 'status');
    const box = el('div', 'compose-box');
    const left = el('div', 'composer-left');
    left.append(attach, at, stop);
    const schedule = iconButton('tool-button', 'clock', M.schedule_send, (event) => {
      if (!canSchedule(conversation)) return;
      markTap(event);
      input.blur();
      timeSheet(M.schedule_send, M.schedule_set, (when) => scheduleRequest(c.key, when));
    });
    const right = el('div', 'composer-right');
    right.append(schedule, submit);
    row.append(left, right);
    // 送る途中の様子か、送れなかったわけ
    const note = el('div', 'composer-note');
    note.setAttribute('role', 'status');
    box.append(edit, quote, chips, input, picker, row);
    // ボタンを押しても、入力欄のフォーカス（キーボード）を保つ。離れたら、少し待ってから 1 行に畳む（押した物が逃げないように）
    box.addEventListener('mousedown', (event) => { if (event.target.closest('button')) event.preventDefault(); });
    input.addEventListener('focus', () => stayLow(slimComposer));
    input.addEventListener('blur', () => { setTimeout(() => stayLow(slimComposer), SLIM_WAIT_MS); });
    form.append(working, picking, suggest, note, box);
    form.hidden = c.kind === 'view';
    const latest = button('latest', undefined, () => followLatest());
    latest.append(icon('down'));
    latest.setAttribute('aria-label', M.to_latest);
    latest.hidden = true;
    form.prepend(latest);
    // 検索では、語に合うチャンネルとエージェントを、投稿の上に出す
    const names = el('div', 'search-names');
    names.hidden = true;
    view.append(names, items, form);
    // asks: 確認・質問・MCP の頼み・「続ける」の帯・順番待ちのカード（{ sig, node }。中身が変わったときだけ作り直す）
    shell = { key: c.key, items, omitted, form, input, submit, schedule, stop, attach, note, chips, quote, picking, suggest, edit, box, working, latest, names, entries: new Map(), asks: { permission: null, question: null, waits: null, scheduled: null, todos: null, tasks: null, offer: null, queue: null } };
    drawComposer();
  }

  // 書きかけも添えた物も無く、打っていない間は、入力欄を 1 行の丸い欄に畳む
  const SLIM_WAIT_MS = 160;
  function slimComposer() {
    if (!shell || !shell.box.isConnected) return;
    const { box, input, edit, quote, chips } = shell;
    const slim = !input.value && document.activeElement !== input && edit.hidden && quote.hidden && chips.hidden;
    // 打っている間は、下のタブをしまう
    document.body.classList.toggle('typing', document.activeElement === input);
    if (box.classList.contains('slim') === slim) return;
    box.classList.toggle('slim', slim);
    fitInput();
  }

  // 作業中は「止める」を出す。「送る」の場所と大きさは、作業中も、欄が空でも変えない（送って欄が空になったときや、作業が始まった
  // ときに、続けて押した 2 回目が「止める」に当たらないように）。「止める」は、「送る」から離れた左の添付の隣に出す
  function drawButtons() {
    const c = conversation;
    if (!shell || !c || shell.key !== c.key) return;
    shell.stop.hidden = !c.busy;
    shell.stop.disabled = Boolean(c.stopping) || stopped.get(c.key) === c.run;
    // 待っている依頼があれば、止めると次が始まることを添える（Mac のツールチップと同じ文）
    const label = c.next_waits ? M.cancel_then_next : M.stop;
    shell.stop.title = label;
    shell.stop.setAttribute('aria-label', label);
    shell.submit.disabled = !sendable(c) || scheduling.has(c.key);
    // 書いた物があるときだけ出す
    shell.schedule.hidden = !sendable(c) || Boolean(editing) || !(attachedOf(c.key).length || shell.input.value.trim());
    shell.schedule.disabled = !canSchedule(c) || scheduling.has(c.key);
  }

  // 入力欄の高さを、文に合わせる（上限は app.css の .request の max-height）
  function fitInput() {
    if (!shell || shell.input.offsetHeight === 0) return;
    const { input } = shell;
    input.style.height = 'auto';
    input.style.height = `${input.scrollHeight + 2}px`;
  }
  // 入力欄や候補の高さが変わっても、一番下を見ていたら付いたままにする
  function stayLow(change) {
    const low = !holding && nearBottom();
    const before = document.body.scrollHeight;
    change();
    if (low && document.body.scrollHeight !== before) toBottom();
  }
  // ---- メンションの候補 ----
  // エージェントとの会話の候補（`/` のコマンドと `@` のファイル）。Mac に、キャレットの前までの文に合う物を聞く
  const SUGGEST_WAIT_MS = 120;
  let suggestTimer = null;
  let suggested = { key: '', text: '', rows: [] };
  const suggestHead = (input) => (document.activeElement === input && input.selectionStart === input.selectionEnd ? input.value.slice(0, input.selectionStart) : '');
  const suggestible = (head) => /^\/\S*$/.test(head) || /(^|\s)@("[^"]*|[^\s"]*)$/.test(head);
  function askSuggest() {
    const { key, input } = shell;
    const head = suggestHead(input);
    if (!suggestible(head) || input.readOnly) { suggested = { key, text: '', rows: [] }; return; }
    if (suggested.key === key && suggested.text === head) return;
    clearTimeout(suggestTimer);
    suggestTimer = setTimeout(async () => {
      let rows = [];
      try { ({ rows = [] } = await call('talk_suggest', { agent: key, text: head })); } catch { /* 候補なしで続ける */ }
      if (!shell || shell.key !== key || suggestHead(shell.input) !== head) return;
      suggested = { key, text: head, rows };
      stayLow(drawSuggest);
    }, SUGGEST_WAIT_MS);
  }
  function drawAgentSuggest() {
    const { key, input, suggest } = shell;
    askSuggest();
    const rows = suggested.key === key && suggested.text && suggested.text === suggestHead(input) ? suggested.rows : [];
    suggest.hidden = !rows.length;
    suggest.replaceChildren(...rows.map((option) => {
      const row = button('suggest-row', undefined, () => {
        const rest = input.value.slice(input.selectionStart);
        input.value = option.text + rest.replace(/^ /, '');
        input.focus();
        input.setSelectionRange(option.text.length, option.text.length);
        input.dispatchEvent(new Event('input'));
      });
      row.setAttribute('role', 'option');
      row.addEventListener('mousedown', (event) => event.preventDefault());
      const text = el('span', 'row-text');
      text.append(el('span', 'suggest-name', option.label), el('span', 'row-sub', option.detail));
      row.append(text);
      return row;
    }));
  }
  function drawSuggest() {
    if (!shell) return;
    const { input, suggest } = shell;
    if (!isPosts(shell.key)) { if (!isView(shell.key)) drawAgentSuggest(); return; }
    const members = (conversation && conversation.members) || [];
    const typed = members.length && document.activeElement === input && input.selectionStart === input.selectionEnd ? Chat.partial(input.value, input.selectionStart) : null;
    const shown = typed ? Chat.matches(members, typed.partial).slice(0, 6) : [];
    suggest.hidden = !shown.length;
    suggest.replaceChildren(...shown.map((member) => {
      const row = button('suggest-row', undefined, () => {
        const next = Chat.mention(input.value, input.selectionStart, typed.from, member.name);
        input.value = next.text;
        input.focus();
        input.setSelectionRange(next.caret, next.caret);
        input.dispatchEvent(new Event('input'));
      });
      row.setAttribute('role', 'option');
      // 押しても入力欄のフォーカス（キーボード）を保つ
      row.addEventListener('mousedown', (event) => event.preventDefault());
      row.append(face(member.key, member.name, 'face small'), el('span', '', member.name));
      return row;
    }));
  }
  function typeAt() {
    const { input } = shell;
    if (input.readOnly) return;
    input.focus();
    const at = input.selectionStart;
    const space = at && !/\s/.test(input.value[at - 1]) ? ' ' : '';
    input.setRangeText(`${space}@`, at, input.selectionEnd, 'end');
    input.dispatchEvent(new Event('input'));
  }

  // ---- 自分の投稿を直す・消す ----
  // 直している投稿 { key, row, saving }。直す間は、書きかけの文を composing に残したまま、入力欄に投稿の文を出す
  let editing = null;
  async function startEdit(key, entry) {
    let { text } = entry;
    if (entry.cut) {
      const value = await postCall('text', { post: entry.row });
      if (!value) return;
      text = value.text;
    }
    if (!shell || shell.key !== key || outbox.has(key)) return;
    editing = { key, row: entry.row, saving: false };
    shell.input.value = text;
    drawComposer();
    fitInput();
    shell.input.focus();
  }
  function endEdit() {
    if (!editing) return;
    const { key } = editing;
    editing = null;
    if (!shell || shell.key !== key) return;
    shell.input.value = composing.get(key) || '';
    drawComposer();
    fitInput();
  }
  async function saveEdit() {
    const target = editing;
    if (target.saving) return;
    target.saving = true;
    drawComposer();
    const saved = await postCall('edit', { post: target.row, text: shell.input.value.trim() });
    if (editing !== target) return;
    target.saving = false;
    if (saved) {
      wholes.delete(target.row);
      endEdit();
    } else drawComposer();
  }
  function drawEdit() {
    const shown = Boolean(editing) && editing.key === shell.key;
    shell.edit.hidden = !shown;
    if (shown === shell.edit.hasChildNodes()) return;
    shell.edit.replaceChildren(...(shown ? [el('span', '', M.editing), button('tool-button', M.file_cancel, () => endEdit())] : []));
  }

  // ---- 順番待ち ----
  // どの操作にも、押したときに見えていた物の ID（作業・依頼・止めている先頭の依頼）を付ける。Mac は今の物と違えば何もしないので、
  // 二度押しや、並びが変わったあとに届いた物が、別の依頼や次の作業に効かない
  // 止めた作業・「始める」を押した先頭の依頼・答えた帯（会話ごと。様子が変わるまで、もう一度押せないようにする）
  const stopped = new Map();
  // 最後に止めた作業と、そのあとに始まった作業（会話ごと。形は Queue.stopping）
  const lastStops = new Map();
  const startedQueues = new Map();
  const answeredOffers = new Set();
  // 取り消している依頼（依頼の ID ごと。形は Queue）と、入力欄に戻すのを待つ物（会話ごと）
  const backs = new Map();
  const restoring = new Map();
  // 送ったが、まだ Mac の一覧に届いていない依頼の行（会話ごと）
  const queuedLocals = new Map();
  // 入力欄の下の知らせ（会話ごと。次に打つか送るまで出す）
  const notices = new Map();

  // 「送る」・×・「始める」・帯の答えを押した場所。画面が動いたあと、同じ場所を続けて押した 2 回目は、どのボタンにも届けない（決まりは
  // queue.js の repeated）。キーボードで押した物（場所が無い）は数えない
  let lastTap = null;
  const tapOf = (event) => ({ x: event.clientX, y: event.clientY, at: event.timeStamp });
  const markTap = (event) => { if (event.detail) lastTap = tapOf(event); };
  document.addEventListener('click', (event) => {
    if (!event.detail || !Queue.repeated(lastTap, tapOf(event))) return;
    event.preventDefault();
    event.stopPropagation();
  }, true);

  // 受け取ったが、まだ欄に戻していない取り消しを控える（ページが消えても、開き直したら続ける）。ログアウトしたら消す。控えられなくても
  // 取り消しは続ける
  function keepBacks() {
    const list = [...[...backs.values()].filter((back) => back.phase === 'confirm'), ...[...restoring.values()].flat()];
    try { Queue.write(localStorage, Kept.BACKS, list); } catch { /* 使えない・いっぱい */ }
  }
  function readBacks() {
    try {
      for (const back of Queue.read(localStorage, Kept.BACKS)) backs.set(back.id, back);
    } catch { /* 使えない */ }
  }
  // 端末に残した書きかけを全部消す。メモリの物も捨て、あとから書き戻さない
  function forgetTexts() {
    for (const kept of [backs, restoring, composing, carried]) kept.clear();
    keepDrafts();
    edits.clear();
    Kept.forget(localStorage);
  }

  // 押したことを覚えて頼む。届かなければ、また押せるように戻す
  async function press(kind, args, undo) {
    render();
    try {
      await call(kind, args);
    } catch (error) {
      undo();
      notices.set(args.agent, failure(error));
      drawComposer();
      render();
    }
  }
  function stopRun(event) {
    const c = conversation;
    if (!c || !c.run || stopped.get(c.key) === c.run) return;
    if (Queue.justBegan(lastStops.get(c.key), c.run, event.timeStamp)) return;
    // 作業が終わると、同じ場所に添付のボタンが広がって来る
    markTap(event);
    stopped.set(c.key, c.run);
    lastStops.set(c.key, Queue.stopping(c.run));
    drawButtons();
    press('stop_run', { agent: c.key, run: c.run }, () => stopped.delete(c.key));
  }
  function startQueue(c) {
    if (startedQueues.get(c.key) === c.queue.start) return;
    startedQueues.set(c.key, c.queue.start);
    press('queue_start', { agent: c.key, queued: c.queue.start }, () => startedQueues.delete(c.key));
  }
  function answerOffer(c, resume) {
    if (answeredOffers.has(c.key)) return;
    answeredOffers.add(c.key);
    press('resume_offer', { agent: c.key, resume }, () => answeredOffers.delete(c.key));
  }

  // 依頼を取り消し、文と添付をこのスマホの入力欄に戻す
  function takeBack(key, id) {
    if (backs.has(id)) return;
    backs.set(id, { key, ...Queue.create(id, crypto.randomUUID()) });
    notices.delete(key);
    advanceBack(backs.get(id));
  }
  async function advanceBack(back) {
    const next = Queue.step(back, connected());
    if (next !== 'wait') Queue.sent(back);
    if (!inPanel()) render();
    if (next === 'wait') return;
    let value = null;
    try {
      value = await call(next === 'ask' ? 'queue_take' : 'queue_taken', { agent: back.key, queued: back.id, token: back.token });
    } catch (error) {
      // 切れたときは、つながったら同じ段から続ける（cutRequests・resumeRequests）
      if (error.message === 'offline') return;
    }
    const done = Queue.answered(back, value);
    if (!done) {
      // 受け取ったと返す（Mac が外す）前に控える
      keepBacks();
      advanceBack(back);
      return;
    }
    backs.delete(back.id);
    if (done.restore) {
      restoring.set(back.key, [...(restoring.get(back.key) || []), back]);
      restoreBacks(back.key);
      keepBacks();
    } else {
      keepBacks();
      for (const entry of back.files) call('attach_drop', { file: entry.file }).catch(() => {});
      notices.set(back.key, M[`queue_${done.note}`] || M.error_failed);
    }
    drawComposer();
    if (!inPanel()) render();
  }
  // 戻した文と添付を、書きかけの後ろに足す。依頼を送っている間（終わると欄を空にする）と、日本語を変換している間は待つ
  function restoreBacks(key) {
    const waiting = restoring.get(key);
    if (!waiting || outbox.has(key) || converting) return;
    restoring.delete(key);
    const showing = shell && shell.key === key;
    let text = showing ? shell.input.value : composing.get(key) || '';
    const lost = [];
    let inserted = carriedOf(key);
    for (const back of waiting) {
      inserted = Queue.carry(text, inserted, back.inserted);
      text = Queue.merge(text, back.text);
      attached.set(key, [...attachedOf(key), ...back.files.map(({ name, file: stored }) => ({ name, blob: null, file: stored, dropped: false }))]);
      lost.push(...back.lost);
      // 欄に別の引用が付いていれば、そちらを残す（Mac と同じ）
      if (back.quote && !quoted.has(key)) quoted.set(key, Queue.restored(back.quote));
    }
    if (text) carried.set(key, inserted);
    composing.set(key, text);
    keepBacks();
    if (showing) {
      shell.input.value = text;
      fitInput();
    }
    if (lost.length) notices.set(key, M.attach_restore_lost.replace('{names}', lost.join(', ')));
    drawComposer();
    pinQuote(key);
  }

  // 「続ける」の帯（Mac の入力欄の上の帯と同じ）
  function offerCard(c) {
    const card = el('section', 'card offer');
    const row = el('div', 'offer-actions');
    const keep = iconButton('secondary', 'close', M.interrupted_offer_dismiss, (event) => { markTap(event); answerOffer(c, false); });
    const resume = iconButton('secondary chosen', 'play', M.interrupted_offer_resume, (event) => { markTap(event); answerOffer(c, true); });
    keep.disabled = resume.disabled = answeredOffers.has(c.key);
    row.append(keep, resume);
    card.append(el('div', 'offer-title', M.interrupted_offer), row);
    return card;
  }
  // 順番待ちの依頼（Mac で積んだ物も）。locals は、送ったばかりで、まだ Mac の一覧に無い物
  function queueCard(c, rows) {
    const card = el('section', 'card queue');
    const head = el('div', 'queue-head');
    const queue = c.queue || {};
    const text = el('div', 'queue-head-text');
    text.append(el('span', 'queue-title', `${queue.title || M.queue_title} ${rows.length}`));
    if (queue.note) text.append(el('span', 'queue-note', queue.note));
    head.append(text);
    if (queue.start) {
      const start = iconButton('tool-button chosen', 'play', M.queue_start, (event) => { markTap(event); startQueue(c); });
      start.disabled = startedQueues.get(c.key) === queue.start;
      head.append(start);
    }
    card.append(head);
    for (const entry of rows) {
      const row = el('div', 'queue-row');
      if (entry.quote) {
        const mark = el('span', 'queue-quote');
        mark.setAttribute('role', 'img');
        mark.setAttribute('aria-label', entry.quote);
        mark.title = entry.quote;
        mark.append(icon('quote'));
        // 一部だけの引用なら「一部」
        if (entry.quote_tag) mark.append(el('span', 'quote-tag', entry.quote_tag));
        row.append(mark);
      }
      if (entry.attached) row.append(icon('clip'));
      row.append(el('span', 'queue-text', entry.text));
      const back = backs.has(entry.id);
      if (back || entry.leaving) row.append(el('span', 'queue-note', back ? M.queue_returning : M.queue_leaving));
      else if (entry.unsure) {
        row.append(el('span', 'queue-note', M.queue_unsure));
        const again = button('queue-remove', undefined, (event) => { markTap(event); again.disabled = true; press('queue_resend', { agent: c.key, queued: entry.id }, () => { again.disabled = false; }); });
        again.append(icon('reload'));
        again.title = M.queue_send_again;
        again.setAttribute('aria-label', `${M.queue_send_again}: ${entry.text}`);
        row.append(again);
      }
      const remove = button('queue-remove', undefined, (event) => { markTap(event); takeBack(c.key, entry.id); });
      remove.append(icon('close'));
      remove.title = M.update_queue_cancel;
      remove.setAttribute('aria-label', `${M.update_queue_cancel}: ${entry.text}`);
      // 接続に渡した依頼は取り消せない
      remove.disabled = back || Boolean(entry.handing);
      row.append(remove);
      card.append(row);
    }
    return card;
  }
  // 会話が届くたびに、押したことの覚えと、送ったばかりの行を片付け、帯と一覧を出す
  function renderQueue(c) {
    if (stopped.get(c.key) !== c.run) stopped.delete(c.key);
    Queue.follow(lastStops.get(c.key), c.run, performance.now());
    if (startedQueues.has(c.key) && (!c.queue || c.queue.start !== startedQueues.get(c.key))) startedQueues.delete(c.key);
    if (!c.offer) answeredOffers.delete(c.key);
    const locals = Queue.unseen(queuedLocals.get(c.key) || [], c.queue_seq || 0);
    if (locals.length) queuedLocals.set(c.key, locals);
    else queuedLocals.delete(c.key);
    const rows = [...(c.queue ? c.queue.rows : []), ...locals];
    setAsk('offer', c.offer ? String(answeredOffers.has(c.key)) : null, () => offerCard(c));
    const sig = JSON.stringify([c.queue, rows, rows.map((entry) => backs.has(entry.id)), startedQueues.get(c.key) || null]);
    setAsk('queue', rows.length ? sig : null, () => queueCard(c, rows));
  }

  // ---- 依頼を送る ----
  // 送った依頼は、Mac が「始めた」「受け箱に積んだ」と返すまで、文と添付を入力欄に残す（送っている間は変えられない）。
  // つながっていなければ、つながるまでためて送る。ためる・送る・聞く・やめるの順の決まりは outbox.js の Outbox にあり、ここは
  // その答えどおりに動くだけ。依頼を送る道は advanceRequest の 1 つだけ
  const connected = () => Boolean(socket && socket.readyState === WebSocket.OPEN);
  // 送っている依頼（会話ごと。形は Outbox）
  const outbox = new Map();
  // 時間がたったら入力欄を戻す時計（会話ごとに 1 つ。1 回だけ鳴る）
  const expiries = new Map();
  // 送れなかったわけ（会話ごと。次に打つか送るまで出す）
  const refusals = new Map();

  function submitRequest(key, text) {
    // 書き出しは、Mac のダイアログではなくスマホで開く
    if (!isPosts(key) && text === '/export' && !attachedOf(key).length) {
      composing.delete(key);
      shell.input.value = '';
      drawComposer();
      fitInput();
      return exportSheet(key);
    }
    refusals.delete(key);
    notices.delete(key);
    noticeScroll();
    // 送ると欄が打てなくなり、キーボードが閉じて位置がずれることがある
    quietUntil = performance.now() + KEYBOARD_MS;
    // moves: 送ったときの、人が動かした数（受け付けが届くまでに動かしたかを見る。送り直しても、始めに送ったときのまま）
    outbox.set(key, { ...Outbox.create(crypto.randomUUID(), text, Date.now(), connected()), moves });
    if (!socket) connect();
    advanceRequest(key);
    return undefined;
  }

  // 送れなかった・やめた。文と添付は入力欄に残っているので、また直して送れる
  function releaseRequest(key, reason) {
    clearTimeout(expiries.get(key));
    expiries.delete(key);
    outbox.delete(key);
    if (reason) refusals.set(key, reason);
    // 送っている間に取り消した依頼を戻す
    restoreBacks(key);
    drawComposer();
  }

  // 送りかけて切れた依頼を手放す。Mac が受け取っているかもしれないので、断ってから。手放した依頼は、つながっても送り直さない
  function letGoRequest(key) {
    const request = outbox.get(key);
    if (!window.confirm(M.send_let_go_confirm)) return;
    // 聞いている間につながって、もう済んでいるかもしれない
    if (outbox.get(key) === request && Outbox.release(request, Date.now()) === 'let_go') releaseRequest(key, M.send_let_go_done);
  }

  // 依頼を次へ進める。押したとき・添付を送り終えたとき・つながったとき・切れたとき・時間がたったときに呼ぶ
  function advanceRequest(key) {
    const request = outbox.get(key);
    if (!request) return;
    // 引用も添付と同じく、Mac が行を確かめる（ID を保存する）まで待つ
    const uploaded = attachedOf(key).every((entry) => entry.file) && (!quoted.has(key) || quoted.get(key).pinned);
    const next = Outbox.step(request, { now: Date.now(), connected: connected(), uploaded });
    if (next === 'expire') return releaseRequest(key, M.send_stale);
    clearTimeout(expiries.get(key));
    const left = Outbox.timeLeft(request, Date.now());
    if (left !== null) expiries.set(key, setTimeout(advanceRequest, left, key));
    if (next === 'wait') return drawComposer();
    transmitRequest(key, request, next === 'ask');
  }

  // Mac に向けて送り、返事を待つ（advanceRequest だけが呼ぶ）。ask: 受け取っていたかだけを聞く
  async function transmitRequest(key, request, ask) {
    Outbox.transmitted(request, Date.now());
    // 返事が来ないまま時間がたったら、手放せるようにする
    expiries.set(key, setTimeout(advanceRequest, Outbox.timeLeft(request, Date.now()), key));
    drawComposer();
    let value;
    try {
      value = await call('send', { agent: key, token: request.token, text: request.text, inserted: carriedOf(key), files: attachedOf(key).map((entry) => entry.file), quote: quoted.has(key) ? quoted.get(key).id : null, quote_part: (quoted.get(key) || {}).part || null, reviews: Boolean(conversation && conversation.key === key && (conversation.reviews || []).length), ask });
    } catch (error) {
      // 切れたときは onclose が進める。待つ間に手放した依頼の返事は見ない
      if (error.message !== 'offline' && outbox.get(key) === request) releaseRequest(key, failure(error));
      return;
    }
    if (outbox.get(key) !== request) return;
    if (value.state === 'unknown') {
      Outbox.unknown(request, crypto.randomUUID());
      return advanceRequest(key);
    }
    if (value.state === 'refused') {
      releaseRequest(key, value.reason);
      // Mac の写しが消えていた添付は、手元の中身から送り直す（取り消して戻した物は手元に中身が無いので外す。名前はわけに出ている）
      for (const entry of attachedOf(key)) {
        if (!value.missing.includes(entry.file)) continue;
        if (entry.blob) entry.file = null;
        else forgetAttached(key, entry);
      }
      uploadAttached(key);
      return;
    }
    if (value.state === 'queued' && value.id) {
      // 欄を空にしても消えたように見えないよう、Mac の一覧に届くまで、行を自分で出す
      const names = attachedOf(key);
      const shown = request.text.split('\n')[0] || names.map((entry) => entry.name).join(', ');
      const { text: quote = null, tag = null } = quoted.get(key) || {};
      queuedLocals.set(key, [...(queuedLocals.get(key) || []), { id: value.id, seq: value.seq, text: shown, attached: names.length > 0, quote, quote_tag: tag, leaving: false }]);
    }
    // 人がいま始めた作業は、すぐ止められる
    if (value.state === 'started') lastStops.delete(key);
    composing.delete(key);
    attached.delete(key);
    quoted.delete(key);
    if (shell && shell.key === key) shell.input.value = '';
    releaseRequest(key);
    fitInput();
    if (!inPanel()) render();
    // 受け付けられたら、どこを見ていても一番下へ動き、送った発言（か順番待ち）と、そのあとの返事を追う（Mac と同じ）。送ったあとに
    // 人が動かしていたら（受け付けが遅れて届いた）、読んでいる所から引き戻さない
    if (shell && shell.key === key && request.moves === moves) followLatest();
  }

  // つながったとき: ためていた依頼を進め、送り終えていない添付を送る
  function resumeRequests() {
    // 積んだ回数は Mac を起動し直すと数え直す。つないだら会話の全部が届くので、自分で出していた行はもう要らない
    queuedLocals.clear();
    for (const back of [...backs.values()]) advanceBack(back);
    for (const key of [...quoted.keys()]) pinQuote(key);
    for (const [key, request] of [...outbox]) {
      Outbox.joined(request, Date.now());
      advanceRequest(key);
    }
    for (const key of attached.keys()) uploadAttached(key);
    drawComposer();
  }

  // 切れたとき: 返事を待っていた依頼は受け取られたか分からない形にし、時間がたったら入力欄を戻す時計を掛ける
  function cutRequests() {
    for (const back of backs.values()) Queue.cut(back);
    for (const [key, request] of [...outbox]) {
      Outbox.cut(request, Date.now());
      advanceRequest(key);
    }
    drawComposer();
  }

  // ---- 添付 ----
  // 送る前のファイル（会話ごと。{ name, blob, file }。file は Mac の置き場の名前で、送り終わるまでは null。blob は手元の
  // 中身で、つながりが切れた・Mac の写しが消えたときに送り直す）
  const attached = new Map();
  const attachedOf = (key) => attached.get(key) || [];

  // ---- 引用返信 ----
  // 入力欄に付いている引用（会話ごとに 1 件だけ。Mac が渡す形 { id: 行の名前, text: 読み上げの 1 行, who, clock, head, code, gone,
  // part・tag・cited: 一部だけの引用なら、その所（中は見ない）と「一部」と書き出し } に、pinned: Mac が行を確かめたか、flying: 確かめている
  // 途中か、at: 「字を選ぶ」で選んだ所（Mac が当てるまで。Press.chosen の at）、を足した物）。文と同じく、画面を閉じるまで会話ごとに残す
  const quoted = new Map();

  // 会話の行を引用する。書いた文と添付は残し、引用だけを入れ替える。送っている間は替えない。pick: 「字を選ぶ」で選んだ所（Press.chosen）
  function quoteRow(key, entry, pick = null) {
    if (outbox.has(key)) return;
    // Mac の返事が来るまでは、手元の文の頭を出しておく（選んだ所の字は写さず、出すときに行から読む。quoteHead）
    const at = pick && pick.at;
    const head = at ? '' : entry.text.trim().split('\n')[0].slice(0, 200);
    quoted.set(key, { id: entry.row, text: head, who: '', clock: '', head, code: false, gone: false, part: null, at, pinned: false, flying: false });
    notices.delete(key);
    if (Press.widened(pick)) notices.set(key, M.quote_part_whole);
    refusals.delete(key);
    drawComposer();
    if (shell && shell.key === key) shell.input.focus();
    pinQuote(key);
  }

  // 引用した行を Mac に確かめてもらう（Mac は、行に ID が無ければここで保存する）。切れていたら、つながったときにまた頼む
  async function pinQuote(key) {
    const quote = quoted.get(key);
    if (!quote || quote.pinned || quote.flying || !connected()) return;
    quote.flying = true;
    let value = null;
    let reason = M.quote_lost;
    try {
      // 投稿は `post`、エージェントとの会話の行は `row` で指す
      value = await call(isPosts(key) ? 'post_quote' : 'quote_row', { agent: key, post: quote.id, ...Queue.asking(quote) });
    } catch (error) {
      quote.flying = false;
      if (error.message === 'offline') return;
      reason = failure(error);
    }
    // 待つ間に、外したか別の行に替えた
    if (quoted.get(key) !== quote) return;
    if (value && value.state === 'quoted') {
      if (Press.unmatched(quote.at, value)) notices.set(key, M.quote_part_whole);
      Object.assign(quote, value.quote, { at: null, pinned: true, flying: false });
      drawComposer();
      advanceRequest(key);
      return;
    }
    // 行がもう無い（Mac を起動し直した・会話が変わった）。文と添付は残し、待っていた依頼も送らずに戻す（黙って引用を減らさない）
    dropQuote(key);
    if (outbox.has(key)) releaseRequest(key, reason);
    else refusals.set(key, reason);
    drawComposer();
  }

  // 引用を外す。その引用についての知らせ（全体の引用になった）も、一緒に消す
  function dropQuote(key) {
    quoted.delete(key);
    if (notices.get(key) === M.quote_part_whole) notices.delete(key);
  }

  // 引用の書き出し { tag: 一部だけの引用なら「一部」, text }。Mac が当てるまでは、選んだ所を今の行から読む（Mac に渡す前に行が変わって
  // いたら、確かめている途中とだけ出す）
  function quoteHead(quote) {
    if (quote.tag) return { tag: quote.tag, text: quote.cited };
    if (quote.at) {
      const found = rowNamed(quote.id);
      const same = found && Press.holds(found.entry.text, quote.at);
      return { tag: M.quote_part, text: same ? found.entry.text.slice(quote.at.from, quote.at.to).trim().split('\n')[0].slice(0, 200) : M.quote_checking };
    }
    // 前の版の控えには、読み上げの 1 行だけがある
    return { tag: null, text: quote.head || quote.text || M.quote_checking };
  }

  // 引用した人と時刻・書き出しの 2 段（箱と札で同じ）
  function quoteLines(quote) {
    const lines = el('span', 'quote-lines');
    if (quote.who) {
      const who = el('span', 'quote-who');
      who.append(el('span', 'quote-name', quote.who));
      if (quote.clock) who.append(el('span', 'quote-clock', quote.clock));
      lines.append(who);
    }
    const head = el('span', 'quote-head');
    if (quote.code) head.append(icon('code'));
    const { tag, text } = quoteHead(quote);
    if (tag) head.append(el('span', 'quote-tag', tag));
    head.append(el('span', 'quote-text', text));
    lines.append(head);
    return lines;
  }

  // 入力欄の上の札（だれの・書き出し・×）
  function drawQuote(key, locked) {
    const quote = quoted.get(key);
    shell.quote.hidden = !quote;
    if (!quote) {
      shell.input.removeAttribute('aria-describedby');
      return shell.quote.replaceChildren();
    }
    const remove = button('quote-remove', undefined, (event) => {
      markTap(event);
      dropQuote(key);
      drawComposer();
      shell.input.focus();
    });
    remove.append(icon('close'));
    remove.title = M.quote_remove;
    remove.setAttribute('aria-label', M.quote_remove);
    remove.disabled = locked;
    const { tag, text } = quoteHead(quote);
    const label = [quote.who, quote.clock, tag, text].filter(Boolean).join(' ');
    shell.quote.setAttribute('aria-label', M.quote_strip.replace('{quote}', () => label));
    shell.input.setAttribute('aria-describedby', shell.quote.id);
    return shell.quote.replaceChildren(icon('quote'), quoteLines(quote), remove);
  }

  // 発言の中の引用の箱。押すと元の行へ飛ぶ。会話に残っていない物は、そのことだけを出す
  function quoteBox(quote) {
    if (quote.gone) {
      const gone = el('div', 'quote-box gone');
      gone.append(quoteLines(quote));
      return gone;
    }
    const box = button('quote-box', undefined, (event) => { markTap(event); openQuoted(quote.id); });
    box.setAttribute('aria-label', quote.text);
    box.append(quoteLines(quote));
    return box;
  }

  // 一番下（か、そのすぐ近く）を見ているか
  const pageEnd = () => document.body.scrollHeight - window.innerHeight;
  const nearBottom = () => Press.nearEnd({ y: window.scrollY, max: pageEnd() });
  // 飛んだ先に留まっているか（一番下の近くへ飛んでも、返事が流れて動かない。人が一番下まで動かすか、送るまで）
  let parked = false;
  // 画面の位置の覚え。画面を描き直すたびとこちらが動かすたびに控え、それと違えば人が動かした物とみなす（指・ホイール・キー・
  // 読み上げの、どの操作でも同じ。中身が伸び縮みして位置がずれた分は数えない）。画面の大きさ（shown: キーボードを除いた高さ。
  // 拡大している分は数えない）と、一番下を見ていたか（near）も一緒に控える
  const placeNow = () => {
    const shown = window.visualViewport;
    return { y: window.scrollY, max: pageEnd(), width: window.innerWidth, height: window.innerHeight, shown: shown ? Math.round(shown.height * shown.scale) : 0, near: nearBottom() };
  };
  let seen = placeNow();
  const keepPlace = () => { seen = placeNow(); };
  function toBottom() {
    window.scrollTo(0, document.body.scrollHeight);
    keepPlace();
  }
  // 人が画面を動かした数（送ったあとに動かしたかを見る）と、最後に動かした時刻・画面に触れている指の数
  let moves = 0;
  let movedAt = -Infinity;
  let fingers = 0;
  for (const name of ['touchstart', 'touchend', 'touchcancel']) document.addEventListener(name, (event) => { fingers = event.touches.length; }, { passive: true });
  // キーボードの出入りで位置がずれうる間（この時刻まで）。人が動かし始めたら、すぐ終わりにする
  const KEYBOARD_MS = 500;
  let quietUntil = 0;
  for (const name of ['focusin', 'focusout']) document.addEventListener(name, () => { quietUntil = performance.now() + KEYBOARD_MS; });
  for (const name of ['touchmove', 'wheel', 'keydown']) document.addEventListener(name, () => { quietUntil = 0; }, { passive: true, capture: true });

  // 位置と大きさが変わったことに気づく。スクロールと大きさの知らせのほか、描き直す前にも呼ぶ（知らせがまだ来ていない分も拾う）
  function noticeScroll() {
    const was = seen;
    keepPlace();
    const now = performance.now();
    const turned = seen.width !== was.width;
    const resized = seen.height !== was.height || seen.shown !== was.shown;
    const moved = seen.y - was.y;
    if ((turned || resized) && picking) {
      // 途中で低い横向きに回して、入力欄が畳まれたら、そこから覚える
      if (!holding.folded() && composerFolded()) holding.fold(was, seen.max);
      else holding.resized(seen.max);
      if (turned) holding.turned(unfoldedLeft());
    }
    if (Press.shifted({ turned, resized, quiet: now < quietUntil, touching: fingers > 0, since: now - movedAt })) {
      // 人が動かしたのではない。大きさが変わり、一番下を見ていたなら、付いたままにする（上を読んでいたら動かさない）
      if (!(turned || resized) || !was.near || parked || !shell || !shell.items.isConnected || readsDown()) return;
      if (holding) holding.flowed(true);
      else toBottom();
      return;
    }
    if (Math.abs(moved) < 1) return;
    // 人が動かした: 飛んだ先に留まるのも、一番下へ戻すのもやめる
    moves += 1;
    movedAt = now;
    if (moved > 0 && seen.near) parked = false;
    if (holding) holding.moved(was, seen);
  }
  window.addEventListener('scroll', noticeScroll, { passive: true });
  // 位置が変わったあと: 続きを頼み、読んだと知らせ、「最新へ」のボタンを出し入れする
  function settled() {
    askMore();
    markSeen();
    if (shell) shell.latest.hidden = readsDown() || nearBottom();
  }
  window.addEventListener('scroll', settled, { passive: true });
  window.addEventListener('resize', noticeScroll);
  if (window.visualViewport) window.visualViewport.addEventListener('resize', noticeScroll);
  // 一番下へ動き、これから届く分を追う
  function followLatest() {
    parked = false;
    // メニューを開いている・字を選んでいる間は動かさず、終わってから動く
    if (holding) holding.follow();
    else toBottom();
  }
  // 上のバーと入力欄の間に見えている会話の範囲（横向きでは狭いので測る）
  function openRoom() {
    const top = $('top').getBoundingClientRect().bottom;
    return { top, height: shell.form.getBoundingClientRect().top - top };
  }
  // 行を、見えている範囲の真ん中に出す。入らない長い返事は、頭を出す
  function centerRow(node) {
    const room = openRoom();
    const rect = node.getBoundingClientRect();
    window.scrollBy(0, rect.top - room.top - Math.max(Press.EDGE, (room.height - rect.height) / 2));
    keepPlace();
  }
  function openQuoted(id) {
    const found = rowNamed(id);
    if (!found) {
      // スマホに出しているのは、会話の終わりの分だけ
      notices.set(shell.key, M.quote_outside);
      return drawComposer();
    }
    const { node } = found;
    parked = true;
    moves += 1;
    const was = placeNow();
    centerRow(node);
    if (holding) holding.moved(was, seen);
    node.classList.remove('flash');
    // 続けて押しても、もう一度光らせる
    void node.offsetWidth;
    node.classList.add('flash');
    node.addEventListener('animationend', (event) => { if (event.target === node) node.classList.remove('flash'); });
    // 読み上げも、飛んだ先から続ける
    node.tabIndex = -1;
    return node.focus({ preventScroll: true });
  }

  // ---- 会話の行の操作（長押しのメニュー） ----
  // 人の発言と返事の行を長押しすると、「引用して返信・全文をコピー・字を選ぶ」を出す。行は Mac が付けた名前（row）で結ぶので、返事が
  // 伸びても並びが動いても、別の行には効かない。長押しの決まりは press.js の Press
  const rowNamed = (row) => (shell ? [...shell.entries.values()].find((entry) => entry.entry.row === row) : undefined);
  // 押している途中の長押し { pointer: 指の番号, row, node, at, timer }・開いているメニュー { row, at, from: 開いたボタン }・「字を選ぶ」の間か
  let pressing = null;
  let rowMenu = null;
  let picking = false;
  // 長押しで開いてから、まだ指を離していないか（離したときに下の物を押さない）
  let heldFinger = false;
  // 長押し・メニュー・「字を選ぶ」の間は、返事が流れても一番下へ動かさない。その間の場所の覚え（Press.holding）
  let holding = null;
  function hold() { holding ||= Press.holding(); }
  function unhold() {
    if (!holding || pressing || rowMenu || picking) return;
    const latest = holding.latest();
    holding = null;
    if (latest && !parked) toBottom();
  }

  // 指で使う端末か。OS の字の選択は app.css がいつも止めていて、「字を選ぶ」の間だけ戻す（setPicking）
  const byTouch = window.matchMedia('(pointer: coarse)');
  function setPicking(on) {
    picking = on;
    document.body.classList.toggle('selecting', on);
  }
  // マウスが主の端末（画面に触れるノートパソコンなど）では、マウスで選べるよう、指を置いた間だけその行の選択を止める
  function guardRow(node) {
    clearTimeout(node.guard);
    node.classList.add('pressing');
  }
  // tapped: 短く触って離しただけ。続けて触って単語を選べるよう、すぐ外す。長押しのあとは、OS が選び始めないよう少し残す
  function endPress(tapped = false) {
    if (!pressing) return;
    const { node, timer, at } = pressing;
    clearTimeout(timer);
    if (tapped) node.classList.remove('pressing');
    else node.guard = setTimeout(() => node.classList.remove('pressing'), Press.RELEASE_MS);
    lastTouch = tapped ? { ...at, at: performance.now() } : null;
    pressing = null;
    unhold();
  }
  // 最後に短く触った所と時刻
  let lastTouch = null;
  function firePress() {
    const { row, at } = pressing;
    heldFinger = true;
    openRowMenu(row, at, null);
    endPress();
  }
  document.addEventListener('pointerdown', (event) => {
    endPress();
    const node = event.target.closest('.msg');
    const found = node && shell && [...shell.entries.values()].find((entry) => entry.node === node);
    if (!found || !found.entry.row || rowMenu) return;
    // 入力欄の中の選択は数えない（会話の字を選んでいるときだけ、OS に任せる）
    const chosen = window.getSelection();
    const already = !chosen.isCollapsed && shell.items.contains(chosen.anchorNode);
    // 投稿の一部に見える物（画像・引用・返信のまとめ）の上では、押せる物でも長押しでメニューを出す（離したときの押しは touchend が止める）
    const pressed = event.target.closest('button, a, input, summary');
    const control = Boolean(pressed) && !pressed.matches('.picture, .zoomable, .quote-box, .replies');
    const at = { x: event.clientX, y: event.clientY };
    // ダブルタップで単語を選べるのは、OS の選択を止めていない端末だけ
    const again = !byTouch.matches && Press.again(lastTouch, at, performance.now());
    if (!Press.begins({ pointer: event.pointerType, primary: event.isPrimary, already, selecting: picking, control, again })) return;
    guardRow(node);
    hold();
    pressing = { pointer: event.pointerId, row: found.entry.row, node, at, timer: setTimeout(firePress, Press.HOLD_MS) };
  });
  // 押している指の出来事か（iPad では、つないだマウスの動きも一緒に届く）
  const ours = (event) => Boolean(pressing) && event.pointerId === pressing.pointer;
  // 指が動いた: 長押しをやめ、見送った分も動かさない（人がスクロールしている）
  const dragPress = () => {
    if (pressing && holding) holding.moved(seen, seen);
    endPress();
  };
  document.addEventListener('pointermove', (event) => {
    if (ours(event) && Press.moved(pressing.at, { x: event.clientX, y: event.clientY })) dragPress();
  });
  document.addEventListener('pointerup', (event) => { if (ours(event)) endPress(true); });
  // スクロールや端のスワイプを、ブラウザが始めた
  document.addEventListener('pointercancel', (event) => { if (ours(event)) dragPress(); });
  // 長押しで OS のメニューも出す機種では、こちらだけを出す（早く来たら、時計を待たずに出す）
  document.addEventListener('contextmenu', (event) => {
    if (!pressing && !heldFinger) return;
    event.preventDefault();
    if (pressing) firePress();
  });
  // 長押しのあとに指を離しても、下の物を押したことにしない
  document.addEventListener('touchend', (event) => {
    if (!heldFinger) return;
    heldFinger = false;
    if (event.cancelable) event.preventDefault();
  }, { passive: false });
  document.addEventListener('touchcancel', () => { heldFinger = false; });

  // 長押しができない使い方（読み上げ・外付けのキーボード）の入口。ふだんは見えず、フォーカスが来ると行の右上に出る。Tab で止まるのは
  // 1 つだけで、上下のキーで行を移る
  const ROW_LABEL = 40;
  const rowLabel = (text) => `${M.row_menu}: ${text.trim().slice(0, ROW_LABEL)}`;
  function rowButton(entry) {
    const node = button('row-button', undefined, () => {
      const found = [...shell.entries.values()].find((other) => other.node === node.closest('.msg'));
      if (!found) return;
      const rect = node.getBoundingClientRect();
      openRowMenu(found.entry.row, { x: rect.left, y: rect.top + rect.height / 2 }, node);
    });
    node.append(icon('more'));
    node.tabIndex = -1;
    node.setAttribute('aria-haspopup', 'menu');
    node.setAttribute('aria-label', rowLabel(entry.text));
    node.addEventListener('keydown', (event) => {
      const buttons = [...shell.items.querySelectorAll('.row-button')];
      const to = Press.step(event.key, buttons.indexOf(node), buttons.length);
      if (to === null) return;
      event.preventDefault();
      node.tabIndex = -1;
      buttons[to].tabIndex = 0;
      buttons[to].focus();
      buttons[to].closest('.msg').scrollIntoView({ block: 'nearest' });
    });
    return node;
  }
  // Tab で止まるボタンを 1 つにそろえる（フォーカスのある物か、いちばん新しい行）
  function roveRows() {
    const buttons = [...shell.items.querySelectorAll('.row-button')];
    const stop = buttons.find((node) => node === document.activeElement || (rowMenu && node === rowMenu.from)) || buttons[buttons.length - 1];
    for (const node of buttons) node.tabIndex = node === stop ? 0 : -1;
  }

  function openRowMenu(row, at, from) {
    closeRowMenu(false);
    const found = rowNamed(row);
    if (!found) return;
    hold();
    // inset: 行の頭から押した所まで（「字を選ぶ」で入力欄を畳むと行の場所が動くので、行からの差で持つ）
    rowMenu = { row, at, from, inset: at ? at.y - found.node.getBoundingClientRect().top : 0 };
    const { key } = shell;
    const line = (name, label, run) => {
      const node = button('bar-menu-row', undefined, (event) => {
        if (node.getAttribute('aria-disabled') === 'true') return;
        // メニューが消えて下の物が出るので、続けて押した 2 回目を受けない
        markTap(event);
        // 開いている間に伸びた文も入れる
        const now = rowNamed(row);
        const { inset } = rowMenu;
        closeRowMenu(true);
        if (now) run(now, inset);
      });
      node.tabIndex = -1;
      node.setAttribute('role', 'menuitem');
      node.append(icon(name), el('span', 'bar-menu-name', label));
      return node;
    };
    const sheet = isPosts(key);
    $('row-menu').classList.toggle('sheet', sheet);
    $('row-cover').classList.toggle('dim', sheet);
    let first;
    if (sheet) {
      const rows = postMenu(key, found.entry, line);
      first = rows[0].matches('button') ? rows[0] : rows[0].querySelector('button');
      $('row-menu').replaceChildren(...rows);
    } else {
      const quote = line('quote', M.quote_reply_entry, ({ entry }) => quoteRow(key, entry));
      // 送っている途中の依頼の引用は替えられない
      quote.setAttribute('aria-disabled', String(outbox.has(key)));
      $('row-menu').replaceChildren(quote, line('copy', M.row_copy, ({ entry }) => copyRow(key, entry)), line('select', M.row_select, startPicking), ...(translates(found.entry) ? [line('globe', M.translate_label, () => translate(row))] : []));
      first = quote;
    }
    $('row-cover').hidden = $('row-menu').hidden = false;
    markMenuRow();
    placeRowMenu();
    // 指で開いたときはフォーカスを移さない（打っている途中のキーボードを閉じない）
    if (from) first.focus();
  }
  // 投稿のメニュー（下から出る）: スタンプ・スレッドで返信・コピー・後で見る・（自分の投稿なら）編集と削除
  function postMenu(key, entry, line) {
    const rows = [];
    const stamps = faces.stamps.filter((stamp) => !stamp.auto);
    if (stamps.length) {
      const strip = el('div', 'stamp-strip');
      for (const stamp of stamps) {
        const mine = (entry.stamps || []).some((other) => other.name === stamp.name && other.mine);
        const node = button(mine ? 'stamp-pick mine' : 'stamp-pick', undefined, (event) => {
          markTap(event);
          const now = rowNamed(entry.row);
          closeRowMenu(true);
          if (now) react(now.entry, stamp.name);
        });
        node.tabIndex = -1;
        node.setAttribute('role', 'menuitemcheckbox');
        node.setAttribute('aria-checked', String(mine));
        node.setAttribute('aria-label', `${stamp.label}（${stamp.meaning}）`);
        node.append(stampMark(stamp.name), el('span', 'stamp-name', stamp.label));
        strip.append(node);
      }
      rows.push(strip);
    }
    if (key.startsWith('channel:')) rows.push(line('thread', M.thread_reply, ({ entry: now }) => openThread(now.row)));
    const quote = line('quote', M.quote_reply_entry, ({ entry: now }) => quoteRow(key, now));
    quote.setAttribute('aria-disabled', String(outbox.has(key) || Boolean(editing)));
    // スレッドの名前は、根の投稿に付く
    const root = entry.replies || entry.root;
    if (root) rows.push(line('rename', entry.thread_name ? M.thread_name_change : M.thread_name_set, ({ entry: now }) => nameThread(key, now)));
    rows.push(
      quote,
      line('copy', M.copy_text, ({ entry: now }) => copyRow(key, now)),
      line('select', M.row_select, startPicking),
      ...(translates(entry) ? [line('globe', M.translate_label, () => translate(entry.row))] : []),
      line('bookmark', entry.saved ? M.saved_remove : M.saved_add, ({ entry: now }) => postCall('save', { post: now.row, on: !now.saved })),
      line('bell', M.saved_remind, ({ entry: now }) => remindSheet((at) => postCall('remind', { post: now.row, at }))),
      ...(entry.remind ? [line('close', M.saved_remind_cancel.replace('{time}', momentText(entry.remind)), ({ entry: now }) => postCall('remind', { post: now.row, at: null }))] : []),
    );
    if (entry.from.key === 'user') {
      const edit = line('edit', M.post_edit, ({ entry: now }) => startEdit(key, now));
      edit.setAttribute('aria-disabled', String(outbox.has(key)));
      const remove = line('trash', M.post_delete, ({ entry: now }) => {
        if (window.confirm(M.post_delete_confirm)) postCall('delete', { post: now.row });
      });
      remove.classList.add('danger');
      rows.push(edit, remove);
    }
    return rows;
  }
  function nameThread(key, entry) {
    const name = window.prompt(M.thread_name_hint, entry.thread_name || '');
    if (name === null) return;
    postCall('thread_name', { agent: `channel:${key.split(':')[1]}`, post: entry.row, name });
  }

  // ---- 画像と動画を全画面で見る ----
  // 開くと履歴を 1 つ増やし、戻ると閉じる（× と下へ引く操作も、戻るのと同じ道を通す）。画像の計算は zoom.js。
  // item: { name, path: 保存するファイル（無ければ空）, shown(): 届いている画像の URL, load(): 届いていなければ頼む, failed, waiting }
  const VIEWER_TAP_MS = 300;
  function zoomable(image, open) {
    const node = button('zoomable', undefined, open);
    node.setAttribute('aria-label', [M.image_open, image.classList.contains('diagram') ? '' : image.alt].filter(Boolean).join(': '));
    node.append(image);
    return node;
  }
  const roundButton = (name, label, run) => {
    const made = button('icon-button', undefined, run);
    made.append(icon(name));
    made.setAttribute('aria-label', label);
    return made;
  };
  // 全画面の土台: バーと、中身を置く所。kind: 見た目の組、cleared: 片付けるときに 1 度呼ぶ。
  // open() で開くと viewer になり、履歴を戻すか、ほかの画面へ移ると remove() で片付く
  function viewerFrame(kind, cleared) {
    const node = el('dialog', kind);
    const stage = el('div', 'viewer-stage');
    const pager = el('div', 'viewer-pager');
    const keep = el('div', 'viewer-keep');
    let leaving = false;
    // 閉じる。履歴を戻すと popstate が片付ける（続けて押しても 1 つだけ戻る）
    const leave = () => {
      if (leaving) return;
      leaving = true;
      history.back();
    };
    const waits = button('awaiting', undefined, (event) => {
      markTap(event);
      if (inPanel()) go({ a: opened() }, null, false, '');
      else leave();
    });
    waits.append(icon('warning'), el('span', '', M.waiting), icon('chevron'));
    waits.hidden = true;
    const bar = el('div', 'viewer-bar');
    bar.append(roundButton('close', M.close, leave), pager, keep);
    const head = el('div', 'viewer-head');
    head.append(bar, waits);
    node.append(stage, head);
    // Esc や Android の戻る操作は、ブラウザが先にダイアログを閉じることがある
    node.addEventListener('cancel', (event) => { event.preventDefault(); leave(); });
    const frame = {
      node, head, stage, pager, waits, leave,
      leaving: () => leaving,
      // つなぎ直した
      joined() {},
      // 保存のボタン（path が空なら出さない）
      keep(path) {
        if (keep.dataset.path === path) return;
        keep.dataset.path = path;
        keep.replaceChildren(...(path ? [downloadButton(path)] : []));
      },
      await(waiting) {
        waits.hidden = !waiting;
        if (waiting) node.classList.remove('bare');
      },
      open() {
        viewer = frame;
        onViewer = true;
        place += 1;
        history.pushState({ i: place, trail: trailNow(), viewer: true }, '', location.hash || location.pathname);
        document.body.append(node);
        node.tabIndex = -1;
        node.showModal();
        node.focus();
        drawAwaiting();
        sendOpen();
      },
      remove() {
        viewer = null;
        if (node.open) node.close();
        node.remove();
        cleared();
      },
    };
    node.addEventListener('close', () => { if (viewer === frame) leave(); });
    return frame;
  }
  function openViewer(items, first, closed = () => {}) {
    if (viewer) return;
    const frame = viewerFrame('viewer', () => {
      clearTimeout(tapTimer);
      window.removeEventListener('resize', resized);
      closed(index);
    });
    const { node, stage, pager, waits, leave, leaving } = frame;
    const count = el('span', 'viewer-count');
    const before = roundButton('back', M.image_previous, () => show(index - 1));
    const after = roundButton('forward', M.image_next, () => show(index + 1));
    pager.hidden = items.length < 2;
    pager.append(before, count, after);

    let index = first;
    let at = Zoom.WHOLE;
    // 出している画像と、その前後（番号ごと。{ box, image }）
    const panes = new Map();
    const viewSize = () => ({ width: stage.clientWidth, height: stage.clientHeight });
    const naturalSize = () => {
      const pane = panes.get(index);
      return pane && pane.image && pane.image.naturalWidth ? { width: pane.image.naturalWidth, height: pane.image.naturalHeight } : null;
    };
    // 計算に使う大きさ。画像がまだ無ければ null
    const sizes = () => {
      const image = naturalSize();
      const view = viewSize();
      if (!image || !view.width || !view.height) return null;
      const size = Zoom.fit(image, view);
      return { size, view, limit: Zoom.most(image, size, window.devicePixelRatio || 1) };
    };
    const pose = (number, image) => {
      const view = viewSize();
      const { s, x, y } = number === index ? at : Zoom.WHOLE;
      image.style.transform = `translate(-50%, -50%) translate(${x}px, ${y}px) scale(${s})`;
      if (image.naturalWidth && view.width) image.style.width = `${Zoom.fit({ width: image.naturalWidth, height: image.naturalHeight }, view).width}px`;
    };
    // 画像と前後の並びを置く。shift: 指で動かしている分、smooth: 動かして見せるか
    const lay = (smooth, shift = { x: 0, y: 0 }) => {
      const view = viewSize();
      for (const [number, { box, image }] of panes) {
        const near = number === index;
        box.classList.toggle('moving', smooth);
        box.style.transform = `translate3d(calc(${(number - index) * 100}% + ${(number - index) * 16 + shift.x}px), ${near ? shift.y : 0}px, 0)`;
        if (!image) continue;
        image.classList.toggle('moving', smooth);
        pose(number, image);
      }
      node.style.setProperty('--shade', String(shift.y > 0 && view.height ? Math.max(0.4, 1 - shift.y / view.height) : 1));
    };
    const fill = (number, url) => {
      const pane = panes.get(number);
      if (!pane) return;
      const image = el('img', 'viewer-image');
      image.alt = items[number].name;
      image.draggable = false;
      image.addEventListener('load', () => pose(number, image));
      image.addEventListener('error', () => { if (panes.get(number) === pane) say(number, M.post_image_missing); });
      image.src = url;
      pose(number, image);
      pane.image = image;
      pane.box.replaceChildren(image);
    };
    const say = (number, text) => {
      const pane = panes.get(number);
      if (!pane) return;
      pane.image = null;
      pane.box.replaceChildren(el('p', 'viewer-note', text));
    };
    // 今の画像と前後を用意する。前後は、もう届いている物だけ出す
    const prepare = () => {
      for (const [number, { box }] of [...panes]) {
        if (Math.abs(number - index) <= 1) continue;
        box.remove();
        panes.delete(number);
      }
      for (const number of [index - 1, index, index + 1]) {
        const item = items[number];
        if (!item) continue;
        if (!panes.has(number)) {
          const box = el('div', 'viewer-pane');
          panes.set(number, { box, image: null, asked: false });
          stage.append(box);
        }
        const pane = panes.get(number);
        pane.box.setAttribute('aria-hidden', String(number !== index));
        if (!pane.image && item.shown()) fill(number, item.shown());
        else if (!pane.image && number === index && !pane.asked) ask(number, pane);
      }
    };
    const ask = async (number, pane) => {
      pane.asked = true;
      if (items[number].waiting) say(number, items[number].waiting);
      else pane.box.replaceChildren(icon('image'));
      try {
        const url = await items[number].load();
        if (url) fill(number, url);
        else say(number, items[number].failed || M.post_image_missing);
      } catch (error) {
        // 前後へ移って戻れば、もう一度頼む
        pane.asked = false;
        say(number, items[number].waiting ? pdfFailure(error) : failure(error));
      }
    };
    const show = (next, smooth = true) => {
      if (!items[next] || leaving()) return;
      index = next;
      at = Zoom.WHOLE;
      const { name, path } = items[index];
      const title = M.image_viewer_title.replace('{i}', index + 1).replace('{n}', items.length);
      node.setAttribute('aria-label', items.length > 1 ? `${title} ${name}` : name);
      count.textContent = `${index + 1} / ${items.length}`;
      before.disabled = index === 0;
      after.disabled = index === items.length - 1;
      frame.keep(path);
      prepare();
      lay(smooth);
    };
    const zoom = (next) => { at = next; lay(true); };

    // ---- 指の操作 ----
    const fingers = new Map();
    // 今の動き: { from: 始めの指の所, at: 始めの倍率と位置, means, moved, began, trail: 最近の指の所 }
    let act = null;
    let tapped = null;
    let tapTimer = null;
    const pointOf = (event) => {
      const box = stage.getBoundingClientRect();
      return { x: event.clientX - box.left - box.width / 2, y: event.clientY - box.top - box.height / 2 };
    };
    const grip = () => {
      const [one, two = one] = [...fingers.values()];
      return { x: (one.x + two.x) / 2, y: (one.y + two.y) / 2, gap: Math.hypot(one.x - two.x, one.y - two.y) };
    };
    // 指の数が変わるたびに、そこから測り直す
    const begin = (now, moved) => {
      const from = grip();
      act = { from, at, means: fingers.size > 1 ? 'pinch' : '', moved, began: now, trail: [{ ...from, now }] };
    };
    const speedOf = (trail, now) => {
      const [old] = trail;
      const last = trail[trail.length - 1];
      const time = now - old.now;
      return time > 0 ? { x: (last.x - old.x) / time, y: (last.y - old.y) / time } : { x: 0, y: 0 };
    };
    stage.addEventListener('pointerdown', (event) => {
      if (leaving() || fingers.size > 1 || (event.pointerType === 'mouse' && event.button !== 0)) return;
      stage.setPointerCapture(event.pointerId);
      fingers.set(event.pointerId, pointOf(event));
      // 横や下へ動かしている途中で 2 本目が触れたら、動かした分は戻す
      begin(event.timeStamp, fingers.size > 1);
    });
    stage.addEventListener('pointermove', (event) => {
      if (!fingers.has(event.pointerId) || !act) return;
      fingers.set(event.pointerId, pointOf(event));
      const to = grip();
      const move = { x: to.x - act.from.x, y: to.y - act.from.y };
      if (!act.moved && !Press.moved(act.from, to)) return;
      act.moved = true;
      act.trail = [...act.trail.filter(({ now }) => event.timeStamp - now < 100), { ...to, now: event.timeStamp }];
      if (!act.means) act.means = Zoom.meaning(act.at, move);
      const now = sizes();
      if (act.means === 'pinch' && now) {
        at = Zoom.pinched(act.at, act.from, to, now.limit);
        lay(false);
      } else if (act.means === 'pan' && now) {
        at = Zoom.dragged(act.at, move, now.size, now.view);
        lay(false);
      } else if (act.means === 'turn') {
        lay(false, { x: Zoom.turning(move.x, index > 0, index < items.length - 1), y: 0 });
      } else if (act.means === 'drop') {
        lay(false, { x: move.x, y: Math.max(0, move.y) });
      }
    });
    const lift = (event, cancelled) => {
      if (!fingers.has(event.pointerId)) return;
      const to = grip();
      fingers.delete(event.pointerId);
      const done = act;
      act = null;
      if (leaving() || !done) return;
      const now = sizes();
      if (fingers.size) {
        // 1 本を離しても、残りの指で動かし続けられる
        begin(event.timeStamp, true);
        if (at.s <= 1) act.means = 'none';
        return;
      }
      if (!done.moved) {
        if (cancelled || event.timeStamp - done.began >= Press.HOLD_MS) return;
        tap(to, event.timeStamp);
        return;
      }
      const move = { x: to.x - done.from.x, y: to.y - done.from.y };
      const speed = cancelled ? { x: 0, y: 0 } : speedOf(done.trail, event.timeStamp);
      const { width, height } = viewSize();
      if (done.means === 'turn' && !cancelled) {
        const way = Zoom.turned(move.x, speed.x, width, index > 0, index < items.length - 1);
        if (way) { show(index + way); return; }
      }
      if (done.means === 'drop' && !cancelled && Zoom.dropped(move.y, speed.y, height)) {
        lay(true, { x: move.x, y: height });
        leave();
        return;
      }
      if (!now) at = Zoom.WHOLE;
      else if (done.means === 'pan') at = Zoom.settled(Zoom.glided(at, speed, now.size, now.view), now.size, now.view, now.limit);
      else at = Zoom.settled(at, now.size, now.view, now.limit, to);
      lay(true);
    };
    stage.addEventListener('pointerup', (event) => lift(event, false));
    stage.addEventListener('pointercancel', (event) => lift(event, true));
    // iOS がページ全体を拡大しないようにする（拡大はこちらで行う）
    for (const name of ['gesturestart', 'gesturechange']) node.addEventListener(name, (event) => event.preventDefault());
    // 1 回のタップはバーの出し入れ、続けて 2 回は拡大
    const tap = (point, now) => {
      clearTimeout(tapTimer);
      if (Press.again(tapped, point, now)) {
        tapped = null;
        const known = sizes();
        if (known) zoom(Zoom.doubled(at, point, known.size, known.view, known.limit));
        return;
      }
      tapped = { ...point, at: now };
      tapTimer = setTimeout(() => node.classList.toggle('bare', waits.hidden && !node.classList.contains('bare')), VIEWER_TAP_MS);
    };
    node.addEventListener('keydown', (event) => {
      if (event.key === 'ArrowLeft') show(index - 1);
      else if (event.key === 'ArrowRight') show(index + 1);
      else if (event.key === '+' || event.key === '-') {
        const known = sizes();
        if (known) zoom(event.key === '-' ? Zoom.WHOLE : Zoom.doubled(Zoom.WHOLE, Zoom.WHOLE, known.size, known.view, known.limit));
      } else return;
      event.preventDefault();
    });
    const resized = () => {
      const now = sizes();
      if (now) at = Zoom.settled(at, now.size, now.view, now.limit);
      lay(false);
    };
    window.addEventListener('resize', resized);

    frame.open();
    show(index, false);
  }

  // ---- 動画を再生する ----
  // 中身は、Mac が発行した URL から、ブラウザが必要な所だけを読む（remote_media.rs）。押すまで何も頼まない。
  const MEDIA_TOUCH_MS = 10000;
  // 一時停止中の失敗を、Mac が送るのをやめたため（60 秒受け取られないとき。remote_media.rs の STALL）とみなす、開いてからの時間。
  // 再生できない動画は開いてすぐ失敗する
  const MEDIA_IDLE_MS = 30000;
  function openVideo(path, name) {
    if (viewer) return;
    const agent = opened();
    // 今の動画の ID（まだ無ければ空）と、読み直しを始めた再生位置
    let media = '';
    let retried = -1;
    // 最後に操作を知らせた時刻（開いた時も含む）
    let touched = 0;
    let openedAt = 0;
    // つながるのを待っている間の、続きの位置と、再生していたか
    let waiting = null;
    const cut = el('p', 'connection', M.disconnected);
    cut.setAttribute('role', 'status');
    const release = () => {
      if (media) call('media_close', { agent, media }).catch(() => {});
      media = '';
    };
    const video = el('video', 'viewer-video');
    const frame = viewerFrame('viewer playing', () => {
      // 続きの読み込みも止める
      video.pause();
      video.removeAttribute('src');
      video.load();
      release();
    });
    const { node, stage, pager } = frame;
    node.setAttribute('aria-label', name);
    pager.hidden = true;
    frame.keep(path);
    video.controls = true;
    video.preload = 'none';
    video.setAttribute('playsinline', '');
    // 映す先の機器は、この URL を読めない
    video.disableRemotePlayback = true;
    const say = (text) => stage.replaceChildren(el('p', 'viewer-note', text));
    // 開いて再生する。from: 続きから始める位置
    const start = async (from, playing = true) => {
      waiting = null;
      cut.remove();
      try {
        const made = await call('media_open', { agent, path });
        media = made.id;
        openedAt = touched = performance.now();
        // 待つ間に閉じた
        if (viewer !== frame) return release();
        video.src = made.url;
        if (from > 0) video.currentTime = from;
        // 拒否されたら、再生バーのボタンで始めてもらう
        if (playing) video.play().catch(() => {});
      } catch (error) {
        if (viewer !== frame) return undefined;
        if (error.message !== 'offline') say(error.message === 'wrong_kind' ? M.video_failed : failure(error));
        else {
          // つながったら、続きから開く
          waiting = { from, playing };
          retried = -1;
          frame.head.append(cut);
        }
      }
      return undefined;
    };
    frame.joined = () => { if (waiting) start(waiting.from, waiting.playing); };
    // 通信が切れた・ファイルが変わったときも同じ知らせなので、1 度は開き直す。同じ所でまた止まれば、再生できない形式とみなす
    video.addEventListener('error', () => {
      if (viewer !== frame || !media) return;
      release();
      const at = video.currentTime || 0;
      // 一時停止している間に Mac が送るのをやめた。続きを読むのは、再生を始めてから
      if (video.paused && performance.now() - openedAt >= MEDIA_IDLE_MS) { start(at, false); return; }
      if (retried >= 0 && at - retried < 1) { say(M.video_failed); return; }
      retried = at;
      start(at, !video.paused);
    });
    // 再生・一時停止・シークは人の操作なので、使わない時間を数え直してもらう。再生が進むだけでは数えない
    for (const kind of ['play', 'pause', 'seeked']) {
      video.addEventListener(kind, () => {
        const now = performance.now();
        // 最後まで再生して止まったのは、人の操作ではない
        if (!media || video.ended || now - touched < MEDIA_TOUCH_MS) return;
        touched = now;
        // 再生バーに触れても、画面には触れた知らせが届かないので、人の操作だと添える
        call('media_touch', { agent, idle: false }).catch(() => {});
      });
    }
    stage.append(video);
    frame.open();
    start(0);
  }

  // ---- 下から出るシート（予約・リマインダーの時刻と、行の操作） ----
  let openedSheet = null;
  function closeSheet() {
    if (openedSheet) openedSheet.close();
  }
  function openSheet(title, rows) {
    closeSheet();
    const node = el('dialog', 'sheet-dialog');
    node.setAttribute('aria-label', title);
    node.append(el('h2', 'sheet-title', title), ...rows);
    // 外側（覆い）を押したら閉じる
    node.addEventListener('click', (event) => { if (event.target === node) { markTap(event); node.close(); } });
    node.addEventListener('close', () => {
      node.remove();
      if (openedSheet === node) openedSheet = null;
    });
    document.body.append(node);
    openedSheet = node;
    node.tabIndex = -1;
    node.showModal();
    // 開いただけで最初の行が選ばれて見えないよう、シートそのものにフォーカスを置く
    node.focus();
  }
  function sheetRow(name, label, run) {
    const node = button('bar-menu-row', undefined, (event) => {
      markTap(event);
      closeSheet();
      run();
    });
    node.append(icon(name), el('span', 'bar-menu-name', label));
    return node;
  }
  // 選べる時刻（Mac の予約と同じ 4 つ。端末の時刻で数える）
  function whenPresets() {
    const now = new Date();
    const morning = (days) => new Date(now.getFullYear(), now.getMonth(), now.getDate() + days, 9);
    return [
      [M.schedule_in_30_minutes, new Date(now.getTime() + 30 * 60000)],
      [M.schedule_in_1_hour, new Date(now.getTime() + 60 * 60000)],
      [M.schedule_tomorrow_morning, morning(1)],
      [M.schedule_next_monday_morning, morning((8 - now.getDay()) % 7 || 7)],
    ];
  }
  const secsOf = (date) => Math.floor(date.getTime() / 1000);
  // 時刻を選ぶシート。pick には UNIX 秒を渡す
  function timeSheet(title, label, pick) {
    const rows = whenPresets().map(([name, date]) => {
      const row = sheetRow('clock', name, () => pick(secsOf(date)));
      row.append(el('span', 'sheet-when', momentText(secsOf(date))));
      return row;
    });
    const wrap = el('label', 'field sheet-field');
    const input = el('input', 'when-input');
    input.type = 'datetime-local';
    const later = new Date(Date.now() + 60 * 60000);
    later.setMinutes(later.getMinutes() - later.getTimezoneOffset(), 0, 0);
    input.value = later.toISOString().slice(0, 16);
    wrap.append(el('span', 'field-name', M.when_label), input);
    const refused = el('p', 'field-error');
    refused.hidden = true;
    refused.setAttribute('role', 'alert');
    const set = button('primary', label, (event) => {
      const at = secsOf(new Date(input.value));
      if (!(at > Date.now() / 1000)) {
        refused.textContent = M.schedule_past;
        refused.hidden = false;
        return;
      }
      markTap(event);
      closeSheet();
      pick(at);
    });
    openSheet(title, [...rows, wrap, refused, set]);
  }

  // ---- やることとタスク ----
  const openTodos = new Set();
  function todoCard(todos) {
    const card = el('section', 'card queue');
    for (const list of todos) {
      const node = el('details', 'todo');
      node.open = openTodos.has(list.id);
      node.addEventListener('toggle', () => { if (node.open) openTodos.add(list.id); else openTodos.delete(list.id); });
      const head = el('summary', 'queue-head');
      const text = el('div', 'queue-head-text');
      text.append(el('span', 'queue-title', `${list.name} ${list.done}/${list.total}`));
      if (list.current) text.append(el('span', 'queue-note', list.current));
      head.append(icon('chevron'), text);
      node.append(head, ...list.cards.map(({ title, mark }) => {
        const row = el('div', `todo-row ${mark}`);
        row.append(el('span', 'todo-mark', mark === 'done' ? '☑' : '☐'), el('span', '', title));
        if (mark === 'done') row.append(el('span', 'sr-only', M.saved_done_note));
        return row;
      }));
      card.append(node);
    }
    return card;
  }
  // 経過時間は端末で数える（Mac からは始まった時刻だけが届く）
  const spanText = (from) => {
    const secs = Math.max(0, Math.floor(Date.now() / 1000) - from);
    const two = (value) => String(value).padStart(2, '0');
    return secs < 3600 ? `${Math.floor(secs / 60)}:${two(secs % 60)}` : `${Math.floor(secs / 3600)}:${two(Math.floor(secs / 60) % 60)}:${two(secs % 60)}`;
  };
  setInterval(() => {
    for (const node of document.querySelectorAll('.task-clock')) node.textContent = spanText(Number(node.dataset.from));
  }, 1000);
  function taskCard(key, tasks) {
    const card = el('section', 'card queue');
    const head = el('div', 'queue-head');
    const text = el('div', 'queue-head-text');
    text.append(el('span', 'queue-title', `${M.task_tray_title} ${tasks.length}`));
    head.append(text);
    card.append(head, ...tasks.map((task) => taskRow(key, task)));
    return card;
  }
  function taskRow(key, task) {
    const row = el('div', 'queue-row task-row');
    const open = button('task-open', undefined, (event) => { markTap(event); showTask(key, task); });
    const text = el('span', 'row-text');
    const head = el('span', 'task-head');
    head.append(el('span', 'task-name', task.name));
    text.append(head);
    const note = [task.state || '', task.stopping ? M.task_stopping : task.progress].filter(Boolean).join(' · ');
    if (note) text.append(el('span', 'row-sub task-note', note));
    open.setAttribute('aria-label', `${task.kind}: ${task.name}`);
    open.append(icon(task.icon), text);
    row.append(open);
    if (task.started && !task.state) {
      const clock = el('span', 'queue-when task-clock', spanText(task.started));
      clock.dataset.from = task.started;
      row.append(clock);
    }
    if (task.stoppable) {
      const stop = button('queue-remove', undefined, async (event) => {
        markTap(event);
        stop.disabled = true;
        await talk(key, 'stop_task', { task: task.id });
      });
      stop.append(icon('stop'));
      stop.disabled = task.stopping;
      stop.title = M.background_stop;
      stop.setAttribute('aria-label', `${M.background_stop}: ${task.name}`);
      row.append(stop);
    }
    return row;
  }
  // 会話の操作を頼む。できなければ理由を知らせて null を返す
  async function talk(key, kind, args = {}) {
    let reason = M.error_not_found;
    try {
      const value = await call(`talk_${kind}`, { agent: key, ...args });
      if (value.state === 'done' || value.state === 'ready') return value;
      if (value.state === 'refused') reason = value.reason;
    } catch (error) {
      reason = failure(error);
    }
    window.alert(reason);
    return null;
  }
  async function showTask(key, task) {
    const value = await talk(key, 'task', { task: task.id });
    if (!value || opened() !== key) return;
    openSheet(task.name, [
      el('p', 'sheet-text', [task.kind, value.status, value.progress].filter(Boolean).join(' · ')),
      ...(value.lines.length ? [el('pre', 'task-lines', value.lines.join('\n'))] : []),
    ]);
  }

  // ---- 会話の書き出し ----
  function saveBlob(name, parts, type) {
    const link = el('a');
    link.href = URL.createObjectURL(new File(parts, name, { type }));
    link.download = name;
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
  }
  function exportSheet(key) {
    const check = (label, checked) => {
      const wrap = el('label', 'export-check');
      const input = el('input');
      input.type = 'checkbox';
      input.checked = checked;
      wrap.append(input, el('span', '', label));
      return { wrap, input };
    };
    const outputs = check(M.export_outputs, true);
    const diffs = check(M.export_changes, true);
    const tilde = check(M.export_home, true);
    const save = button('primary', M.export_html, async () => {
      save.disabled = true;
      const value = await talk(key, 'export', { tool_output: outputs.input.checked, diffs: diffs.input.checked, tilde: tilde.input.checked });
      closeSheet();
      if (value) saveBlob(value.name, [value.html], 'text/html');
    });
    openSheet(M.export_title, [outputs.wrap, diffs.wrap, tilde.wrap, el('p', 'sheet-text sheet-warn', M.export_warning), save]);
  }

  // ---- 予約 ----
  // 入力欄の文・添付・引用を、選んだ時刻に送るよう予約する。受け付けられるまでは、入力欄に残す
  const canSchedule = (c) => sendable(c) && !editing && attachedOf(c.key).every((entry) => entry.file) && (!quoted.has(c.key) || quoted.get(c.key).pinned) && connected();
  const scheduling = new Set();
  async function scheduleRequest(key, at) {
    if (!shell || shell.key !== key || !canSchedule(conversation) || scheduling.has(key)) return;
    const text = shell.input.value.trim();
    const quote = quoted.get(key) || {};
    scheduling.add(key);
    refusals.delete(key);
    notices.delete(key);
    drawComposer();
    let reason = null;
    try {
      const value = await call('schedule_add', { agent: key, text, inserted: carriedOf(key), files: attachedOf(key).map((entry) => entry.file), quote: quote.id || null, quote_part: quote.part || null, at });
      if (value.state !== 'done') reason = value.reason || M.not_found;
    } catch (error) {
      reason = error.message === 'offline' ? M.schedule_unsure : failure(error);
    }
    scheduling.delete(key);
    if (reason) refusals.set(key, reason);
    else {
      composing.delete(key);
      attached.delete(key);
      quoted.delete(key);
      if (shell && shell.key === key) shell.input.value = '';
      notices.set(key, (isPosts(key) ? M.schedule_post_added : M.schedule_added).replace('{time}', momentText(at)));
    }
    drawComposer();
    fitInput();
  }
  async function scheduleCall(key, kind, args) {
    let reason = M.schedule_gone;
    try {
      const value = await call(`schedule_${kind}`, { agent: key, ...args });
      if (value.state === 'done' || value.state === 'ready') return value;
      if (value.state === 'refused') reason = value.reason;
    } catch (error) {
      reason = failure(error);
      if (error.message === 'offline') reason = M.schedule_unsure;
    }
    notices.set(key, reason);
    drawComposer();
    return null;
  }
  // 取り消す。自分の予約は、先に中身を受け取ってから取り消し、入力欄に戻す（途中で切れても文を失わない）
  async function cancelSchedule(key, entry) {
    const taken = entry.mine ? await scheduleCall(key, 'take', { scheduled: entry.id }) : null;
    if (entry.mine && !taken) return;
    const gone = await scheduleCall(key, 'cancel', { scheduled: entry.id });
    if (gone) notices.delete(key);
    drawComposer();
    if (!taken || !gone) return;
    restoring.set(key, [...(restoring.get(key) || []), { key, id: entry.id, token: entry.id, text: taken.text, files: taken.files, lost: taken.lost, quote: taken.quote, inserted: taken.inserted || null, phase: 'confirm', flying: false }]);
    restoreBacks(key);
  }
  function scheduleCard(c) {
    const card = el('section', 'card queue');
    const head = el('div', 'queue-head');
    const text = el('div', 'queue-head-text');
    text.append(el('span', 'queue-title', `${isPosts(c.key) ? M.schedule_posts_title : M.schedule_list_title} ${c.scheduled.length}`));
    head.append(text);
    card.append(head);
    for (const entry of c.scheduled) {
      const row = el('div', 'queue-row');
      row.append(el('span', 'queue-when', momentText(entry.at)));
      if (entry.missed) row.append(el('span', 'badge warn', M.schedule_missed_short));
      if (entry.quote) row.append(icon('quote'));
      if (entry.files) row.append(icon('clip'));
      const body = [entry.by, entry.text || M.schedule_post_images.replace('{n}', entry.files)].filter(Boolean).join('  ');
      row.append(el('span', 'queue-text', body));
      if (entry.status) row.append(el('span', 'queue-note', entry.status));
      const more = button('queue-remove', undefined, (event) => { markTap(event); scheduleSheet(c.key, entry); });
      more.append(icon('more'));
      more.setAttribute('aria-label', `${M.schedule_menu}: ${body}`);
      // 送っている途中の投稿は、もう変えられない
      more.disabled = isPosts(c.key) && Boolean(entry.status);
      row.append(more);
      card.append(row);
    }
    return card;
  }
  function scheduleSheet(key, entry) {
    const args = { scheduled: entry.id };
    const waiting = !entry.status;
    openSheet(entry.by || M.schedule_list_title, [
      el('p', 'sheet-text', entry.text || M.schedule_post_images.replace('{n}', entry.files)),
      ...(waiting ? [sheetRow('send', M.schedule_send_now, () => scheduleCall(key, 'now', args))] : []),
      ...(waiting && !entry.fixed ? [sheetRow('clock', M.schedule_move, () => timeSheet(M.schedule_move, M.schedule_set, (at) => scheduleCall(key, 'move', { ...args, at })))] : []),
      sheetRow('close', M.schedule_cancel, () => cancelSchedule(key, entry)),
    ]);
  }
  function placeRowMenu() {
    if (!rowMenu) return;
    const menu = $('row-menu');
    // 投稿のメニューは、いつも画面の下に出す（場所は app.css の .row-menu.sheet）
    if (menu.classList.contains('sheet')) {
      menu.style.left = menu.style.top = '';
      return;
    }
    const shown = window.visualViewport;
    const view = shown ? { left: shown.offsetLeft, top: shown.offsetTop, width: shown.width, height: shown.height } : { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight };
    const { left, top } = Press.placed(rowMenu.at, { width: menu.offsetWidth, height: menu.offsetHeight }, view);
    menu.style.left = `${left}px`;
    menu.style.top = `${top}px`;
  }
  // どの行のメニューかを、行の地で示す
  function markMenuRow() {
    for (const { entry, node } of shell ? shell.entries.values() : []) node.classList.toggle('held', Boolean(rowMenu) && entry.row === rowMenu.row);
  }
  function closeRowMenu(back) {
    if (!rowMenu) return;
    const { from } = rowMenu;
    rowMenu = null;
    $('row-cover').hidden = $('row-menu').hidden = true;
    markMenuRow();
    if (back && from && from.isConnected) from.focus({ preventScroll: true });
    unhold();
  }
  $('row-menu').setAttribute('aria-label', M.row_menu);
  $('row-cover').addEventListener('click', (event) => { markTap(event); closeRowMenu(true); });
  document.addEventListener('keydown', (event) => {
    if (!rowMenu) return;
    if (event.key === 'Escape') { event.preventDefault(); return closeRowMenu(true); }
    if (event.key === 'Tab') return closeRowMenu(true);
    const rows = [...$('row-menu').querySelectorAll('button')];
    const to = Bar.step(event.key, rows.indexOf(document.activeElement), rows.length);
    if (to === null) return undefined;
    event.preventDefault();
    return rows[to].focus();
  });
  window.addEventListener('resize', placeRowMenu);
  if (window.visualViewport) window.visualViewport.addEventListener('resize', placeRowMenu);

  // 全文をコピーする。画面の文は長いと切ってあるので（cut）、そのときだけ Mac から全文をもらう。iOS は押した流れの中でしか写せない
  // ので、待つ文は約束のまま渡す
  async function copyRow(key, entry) {
    const whole = async () => {
      const value = await (isPosts(key) ? call('post_text', { agent: key, post: entry.row }) : call('row_text', { agent: key, row: entry.row }));
      if (value.state !== 'text') throw new Error('not_found');
      return value.text;
    };
    let note = M.row_copied;
    try {
      if (!entry.cut) await navigator.clipboard.writeText(entry.text);
      else {
        const text = whole();
        try {
          await navigator.clipboard.write([new ClipboardItem({ 'text/plain': text.then((all) => new Blob([all], { type: 'text/plain' })) })]);
        } catch {
          // ClipboardItem が無い・約束を受けないブラウザでは、文が届いてから書く
          await navigator.clipboard.writeText(await text);
        }
      }
    } catch {
      note = M.row_copy_failed;
    }
    notices.set(key, note);
    drawComposer();
  }

  // 「字を選ぶ」: 押した行の文を選んだ形から始め、終わるまで長押しを OS に任せる（どの行でも、今までどおり選べる）
  function startPicking({ entry, node }, inset) {
    setPicking(true);
    pickedFrom = entry.row;
    // 返事は、Markdown を解かない形に作り直してから選ぶ
    if (entry.kind === 'assistant') {
      render();
      node = (rowNamed(entry.row) || { node }).node;
    }
    const was = placeNow();
    hold();
    drawPicking();
    // 低い横向きの画面では入力欄が畳まれて（app.css の .choosing）、行の場所が動く。長押しした所が見えなくなる分だけ動かし、終わったら
    // 戻せるよう、始める前の場所を持つ。畳まない画面（縦向き）では何も動かさない
    const folded = composerFolded();
    const rect = node.getBoundingClientRect();
    const shift = Press.reveal(folded, Math.min(rect.top + inset, rect.bottom), openRoom());
    if (shift) window.scrollBy(0, shift);
    if (folded) {
      keepPlace();
      holding.fold(was, seen.max);
    }
    const text = node.querySelector('.msg-text');
    if (text) window.getSelection().selectAllChildren(text);
    refreshChoice();
  }
  function endPicking() {
    if (!picking) return;
    setPicking(false);
    pickedFrom = choice = null;
    aim.drop();
    window.getSelection().removeAllRanges();
    drawPicking();
    render();
    // 畳んでいたなら、始める前の場所へ戻す（どこへ戻すか・一番下へ動くかは Press.holding が決める。一番下へは unhold が動かす）
    if (holding.folded()) {
      const y = holding.unfold(window.innerWidth);
      if (y !== null) window.scrollTo(0, y);
      keepPlace();
    }
    unhold();
  }
  // 「字を選ぶ」の間の、入力欄が畳まれているか（低い横向きの画面。app.css の .choosing）
  const composerFolded = () => shell.input.offsetHeight === 0;
  // 今の場所から一番下までの、入力欄を畳まない画面での残り（畳むのを少しだけやめて測る。描く前に戻すので、画面には出ない）
  function unfoldedLeft() {
    shell.form.classList.remove('choosing');
    const left = pageEnd() - window.scrollY;
    shell.form.classList.add('choosing');
    return left;
  }
  function drawPicking() {
    // 出ている物を作り直さない（読み上げが、同じ知らせを繰り返さないように）
    if (!shell) return;
    shell.form.classList.toggle('choosing', picking);
    if (!picking || !shell.picking.hasChildNodes()) {
      shell.picking.hidden = !picking;
      shell.picking.replaceChildren(...(picking ? [el('span', '', M.row_select_note), ...(isPosts(shell.key) ? [] : [pickButton()]), button('tool-button', M.row_select_done, (event) => { markTap(event); endPicking(); })] : []));
    }
    refreshChoice();
  }

  // 「選んだ所を引用」。選んでいる所 { row: 行の名前, node: 行の要素, at, all }（Press.chosen の形。選んでいなければ null）と、「字を選ぶ」を
  // 始めた行の名前、ボタンを押す間の覚え（Press.aiming）
  let choice = null;
  let pickedFrom = null;
  const aim = Press.aiming();
  // 行の文 holder の中の、何字目か（文より前なら 0、後ろなら終わり）
  function offsetIn(holder, node, offset) {
    const range = document.createRange();
    range.selectNodeContents(holder);
    const side = range.comparePoint(node, offset);
    if (side < 0) return 0;
    if (side === 0) range.setEnd(node, offset);
    return String(range).length;
  }
  function readChoice() {
    const selection = window.getSelection();
    // 投稿は、Markdown を解いた字を出しているので、選んだ所の引用は出さない（コピーだけ）
    if (!picking || !shell || isPosts(shell.key) || !selection.rangeCount || selection.isCollapsed) return null;
    const range = selection.getRangeAt(0);
    const rows = [];
    for (const { entry, node } of shell.entries.values()) {
      const holder = entry.row && node.querySelector('.msg-text');
      if (!holder || !range.intersectsNode(holder)) continue;
      // Markdown を解いて出している返事は、字の位置が文と合わないので、行の全体とみなす
      const solved = holder.classList.contains('md');
      const from = solved ? 0 : offsetIn(holder, range.startContainer, range.startOffset);
      const to = solved ? entry.text.length : offsetIn(holder, range.endContainer, range.endOffset);
      if (entry.text.slice(from, to).trim()) rows.push({ row: entry.row, node, text: entry.text, from, to });
    }
    if (!rows.length) return null;
    // またがって選んだら、「字を選ぶ」を始めた行（そこを選んでいなければ、選び始めの行）の、全体の引用
    const { row, node, text, from, to } = rows.find((one) => one.row === pickedFrom) || rows[0];
    const count = (part) => part.replace(/\s/g, '').length;
    const across = rows.length > 1 || count(String(range)) > count(text.slice(from, to));
    const chosen = Press.chosen(text, from, to, across);
    return chosen && { row, node, ...chosen };
  }
  function refreshChoice() {
    if (!picking || !shell) return;
    choice = readChoice();
    aim.changed(choice);
    if (aim.pressing()) return;
    const node = shell.picking.querySelector('.pick-quote');
    // 押せない間も場所は変えない。送っている途中の依頼の引用は替えられない
    const off = String(!choice || outbox.has(shell.key));
    if (node && node.getAttribute('aria-disabled') !== off) node.setAttribute('aria-disabled', off);
  }
  function pickButton() {
    const node = button('tool-button pick-quote', M.quote_picked, (event) => {
      const pick = aim.take(choice, performance.now());
      if (!pick || outbox.has(shell.key)) return refreshChoice();
      const { key } = shell;
      // 押している間に発言が直されると、要素は作り直される。Mac を起動し直すと、要素はそのままで名前だけが替わる
      const found = rowNamed(pick.row) || [...shell.entries.values()].find((entry) => entry.node === pick.node && entry.entry.row);
      // 帯が消えて下の物が動くので、続けて押した 2 回目を受けない
      markTap(event);
      endPicking();
      if (found) return quoteRow(key, found.entry, Press.settled(pick, found.entry.text));
      // 前に付けた引用があれば、そのまま残す。前の誤り（断られたわけ）が出ていると知らせが隠れるので、消してから出す
      refusals.delete(key);
      notices.set(key, M.quote_missing);
      return drawComposer();
    });
    node.addEventListener('pointerdown', (event) => {
      refreshChoice();
      aim.down(choice, event.pointerId);
      aimRect = node.getBoundingClientRect();
    });
    // 押すとフォーカスが移って選択が消えるのを、止められるブラウザでは止める
    node.addEventListener('mousedown', (event) => event.preventDefault());
    return node;
  }
  // ボタンを押す間の覚えは、その 1 回の押しだけの物。どこかに次に触れた・取りやめた・キーを押したら捨てる（ボタンの pointerdown より先に
  // 届くよう、窓から拾う）。離したら、ボタンの上だったときだけ、押した知らせが来るまで持つ
  const forgetAim = () => { aim.drop(); refreshChoice(); };
  for (const name of ['pointerdown', 'pointercancel', 'keydown']) window.addEventListener(name, forgetAim, true);
  // 押し込んだときのボタンの場所。押している間に会話が縮むと、指の下でボタンが動くので、離した所はこれと比べる
  let aimRect = null;
  window.addEventListener('pointerup', (event) => {
    if (!aim.pressing()) return;
    aim.up(event.pointerId, Press.on(aimRect, { x: event.clientX, y: event.clientY }), performance.now());
    refreshChoice();
  }, true);
  document.addEventListener('selectionchange', refreshChoice);
  // 会話の画面を離れる・作り直すとき、行の操作を全部やめる
  function leaveRows() {
    endPress();
    closeRowMenu(false);
    setPicking(false);
    pickedFrom = choice = null;
    aim.drop();
    parked = false;
    holding = null;
    // ほかの画面へ行って戻ったあとに受け付けが届いても、動かさない
    moves += 1;
  }
  // 選んだ字を OS のメニューでコピーしたら、終わりにする
  document.addEventListener('copy', () => { if (picking) setTimeout(endPicking, 0); });

  // 送れるか（送っている途中の依頼が無い・文かファイルがある。作業中でもよい。添付を送り終えていなければ、終わるまでためる）
  const sendable = (c) => Boolean(c && shell && shell.key === c.key && !outbox.has(c.key)
    && (editing ? !editing.saving && shell.input.value.trim() : attachedOf(c.key).length || (c.reviews || []).length || shell.input.value.trim()));

  // 入力欄: ファイルの札（名前と ×。Mac へ送っている間はその様子）と、依頼を送っている様子
  function drawComposer() {
    if (!shell) return;
    const { key } = shell;
    noticeScroll();
    // 一番下を見ているときに札や知らせで欄が高くなっても、一番下に付いたままにする
    const following = shell.entries.size > 0 && nearBottom() && !parked && !holding;
    const request = outbox.get(key);
    const scrolled = shell.chips.scrollTop;
    shell.chips.replaceChildren(...attachedOf(key).map((entry) => {
      const chip = el('div', 'attached-chip');
      const name = el('span', 'attached-name', entry.name);
      const remove = button('attached-remove', undefined, () => dropAttached(key, entry));
      remove.append(icon('close'));
      remove.title = M.attach_remove;
      remove.setAttribute('aria-label', `${M.attach_remove}: ${entry.name}`);
      remove.disabled = Boolean(request);
      chip.append(icon('file'), name);
      if (!entry.file) chip.append(el('span', 'attached-note', connected() ? M.attach_sending : M.attach_waiting));
      chip.append(remove);
      return chip;
    }));
    shell.chips.hidden = !attachedOf(key).length;
    shell.chips.scrollTop = scrolled;
    drawQuote(key, Boolean(request));
    drawPicking();
    drawEdit();
    shell.input.readOnly = Boolean(request) || Boolean(editing && editing.saving);
    shell.attach.disabled = Boolean(request) || Boolean(editing);
    drawButtons();
    const refusal = refusals.get(key);
    shell.note.className = refusal ? 'composer-note danger' : 'composer-note';
    shell.note.replaceChildren();
    const notice = refusal || request ? null : notices.get(key);
    if (refusal || notice) shell.note.append(el('span', '', refusal || notice));
    if (request) {
      const phases = { replying: M.send_replying, checking: M.send_checking, uploading: M.send_uploading, waiting: M.send_waiting };
      shell.note.append(el('span', '', phases[Outbox.phase(request, connected())]));
      const release = Outbox.release(request, Date.now());
      if (release === 'cancel') shell.note.append(button('tool-button', M.send_cancel, () => releaseRequest(key)));
      if (release === 'let_go') shell.note.append(button('tool-button', M.send_let_go, () => letGoRequest(key)));
    }
    shell.note.hidden = !request && !refusal && !notice;
    slimComposer();
    if (following && !readsDown()) toBottom();
    // 欄が低くなって、位置がずれることがある
    keepPlace();
  }

  function forgetAttached(key, entry) {
    attached.set(key, attachedOf(key).filter((other) => other !== entry));
    drawComposer();
  }

  function dropAttached(key, entry) {
    entry.dropped = true;
    forgetAttached(key, entry);
    // Mac の写しも消す（消せなくても、Mac を起動したときに片付く）
    if (entry.file) call('attach_drop', { file: entry.file }).catch(() => {});
  }

  const base64Of = (blob) => new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result.slice(reader.result.indexOf(',') + 1));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });

  const tooLarge = (name) => M.attach_too_large.replace('{name}', name).replace('{size}', Math.round(CONFIG.attachMaxBytes / 1024 / 1024));

  // 選んだファイルを添える。大きさの上限は tanacode と同じ（超えると伝文の上限で接続が切れるため）。数では断らない（tanacode と同じ）
  function attachFiles(key, files) {
    const added = [];
    for (const blob of files) {
      if (blob.size > CONFIG.attachMaxBytes) window.alert(tooLarge(blob.name));
      else added.push({ name: blob.name || 'file', blob, file: null, dropped: false });
    }
    attached.set(key, [...attachedOf(key), ...added]);
    refusals.delete(key);
    drawComposer();
    uploadAttached(key);
  }

  // まだ Mac に送っていない添付を、1 つずつ送る（会話ごとに 1 列）。つながりが切れたら残しておき、つながったら続きから送る
  const uploading = new Set();
  async function uploadAttached(key) {
    if (uploading.has(key)) return;
    uploading.add(key);
    for (let entry; connected() && (entry = attachedOf(key).find((other) => !other.file));) {
      try {
        const data = await base64Of(entry.blob);
        if (entry.dropped) continue;
        // size は、Mac が途中で切れていないかを確かめるのに使う
        const value = await call('attach_file', { agent: key, name: entry.name, size: entry.blob.size, data });
        entry.file = value.file;
        if (entry.dropped) call('attach_drop', { file: entry.file }).catch(() => {});
        drawComposer();
      } catch (error) {
        if (entry.dropped) continue;
        if (error.message === 'offline') break;
        // 送れない添付は外して知らせる。待っていた依頼も送らずに戻す（黙って減らさない）
        forgetAttached(key, entry);
        if (outbox.has(key)) releaseRequest(key, M.send_attach_failed);
        window.alert(error.message === 'too_large' ? tooLarge(entry.name) : `${entry.name}: ${failure(error)}`);
      }
    }
    uploading.delete(key);
    // 切れて抜けたあと、もうつながっていれば続ける
    if (connected() && attachedOf(key).some((entry) => !entry.file)) return uploadAttached(key);
    drawComposer();
    advanceRequest(key);
  }

  // ---- 受け取ったファイル ----
  // Mac が返した、ファイルの元の名前（場所ごと）
  const shownNames = new Map();
  // 保存している途中のファイル（場所ごと）
  const downloading = new Set();

  // 分けて受け取り、全部をメモリに集めてから端末に保存する（保存できる大きさは、端末のメモリで決まる。iPhone では共有の
  // 一覧から「ファイルに保存」や、ほかのアプリを選べる）。stamp は始めの回の印で、途中で元が変わったら Mac が断る
  // node: 進み具合を出す要素（最後の子の文字を替える）、after: 終わったあとの文字
  async function download(path, node, after = M.file_download) {
    if (downloading.has(path)) return;
    downloading.add(path);
    const label = node.lastChild;
    const agent = opened();
    try {
      const parts = [];
      let name;
      let stamp = null;
      for (let offset = 0, done = false; !done;) {
        const value = await call('download_file', { agent, path, offset, stamp });
        parts.push(Uint8Array.from(atob(value.data), (char) => char.charCodeAt(0)));
        ({ done, name, stamp } = value);
        offset = value.next;
        label.textContent = M.file_downloading.replace('{n}', value.size ? Math.floor(offset * 100 / value.size) : 100);
      }
      saveBlob(name, parts, 'application/octet-stream');
    } catch (error) {
      window.alert(`${nameOf(path)}: ${failure(error)}`);
    }
    downloading.delete(path);
    label.textContent = after;
  }
  const downloadButton = (path) => {
    const node = iconButton('tool-button', 'download', M.file_download, () => download(path, node));
    return node;
  };

  function fileCard(shown) {
    shownNames.set(shown.path, shown.name);
    const row = el('div', 'file-card');
    const open = button('file-open', undefined, () => (shown.video ? openVideo(shown.path, shown.name) : go({ a: opened(), f: shown.path })));
    if (shown.video) open.setAttribute('aria-label', [M.video_play, shown.name, shown.note].filter(Boolean).join(' '));
    const text = el('span', 'file-card-text');
    text.append(el('span', 'file-card-name', shown.name));
    if (shown.note) text.append(el('span', 'file-card-note', shown.note));
    open.append(icon(shown.video ? 'play' : 'file'), text);
    row.append(open, downloadButton(shown.path));
    return row;
  }
  // 届いた・添えたファイルのカード。行を押すとファイルの画面で開く（文字と画像。ほかは保存できる）
  function filesCard(entry) {
    const node = el('div', 'msg files');
    if (entry.title) node.append(el('div', 'msg-label', entry.title));
    if (entry.caption) node.append(el('div', 'msg-text', entry.caption));
    node.append(...entry.files.map(fileCard));
    return node;
  }

  // ---- 人を待っている頼み（MCP サーバーの質問・ブラウザの操作・MCP のログインとキー） ----
  // 値を確かめるのは Mac（phone_asks.rs）。誤りは項目ごとの文で届く。
  async function answerAsk(ask, state, args) {
    if (!Answer.begin(state)) return;
    redraw();
    try {
      const value = await call(`ask_${ask.kind}`, { agent: ask.agent, card: ask.id, ...args }, Answer.REPLY_MS);
      if (Answer.settled(state, value, M.ask_gone)) {
        setTimeout(() => { if (cards.again(state)) redraw(); }, Answer.REOPEN_MS);
      }
    } catch (error) {
      Answer.failed(state, failure(error), error.message === 'offline');
    }
    redraw();
  }

  // MCP サーバーの質問の 1 項目。端末の欄（日付・一覧など）を使う
  function askField(field, state, ask, index) {
    const set = (value) => { state.values[index] = value; };
    const title = field.required ? `${field.title}${M.field_required}` : field.title;
    const box = el(field.kind === 'multi' ? 'div' : 'label', 'field');
    const check = (on, label, change) => {
      const row = el('label', 'check-row');
      const input = el('input');
      input.type = 'checkbox';
      input.checked = on;
      input.addEventListener('change', () => change(input.checked));
      row.append(input, el('span', '', label));
      return row;
    };
    if (field.kind !== 'boolean') box.append(el('span', 'field-name', title));
    if (field.kind === 'boolean') {
      box.append(check(state.values[index], title, set));
    } else if (field.kind === 'select') {
      box.append(picker([{ id: null, label: M.elicitation_choose }, ...field.choices], state.values[index][0] ?? null, (id) => set(id === null ? [] : [id])));
    } else if (field.kind === 'multi') {
      box.setAttribute('role', 'group');
      box.setAttribute('aria-label', title);
      box.append(...field.choices.map(({ id, label }) => check(state.values[index].includes(id), label, (on) => set(on ? [...state.values[index], id] : state.values[index].filter((one) => one !== id)))));
    } else {
      const input = el('input', `ask-${ask}-${index}`);
      input.type = field.kind === 'number' ? 'text' : field.kind;
      if (field.kind === 'number') input.inputMode = 'decimal';
      input.autocapitalize = 'off';
      input.value = state.values[index];
      input.addEventListener('input', () => set(input.value));
      box.append(input);
    }
    const nodes = [box];
    if (state.problems[index]) nodes.push(el('p', 'field-error', state.problems[index]));
    else if (field.description) nodes.push(el('p', 'field-note', field.description));
    return nodes;
  }

  function askCard(ask, key) {
    const state = ask.id ? cards.of(key, ask.id) : null;
    const card = state ? askSection(state) : el('section', 'card ask');
    const who = (name) => el('div', 'ask-agent', name);
    // ログインとキーの入力は Mac だけで行う
    if (ask.kind === 'login' || ask.kind === 'secret') {
      card.append(askHead('key', ask.kind === 'login' ? M.mcp_login_card_title : M.mcp_secret_card_title), who(ask.server), el('p', 'lead', ask.kind === 'login' ? M.ask_login : M.ask_secret));
      return card;
    }
    state.values ??= (ask.fields || []).map((field) => field.value);
    const row = el('div', 'actions');
    if (ask.kind === 'browser') {
      card.append(askHead('globe', M.browser_ask_title));
      if (ask.name) card.append(who(`@${ask.name}`));
      card.append(el('p', 'lead', ask.message), reasonField(state, M.browser_ask_reason));
      row.append(
        iconButton('secondary', 'globe', M.ask_open_browser, () => go({ a: ask.agent, w: '' })),
        iconButton('primary', 'check', M.browser_ask_done, () => answerAsk(ask, state, { done: true })),
        iconButton('secondary quiet', 'close', M.browser_ask_decline, () => answerAsk(ask, state, { done: false, reason: reasonOf(state) })),
      );
    } else {
      card.append(askHead('mcp', M.elicitation_title), who(ask.name ? `@${ask.name} · ${ask.server}` : ask.server));
      if (ask.message) card.append(el('p', 'lead', ask.message));
      const fields = ask.fields || [];
      fields.forEach((field, index) => card.append(...askField(field, state, ask.id, index)));
      const names = ask.unsupported || [];
      if (ask.host !== undefined) card.append(el('p', 'field-note first', M.ask_page.replace('{host}', ask.host)));
      else if (names.length) card.append(el('p', 'field-note first', M.elicitation_unsupported.replace('{names}', names.join(', '))));
      else row.append(iconButton('primary', 'send', M.elicitation_send, () => answerAsk(ask, state, { reply: 'send', values: state.values })));
      row.append(
        iconButton('secondary', 'close', M.elicitation_decline, () => answerAsk(ask, state, { reply: 'decline' })),
        iconButton('secondary quiet', 'stop', M.elicitation_cancel, () => answerAsk(ask, state, { reply: 'cancel' })),
      );
    }
    card.append(row);
    return showAnswer(card, state);
  }
  function renderAsks(c) {
    const asks = c.asks || [];
    // 消えたカードの様子と書きかけは捨てる（同じ中身の確認や質問がまた届いたら、初めから答えられる）
    const live = [c.permission, c.question, ...asks].filter((card) => card && card.id).map(({ id }) => id);
    const plugins = [...(c.plugin_commands || []), c.lsp_offer].filter(Boolean).map(pluginId);
    const posts = c.items.filter(({ card }) => card && ['permission', 'question'].includes(card.state)).map(({ card }) => card.id);
    cards.follow(c.key, [...live, ...plugins], posts);
    const sig = asks.length ? JSON.stringify(asks.map((ask) => [ask, ask.id ? cards.of(c.key, ask.id).rev : 0])) : null;
    setAsk('waits', sig, () => {
      const box = el('div', 'waits');
      box.append(...asks.map((ask) => askCard(ask, c.key)));
      return box;
    });
  }

  // プラグインのコマンドの確認と、言語サーバーのおすすめ
  const pluginId = ({ id }) => `plugin:${id}`;
  function renderPlugins(c) {
    const commands = c.plugin_commands || [];
    const offer = c.lsp_offer;
    setAsk('plugins', commands.length || offer ? JSON.stringify([commands, offer]) : null, () => {
      const box = el('div', 'waits');
      const card = (one, title, from, kind, args, buttons) => {
        const node = askSection(cards.of(c.key, pluginId(one)));
        node.append(askHead('mcp', title), el('div', 'ask-agent', from), el('p', 'lead', one.text));
        if (one.note || one.place) node.append(el('p', 'field-note first', one.note || one.place));
        if (one.lines) node.append(el('pre', 'plugin-lines', one.lines.join('\n')));
        if (one.busy) node.append(el('p', 'field-note first', M.plugin_working));
        else {
          const row = el('div', 'actions');
          row.append(...buttons.map(([look, name, label, reply]) => iconButton(look, name, label, async () => {
            for (const press of row.children) press.disabled = true;
            if (!await talk(c.key, kind, { ...args, ...reply })) for (const press of row.children) press.disabled = false;
          })));
          node.append(row);
        }
        box.append(node);
      };
      for (const one of commands) {
        card(one, M.plugin_command_title, one.plugin, 'plugin_command', { command: one.id, plugin: one.plugin }, [
          ['primary', 'play', M.plugin_command_run, { run: true }], ['secondary quiet', 'close', M.plugin_command_cancel, { run: false }],
        ]);
      }
      if (offer) {
        card(offer, M.lsp_recommend_title, offer.id, 'offer', { offer: offer.id }, [
          ['primary', 'download', M.lsp_recommend_install, { reply: 'install' }], ['secondary', 'clock', M.lsp_recommend_not_now, { reply: 'not_now' }],
          ['secondary', 'minus', M.lsp_recommend_never, { reply: 'never' }], ['secondary quiet', 'close', M.lsp_recommend_disable_all, { reply: 'off' }],
        ]);
      }
      return box;
    });
  }

  // 確認・質問・人を待っている頼み・「続ける」の帯・順番待ちのカードを、変わったときだけ作り直す（並びはこの順で、入力欄の上）。
  // owner はカードが持つ物（質問の答えかけ）で、替わったら中身の印が同じでも作り直す（捨てた答えかけを持ち続けない）
  const ASK_ORDER = ['permission', 'question', 'waits', 'plugins', 'scheduled', 'walk', 'todos', 'tasks', 'reviews', 'offer', 'queue'];
  function setAsk(name, sig, make, owner = null) {
    const current = shell.asks[name];
    if (current && current.sig === sig && current.owner === owner) return;
    if (current) current.node.remove();
    shell.asks[name] = null;
    if (sig === null) return;
    const node = make();
    const after = ASK_ORDER.slice(ASK_ORDER.indexOf(name) + 1).map((next) => shell.asks[next]).find(Boolean);
    shell.form.parentNode.insertBefore(node, after ? after.node : shell.form);
    shell.asks[name] = { sig, node, owner };
  }

  // 会話の件を、変わった件だけ作り直して並べる（件の位置は会話の中の位置。同じ位置で同じ中身なら要素を残す）。名前（row）のある行は
  // 名前で前の要素を探す（前の行が抜けて位置がずれても、選んでいる字と押している行が替わらない）
  function patchItems(c) {
    const next = new Map();
    const seenItems = shell.filled ? [...shell.entries].map(([at, { entry }]) => ({ at, row: entry.row })) : null;
    const risen = Chat.arrived(seenItems, c.items.map(({ row, kind }, index) => ({ at: c.omitted + index, row, kind })));
    shell.filled = true;
    const named = new Map([...shell.entries.values()].filter(({ entry }) => entry.row).map((prev) => [prev.entry.row, prev]));
    const kept = new Set(c.items.map((entry) => named.get(entry.row)).filter(Boolean));
    const nodes = c.items.map((entry, index) => {
      const at = c.omitted + index;
      const sig = itemSig(entry);
      const same = shell.entries.get(at);
      const prev = named.get(entry.row) || (kept.has(same) ? undefined : same);
      const node = prev && (prev.sig === sig || grow(prev, entry)) ? prev.node : item(entry, at);
      next.set(at, { sig, entry, node });
      return node;
    });
    shell.entries = next;
    // 無くなった要素を先に外す（残る要素を動かさずに済み、選んでいる字が消えない）
    const staying = new Set([shell.omitted, ...nodes]);
    for (const node of [...shell.items.childNodes]) if (!staying.has(node)) node.remove();
    let cursor = shell.omitted.nextSibling;
    for (const node of nodes) {
      if (node === cursor) cursor = cursor.nextSibling;
      else shell.items.insertBefore(node, cursor);
    }
    // 送った文と届いた返信は、下からふわっと出す（開いたとき・前の投稿を読み足したとき・一度にたくさん届いたときは動かさない）
    if (!still.matches && c.kind !== 'view') for (const at of risen) nodes[at].animate([{ opacity: 0, transform: 'translateY(8px)' }, { opacity: 1, transform: 'none' }], timing());
    roveRows();
    // メニューの行が会話から無くなったら閉じる
    if (rowMenu && !rowNamed(rowMenu.row)) closeRowMenu(true);
    markMenuRow();
    // 選んでいた行が会話から無くなっても、選択が変わった知らせは来ないことがある
    refreshChoice();
  }

  // 上のバーの題（チャンネルは押すとメンバー、スレッドは押すとそのチャンネル）
  function titleFor(key, c) {
    const views = { 'view:threads': M.threads, 'view:inbox': M.inbox, 'view:later': M.saved_kind };
    if (isSearch(key)) return searchTitle();
    if (views[key]) return setTitle(views[key]);
    if (!isPosts(key)) {
      const row = list && agentsOf().find(({ agent }) => agent.key === key);
      if (!c && !row) return setTitle('');
      const { name, title } = c || row.agent;
      return setTitle(name, [row && row.channel.name ? `#${row.channel.name}` : '', title].filter(Boolean).join(' · '), { a: key, i: '' });
    }
    const [kind, id] = key.split(':');
    const channel = list && list.channels.find((other) => other.id === id);
    const name = c ? c.name : channel ? channel.name : '';
    if (kind === 'thread') return setTitle((c && c.title) || M.tab_thread, name ? `#${name}` : '', { a: `channel:${id}` });
    const count = channel ? channel.agents.length + 1 : 0;
    return setTitle(name ? `# ${name}` : '', count ? M.members_count.replace('{n}', count) : '', { a: key, i: '' });
  }
  function renderConversation(view) {
    const c = conversation;
    if (!c) {
      // 場所は、開いてから届くまでの間がある（無い物は null が届く）
      titleFor(opened(), null);
      if (isSearch(opened())) view.append(searchNames(), el('h3', 'section-title', M.search_found), searchFilters());
      const listed = isPosts(opened()) || isView(opened()) || !list || agentsOf().some(({ agent }) => agent.key === opened());
      if (list && (missing || !listed)) view.append(el('p', 'lead', M.not_found));
      else if (!missing) showLoading(view);
      return;
    }
    titleFor(c.key, c);
    // Mac が会話を読み込めなかった（わけを添えて出す）
    if (c.load_failed) {
      view.append(el('p', 'lead', M.load_failed));
      if (c.reason) view.append(el('p', 'notice', c.reason));
      return;
    }
    // 開いたあとに動いていたツールが済んだ（様子が変わった）行は、中身を頼み直す（出力が増えているため）。
    // 印を作る前に頼み、頼んだあとの様子で印を作る（次に届いたときに、もう 1 回作り直さない）
    for (const entry of c.items) {
      if (entry.kind !== 'tools') continue;
      for (const row of entry.rows) {
        const shown = toolDetails.get(row.key);
        if (row.detail && shown && shown.data && shown.state !== row.state) loadToolDetail(row.key, row.state, shown);
      }
    }
    const fresh = !shell;
    if (!shell) buildShell(view, c);
    shell.omitted.hidden = !c.omitted || Boolean(c.kind);
    shell.omitted.textContent = c.omitted ? M.omitted.replace('{n}', c.omitted) : '';
    const items = arranged(c);
    patchItems({ ...c, items });
    if (isSearch(c.key)) {
      // 選択の一覧を開いている間は作り直さない
      if (document.activeElement.tagName !== 'SELECT') shell.names.replaceChildren(searchNames(), el('h3', 'section-title', M.search_found), searchFilters());
      shell.names.hidden = false;
    }
    if (c.key === 'view:inbox') {
      shell.names.replaceChildren(inboxFilter());
      shell.names.hidden = false;
    }
    if (c.kind && !items.length) shell.omitted.textContent = isSearch(c.key) ? M.find_none : { 'view:threads': M.threads_empty, 'view:inbox': unreadOnly ? M.inbox_empty_unread : M.inbox_empty, 'view:later': M.saved_empty }[c.key] || M.channel_empty;
    if (c.kind) shell.omitted.hidden = items.length > 0;
    const working = (c.working || []).length ? M.working_now.replace('{name}', c.working.length > 1 ? `${c.working[0]} +${c.working.length - 1}` : c.working[0]) : '';
    if (shell.working.textContent !== working) shell.working.textContent = working;
    if (fresh) landing = c.key;
    // 会話の確認と質問に答える
    const asking = (kind, card) => {
      const state = cards.of(c.key, card.id);
      return { rev: state.rev, state, reply: (args) => answerAsk({ kind, id: card.id, agent: c.key }, state, args) };
    };
    const permission = c.permission ? asking('permission', c.permission) : null;
    setAsk('permission', permission ? JSON.stringify([c.permission, permission.rev]) : null, () => showAnswer(permissionCard(c.permission, permission.state, permission.reply, () => call('ask_text', { agent: c.key, card: c.permission.id }, Answer.REPLY_MS)), permission.state));
    // 質問のカードは、カードと同じ答えかけを見て、選んだ選択肢が変わった・答えかけが替わったときも作り直す
    // （書いた文は欄が持つので、打っている間は作り直さない）
    const question = c.question ? asking('question', c.question) : null;
    const answers = question ? draftOf(c.question, question.state) : null;
    setAsk('question', c.question ? JSON.stringify([c.question, question.rev, answers.map((answer) => answer.picked)]) : null, () => showAnswer(questionCard(c.question, question.state, (picked) => question.reply({ answers: picked })), question.state), answers);
    renderAsks(c);
    renderPlugins(c);
    setAsk('scheduled', (c.scheduled || []).length ? JSON.stringify([c.scheduled, dayMark(Date.now() / 1000)]) : null, () => scheduleCard(c));
    const { todos = [], tasks = [], reviews = [], walk: walking } = c;
    setAsk('walk', walking && walking.open ? JSON.stringify(walking) : null, () => walkCard(c.key, walking));
    setAsk('reviews', reviews.length ? JSON.stringify(reviews) : null, () => reviewCard(c.key, reviews));
    setAsk('todos', todos.length ? JSON.stringify(todos) : null, () => todoCard(todos));
    setAsk('tasks', tasks.length ? JSON.stringify(tasks) : null, () => taskCard(c.key, tasks));
    renderQueue(c);
    shell.input.placeholder = c.kind === 'thread' ? M.thread_placeholder : c.kind ? M.channel_placeholder.replace('{name}', c.name) : c.busy ? M.placeholder_busy : M.placeholder;
    if (fresh) fitInput();
    drawButtons();
  }

  // 開いた直後に見せる所: 飛ぶ先の投稿（&m=）、無ければ「ここから未読」の線、無ければ一番下
  let landing = null;
  // 開いた場所が無い（Mac が null を返した）
  let missing = false;
  function land() {
    if (!landing || !shell || shell.key !== landing) return;
    landing = null;
    const target = route().get('m');
    if (target && rowNamed(target)) return openQuoted(target);
    // 回答を待つカードが画面より高ければ、頭から読めるようにする
    const ask = ['permission', 'question', 'waits'].map((name) => shell.asks[name]).find(Boolean);
    const above = ask ? ask.node.getBoundingClientRect().top - openRoom().top - 8 : 0;
    if (above < 0) {
      window.scrollBy(0, above);
      return keepPlace();
    }
    const line = shell.items.querySelector('.divider.fresh');
    if (!line || readsDown()) return;
    // 線から下が画面に収まるなら、一番下のまま
    if (document.body.scrollHeight - (line.getBoundingClientRect().top + window.scrollY) < openRoom().height) return;
    window.scrollBy(0, line.getBoundingClientRect().top - openRoom().top - 48);
    keepPlace();
  }

  // 今の画面の部品を、そのまま直せるか（同じ会話の画面を出していて、部品が画面にある）
  const shellFits = () => Boolean(shell && conversation && !conversation.load_failed && shell.key === conversation.key && shell.items.isConnected);

  // 読んでいる所の件（上の帯の下の端にかかる、いちばん上の件）と、その画面の中の位置
  function readingAnchor() {
    const edge = $('top').getBoundingClientRect().bottom;
    for (const { node } of shell.entries.values()) {
      const rect = node.getBoundingClientRect();
      if (rect.bottom > edge) return { node, top: rect.top };
    }
    return null;
  }

  // ---- ファイル ----
  // 今の URL のフォルダかファイルを読み、見張ってもらう（Mac やエージェントが変えたら 'changed' が届く）
  async function load() {
    const params = route();
    const key = params.get('a');
    if (params.has('f')) {
      const path = params.get('f');
      // stale: 編集中に変わった、ディスクの新しい中身（「やめる」で替える）
      // line: 会話のツールの行から開いたときの行（印を付ける）。reveal: 読めたあと、その行まで送るか（1 度だけ）
      const line = Number.parseInt(params.get('l'), 10) || 0;
      file = { key, path, data: null, stale: null, error: null, editing: false, draft: '', saving: false, conflict: false, note: '', line, reveal: line > 0 };
      folder = null;
      send({ type: 'watch', agent: key, path });
      render();
      try {
        const data = await call('read_file', { path });
        if (file && file.key === key && file.path === path) {
          file.data = data;
          const restored = Edits.restore(data, edits.get(Edits.file(key, path)));
          if (restored) Object.assign(file, restored, { note: restored.stale ? M.file_changed : M.file_restored });
        }
      } catch (error) {
        // つながっていないときは、つないだときに読み直す（つながりの様子は上の帯に出る）
        if (file && file.key === key && file.path === path && error.message !== 'offline') file.error = failure(error);
      }
    } else {
      const dir = params.get('d') || '';
      folder = { key, dir, entries: null, error: null, note: '' };
      file = null;
      send({ type: 'watch', agent: key, path: dir });
      render();
      try {
        const value = await call('list_dir', { path: dir });
        if (folder && folder.key === key && folder.dir === dir) Object.assign(folder, { entries: value.entries, paths: value.paths });
      } catch (error) {
        if (folder && folder.key === key && folder.dir === dir && error.message !== 'offline') folder.error = failure(error);
      }
    }
    if (inFiles()) render();
  }

  // つなぎ直したとき: 読めていなければ読み、読めていれば見張りを頼み直して、変わっていないかを確かめる
  function resync() {
    const current = folder ? folder.dir : file ? file.path : null;
    const loaded = folder ? folder.entries : file ? file.data : null;
    if (current === null || !loaded) return load();
    send({ type: 'watch', agent: opened(), path: current });
    changed(current);
  }

  // 見張っている物が変わった。フォルダは読み直す。ファイルは、編集していなければ読み直し（中身が同じなら描き直さない）、
  // 編集中なら新しい中身を控えて知らせだけを出す（保存すると衝突として聞き、「やめる」なら控えた中身に替える）
  async function changed(path) {
    if (folder && folder.dir === path) {
      const { key, dir } = folder;
      try {
        const value = await call('list_dir', { path: dir });
        if (folder && folder.key === key && folder.dir === dir) Object.assign(folder, { entries: value.entries, paths: value.paths, error: null });
      } catch (error) {
        if (folder && folder.key === key && folder.dir === dir && error.message !== 'offline') folder.error = failure(error);
      }
      return render();
    }
    if (!file || file.path !== path) return;
    const { key } = file;
    try {
      const data = await call('read_file', { path });
      if (!file || file.key !== key || file.path !== path) return;
      // 開いたときの版に戻っていれば、控えた中身と知らせを消す（「やめる」で途中の中身を出さない）
      if (file.data && data.version && data.version === file.data.version) {
        if (file.stale) {
          Object.assign(file, { stale: null, note: '' });
          render();
        }
        return;
      }
      if (file.editing) Object.assign(file, { stale: data, note: M.file_changed });
      else Object.assign(file, { data, stale: null, error: null, note: '' });
    } catch (error) {
      if (!file || file.key !== key || file.path !== path || error.message === 'offline') return;
      file.error = failure(error);
    }
    render();
  }

  // URL を置き換える（名前を変えた・ゴミ箱に入れたあと。戻るで、もう無いパスに戻らないように）
  const replaceRoute = (params) => {
    const hash = new URLSearchParams(params).toString();
    onViewer = false;
    history.replaceState({ i: place }, '', hash ? `#${hash}` : location.pathname);
    routed();
  };
  // 画面に出す名前。添えたファイルの写しは、置き場の名前でなく、Mac が返した元の名前（カードと、読んだ返事の name）で出す
  const nameOf = (path) => (file && file.path === path && file.data && file.data.name)
    || shownNames.get(path) || path.slice(path.lastIndexOf('/') + 1);

  async function createEntry(dir) {
    const name = window.prompt(dir ? M.file_new_folder : M.file_new_file, '');
    if (name === null || !name.trim()) return;
    const { key } = folder;
    try {
      const value = await call('create_entry', { path: folder.dir, name, dir });
      if (dir) await changed(folder.dir);
      else go({ a: key, f: value.path });
    } catch (error) {
      if (folder) { folder.note = failure(error); render(); }
    }
  }

  async function renameEntry(path, isDir) {
    // 保存していない変更があれば、先に保存するか聞く（tanacode の beforeRename と同じ）
    if (!isDir && unsaved()) {
      if (!window.confirm(M.file_save_before_rename.replace('{name}', nameOf(path)))) return;
      await save(false);
      if (unsaved()) return window.alert(M.file_save_failed);
    }
    const name = window.prompt(M.file_rename, nameOf(path));
    if (name === null || name === nameOf(path)) return;
    const key = opened();
    try {
      const value = await call('rename_entry', { path, name });
      replaceRoute(isDir ? { a: key, d: value.path } : { a: key, f: value.path });
    } catch (error) {
      const target = isDir ? folder : file;
      if (target) { target.note = failure(error); render(); }
    }
  }

  async function trashEntry(path, isDir) {
    const text = (!isDir && unsaved() ? M.file_trash_unsaved : M.file_trash_confirm).replace('{name}', nameOf(path));
    if (!window.confirm(text)) return;
    const key = opened();
    try {
      await call('trash_entry', { path });
      if (file) { file.editing = false; dropEdit(); }
      replaceRoute({ a: key, d: parentOf(path) });
    } catch (error) {
      const target = isDir ? folder : file;
      if (target) { target.note = failure(error); render(); }
    }
  }

  function renderFolder(view) {
    setTitle(folder.dir ? nameOf(folder.dir) : M.files);
    if (folder.error) return view.append(el('p', 'lead', folder.error));
    if (!folder.entries) return showLoading(view);
    if (folder.dir) view.append(el('div', 'file-path', folder.dir));
    const tools = el('div', 'file-tools');
    tools.append(iconButton('tool-button', 'search', M.tab_search, () => go({ a: folder.key, find: '', ...withRoot(workRootOf(folder.key, folder.dir)) })));
    tools.append(
      iconButton('tool-button', 'file', M.file_new_file, () => createEntry(false)),
      iconButton('tool-button', 'folder', M.file_new_folder, () => createEntry(true)),
    );
    // 作業フォルダそのものは、名前を変えたりゴミ箱に入れたりしない（Mac のエクスプローラーと同じ）
    moreTools(tools, folder.dir, true, folder.paths, isWorkFolder(folder.key, folder.dir));
    if (folder.note) tools.append(el('span', 'file-note', folder.note));
    view.append(tools);
    if (!folder.entries.length) return view.append(el('p', 'lead', M.files_empty));
    const ul = el('ul', 'entries');
    for (const entry of folder.entries) {
      const path = join(folder.dir, entry.name);
      const row = button('entry', undefined, () => go(entry.dir ? { a: folder.key, d: path } : { a: folder.key, f: path }));
      row.append(icon(entry.dir ? 'folder' : 'file'), el('span', 'entry-name', entry.name));
      if (entry.dir) row.append(icon('chevron'));
      const li = el('li');
      li.append(row);
      ul.append(li);
    }
    markLong(ul, folder.entries.length);
    view.append(ul);
  }

  // ---- 長い一覧の画面の外の行の描画を省く ----
  // 行の数が LONG_LIST 以上の一覧（フォルダの項目・変更の一覧・ファイルの行）は、全部の行を今までどおり DOM に置いたまま、
  // CSS の `content-visibility: auto` で画面の外の行の描画とレイアウトを省く（app.css の `.long`）。行を DOM から外さないので、
  // ページ内の検索・選んでコピー・行へ飛ぶ・押す・長押しは今までと同じに動き、スクロールで行を作り直さない（見回りも無い）。
  // `content-visibility` を読めないブラウザ（古い iOS の Safari）では、省かないだけで今までと同じに全部描く。行の少ない
  // 一覧には付けない（今までと同じ）
  const LONG_LIST = 200;
  // 長いファイルの行を、描画を省く単位にまとめる行の数（1 行ずつにすると要素が多くなるので、まとめて省く）
  const LINES_PER_CHUNK = 100;

  // 一覧（`.entries`）の行が長ければ、画面の外の行の描画を省く印を付ける
  function markLong(ul, count) {
    if (count >= LONG_LIST) ul.classList.add('long');
  }

  // 開いているファイルの、端末に残した編集を消す（保存した・破棄した）
  const keepFile = () => keepEdit(Edits.file(file.key, file.path), unsaved() ? { text: file.draft, version: file.data.version } : null);
  const dropEdit = () => edits.drop(Edits.file(file.key, file.path));

  async function save(force) {
    // 待つ間に別のファイルを開いたり、入力を続けたりすることがある
    const saved = file;
    const sent = saved.draft;
    Object.assign(saved, { saving: true, note: M.file_saving });
    render();
    try {
      const value = await call('write_file', { path: saved.path, text: sent, base: force ? null : saved.data.version, eol: saved.data.eol });
      saved.data = { ...saved.data, text: sent, version: value.version };
      Object.assign(saved, { conflict: false, stale: null });
      if (saved.editing && saved.draft !== sent) {
        saved.note = M.file_saved_typing;
        if (file === saved) keepFile();
      } else {
        Object.assign(saved, { editing: false, note: M.file_saved });
        edits.drop(Edits.file(saved.key, saved.path));
      }
    } catch (error) {
      if (error.message === 'conflict') Object.assign(saved, { conflict: true, note: '' });
      else saved.note = failure(error);
    }
    saved.saving = false;
    if (file === saved) render();
  }

  // 名前を変える・ゴミ箱に入れる・パスをコピーするボタン
  const entryTools = (tools) => {
    const { path } = file;
    const progress = el('span', 'file-note');
    progress.append(el('span'));
    // 表示できないファイルは、端末に保存して開くことが多いので、メニューに入れない
    const hidden = file.data && !['text', 'image', 'pdf'].includes(file.data.kind);
    if (hidden) tools.append(downloadButton(path));
    // 編集中に出すと、編集の「保存」と取り違える
    const save = file.editing || hidden ? [] : [sheetRow('download', M.file_download, () => download(path, progress, ''))];
    // 添えたファイルの写し（読むだけ）は、名前もゴミ箱も変えられない
    moreTools(tools, path, false, file.data && file.data.paths, Boolean(file.data && file.data.readonly), save);
    tools.append(progress);
  };

  // 名前の変更・ゴミ箱・パスのコピー（と、first の行）は、読む物が下へ押されないよう「…」にまとめる
  function moreTools(tools, path, isDir, paths, readonly, first = []) {
    const trash = sheetRow('trash', M.file_trash, () => trashEntry(path, isDir));
    trash.classList.add('danger');
    const change = readonly ? [] : [sheetRow('rename', M.file_rename, () => renameEntry(path, isDir)), trash];
    const rows = [...first, ...change, ...copyRows(paths)];
    if (!rows.length) return;
    const more = button('row-action', undefined, () => openSheet(nameOf(path) || M.files, rows));
    more.append(icon('more'));
    more.setAttribute('aria-label', M.file_more);
    more.title = M.file_more;
    tools.append(more);
  }

  // パスをコピーする行（tanacode のエクスプローラーのメニューの「パスをコピー」「相対パスをコピー」と同じ写し方。
  // paths は待ち受けが返す { abs, rel }。作業フォルダそのものと作業フォルダの外のファイルは、相対パスが無いので出さない）。
  // tanacode と同じく、写せなかったときも知らせない
  function copyRows(paths) {
    if (!paths) return [];
    const copy = (text) => () => { if (navigator.clipboard) navigator.clipboard.writeText(text).catch(() => {}); };
    return [
      sheetRow('copy', M.explorer_copy_path, copy(paths.abs)),
      ...(paths.rel ? [sheetRow('copy', M.explorer_copy_relative_path, copy(paths.rel))] : []),
    ];
  }

  function renderFile(view) {
    setTitle(nameOf(file.path));
    if (file.error) return view.append(el('p', 'lead', file.error));
    const data = file.data;
    if (!data) return showLoading(view);
    view.append(el('div', 'file-path', file.path));
    const tools = el('div', 'file-tools');
    if (data.kind !== 'text') {
      entryTools(tools);
      if (file.note) tools.append(el('span', 'file-note', file.note));
      view.append(tools);
      if (data.kind === 'image') {
        // 画像は data URL で見せる（MIME は待ち受けが拡張子の表から決めた物）
        const url = `data:${data.mime};base64,${data.data}`;
        const image = el('img', 'image-view');
        image.alt = nameOf(file.path);
        image.src = url;
        return view.append(zoomable(image, () => openViewer([{ name: image.alt, path: file.path, shown: () => url }], 0)));
      }
      if (data.kind === 'pdf') return pdfPages(view);
      if (data.kind === 'video') {
        const row = el('div', 'file-tools');
        row.append(iconButton('tool-button primary-tool', 'play', M.video_play, () => openVideo(file.path, nameOf(file.path))), el('span', 'file-note', data.note));
        return view.append(row);
      }
      const why = { binary: M.file_binary, too_large: M.file_too_large, image_too_large: M.file_image_too_large }[data.kind] || M.error_failed;
      return view.append(el('p', 'lead', why));
    }
    if (file.editing) {
      const saveButton = iconButton('tool-button primary-tool', 'check', M.file_save, () => save(false));
      saveButton.disabled = file.saving;
      tools.append(saveButton, iconButton('tool-button', 'close', M.file_cancel, () => {
        // 編集中にディスクが変わっていたら、その中身に替える
        if (file.stale) Object.assign(file, { data: file.stale, stale: null });
        Object.assign(file, { editing: false, conflict: false, note: '' });
        dropEdit();
        render();
      }));
    } else if (!data.readonly) {
      tools.append(iconButton('tool-button', 'edit', M.file_edit, () => {
        Object.assign(file, { editing: true, draft: data.text, note: '' });
        render();
      }));
    }
    if (!file.editing && MARKDOWN.test(file.path)) {
      const preview = iconButton(file.preview ? 'tool-button chosen' : 'tool-button', 'file', M.editor_preview, () => { file.preview = !file.preview; file.comment = null; render(); });
      preview.setAttribute('aria-pressed', String(Boolean(file.preview)));
      tools.append(preview);
    }
    // 行へのコメントは、そのエージェントへの次の依頼に添える（チャンネルの画面には送り先が無いので出さない）
    const comments = !file.editing && !file.preview && !isPosts(file.key);
    if (comments) {
      const add = iconButton(file.comment ? 'tool-button chosen' : 'tool-button', 'chat', M.code_comment, () => { file.comment = file.comment ? null : { start: 0, end: 0, text: '' }; render(); });
      add.setAttribute('aria-pressed', String(Boolean(file.comment)));
      tools.append(add);
    }
    // 名前を変える・ゴミ箱は、編集中にも出す（tanacode のスマホの画面ではエクスプローラーからいつでもできる）
    entryTools(tools);
    if (file.note) tools.append(el('span', 'file-note', file.note));
    view.append(tools);
    if (file.conflict) {
      const card = el('section', 'card conflict');
      card.append(el('p', 'lead', M.file_conflict));
      const row = el('div', 'actions');
      row.append(button('secondary', M.file_overwrite, () => save(true)), button('secondary', M.file_revert, () => {
        file.editing = false;
        dropEdit();
        load();
      }));
      card.append(row);
      view.append(card);
    }
    if (file.editing) {
      const editor = el('textarea', 'file-editor');
      editor.value = file.draft;
      editor.spellcheck = false;
      editor.autocapitalize = 'off';
      editor.setAttribute('autocorrect', 'off');
      editor.addEventListener('input', () => {
        file.draft = editor.value;
        keepFile();
      });
      view.append(editor);
      return;
    }
    if (file.preview) return view.append(previewOf(data.text));
    const code = el('div', 'code');
    const lines = data.text.split('\n');
    if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
    const gutter = el('pre', 'gutter');
    const text = el('pre', 'code-text');
    code.append(gutter, text);
    // 会話から開いた行の印（選択状態の紫。行の高さは CSS の行の高さから決まる）
    if (file.line > 0 && file.line <= lines.length) {
      const mark = el('div', 'line-mark');
      mark.style.setProperty('--line', String(file.line - 1));
      code.append(mark);
    }
    const { comment } = file;
    if (comment && comment.start) {
      const mark = el('div', 'line-mark');
      mark.style.setProperty('--line', String(comment.start - 1));
      mark.style.setProperty('--rows', String(comment.end - comment.start + 1));
      code.append(mark);
    }
    view.append(code);
    fillLines(code, gutter, text, lines, data.text);
    if (!comments) return undefined;
    // 行の番号を押すとコメントを始める。始めたあとは、行を押すとその行まで範囲を広げる
    code.addEventListener('click', (event) => {
      if (!file.comment && !gutter.contains(event.target)) return;
      const style = getComputedStyle(text);
      const line = Math.floor((event.clientY - text.getBoundingClientRect().top - Number.parseFloat(style.paddingTop)) / Number.parseFloat(style.lineHeight)) + 1;
      if (line < 1 || line > lines.length) return;
      const now = file.comment || { start: 0, end: 0, text: '' };
      const one = !now.start || now.start !== now.end || line === now.start;
      file.comment = { ...now, start: one ? line : Math.min(now.start, line), end: one ? line : Math.max(now.end, line) };
      render();
    });
    if (comment) view.append(commentBox());
    return undefined;
  }
  // PDF。Mac がページごとに絵にして送る。file.pdf: { page, pages, image, error, busy, partial }
  function pdfPages(view) {
    if (!file.pdf) {
      file.pdf = { page: 1, pages: 0, image: '', error: '', busy: false, partial: false };
      loadPdf(1);
    }
    const { page, pages, image, error, busy, partial } = file.pdf;
    const bar = el('div', 'pdf-bar');
    const step = (name, label, to) => {
      const node = button('icon-button', undefined, () => loadPdf(to));
      node.append(icon(name));
      node.setAttribute('aria-label', label);
      node.disabled = busy || to < 1 || to > pages;
      return node;
    };
    bar.append(step('back', M.pdf_previous, page - 1), el('span', '', pages ? `${page} / ${pages}` : ''), step('forward', M.pdf_next, page + 1));
    if (pages > 1) view.append(bar);
    if (error) view.append(el('p', 'lead', error));
    else if (busy && !image) view.append(el('p', 'lead', M.editor_pdf_loading));
    if (partial) view.append(el('p', 'field-note add-note', M.pdf_partial));
    if (image && !error) {
      const node = el('img', `image-view pdf-page${busy ? ' busy' : ''}`);
      node.alt = `${nameOf(file.path)} ${page}`;
      node.src = image;
      view.append(zoomable(node, () => openPdf(page)));
    }
    return undefined;
  }
  // PDF のページを全画面で見る。閉じたら、最後に見たページを出す
  const PDF_KEPT = 3;
  function openPdf(page) {
    const mine = file;
    const { pdf } = mine;
    const drawn = new Map([[page, pdf]]);
    const items = Array.from({ length: pdf.pages }, (_, index) => ({
      name: `${nameOf(mine.path)} ${index + 1}`,
      path: mine.path,
      shown: () => (drawn.has(index + 1) ? drawn.get(index + 1).image : ''),
      load: async () => {
        const made = await drawPdf(mine, index + 1);
        drawn.set(index + 1, made);
        // 長い PDF でメモリを使い切らないよう、離れたページは捨てる
        for (const kept of [...drawn.keys()]) if (Math.abs(kept - index - 1) > PDF_KEPT) drawn.delete(kept);
        return made.image;
      },
      failed: M.editor_pdf_failed,
      waiting: M.editor_pdf_loading,
    }));
    openViewer(items, page - 1, (index) => {
      const last = drawn.get(index + 1);
      if (file !== mine || index + 1 === pdf.page || !last) return;
      Object.assign(pdf, { page: last.page, pages: last.pages, image: last.image, partial: last.partial, error: '' });
      render();
    });
  }
  async function drawPdf(mine, page) {
    const value = await call('pdf_page', { agent: mine.key, path: mine.path, page });
    if (value.state !== 'ready') throw new Error('not_ready');
    return { page: value.page, pages: value.pages, image: `data:image/png;base64,${value.data}`, partial: value.warning };
  }
  const pdfFailure = (error) => ({ failed: M.editor_pdf_failed, not_ready: M.editor_pdf_not_ready }[error.message] || failure(error));
  async function loadPdf(page) {
    const mine = file;
    const { pdf } = mine;
    Object.assign(pdf, { busy: true, error: '' });
    if (file === mine) render();
    try {
      Object.assign(pdf, await drawPdf(mine, page));
    } catch (error) {
      pdf.error = pdfFailure(error);
    }
    pdf.busy = false;
    if (file === mine) render();
  }
  // Markdown のプレビュー。mermaid の図は Mac が絵にする（描き終わるまで聞き直す）
  const DIAGRAM_POLL_MS = 700;
  const diagrams = new Map();
  function previewOf(text, key) {
    const node = markdown(text, whoNow());
    const sources = Chat.blocks(text, whoNow()).filter((block) => block.t === 'pre').map((block) => (block.lang === 'mermaid' ? block.text : ''));
    [...node.querySelectorAll('.md-pre')].forEach((pre, index) => { if (sources[index]) pre.replaceWith(diagram(sources[index], pre, key)); });
    return node;
  }
  // 図 1 つ。描けるまでは元の文を出し、届いたらその場で差し替える
  function diagram(source, pre, key = file.key) {
    const box = el('div', 'diagram-wait');
    box.dataset.source = source;
    fillDiagram(box, source, pre.cloneNode(true));
    if (!diagrams.has(source)) {
      diagrams.set(source, {});
      // 画面に付いてから頼む（待つ間に画面を離れたら、頼み直さない）
      setTimeout(() => loadDiagram(key, source), 0);
    }
    return box;
  }
  function fillDiagram(box, source, pre) {
    const { image, error } = diagrams.get(source) || {};
    if (!image) return box.replaceChildren(pre, el('p', error ? 'field-error' : 'field-note', error || M.diagram_loading));
    const shown = el('img', 'image-view diagram');
    shown.alt = source;
    shown.src = image;
    return box.replaceChildren(zoomable(shown, () => openViewer([{ name: M.image_open, path: '', shown: () => image }], 0)));
  }
  const waitingFor = (source) => [...document.querySelectorAll('.diagram-wait')].filter((box) => box.dataset.source === source);
  async function loadDiagram(key, source) {
    let made = {};
    try {
      const value = await call('code_diagram', { agent: key, source });
      if (value.state === 'loading') {
        if (waitingFor(source).length) setTimeout(() => loadDiagram(key, source), DIAGRAM_POLL_MS);
        else diagrams.delete(source);
        return;
      }
      made = value.state === 'ready' ? { image: `data:image/png;base64,${value.data}` } : { error: value.reason || M.error_failed };
    } catch (error) {
      if (error.message === 'offline') { diagrams.delete(source); return; }
      made = { error: failure(error) };
    }
    diagrams.set(source, made);
    for (const box of waitingFor(source)) fillDiagram(box, source, box.firstChild);
  }
  const MARKDOWN = /\.(md|markdown|mdx)$/i;
  // 選んだ行へのコメントの欄（画面の下に留める）
  function commentBox() {
    const { comment } = file;
    const box = el('form', 'comment-box');
    if (!comment.start) {
      box.append(el('p', 'field-note', M.code_comment_pick));
      return box;
    }
    const range = comment.start === comment.end ? comment.start : `${comment.start}-${comment.end}`;
    const label = M.review_title.replace('{place}', `${nameOf(file.path)}:${range}`);
    const input = el('textarea', 'when-input comment-text');
    input.rows = 2;
    input.placeholder = M.code_comment_hint;
    input.setAttribute('aria-label', label);
    input.value = comment.text;
    const add = iconButton('tool-button primary-tool', 'check', M.review_add_button);
    add.type = 'submit';
    const ready = () => { add.disabled = !input.value.trim(); };
    input.addEventListener('input', () => { comment.text = input.value; ready(); });
    ready();
    const tools = el('div', 'me-tools');
    tools.append(add, iconButton('tool-button', 'close', M.file_cancel, () => { file.comment = null; render(); }));
    box.append(el('p', 'field-name', label), input, tools);
    box.addEventListener('submit', async (event) => {
      event.preventDefault();
      const mine = file;
      add.disabled = true;
      if (!await codeCall(mine.key, 'comment', { path: mine.path, start: comment.start, end: comment.end, text: comment.text })) return ready();
      Object.assign(mine, { comment: null, note: M.code_comment_added });
      if (file === mine) render();
      return undefined;
    });
    return box;
  }
  async function codeCall(key, kind, args = {}) {
    let reason = M.error_not_found;
    try {
      const value = await call(`code_${kind}`, { agent: key, ...args });
      if (value.state === 'done' || value.state === 'ready') return value;
      if (value.state === 'refused') reason = value.reason;
    } catch (error) {
      reason = failure(error);
    }
    window.alert(reason);
    return null;
  }
  // 次の依頼に添えるコメントの一覧（入力欄の上）
  function reviewCard(key, reviews) {
    const card = el('section', 'card queue');
    const head = el('div', 'queue-head');
    const text = el('div', 'queue-head-text');
    text.append(el('span', 'queue-title', `${M.review_list_title} ${reviews.length}`), el('span', 'queue-note', M.review_list_hint));
    head.append(text);
    card.append(head, ...reviews.map(({ place, text: body }, row) => {
      const node = el('div', 'queue-row review-row');
      const words = el('span', 'row-text');
      words.append(el('span', 'review-place', place), el('span', '', body));
      const remove = button('queue-remove', undefined, () => codeCall(key, 'uncomment', { row, place, text: body }));
      remove.append(icon('trash'));
      remove.setAttribute('aria-label', `${M.review_delete}: ${place}`);
      node.append(words, remove);
      return node;
    }));
    return card;
  }

  // ---- 作業フォルダの検索（ファイル名と、ファイルの中身） ----
  // 探すのは Mac（remote_search.rs）。find: { key, text: 中身を探すか, query, exact, regex, value, error, busy, round: 探した回 }
  let find = null;
  const FIND_WAIT_MS = 300;
  let findTimer = 0;
  function enterFind() {
    const key = opened();
    const root = rootOf();
    const fresh = !find || find.key !== key || find.root !== root;
    if (fresh) find = { key, root, text: false, query: '', exact: false, regex: false, value: null, error: '', busy: false, round: 0 };
    render();
    if (fresh || !find.value) lookFor(0);
    const input = document.querySelector('.finder-input');
    if (fresh && input) input.focus();
  }
  function lookFor(wait = FIND_WAIT_MS) {
    clearTimeout(findTimer);
    const mine = find;
    mine.round += 1;
    const { round } = mine;
    findTimer = setTimeout(async () => {
      mine.busy = true;
      if (find === mine && inFind()) render();
      let error = '';
      let value = null;
      try {
        value = await call(mine.text ? 'search_text' : 'search_names', { query: mine.query, case: mine.exact, regex: mine.regex, root: mine.root || null });
      } catch (failed) {
        if (failed.message !== 'offline') error = failure(failed);
      }
      if (find !== mine || mine.round !== round) return;
      Object.assign(mine, { value, error, busy: false });
      if (inFind()) render();
    }, wait);
  }
  function renderFind(view) {
    setTitle(M.tab_search, rootOf() ? nameOf(rootOf()) : nameOfPlace(opened()));
    if (!find) return;
    const wrap = el('label', 'finder');
    const input = el('input', 'finder-input');
    input.type = 'search';
    input.placeholder = find.text ? M.search_placeholder : M.quick_open_placeholder;
    input.setAttribute('aria-label', input.placeholder);
    input.value = find.query;
    input.autocapitalize = 'off';
    input.autocomplete = 'off';
    input.spellcheck = false;
    input.addEventListener('input', () => { find.query = input.value; if (!converting) lookFor(); });
    input.addEventListener('compositionend', () => { find.query = input.value; lookFor(); });
    wrap.append(icon('search'), input);
    view.append(wrap);
    const pick = (change) => () => { Object.assign(find, change, { value: null }); render(); lookFor(0); };
    view.append(filters([[M.find_names, !find.text, pick({ text: false })], [M.find_text, find.text, pick({ text: true })]]));
    if (find.text) view.append(filters([[M.search_case_sensitive, find.exact, pick({ exact: !find.exact })], [M.search_regex, find.regex, pick({ regex: !find.regex })]]));
    if (find.error) return view.append(el('p', 'lead', find.error));
    const { value } = find;
    if (!value) { if (find.busy) view.append(el('p', 'lead', M.search_searching)); return undefined; }
    if (value.invalid) return view.append(el('p', 'lead', M.search_invalid_regex));
    if (find.text && !find.query) return undefined;
    if (!value.files.length) return view.append(el('p', 'lead', M.quick_open_empty));
    if (!find.text) {
      const ul = el('ul', 'entries');
      for (const path of value.files) ul.append(fileEntry(path));
      return view.append(ul);
    }
    view.append(el('p', 'field-note add-note', (value.more ? M.search_summary_truncated : M.search_summary).replace('{files}', value.found).replace('{matches}', value.count)));
    for (const { path, rows } of value.files) {
      const ul = el('ul', 'entries found');
      ul.append(fileEntry(path), ...rows.map(({ line, text: [before, hit, after] }) => {
        const li = el('li');
        const row = button('entry found-row', undefined, () => go({ a: find.key, f: join(find.root, path), l: line }));
        const text = el('span', 'found-text');
        text.append(before, el('mark', '', hit), after);
        row.append(el('span', 'found-line', line), text);
        li.append(row);
        return li;
      }));
      view.append(ul);
    }
    return undefined;
  }
  function fileEntry(path) {
    const li = el('li');
    const row = button('entry', undefined, () => go({ a: find.key, f: join(find.root, path) }));
    row.append(icon('file'), el('span', 'entry-name', nameOf(path)));
    if (parentOf(path)) row.append(el('span', 'entry-dir', parentOf(path)));
    li.append(row);
    return li;
  }
  // 場所の名前（題の下に出す）
  function nameOfPlace(key) {
    if (isPosts(key)) {
      const channel = list && list.channels.find((other) => other.id === key.split(':')[1]);
      return channel ? `#${channel.name}` : '';
    }
    const row = list && agentsOf().find(({ agent }) => agent.key === key);
    return row ? `@${row.agent.name}` : '';
  }

  // ---- ウォークスルー ----
  // エージェントごとの今の 1 つを、Mac と一緒に見る（core/phone/code.rs）。walk: { key, value, error, seq, busy, question }
  let walk = null;
  async function enterWalk(kind = 'walk', args = {}) {
    const key = opened();
    if (!walk || walk.key !== key) walk = { key, value: null, error: '', seq: null, busy: false, question: '' };
    const mine = walk;
    if (mine.busy) return;
    mine.busy = true;
    render();
    try {
      const value = await call(`code_${kind}`, { agent: key, ...args });
      Object.assign(mine, value.state === 'ready' ? { value, seq: value.seq, error: '' } : { error: M.error_not_found });
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    mine.busy = false;
    if (walk !== mine || !inWalk()) return;
    render();
    if (kind !== 'walk') window.scrollTo(0, 0);
  }
  // エージェントか Mac が別のステップを出したら読み直す
  function followWalk() {
    if (!inWalk() || !walk || walk.busy || !conversation || conversation.key !== walk.key || !conversation.walk) return;
    if (conversation.walk.seq !== walk.seq) enterWalk();
  }
  function walkCard(key, now) {
    const card = el('section', 'card queue');
    const row = button('walk-row', undefined, () => go({ a: key, i: 'walk' }));
    const text = el('span', 'row-text');
    const count = now.aside || !now.total ? M.walkthrough_aside : M.walkthrough_count.replace('{step}', now.current + 1).replace('{total}', now.total);
    text.append(el('span', 'row-name', `${M.walk_title} ${count}`), el('span', 'row-sub', now.title || now.place));
    row.append(icon('play'), text, icon('chevron'));
    card.append(row);
    return card;
  }
  function renderWalk(view) {
    setTitle(M.walk_title, nameOfPlace(opened()));
    if (!walk) return;
    if (walk.error) return view.append(el('p', 'lead', walk.error));
    const { value } = walk;
    if (!value) return showLoading(view);
    const { step, current, steps, aside } = value;
    const total = steps.length;
    const count = (template, at) => template.replace('{step}', at + 1).replace('{total}', total);
    const head = el('div', 'walk-head');
    head.append(el('p', 'field-note', aside || !total ? M.walkthrough_aside : `${value.title}  ${count(M.walkthrough_count, current)}`), el('h2', '', step.title));
    view.append(head);
    if (step.body) view.append(markdown(step.body, whoNow()));
    const place = button('row channel-row act-row', undefined, () => go({ a: walk.key, f: step.path, l: step.start }));
    place.append(icon('file'), el('span', 'row-text', step.place), icon('chevron'));
    view.append(place);
    const code = el('div', 'code');
    const gutter = el('pre', 'gutter');
    const text = el('pre', 'code-text');
    const mark = el('div', 'line-mark');
    mark.style.setProperty('--line', String(step.start - step.from));
    mark.style.setProperty('--rows', String(Math.max(1, Math.min(step.end - step.from + 1, step.lines.length) - (step.start - step.from))));
    code.append(gutter, text, mark);
    if (step.lines.length) {
      gutter.textContent = step.lines.map((_, index) => step.from + index).join('\n');
      text.textContent = step.lines.join('\n');
      view.append(code);
    }
    if (step.diff && step.diff.lines.length) {
      view.append(el('h3', 'section-title', M.changes));
      appendDiff(view, step.diff);
    } else if (step.view === 'diff') view.append(el('p', 'field-note add-note', M.walkthrough_no_diff));
    const ask = el('form', 'memo-add walk-ask');
    const input = el('input', 'when-input walk-question');
    input.placeholder = M.walkthrough_ask_here;
    input.setAttribute('aria-label', M.walkthrough_ask_here);
    input.value = walk.question;
    input.autocomplete = 'off';
    const send = iconButton('tool-button', 'send', M.walkthrough_ask);
    send.type = 'submit';
    const ready = () => { send.disabled = !input.value.trim(); };
    input.addEventListener('input', () => { walk.question = input.value; ready(); });
    ask.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (!input.value.trim()) return;
      send.disabled = true;
      // 答えは会話に届くので、会話へ戻る
      if (await codeCall(walk.key, 'walk_ask', { text: input.value.trim() })) { walk.question = ''; go({ a: walk.key }, null, false, 'back'); } else ready();
    });
    ready();
    ask.append(input, send);
    view.append(ask);
    const foot = el('div', 'def-foot walk-foot');
    const move = (at) => enterWalk('walk_go', { step: at });
    if (aside && total) foot.append(iconButton('secondary', 'back', count(M.walkthrough_back_to, current), () => move(current)));
    else {
      const previous = iconButton('secondary', 'back', M.walkthrough_previous, () => move(current - 1));
      previous.disabled = current === 0;
      foot.append(previous);
    }
    const last = !total || current + 1 >= total;
    if (!aside || !total) foot.append(button('primary', last ? M.walkthrough_finish : M.walkthrough_next, async () => {
      if (!last) return move(current + 1);
      if (await codeCall(walk.key, 'walk_close')) { walk = null; go({ a: opened() }, null, false, 'back'); }
      return undefined;
    }));
    view.append(foot);
    if (total > 1) {
      view.append(el('h3', 'section-title', M.walk_steps));
      const rows = el('div', 'rows');
      steps.forEach((one, at) => {
        const row = button('row agent-row act-row', undefined, () => move(at));
        const words = el('span', 'row-text');
        words.append(el('span', 'row-name', `${at + 1}. ${one.title}`), el('span', 'row-sub', one.place));
        row.append(words);
        if (one.seen && at !== current) row.append(icon('check'));
        if (at === current && !aside) row.setAttribute('aria-current', 'step');
        rows.append(row);
      });
      view.append(rows);
    }
    return undefined;
  }

  // ファイルの中身の行（行の番号と字）を入れる。行の少ないファイルは今までどおり 1 つの字で入れる。長いファイル
  // （LONG_LIST 行以上）も全部の行を入れたまま、LINES_PER_CHUNK（100）行ずつのまとまりに分け、画面の外のまとまりの描画
  // だけを CSS の `content-visibility` で省く（ページ内の検索・選んでコピー・行へ飛ぶは今までと同じ）。描いていないまとまりは
  // 幅を持たないので、横の幅はいちばん長い行の字の数と行の番号の桁の数を CSS の変数で渡して取っておく
  function fillLines(code, gutter, text, lines, whole) {
    if (lines.length < LONG_LIST) {
      gutter.textContent = lines.map((_, index) => index + 1).join('\n');
      text.textContent = whole;
      return;
    }
    // 長いファイルは、行を LINES_PER_CHUNK 行ずつのまとまり（ブロックの span）に分けて全部入れ、画面の外のまとまりの描画を
    // 省く（app.css の `.code.long`。まとまりの高さは行の数から CSS が決める）。まとまりの終わりの改行は行にならないので、
    // まとまりの終わりが空の行にならないように延ばす。終わりのまとまりは、ファイルの終わりの字をそのまま入れる（今までと同じ）
    code.classList.add('long');
    const chunk = (body, count) => {
      const node = el('span', 'line-chunk', body);
      node.style.setProperty('--lines', String(count));
      return node;
    };
    for (let start = 0; start < lines.length;) {
      let end = Math.min(lines.length, start + LINES_PER_CHUNK);
      while (end < lines.length && lines[end - 1] === '') end += 1;
      const tail = end === lines.length && whole.endsWith('\n') ? '\n' : '';
      const numbers = [];
      for (let index = start; index < end; index += 1) numbers.push(index + 1);
      gutter.append(chunk(numbers.join('\n'), end - start));
      text.append(chunk(lines.slice(start, end).join('\n') + tail, end - start));
      start = end;
    }
    // 横の幅は、いちばん長い行の字の数と、行の番号の桁の数で取っておく（描いていないまとまりは幅を持たないので、縦に送っても
    // 横の幅と横の位置が変わらないように）。全角の字の幅（`--code-wide`）とタブの幅（`tab-size`）は CSS から引き、引けない
    // ときは取っておかない（今までと同じく、描いた行の幅になるだけ）
    const style = getComputedStyle(code);
    const wide = Number.parseFloat(style.getPropertyValue('--code-wide'));
    const tab = Number.parseFloat(getComputedStyle(text).tabSize);
    if (wide > 0 && tab > 0) {
      const columns = (line) => {
        let count = 0;
        // U+1100 からの字（ハングル・かな・漢字・全角の記号など）を全角とみなす
        for (const char of line) count += char === '\t' ? tab : char.codePointAt(0) >= 0x1100 ? wide : 1;
        return count;
      };
      code.style.setProperty('--code-cols', String(lines.reduce((most, line) => Math.max(most, columns(line)), 0)));
    }
    code.style.setProperty('--gutter-cols', String(String(lines.length).length));
  }

  // 会話から開いたファイルを、読めた最初の 1 度だけ、印の行が画面の中ほどに来るまで送る（tanacode のエディタの reveal と同じ）
  function revealLine() {
    file.reveal = false;
    const mark = document.querySelector('.line-mark');
    if (mark) mark.scrollIntoView({ block: 'center' });
  }

  // ---- ブラウザの映し（tanacode のスマホのミラーリングと同じ） ----
  // web: 開いている会話のブラウザの画面の様子。list はタブの一覧とキーのボタン、owner・target は映しているタブ、
  // frame は最後に届いた絵の大きさ、image は最後に届いた絵（描き直して img を作り直したときに入れ直す）
  let web = null;
  // なぞったスクロールをまとめて送る間隔（ms）
  const SCROLL_SEND_MS = 100;

  async function enterWeb() {
    const key = opened();
    const params = route();
    if (!web || web.key !== key) web = { key, list: null, error: '', note: '', saver: false, url: '', text: '' };
    const owner = params.get('w') || null;
    const target = params.get('x') || null;
    // 同じタブを映し直すときは、次の絵が届くまで前の絵を出しておく
    const same = web.owner === owner && web.target === target;
    Object.assign(web, { owner, target, stopped: false, frame: same ? web.frame : null, image: same ? web.image : null });
    render();
    if (web.target) startMirror();
    else send({ type: 'mirror_stop' });
    try {
      const list = await call('browser_tabs', {});
      if (web && web.key === key) Object.assign(web, { list, error: '' });
    } catch (error) {
      if (web && web.key === key && error.message !== 'offline') web.error = failure(error);
    }
    if (inWeb()) render();
  }

  // 映し始める（絵の大きさは、スマホの画面の幅と高さを画素で）
  function startMirror() {
    const scale = window.devicePixelRatio || 1;
    send({
      type: 'mirror_start', agent: web.key, owner: web.owner, target: web.target,
      width: Math.round(window.innerWidth * scale), height: Math.round(window.innerHeight * scale), saver: web.saver,
    });
  }

  // 絵が届いた。描き終えたら知らせる（知らせるまで、Mac は次の絵を受け取らない）
  function mirrorFrame(message) {
    if (!web || !web.target) return;
    web.frame = { width: message.width, height: message.height };
    web.image = `data:image/jpeg;base64,${message.data}`;
    web.stopped = false;
    clearBusy();
    const image = document.querySelector('.mirror-image');
    // 絵の置き場がまだ無ければ描き直す（描き直すときに最後の絵を入れる）
    if (!image) return render();
    stopLoading();
    image.src = web.image;
  }

  // 「重なっています」を消す（次の絵や操作が通ったら。描き直さず、その一言だけ外す）
  function clearBusy() {
    if (!web || web.note !== M.error_busy) return;
    web.note = '';
    const note = document.querySelector('.mirror-note');
    if (note) note.remove();
  }

  // 操作が多すぎて Mac が捨てた（ターミナルに打つ頼みと同じく、重なっていると出す）
  function mirrorBusy() {
    if (!web || !web.target) return;
    web.note = M.error_busy;
    render();
  }

  function mirrorStopped() {
    if (!web || !web.target) return;
    web.stopped = true;
    render();
  }

  // 戻る・進む・読み込み直し・URL への移動
  async function navigateMirror(navigation, url) {
    try {
      await call('browser_navigate', { owner: web.owner, target: web.target, navigation, ...(url ? { url } : {}) });
      web.note = '';
    } catch (error) {
      web.note = failure(error);
      render();
    }
  }

  const mirrorInput = (input) => {
    clearBusy();
    send({ type: 'mirror_input', input });
  };

  function renderWebList(view) {
    setTitle(M.browser);
    if (web.error) return view.append(el('p', 'lead', web.error));
    if (!web.list) return showLoading(view);
    openWebRow(view);
    let count = 0;
    for (const group of web.list.owners) {
      if (!group.tabs.length) continue;
      view.append(el('h3', 'group', group.label));
      const ul = el('ul', 'entries');
      for (const tab of group.tabs) {
        count += 1;
        const li = el('li');
        const row = button(tab.current ? 'entry current' : 'entry', undefined, () => go({ a: web.key, w: group.owner, x: tab.target }));
        row.append(icon('globe'), el('span', 'entry-name', tab.title || tab.url));
        if (tab.title) row.append(el('span', 'entry-dir', tab.url));
        li.append(row);
        ul.append(li);
      }
      view.append(ul);
    }
    if (!count) view.append(el('p', 'lead', M.browser_empty));
  }
  // URL を入力して、選んだ持ち主のタブで開く（Mac のアドレス欄と同じ。タブが無ければ作る）
  function openWebRow(view) {
    const { owners } = web.list;
    if (!owners.length) return;
    if (!owners.some(({ owner }) => owner === web.opener)) web.opener = (owners.find(({ owner }) => owner === web.key) || owners[0]).owner;
    const form = el('form', 'memo-add web-open');
    const input = el('input', 'when-input web-address');
    input.placeholder = M.browser_url;
    input.setAttribute('aria-label', M.browser_url);
    input.value = web.address || '';
    input.inputMode = 'url';
    input.autocapitalize = 'off';
    input.autocomplete = 'off';
    input.spellcheck = false;
    const open = iconButton('tool-button', 'globe', M.browser_open_tab);
    open.type = 'submit';
    const ready = () => { open.disabled = web.opening || !input.value.trim(); };
    input.addEventListener('input', () => { web.address = input.value; ready(); });
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (!input.value.trim() || web.opening) return;
      const mine = web;
      Object.assign(mine, { opening: true, note: '' });
      ready();
      try {
        const value = await call('browser_open', { owner: mine.opener, url: input.value.trim() });
        if (value.done) mine.address = '';
        else mine.note = value.reason;
      } catch (error) {
        mine.note = error.message === 'bad_request' ? M.browser_url_invalid : failure(error);
      }
      mine.opening = false;
      if (web === mine && inWeb()) enterWeb();
    });
    ready();
    form.append(input, open);
    if (owners.length > 1) view.append(picker(owners.map(({ owner, label }) => ({ id: owner, label })), web.opener, (owner) => { web.opener = owner; }));
    view.append(form);
    if (web.note) view.append(el('p', 'field-error', web.note));
  }

  function renderMirror(view) {
    const group = web.list && web.list.owners.find((item) => item.owner === web.owner);
    const tab = group && group.tabs.find((item) => item.target === web.target);
    setTitle(tab ? (tab.title || tab.url) : M.browser);
    // 戻る・進む・読み込み直しと、節約の切り替え（選んでいる間は紫）
    const tools = el('div', 'file-tools');
    for (const [name, label, navigation] of [['back', M.browser_back, 'back'], ['forward', M.browser_forward, 'forward'], ['reload', M.browser_reload, 'reload']]) {
      const action = button('row-action', undefined, () => navigateMirror(navigation));
      action.append(icon(name));
      action.setAttribute('aria-label', label);
      action.title = label;
      tools.append(action);
    }
    const saver = button(web.saver ? 'tool-button chosen' : 'tool-button', M.browser_saver, () => {
      web.saver = !web.saver;
      render();
      startMirror();
    });
    saver.setAttribute('aria-pressed', String(web.saver));
    tools.append(saver);
    const widths = [['full', M.browser_width_full], ['phone', M.browser_width_phone], ['tablet', M.browser_width_tablet]].map(([id, label]) => ({ id, label }));
    // エージェントが機種や数で決めた大きさのときは、選んでいる物が無い
    if (group && !group.width) widths.unshift({ id: '', label: M.browser_width_other });
    const width = picker(widths, (group && group.width) || (group ? '' : 'full'), async (id) => {
      if (!id) return;
      try {
        const value = await call('browser_width', { owner: web.owner, width: id });
        web.note = value.done ? '' : value.reason;
        if (value.done && group) group.width = id;
      } catch (error) { web.note = failure(error); }
      render();
    }, !group);
    width.classList.add('width-picker');
    width.firstChild.setAttribute('aria-label', M.browser_width.replace('{width}', '').replace(/[:：]\s*$/, ''));
    tools.append(width);
    if (web.note) tools.append(el('span', 'file-note mirror-note', web.note));
    view.append(tools);
    // URL を打って開く
    const row = el('div', 'term-line');
    const url = el('input', 'mirror-url');
    url.placeholder = M.browser_url;
    url.value = web.url || (tab ? tab.url : '');
    url.autocapitalize = 'off';
    url.spellcheck = false;
    url.setAttribute('autocorrect', 'off');
    url.addEventListener('input', () => { web.url = url.value; });
    const openUrl = () => { if (url.value.trim()) { navigateMirror('open', url.value.trim()); web.url = ''; } };
    url.addEventListener('keydown', (event) => { if (event.key === 'Enter' && !event.isComposing) { event.preventDefault(); openUrl(); } });
    row.append(url, iconButton('tool-button', 'globe', M.browser_open, openUrl));
    view.append(row);
    if (web.stopped) {
      view.append(el('p', 'lead', M.browser_stopped));
      view.append(iconButton('tool-button primary-tool', 'play', M.browser_restart, () => { web.stopped = false; render(); startMirror(); }));
      return;
    }
    if (!web.image) showLoading(view);
    // 絵（押すとタップ、なぞるとスクロール）
    const image = el('img', 'mirror-image');
    image.alt = tab ? (tab.title || tab.url) : '';
    image.addEventListener('load', () => {
      // 縦長のタブも画面に収まる高さにする（app.css）
      image.style.setProperty('--ratio', String(image.naturalWidth / image.naturalHeight));
      send({ type: 'mirror_done' });
    });
    // 描き直して作り直したときは、最後に届いた絵を入れ直す（白いままにしない）
    if (web.image) image.src = web.image;
    const at = (clientX, clientY) => {
      const box = image.getBoundingClientRect();
      const clamp = (n) => Math.min(1, Math.max(0, n));
      return { x: clamp((clientX - box.left) / box.width), y: clamp((clientY - box.top) / box.height) };
    };
    let drag = null;
    let moved = false;
    let pending = { dx: 0, dy: 0 };
    let timer = null;
    const flushScroll = () => {
      timer = null;
      if (!drag || (!pending.dx && !pending.dy)) return;
      mirrorInput({ type: 'scroll', ...drag.point, deltaX: pending.dx, deltaY: pending.dy });
      pending = { dx: 0, dy: 0 };
    };
    image.addEventListener('pointerdown', (event) => {
      drag = { x: event.clientX, y: event.clientY, point: at(event.clientX, event.clientY) };
      moved = false;
      image.setPointerCapture(event.pointerId);
    });
    image.addEventListener('pointermove', (event) => {
      if (!drag) return;
      const box = image.getBoundingClientRect();
      const dx = (drag.x - event.clientX) / box.width;
      const dy = (drag.y - event.clientY) / box.height;
      if (Math.abs(dx) + Math.abs(dy) < 0.01 && !moved) return;
      moved = true;
      pending = { dx: pending.dx + dx, dy: pending.dy + dy };
      drag.x = event.clientX;
      drag.y = event.clientY;
      if (!timer) timer = setTimeout(flushScroll, SCROLL_SEND_MS);
    });
    image.addEventListener('pointerup', (event) => {
      if (drag && !moved) mirrorInput({ type: 'tap', ...at(event.clientX, event.clientY) });
      flushScroll();
      drag = null;
    });
    image.addEventListener('pointercancel', () => { drag = null; });
    view.append(image);
    // 文字と、決まったキー
    const foot = el('div', 'mirror-foot');
    const keys = el('div', 'term-keys');
    for (const item of (web.list && web.list.keys) || []) {
      keys.append(button('tool-button', item.label, () => mirrorInput({ type: 'key', key: item.key })));
    }
    const textRow = el('div', 'term-line');
    const text = el('input', 'mirror-text');
    text.placeholder = M.terminal_placeholder;
    text.value = web.text;
    text.addEventListener('input', () => { web.text = text.value; });
    const sendText = () => {
      if (!text.value) return;
      mirrorInput({ type: 'text', text: text.value });
      web.text = '';
      text.value = '';
    };
    text.addEventListener('keydown', (event) => { if (event.key === 'Enter' && !event.isComposing) { event.preventDefault(); sendText(); } });
    textRow.append(text, iconButton('tool-button', 'send', M.terminal_send, sendText));
    // 絵をどこまで見ていても、キーと文字を入力できるように、画面の下に固定する
    foot.append(keys, textRow);
    view.append(foot);
  }

  // ---- ターミナル ----
  // term: 開いている会話のターミナルの画面の様子。list はタブと開ける場所と補助キー、id は見ているターミナル、
  // lines は届いた中身（色とカーソル付きの行。届くたびに drop・keep を当てて今の中身にする）
  let term = null;

  // URL のターミナルの画面に入る: 一覧なら読み、ターミナルなら見るのを頼む（つなぎ直したときも、ここから頼み直す）
  async function enterTerm() {
    const key = opened();
    const id = route().get('t') || null;
    if (!term || term.key !== key) term = { key, list: null, error: '', note: '', input: '', enter: true, ctrl: false };
    // 同じターミナルを見直すとき（つなぎ直した・アプリに戻った）は、新しい内容が届くまで前の内容を残す。描き直しもしないので、
    // 読んでいた位置と入力中の文字もそのまま残る
    const same = Boolean(id) && term.id === id && !term.closed;
    if (!same) Object.assign(term, { id, lines: [], exitCode: null, cols: 0, closed: false, loaded: false });
    send({ type: 'term_watch', agent: key, terminal: id });
    if (!same) render();
    const before = JSON.stringify(term.list);
    try {
      const list = await call('term_list', {});
      if (term && term.key === key) Object.assign(term, { list, error: '' });
    } catch (error) {
      if (term && term.key === key && error.message !== 'offline') term.error = failure(error);
    }
    if (inTerm() && !(same && term && before === JSON.stringify(term.list))) render();
  }

  // 中身の続きが届いた: 前の中身の先頭から drop 行を捨てて keep 行を残し、届いた行を足す
  function termScreen(message) {
    if (!term || term.id !== message.terminal) return;
    term.lines = term.lines.slice(message.drop, message.drop + message.keep).concat(message.lines);
    Object.assign(term, { exitCode: message.exit_code, cols: message.cols, loaded: true });
    stopLoading();
    drawTermScreen();
  }

  function termClosed(message) {
    if (!term || term.id !== message.terminal) return;
    term.closed = true;
    render();
  }

  // 中身だけを描き直す（欄や補助キーは作り直さない。打っている途中の字と変換を切らないため）。下にいたら下へついていく
  function drawTermScreen() {
    const screen = document.querySelector('.term-screen');
    if (!screen) return render();
    const follow = screen.scrollTop + screen.clientHeight >= screen.scrollHeight - 24;
    fillTermScreen(screen);
    if (follow) screen.scrollTop = screen.scrollHeight;
    const state = document.querySelector('.term-state');
    if (state) state.textContent = term.exitCode === null || term.exitCode === undefined ? '' : `${M.terminal_exited} (${term.exitCode})`;
  }

  // 中身の行を、色とカーソル付きで入れる（tanacode のスマホと同じく、色とカーソルを出す）。送る形（行は字だけか、
  // ひと続きの並び。キー t f b bo d it u r c）は docs/architecture.md の remote_terminal.rs の所が正本。
  // 色は待ち受けが Mac と同じ表で直した #rrggbb で、既定の色と反転の入れ替えはこの画面の既定の色（--term-fg・--term-bg）で
  // 行う（Mac の terminal_view の cell_colors と同じ順: 入れ替えてから、薄い字は字の色だけを薄くする）。
  // 薄い字とカーソルの濃さは、Mac と同じ値を待ち受けから受ける（terminal::DIM_ALPHA・CURSOR_ALPHA）。字は textContent でだけ入れる
  const HEX = /^#[0-9a-f]{6}$/;
  const percent = (alpha) => `${Math.round(alpha * 100)}%`;
  // 薄い字の色。先に color-mix() を読めない古いブラウザ（iOS 16.2 より前など）でも読める形を置き（#rrggbb は rgba、
  // 既定の色は字の色のままで全体を薄くする）、そのあと color-mix() を置く。読めたときだけ全体の薄さを外す
  function dimColor(span, base) {
    const alpha = CONFIG.termDimAlpha;
    if (HEX.test(base)) {
      const [r, g, b] = [1, 3, 5].map((at) => Number.parseInt(base.slice(at, at + 2), 16));
      span.style.color = `rgba(${r}, ${g}, ${b}, ${alpha})`;
    } else {
      span.style.color = base;
      span.style.opacity = String(alpha);
    }
    span.style.color = `color-mix(in srgb, ${base} ${percent(alpha)}, transparent)`;
    if (span.style.color.startsWith('color-mix')) span.style.opacity = '';
  }
  function fillTermScreen(screen) {
    screen.style.setProperty('--term-cursor-alpha', percent(CONFIG.termCursorAlpha));
    screen.style.setProperty('--term-cursor-opacity', String(CONFIG.termCursorAlpha));
    const out = document.createDocumentFragment();
    term.lines.forEach((line, index) => {
      if (index) out.append('\n');
      if (typeof line === 'string') return out.append(line);
      for (const run of line) {
        if (typeof run === 'string') { out.append(run); continue; }
        const span = el('span', run.c ? 'term-cursor' : '', run.t);
        // 等幅のフォントとは幅が違う字を、ます目の数の幅にそろえる（後ろの列がずれないように）。漢字やかなは字の間を
        // 広げ（term-wide）、絵文字や記号は 1 字ずつ枠に入れる（term-cell）
        if (run.w) span.classList.add('term-wide');
        if (run.x) { span.classList.add('term-cell'); span.style.width = `${run.x === 2 ? 2 : 1}ch`; }
        const fg = HEX.test(run.f) ? run.f : '';
        const bg = HEX.test(run.b) ? run.b : '';
        const color = run.r ? bg || 'var(--term-bg)' : fg;
        const ground = run.r ? fg || 'var(--term-fg)' : bg;
        // 薄い字は字の色だけを薄くする（地の色は薄くしない）
        if (run.d) dimColor(span, color || 'var(--term-fg)');
        else if (color) span.style.color = color;
        if (ground) span.style.background = ground;
        if (run.bo) span.style.fontWeight = '700';
        if (run.it) span.style.fontStyle = 'italic';
        if (run.u) span.style.textDecoration = 'underline';
        out.append(span);
      }
    });
    screen.replaceChildren(out);
  }

  async function termCall(kind, args) {
    try {
      const value = await call(kind, args);
      term.note = '';
      return value;
    } catch (error) {
      term.note = failure(error);
      render();
      return null;
    }
  }

  // 開ける場所の番号と、そのフォルダを送る（一覧が古ければ待ち受けが断る）
  async function openTerm(index) {
    const made = await termCall('term_open', { place: index, cwd: term.list.places[index].cwd });
    if (made) go({ a: term.key, t: made.id });
    else enterTerm();
  }

  // Ctrl を押したまま打った字にする（a〜z と @ [ \ ] ^ _ だけ。ほかはそのまま。tanacode のスマホと同じ）
  const withCtrl = (data) => {
    if (data.length !== 1) return data;
    const code = data.toUpperCase().charCodeAt(0);
    return code >= 64 && code <= 95 ? String.fromCharCode(code - 64) : data;
  };

  // 字をそのまま打つ（Ctrl のトグルが入っていれば、その 1 字を Ctrl 付きにしてトグルを切る）
  function typeData(data) {
    if (!data) return;
    let sent = data;
    if (term.ctrl) {
      sent = withCtrl(data);
      term.ctrl = false;
      const toggle = document.querySelector('.term-ctrl');
      if (toggle) { toggle.classList.remove('chosen'); toggle.setAttribute('aria-pressed', 'false'); }
    }
    termCall('term_write', { terminal: term.id, data: sent });
  }

  // 貼り付けた文を送る。待ち受けが、改行を Enter にし、プログラムが頼んでいれば貼り付けの囲みを付ける（何行もある文を
  // シェルに貼っても、1 行ずつ動かない）
  const pasteData = (data) => termCall('term_write', { terminal: term.id, data, paste: true });

  // 画面に直に打つ: 画面を押すと隠れた欄に入り、打った字をそのつど送る（日本語の変換は、決まった字だけを送る）
  const DIRECT_KEYS = { ArrowLeft: 'left', ArrowUp: 'up', ArrowDown: 'down', ArrowRight: 'right', Escape: 'escape', Tab: 'tab' };
  // 直に打つ欄に置いておく目印（幅の無い字。ターミナルには送らない）
  const DIRECT_MARK = '​';
  function directInput() {
    const direct = el('textarea', 'term-direct');
    direct.autocapitalize = 'off';
    direct.spellcheck = false;
    direct.setAttribute('autocorrect', 'off');
    direct.setAttribute('aria-label', M.terminal_direct);
    // 欄には目印の 1 字を置いておく（欄が空だと、Backspace を押しても消す物が無く、input が来ない機種があるため）
    const reset = () => {
      direct.value = DIRECT_MARK;
      direct.setSelectionRange(DIRECT_MARK.length, DIRECT_MARK.length);
    };
    reset();
    // Enter と Backspace は、keydown で来ればそこで送って既定の動きを止める（そのときは input が来ないので二重にならない）。
    // keydown の key が Enter・Backspace で来ない機種では、input（insertLineBreak・deleteContentBackward）で送る
    direct.addEventListener('keydown', (event) => {
      if (event.isComposing) return;
      if (event.key === 'Enter') { event.preventDefault(); typeData('\r'); return; }
      if (event.key === 'Backspace') { event.preventDefault(); typeData('\x7f'); return; }
      const key = DIRECT_KEYS[event.key];
      if (key) { event.preventDefault(); termCall('term_write', { terminal: term.id, key }); }
    });
    // 字は、欄に入った字（event.data ではなく、目印のあとの中身）を送り、送ったら目印だけに戻す。変換の確定のあとに、
    // ブラウザによって compositionend と input（insertText など）の両方が来ても、先に来た方が送り、あとの方は
    // 目印だけの欄を見て何も送らない（同じ字を 2 回送らない）
    const flush = (pasted) => {
      // 目印は頭にあるとは限らない（カーソルの位置によって字のあとに残る）ので、どこにあっても全部除く
      const text = direct.value.split(DIRECT_MARK).join('');
      // 何行もある字は、貼り付けと同じに扱う（そのまま送ると、1 行ずつ動く）
      if (text && (pasted || /[\r\n]/.test(text))) pasteData(text);
      else typeData(text);
      reset();
    };
    direct.addEventListener('input', (event) => {
      if (event.isComposing) return;
      if (event.inputType === 'deleteContentBackward') { typeData('\x7f'); reset(); return; }
      if (event.inputType === 'insertLineBreak' || event.inputType === 'insertParagraph') { typeData('\r'); reset(); return; }
      flush(event.inputType === 'insertFromPaste');
    });
    direct.addEventListener('compositionend', () => flush(false));
    direct.addEventListener('focus', reset);
    return direct;
  }

  // ターミナルを終了する。中のプロセスも終わるので確認する（tab: 一覧の行。もう終わっていれば聞かない）
  async function closeTerm(id) {
    const tab = ((term.list && term.list.tabs) || []).find((one) => one.id === id);
    const exited = tab && tab.exit_code !== null && tab.exit_code !== undefined;
    if (!exited && !window.confirm(M.terminal_end_confirm.replace('{name}', tab ? tab.title : M.terminal))) return;
    if (await termCall('term_close', { terminal: id })) {
      if (term.id === id) replaceRoute({ a: term.key, t: '' });
      else enterTerm();
    }
  }

  function renderTermList(view) {
    setTitle(M.terminal);
    if (term.error) return view.append(el('p', 'lead', term.error));
    if (!term.list) return showLoading(view);
    const tools = el('div', 'file-tools');
    term.list.places.forEach((place, index) => tools.append(iconButton('tool-button', 'add', M.terminal_new.replace('{place}', place.label), () => openTerm(index))));
    if (term.note) tools.append(el('span', 'file-note', term.note));
    view.append(tools);
    if (!term.list.tabs.length) return view.append(el('p', 'lead', M.terminal_empty));
    const ul = el('ul', 'entries');
    for (const tab of term.list.tabs) {
      const li = el('li', 'scm-row');
      const open = button('entry', undefined, () => go({ a: term.key, t: tab.id }));
      open.append(icon('terminal'), el('span', 'entry-name', tab.title));
      if (tab.tag) open.append(el('span', 'entry-dir', tab.tag));
      if (tab.exit_code !== null && tab.exit_code !== undefined) open.append(el('span', 'entry-dir', `${M.terminal_exited} (${tab.exit_code})`));
      const close = button('row-action', undefined, () => closeTerm(tab.id));
      close.append(icon('close'));
      close.setAttribute('aria-label', M.terminal_end);
      close.title = M.terminal_end;
      li.append(open, close);
      ul.append(li);
    }
    view.append(ul);
  }

  // 1 行の入力を送る（長さの上限も制御文字の取り除きも無い。tanacode のスマホと同じ）
  async function typeLine() {
    const data = term.input;
    if (!data && !term.enter) return;
    if (await termCall('term_write', { terminal: term.id, data, enter: term.enter })) {
      term.input = '';
      const input = document.querySelector('.term-input');
      if (input) input.value = '';
    }
  }

  function renderTerm(view) {
    const tab = term.list && term.list.tabs.find((item) => item.id === term.id);
    setTitle(tab ? tab.title : M.terminal);
    if (term.closed) return view.append(el('p', 'lead', M.terminal_closed));
    const tools = el('div', 'file-tools');
    tools.append(el('span', 'term-state', ''));
    const close = iconButton('tool-button danger-tool', 'stop', M.terminal_end, () => closeTerm(term.id));
    tools.append(close);
    if (term.note) tools.append(el('span', 'file-note', term.note));
    view.append(tools);
    if (!term.loaded) showLoading(view);
    // 桁数は Mac のまま（はみ出す分は横に送る）。画面を押すと、隠れた欄に入って直に打てる
    const screen = el('pre', 'term-screen');
    const direct = directInput();
    screen.addEventListener('click', () => direct.focus({ preventScroll: true }));
    view.append(screen, direct);
    // 補助キー（tanacode のスマホと同じ並び）と Ctrl のトグル、1 行の入力
    const keys = el('div', 'term-keys');
    const ctrl = button(term.ctrl ? 'tool-button term-ctrl chosen' : 'tool-button term-ctrl', M.terminal_ctrl, () => {
      term.ctrl = !term.ctrl;
      ctrl.classList.toggle('chosen', term.ctrl);
      ctrl.setAttribute('aria-pressed', String(term.ctrl));
    });
    ctrl.setAttribute('aria-pressed', String(Boolean(term.ctrl)));
    keys.append(ctrl);
    for (const item of (term.list && term.list.keys) || []) {
      keys.append(button('tool-button', item.label, () => (item.key ? termCall('term_write', { terminal: term.id, key: item.key }) : typeData(item.data))));
    }
    view.append(keys);
    const row = el('div', 'term-line');
    const input = el('input', 'term-input');
    input.placeholder = M.terminal_placeholder;
    input.value = term.input;
    input.autocapitalize = 'off';
    input.spellcheck = false;
    input.setAttribute('autocorrect', 'off');
    input.addEventListener('input', () => { term.input = input.value; });
    input.addEventListener('keydown', (event) => { if (event.key === 'Enter' && !event.isComposing) { event.preventDefault(); typeLine(); } });
    // 1 行の欄に何行もある文を貼ると、ブラウザが改行を除いて 1 行につないでしまうので、ターミナルに直に貼る
    input.addEventListener('paste', (event) => {
      const text = event.clipboardData ? event.clipboardData.getData('text/plain') : '';
      if (!/[\r\n]/.test(text.trim())) return;
      event.preventDefault();
      pasteData(text);
    });
    row.append(input, iconButton('tool-button', 'send', M.terminal_send, typeLine));
    view.append(row);
    const enter = el('label', 'check-row');
    const check = el('input', 'term-enter');
    check.type = 'checkbox';
    check.checked = term.enter;
    check.addEventListener('change', () => { term.enter = check.checked; });
    enter.append(check, el('span', '', M.terminal_enter));
    view.append(enter);
    requestAnimationFrame(() => {
      fillTermScreen(screen);
      screen.scrollTop = screen.scrollHeight;
      drawTermScreen();
    });
  }

  // ---- 変更（ソース管理） ----
  // scm: 開いている会話の変更の画面の様子。同じ会話の中で一覧と差分を行き来しても、書きかけのコミットメッセージは残す
  let scm = null;
  // 待ち受けに変更の一覧を見張ってもらっているか（見張りは接続ごと。開いている間だけ頼む）
  let scmWatching = false;
  const SIDES = { staged: 'staged', changed: 'changed', branch: 'branch' };

  function enterScm() {
    const key = opened();
    const root = rootOf();
    if (!scm || scm.key !== key || scm.root !== root) {
      scm = { key, root, state: null, stateText: '', error: '', note: '', busy: false, running: '', done: '', message: (edits.get(Edits.commit(join(key, root))) || { text: '' }).text, amend: false, branches: null, picking: false, newBranch: '', diff: null, diffText: '' };
    }
    const params = route();
    scm.diff = params.has('p') ? { path: params.get('p'), side: params.get('s'), base: params.get('b') || '', data: null, error: '' } : null;
    scm.diffText = '';
    render();
    refreshScm();
    watchScm(true);
  }

  // 変更の一覧を出している間は、待ち受けに作業フォルダの下を見張ってもらい、git の様子が変わりうるとき（`scm_changed`）に
  // 読み直す（前の 5 秒ごとの読み直しの代わり。Mac のソース管理と同じく、変わったときだけ読み直す。待ち受けは、画面が裏に
  // 回ったら見張りを外し、取りこぼしの備えに数分に 1 回も知らせる）。一覧を離れたら、見張りをやめてもらう
  function watchScm(on) {
    if (!on && !scmWatching) return;
    scmWatching = on;
    send({ type: 'scm_watch', agent: on ? opened() : null, root: (on && rootOf()) || null });
  }

  // 様子（と、開いていれば差分）を読み直し、変わったときだけ描き直す（打っている途中の欄を描き直さないため）
  // 読み込み中と操作中は飛ばす（Mac のソース管理と同じ。操作のあとは操作の側が読み直す）。読み込み中に頼まれたら
  // （差分を開いたなど）、終わってからもう一度読む
  async function refreshScm() {
    if (!inScm() || !scm) return;
    // 操作中・読み込み中に頼まれたら（scm_changed が届いたなど）、捨てずに、終わってからもう一度読む（操作のあとは操作の側が
    // 読み直し、その読み直しのあとで、もう一度読む）
    if (scm.busy || scm.loading) { scm.again = true; return; }
    const current = scm;
    current.loading = true;
    try {
      await readScm();
    } finally {
      current.loading = false;
    }
    if (current.again && scm === current) {
      current.again = false;
      refreshScm();
    }
  }

  async function readScm() {
    const { key, root } = scm;
    const same = () => scm && scm.key === key && scm.root === root;
    let dirty = false;
    try {
      const state = await call('git_state', { root: root || null });
      const text = JSON.stringify(state);
      if (same() && text !== scm.stateText) {
        Object.assign(scm, { state, stateText: text, error: '' });
        dirty = true;
      }
    } catch (error) {
      if (same() && error.message !== 'offline' && scm.error !== failure(error)) { scm.error = failure(error); dirty = true; }
    }
    // 差分を見ているファイルが一覧から消えたら（ステージした・破棄したなど）、一覧に戻る（Mac が選びをやめるのと同じ）
    if (scm && scm.diff && scm.state && !stillListed(scm.state, scm.diff)) return replaceRoute({ a: scm.key, g: '', ...withRoot(scm.root) });
    const diff = scm && scm.diff;
    if (diff) {
      try {
        const data = await call('git_diff', { root: root || null, path: diff.path, side: diff.side, ...(diff.side === SIDES.branch ? { base: diff.base } : {}) });
        const text = JSON.stringify(data);
        if (scm && scm.diff === diff && text !== scm.diffText) { Object.assign(diff, { data, error: '' }); scm.diffText = text; dirty = true; }
      } catch (error) {
        if (scm && scm.diff === diff && error.message !== 'offline') { diff.error = failure(error); dirty = true; }
      }
    }
    if (dirty && inScm()) render();
  }

  // 差分を見ているファイルが、今も一覧のその側にあるか（Mac の `scm_view` の `receive` と同じ見方）
  function stillListed(state, diff) {
    if (!state.repo) return false;
    const has = (items) => items.some((item) => item.path === diff.path);
    if (diff.side === SIDES.staged) return has(state.staged);
    if (diff.side === SIDES.changed) return has(state.changed);
    return Boolean(state.base && state.base.merge_base === diff.base && has(state.branch_files));
  }

  // 操作（ステージなど）。終わったら読み直す。失敗は Mac と同じ文を出す
  // name: 実行中と完了を知らせる操作の名前（ほかの操作は、一覧が変わるので分かる）
  async function runGit(action, args = {}, name = '') {
    if (scm.busy) return false;
    Object.assign(scm, { busy: true, note: '', done: '', running: name });
    render();
    let ok = true;
    try {
      await call('git_run', { root: scm.root || null, action, ...args });
    } catch (error) {
      ok = false;
      scm.note = failure(error);
    }
    Object.assign(scm, { busy: false, running: '', done: ok ? name : '' });
    render();
    await refreshScm();
    return ok;
  }

  // 破棄は、出している一覧のパスだけを送る（「すべて破棄」も。確かめている間に増えた、見ていない物は巻き込まない。Mac・tanacode と同じ）
  const discard = (paths, all, folderPath) => {
    const text = all ? M.scm_discard_all_confirm : folderPath ? M.scm_discard_folder_confirm.replace('{path}', folderPath).replace('{count}', paths.length) : M.scm_discard_confirm.replace('{path}', paths[0]);
    if (window.confirm(text)) runGit('discard', { paths });
  };

  function push() {
    const { branch, upstream, ahead } = scm.state;
    const text = upstream ? M.scm_push_confirm.replace('{n}', ahead).replace('{upstream}', upstream) : M.scm_push_new_confirm;
    if (window.confirm(text.replace('{branch}', branch || M.scm_detached))) runGit('push', {}, M.scm_push);
  }

  async function commit() {
    const { key, root, message } = scm;
    if (await runGit('commit', { message, amend: scm.amend }, M.scm_commit)) {
      // 待つ間に書き換えたメッセージは、次のコミットのために残す
      if (scm.key === key && scm.root === root && scm.message === message) {
        scm.message = '';
        edits.drop(Edits.commit(join(key, root)));
      }
      scm.amend = false;
      render();
    }
  }

  async function pickBranch() {
    scm.picking = !scm.picking;
    render();
    if (!scm.picking) return;
    try {
      scm.branches = await call('git_branches', { root: scm.root || null });
    } catch (error) {
      scm.note = failure(error);
    }
    render();
  }

  async function checkout(branch, mode) {
    if (await runGit('checkout', { branch, mode }, M.scm_switch_branch)) {
      Object.assign(scm, { picking: false, newBranch: '' });
      render();
    }
  }

  // 一覧の 1 行（記号は Mac と同じ字と色合い。押すと差分）
  function scmRow(item, side, actions) {
    const li = el('li', 'scm-row');
    const open = button('entry', undefined, () => go({ a: scm.key, g: '', ...withRoot(scm.root), p: item.path, s: side, ...(side === SIDES.branch ? { b: scm.state.base.merge_base } : {}) }));
    const name = el('span', 'entry-name', nameOf(item.path));
    const dir = parentOf(item.path);
    open.append(icon('file'), name);
    if (dir && !scmTree) open.append(el('span', 'entry-dir', dir));
    if (item.added !== undefined) open.append(el('span', 'entry-dir', item.binary ? M.scm_binary : `+${item.added} −${item.removed}`));
    open.append(el('span', `scm-code tone-${item.tone}`, item.code));
    if (item.code === 'D') name.classList.add('deleted');
    li.append(open);
    li.append(...scmActions(actions));
    return li;
  }
  const scmActions = (actions) => actions.map(([iconName, label, onClick]) => {
    const action = button('row-action', undefined, onClick);
    action.append(icon(iconName));
    action.setAttribute('aria-label', label);
    action.title = label;
    action.disabled = scm.busy;
    return action;
  });

  // items: 変更の並び。actionsOf(paths) はその行に出す操作（フォルダの行では、その下のファイルすべてに行う）
  function scmGroup(view, title, items, headerActions, side, actionsOf) {
    const head = el('div', 'scm-head');
    head.append(el('h3', 'group', `${title} (${items.length})`));
    for (const [name, label, onClick] of headerActions) {
      const action = iconButton('tool-button', name, label, onClick);
      action.disabled = scm.busy;
      head.append(action);
    }
    view.append(head);
    const ul = el('ul', 'entries');
    const row = (item) => scmRow(item, side, actionsOf([item.path]));
    if (scmTree) scmBranch(ul, side, treeOf(items), 0, row, actionsOf);
    else for (const item of items) ul.append(row(item));
    markLong(ul, ul.children.length);
    view.append(ul);
  }
  // 変更の見せ方（一覧かツリー。この端末に覚える）と、閉じたフォルダ（`側:パス`）
  const TREE_KEY = 'tanacode-ex-remote-scm-tree';
  let scmTree = false;
  try { scmTree = localStorage.getItem(TREE_KEY) === '1'; } catch { /* 使えない */ }
  const scmClosed = new Set();
  function treeOf(items) {
    const root = { dirs: new Map(), files: [], path: '' };
    for (const item of items) {
      let at = root;
      for (const name of parentOf(item.path).split('/').filter(Boolean)) {
        if (!at.dirs.has(name)) at.dirs.set(name, { dirs: new Map(), files: [], path: at.path ? `${at.path}/${name}` : name });
        at = at.dirs.get(name);
      }
      at.files.push(item);
    }
    return root;
  }
  const pathsIn = (dir) => [...dir.files.map((item) => item.path), ...[...dir.dirs.values()].flatMap(pathsIn)];
  // フォルダが先・ファイルが後。子がフォルダ 1 つだけのフォルダは 1 行にまとめる（Mac と同じ）
  function scmBranch(ul, side, dir, depth, row, actionsOf) {
    const byName = (a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' });
    for (const first of [...dir.dirs.keys()].sort(byName)) {
      let [name, at] = [first, dir.dirs.get(first)];
      while (!at.files.length && at.dirs.size === 1) {
        const [[next, below]] = at.dirs;
        [name, at] = [`${name}/${next}`, below];
      }
      const mark = `${side}:${at.path}`;
      const li = el('li', 'scm-row');
      li.style.setProperty('--depth', depth);
      const open = !scmClosed.has(mark);
      const fold = button('entry scm-dir', undefined, () => { if (open) scmClosed.add(mark); else scmClosed.delete(mark); render(); });
      fold.setAttribute('aria-expanded', String(open));
      fold.append(icon('chevron'), icon('folder'), el('span', 'entry-name', name));
      li.append(fold, ...scmActions(actionsOf(pathsIn(at), at.path)));
      ul.append(li);
      if (open) scmBranch(ul, side, at, depth + 1, row, actionsOf);
    }
    for (const item of [...dir.files].sort((a, b) => byName(nameOf(a.path), nameOf(b.path)))) {
      const li = row(item);
      li.style.setProperty('--depth', depth);
      ul.append(li);
    }
  }

  function renderBranchPicker(view) {
    const box = el('section', 'card branch-picker');
    if (!scm.branches) { view.append(box); return; }
    const list = (title, names, mode) => {
      if (!names.length) return;
      box.append(el('div', 'question-header', title));
      for (const name of names) {
        const current = mode === 'local' && name === scm.state.branch;
        const choice = choiceButton(current, false, () => { if (!current && window.confirm(M.scm_checkout_confirm.replace('{branch}', name))) checkout(name, mode); });
        choice.disabled = scm.busy;
        choice.lastChild.append(el('span', 'choice-label', name));
        box.append(choice);
      }
    };
    list(M.scm_local_branches, scm.branches.local, 'local');
    list(M.scm_remote_branches, scm.branches.remote, 'remote');
    const input = el('input', 'new-branch');
    input.placeholder = M.scm_new_branch;
    input.value = scm.newBranch;
    input.autocapitalize = 'off';
    input.setAttribute('autocorrect', 'off');
    input.addEventListener('input', () => { scm.newBranch = input.value; create.disabled = scm.busy || !input.value.trim(); });
    const create = iconButton('tool-button primary-tool', 'add', M.scm_create, () => checkout(scm.newBranch.trim(), 'create'));
    create.disabled = scm.busy || !scm.newBranch.trim();
    const row = el('div', 'file-tools');
    row.append(input, create);
    box.append(row);
    view.append(box);
  }

  function renderScm(view) {
    setTitle(M.changes, scm.root ? nameOf(scm.root) : '');
    if (scm.error) view.append(el('p', 'lead', scm.error));
    const state = scm.state;
    if (!state) return scm.error ? undefined : showLoading(view, M.scm_loading);
    if (!state.repo) return view.append(el('p', 'lead', M.scm_not_repo));
    // ブランチと同期
    const bar = el('div', 'file-tools');
    const branch = el('span', 'scm-branch');
    branch.append(icon('branch'), el('span', '', state.branch || M.scm_detached));
    if (state.ahead || state.behind) branch.append(el('span', 'entry-dir', `↑${state.ahead} ↓${state.behind}`));
    bar.append(branch);
    for (const [name, label, onClick] of [
      ['branch', M.scm_switch_branch, pickBranch],
      ['fetch', M.scm_fetch, () => runGit('fetch', {}, M.scm_fetch)],
      ['pull', M.scm_pull, () => runGit('pull', {}, M.scm_pull)],
      ['push', M.scm_push, push],
      ['default_branch', M.scm_latest_default, () => { if (window.confirm(M.scm_default_confirm)) runGit('switch_default', {}, M.scm_latest_default); }],
    ]) {
      const action = iconButton('tool-button', name, label, onClick);
      action.disabled = scm.busy;
      bar.append(action);
    }
    view.append(bar);
    if (scm.picking) renderBranchPicker(view);
    if (scm.note) view.append(el('p', 'danger-note', scm.note));
    if (scm.running || scm.done) {
      const status = el('p', 'scm-status', scm.running ? M.scm_running.replace('{action}', scm.running) : M.scm_done.replace('{action}', scm.done));
      status.setAttribute('role', 'status');
      view.append(status);
    }
    // コミット
    const box = el('div', 'composer-inline');
    const message = el('textarea', 'commit-message');
    message.rows = 2;
    message.placeholder = M.scm_message_placeholder;
    message.value = scm.message;
    message.addEventListener('input', () => {
      scm.message = message.value;
      keepEdit(Edits.commit(join(scm.key, scm.root)), scm.message.trim() ? { text: scm.message } : null);
    });
    const amend = el('label', 'check-row');
    const check = el('input', 'amend');
    check.type = 'checkbox';
    check.checked = scm.amend;
    check.addEventListener('change', async () => {
      scm.amend = check.checked;
      // 修正するときは、欄が空なら直前のメッセージを入れる（Mac と同じ）
      if (scm.amend && !scm.message.trim()) {
        try { scm.message = (await call('git_last_message', { root: scm.root || null })).message; } catch { /* 入れられなくても、そのまま書ける */ }
      }
      render();
    });
    amend.append(check, el('span', '', M.scm_amend));
    const commitButton = iconButton('tool-button primary-tool', 'commit', M.scm_commit, commit);
    commitButton.disabled = scm.busy;
    box.append(message, amend, commitButton);
    view.append(box);
    // 変更の一覧（Mac と同じ並び: ステージ済み・変更・ブランチの変更）
    const named = (action, inside) => (inside ? M.scm_in_folder.replace('{action}', action) : action);
    if (state.staged.length || state.changed.length || state.branch_files.length) {
      const show = (tree) => () => {
        scmTree = tree;
        try { localStorage.setItem(TREE_KEY, tree ? '1' : ''); } catch { /* 使えない */ }
        render();
      };
      view.append(filters([[M.scm_view_list, !scmTree, show(false)], [M.scm_view_tree, scmTree, show(true)]]));
    }
    if (!state.staged.length && !state.changed.length) view.append(el('p', 'lead', M.scm_clean));
    if (state.staged.length) {
      const all = state.staged.map((item) => item.path);
      scmGroup(view, M.scm_staged, state.staged, [['minus', M.scm_unstage_all, () => runGit('unstage', { paths: all })]], SIDES.staged,
        (paths, inside) => [['minus', named(M.scm_unstage, inside), () => runGit('unstage', { paths })]]);
    }
    if (state.changed.length) {
      const all = state.changed.map((item) => item.path);
      scmGroup(view, M.scm_changes, state.changed, [
        ['undo', M.scm_discard_all, () => discard(all, true)],
        ['add', M.scm_stage_all, () => runGit('stage', { paths: all })],
      ], SIDES.changed, (paths, inside) => [
        ['undo', named(M.scm_discard, inside), () => discard(paths, false, inside)],
        ['add', named(M.scm_stage, inside), () => runGit('stage', { paths })],
      ]);
    }
    if (state.base && state.branch_files.length) {
      const title = (state.base.from_branch ? M.scm_branch_changes : M.scm_unpushed_changes).replace('{base}', state.base.ref);
      const added = state.branch_files.reduce((sum, item) => sum + item.added, 0);
      const removed = state.branch_files.reduce((sum, item) => sum + item.removed, 0);
      scmGroup(view, `${title}  +${added} −${removed}`, state.branch_files, [], SIDES.branch, () => []);
    }
  }

  function renderDiff(view) {
    const diff = scm.diff;
    setTitle(nameOf(diff.path));
    view.append(el('div', 'file-path', diff.path));
    // 差分の画面からも、そのファイルをステージ・取り消し・破棄できる（一覧と同じ操作）
    const tools = el('div', 'file-tools');
    const actions = diff.side === SIDES.staged
      ? [['minus', M.scm_unstage, () => runGit('unstage', { paths: [diff.path] })]]
      : diff.side === SIDES.changed
        ? [['undo', M.scm_discard, () => discard([diff.path], false)], ['add', M.scm_stage, () => runGit('stage', { paths: [diff.path] })]]
        : [];
    for (const [name, label, onClick] of actions) {
      const action = iconButton('tool-button', name, label, onClick);
      action.disabled = scm.busy;
      tools.append(action);
    }
    if (scm.note) tools.append(el('span', 'file-note', scm.note));
    if (actions.length || scm.note) view.append(tools);
    if (diff.error) return view.append(el('p', 'lead', diff.error));
    if (!diff.data) return showLoading(view, M.scm_loading);
    if (!diff.data.lines.length) return view.append(el('p', 'lead', M.scm_no_text_diff));
    appendDiff(view, diff.data);
  }

  // 差分の行（変更の差分とツールの行の差分で同じ見た目）。行の種類は待ち受けが返す（Mac の差分の行と同じ見分け）
  function appendDiff(view, data) {
    const pre = el('pre', 'diff');
    for (const line of data.lines) pre.append(el('span', `diff-line ${line.kind}`, `${line.text}\n`));
    view.append(pre);
    if (data.omitted) view.append(el('p', 'omitted', M.more_lines.replace('{n}', data.omitted)));
  }

  // 書きかけがあるか（欄は改行を LF に直すので、改行の形は比べない）
  // ---- エージェント定義（一覧・追加・編集） ----
  // 選べる物と、使える値かの確かめは Mac が決める（core/phone/definitions.rs）。接続のキーや URL は届かない。
  // defs: 一覧（{ definitions, faces }。届くまで value は null）。def: 編集の画面。at: URL の ID（新しい定義は空）、form: 届いた中身と
  // 選べる物、draft: 書きかけ、base: 開いたときの中身の字、models: 接続ごとのモデルの一覧、refused: 断られた欄とわけ、
  // conflict: ほかで変わっていたときの、今の印
  let defs = null;
  let def = null;
  const MODELS_WAIT_MS = 1000;
  const MODELS_TRIES = 60;
  const defUnsaved = () => Boolean(def && def.form && JSON.stringify(def.draft) !== def.base);
  const defsShown = () => (route().get('v') === 'def' ? Boolean(def && (def.form || def.error)) : Boolean(defs && (defs.value || defs.error)));

  function enterDefs() {
    if (route().get('v') === 'defs') return loadDefs();
    const at = route().get('id') || '';
    const member = route().get('of') === 'agent';
    if (!def || def.at !== at) def = { at, member, form: null, draft: null, base: '', models: new Map(), error: '', refused: null, conflict: null, saving: false };
    if (!def.form) return loadDef();
    // つなぎ直したとき: 切れて読めなかったモデルの一覧だけを頼み直す
    const { connection } = def.draft;
    if (connection && !(def.models.get(connection) || {}).models) loadModels(connection, false);
    return undefined;
  }
  async function loadDefs() {
    const mine = defs || { value: null, error: '' };
    defs = mine;
    render();
    try {
      Object.assign(mine, { value: await call('def_list'), error: '' });
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (defs === mine) render();
  }
  // チャンネルのエージェントの編集なら、頼みに付ける印と、無くなっていたときの文を替える
  const ofAgent = (mine) => (mine.member ? { of: 'agent' } : {});
  const goneText = (mine) => (mine.member ? M.error_not_found : M.def_gone);
  async function loadDef() {
    const mine = def;
    render();
    try {
      const form = await call('def_open', { definition: mine.at || null, ...ofAgent(mine) });
      if (def !== mine || mine.form) return;
      if (form.state === 'gone') mine.error = goneText(mine);
      else {
        const { id, version, ...draft } = form.definition;
        Object.assign(mine, { form, id, version, draft, base: JSON.stringify(draft), error: '' });
      }
    } catch (error) {
      if (error.message !== 'offline') mine.error = failure(error);
    }
    if (def !== mine) return;
    render();
    if (mine.form && mine.draft.connection) loadModels(mine.draft.connection, false);
    // 新しい定義なら、取り込めるファイルの定義の一覧ももらう
    if (mine.form && !mine.at) {
      try { mine.personas = (await call('def_personas')).rows; } catch { return; }
      if (def === mine) render();
    }
  }
  // ファイルの定義を、新しい定義の下書きに写す
  async function takePersona(persona) {
    const mine = def;
    if (!persona) return;
    try {
      const form = await call('def_persona', { persona });
      if (def !== mine || form.state !== 'ready') return;
      const { id, version, ...draft } = form.definition;
      Object.assign(mine, { form, id, version, draft, refused: null });
    } catch (error) {
      if (def === mine) mine.refused = { field: '', reason: failure(error) };
    }
    render();
    if (mine.draft.connection) loadModels(mine.draft.connection, false);
  }
  // 接続のモデルの一覧。Mac が読み終わるまで、少しずつ待って聞き直す
  // mine: 書きかけの入れ物（def か、設定の画面の settings.picks の 1 つ）
  async function loadModels(connection, reload, mine = def) {
    const stale = () => mine !== def && !(settings && Object.values(settings.picks).includes(mine));
    if ((mine.models.get(connection) || {}).state === 'loading') return;
    mine.models.set(connection, { state: 'loading' });
    render();
    let value = { state: 'failed' };
    try {
      for (let tries = 0; tries < MODELS_TRIES; tries += 1) {
        value = await call('def_models', { connection, reload: reload && !tries });
        if (stale()) return;
        if (value.state !== 'loading') break;
        await new Promise((resolve) => { setTimeout(resolve, MODELS_WAIT_MS); });
        if (stale()) return;
      }
    } catch { value = { state: 'failed' }; }
    if (stale()) return;
    mine.models.set(connection, value.state === 'loading' ? { state: 'failed' } : value);
    // 接続を選んで、まだモデルを選んでいなければ、先頭を選んでおく（Mac と同じ）
    if (value.models && mine.draft.connection === connection && !mine.draft.model) mine.draft.model = value.models[0] || null;
    render();
  }
  // 編集の画面から戻る先（エージェントを追加する画面から開いたなら、そこへ）
  function leaveDef() {
    const from = route().get('c');
    if (route().get('of') === 'agent') return go({ a: route().get('id'), i: '' }, trailNow().slice(0, -1), false, 'back');
    if (from) return go({ a: from, i: 'add' }, trailNow().slice(0, -1), false, 'back');
    return go({ v: 'defs' }, trailNow(), false, 'back');
  }
  async function saveDef(version) {
    const mine = def;
    Object.assign(mine, { saving: true, refused: null, conflict: null });
    render();
    const sent = JSON.stringify(mine.draft);
    let value;
    try {
      value = await call('def_save', { ...mine.draft, definition: mine.id, version, ...ofAgent(mine) });
    } catch (error) {
      value = { state: 'refused', field: '', reason: failure(error) };
    }
    if (def !== mine) return;
    mine.saving = false;
    if (value.state === 'saved') {
      mine.base = sent;
      return leaveDef();
    }
    if (value.state === 'conflict') mine.conflict = value.version;
    else mine.refused = value.state === 'refused' ? value : { field: '', reason: goneText(mine) };
    render();
    const spot = $('view').querySelector('.field-error, .card.conflict');
    if (spot) spot.scrollIntoView({ block: 'center' });
    return undefined;
  }

  // 定義の顔（一覧と、アイコンを選ぶ格子）
  function lookFace(id, faces, name, className) {
    const node = el('span', className, (name || '').slice(0, 1));
    node.setAttribute('aria-hidden', 'true');
    paint(node, faces[id] || '');
    return node;
  }
  function renderDefs(view) {
    setTitle(M.defs);
    if (!defs) return;
    if (defs.error) return view.append(el('p', 'lead', defs.error));
    if (!defs.value) return showLoading(view);
    const { definitions, faces } = defs.value;
    view.append(el('p', 'lead defs-lead', M.defs_lead));
    const box = el('div', 'rows');
    box.append(
      ...definitions.map((row) => listRow({ lead: lookFace(row.face, faces, row.name, 'face small'), name: row.name, sub: row.uses, tag: icon('chevron'), to: { v: 'def', id: row.id }, className: 'agent-row' })),
      listRow({ lead: iconFace('add'), name: M.def_add, to: { v: 'def', id: '' }, className: 'agent-row' }),
    );
    view.append(box);
  }

  // 欄 1 つ（見出し・部品・断られたわけ）
  function field(view, name, caption, control, note = '') {
    const wrap = el('label', 'field');
    wrap.append(el('span', 'field-name', caption), control);
    view.append(wrap);
    if (note) view.append(el('p', 'field-note', note));
    if (inDefs() && def.refused && def.refused.field === name) {
      control.classList.add('refused');
      wrap.after(el('p', 'field-error', def.refused.reason));
    }
    return wrap;
  }
  // 選ぶ欄。端末の選ぶ画面を使う。items: { id, label }（id が null なら、決めない）
  function picker(items, chosen, pick, locked = false) {
    const wrap = el('span', 'picker');
    const node = el('select', 'picker-input');
    node.append(...items.map(({ label }) => el('option', '', label)));
    node.selectedIndex = Math.max(0, items.findIndex(({ id }) => id === chosen));
    node.disabled = locked;
    node.addEventListener('change', () => pick(items[node.selectedIndex].id));
    wrap.append(node, icon('chevron'));
    return wrap;
  }
  const change = (name, value) => {
    def.draft[name] = value;
    // 断られた欄を直し始めたら、わけを消す
    if (def.refused && (def.refused.field === name || !def.refused.field)) {
      def.refused = null;
      render();
    } else drawSave();
  };
  function drawSave() {
    const node = $('view').querySelector('.def-save');
    if (node) node.disabled = def.saving || (Boolean(def.at) && !defUnsaved());
  }
  function fitPrompt(node) {
    node.style.height = 'auto';
    node.style.height = `${node.scrollHeight + 2}px`;
  }

  function iconField(view) {
    const { form, draft } = def;
    const box = el('div', 'field');
    box.append(el('span', 'field-name', M.profile_icon));
    const grid = el('div', 'look-grid');
    grid.setAttribute('role', 'group');
    grid.setAttribute('aria-label', M.profile_icon);
    const choose = (id) => () => { change('icon', id); render(); };
    grid.append(...form.icons.map((id, index) => {
      const node = button(`look${draft.icon === id ? ' chosen' : ''}`, undefined, choose(id));
      node.setAttribute('aria-pressed', String(draft.icon === id));
      node.setAttribute('aria-label', M.avatar_template.replace('{n}', index + 1));
      node.append(lookFace(id, form.faces, '', 'face'));
      return node;
    }));
    const auto = iconButton(`tool-button${draft.icon ? '' : ' chosen'}`, draft.icon ? 'undo' : 'check', M.def_icon_auto, choose(null));
    auto.setAttribute('aria-pressed', String(!draft.icon));
    const mine = def;
    const own = iconButton('tool-button', 'image', M.stamp_image, () => pickPicture(async (data) => {
      let value;
      try { value = await call('def_picture', { data }); } catch (error) { value = { reason: failure(error) }; }
      if (def !== mine) return;
      if (value.state === 'done') {
        if (!form.icons.includes(value.icon)) form.icons.push(value.icon);
        form.faces[value.icon] = value.face;
        change('icon', value.icon);
      } else def.refused = { field: 'icon', reason: value.reason };
      render();
    }));
    const tools = el('div', 'me-tools');
    tools.append(own, auto);
    box.append(grid, tools);
    if (def.refused && def.refused.field === 'icon') box.append(el('p', 'field-error', def.refused.reason));
    view.append(box);
  }
  // 接続 → モデル → エフォートの順（前を変えたら、後ろは選び直す。Mac と同じ）
  // 接続・モデル・エフォートの欄。change は欄を変えたときに呼ぶ
  function connectionFields(view, mine, { form, draft, models } = mine, changed = change) {
    const chosen = form.connections.find(({ id }) => id === draft.connection) || form.connections[0];
    const pickConnection = (id) => {
      Object.assign(draft, { model: null, effort: null });
      changed('connection', id);
      const known = models.get(id);
      if (known && known.models) draft.model = known.models[0] || null;
      render();
      if (id && !(known && known.models)) loadModels(id, false, mine);
    };
    field(view, 'connection', M.picker_connection, picker(form.connections, draft.connection, pickConnection), form.connections.length > 1 || mine !== def ? '' : M.def_no_connection);
    if (!draft.connection && chosen.model) field(view, 'model', M.picker_model, picker([{ id: null, label: chosen.model }], null, () => {}, true));
    else if (draft.connection) {
      const known = models.get(draft.connection) || { state: 'loading' };
      const names = known.models || [];
      const items = [
        ...(draft.model ? [] : [{ id: null, label: known.state === 'loading' ? M.loading_models : M.template_pick_model }]),
        // 今のモデルが一覧に無くても（まだ読んでいない・無くなった）、選んだままにできる
        ...(draft.model && !names.includes(draft.model) ? [draft.model] : []).concat(names).map((name) => ({ id: name, label: name })),
      ];
      const why = { failed: M.def_models_failed, asleep: M.def_models_asleep, gone: M.def_models_failed }[known.state] || '';
      field(view, 'model', M.picker_model, picker(items, draft.model, (id) => { changed('model', id); render(); }, items.length < 2 && !names.length), why || (known.state === 'loading' && draft.model ? M.loading_models : ''));
      if (why) view.append(iconButton('tool-button field-tool', 'reload', M.def_models_reload, () => loadModels(draft.connection, true, mine)));
    }
    if (chosen.efforts) field(view, 'effort', M.effort, picker(chosen.efforts, draft.effort, (id) => changed('effort', id)));
  }
  function renderDef(view) {
    setTitle(def && def.member ? M.agent_edit : def && def.at ? M.def_edit : M.def_new);
    if (!def) return;
    if (def.error) return view.append(el('p', 'lead', def.error));
    if (!def.form) return showLoading(view);
    const { draft } = def;
    const form = el('div', 'def-form');
    view.append(form);
    form.append(el('p', 'def-note', def.member ? M.agent_edit_note : def.at ? M.def_edit_note : M.def_new_note));
    if (!def.at && def.personas && def.personas.length) field(form, 'persona', M.agent_import, picker([{ id: null, label: M.agent_import_pick }, ...def.personas], null, takePersona));
    iconField(form);

    const name = el('input', 'def-name');
    Object.assign(name, { type: 'text', value: draft.name, autocapitalize: 'off', autocomplete: 'off', spellcheck: false });
    name.setAttribute('autocorrect', 'off');
    name.addEventListener('input', () => change('name', name.value));
    const named = el('span', 'name-box');
    named.append(el('span', 'name-at', '@'), name);
    field(form, 'name', M.agent_profile_name, named);

    connectionFields(form, def);

    const size = el('input', 'def-context');
    Object.assign(size, { type: 'text', inputMode: 'numeric', autocomplete: 'off', placeholder: M.context_size_auto, value: draft.context_size === null ? '' : String(draft.context_size) });
    size.addEventListener('input', () => {
      const digits = size.value.replace(/[^0-9]/g, '').slice(0, 12);
      if (digits !== size.value) size.value = digits;
      change('context_size', digits ? Number(digits) : null);
    });
    field(form, 'context_size', M.agent_context_size, size);

    const prompt = el('textarea', 'def-prompt');
    prompt.rows = 6;
    prompt.value = draft.prompt;
    prompt.addEventListener('input', () => { fitPrompt(prompt); change('prompt', prompt.value); });
    field(form, 'prompt', M.template_instructions, prompt);
    fitPrompt(prompt);

    const foot = el('div', 'def-foot');
    if (def.conflict) {
      const card = el('section', 'card conflict');
      const actions = el('div', 'actions');
      const { conflict } = def;
      actions.append(
        button('secondary', M.def_overwrite, () => saveDef(conflict)),
        button('secondary', M.def_reopen, () => { def = null; enterDefs(); }),
      );
      card.append(el('p', 'lead', M.def_conflict), actions);
      form.append(card);
    }
    if (def.refused && !def.refused.field) foot.append(el('p', 'field-error', def.refused.reason));
    // 重なったときは、上書きするか開き直すかを先に選ぶ
    if (!def.conflict) foot.append(button('primary def-save', def.saving ? M.file_saving : M.save, () => saveDef(def.version)));
    form.append(foot);
    if (def.at && !def.member) {
      const mine = def;
      const remove = iconButton('secondary danger def-delete', 'trash', M.template_delete, async () => {
        if (!window.confirm(`${M.template_delete_confirm.replace('{name}', JSON.parse(mine.base).name)}\n${M.template_delete_note}`)) return;
        let value;
        try { value = await call('def_delete', { definition: mine.id }); } catch (error) { value = { reason: failure(error) }; }
        if (def !== mine) return;
        // 消した後に、書きかけがあると尋ねられないようにする
        if (value.state === 'done') { mine.base = JSON.stringify(mine.draft); leaveDef(); } else { def.refused = { field: '', reason: value.reason || M.def_gone }; render(); }
      });
      remove.disabled = def.saving;
      form.append(remove);
    }
    drawSave();
  }

  const unsaved = () => Boolean(file && file.editing && file.data && Edits.lf(file.draft) !== Edits.lf(file.data.text));

  // 日本語の変換の途中は描き直さない（欄を作り直すと変換が切れる）。変換が終わったら描き直す
  let converting = false;
  let deferred = false;
  document.addEventListener('compositionstart', () => { converting = true; });
  const converted = () => {
    converting = false;
    if (deferred) { deferred = false; render(); }
    for (const key of [...restoring.keys()]) restoreBacks(key);
  };
  document.addEventListener('compositionend', converted);
  // 変換の終わりの知らせが来ないまま欄を離れても、描き直しが止まったままにならないようにする
  document.addEventListener('focusout', () => { if (converting) converted(); });

  function render() {
    followWalk();
    if (converting) { deferred = true; return; }
    const view = $('view');
    // 打っている文字の欄がある間は、描き直したあとも同じ欄の同じ位置にいる（チェックボックスなどは位置を持たない）
    const focused = document.activeElement;
    const typing = focused && (focused.tagName === 'TEXTAREA' || focused.tagName === 'INPUT') && typeof focused.selectionStart === 'number';
    const keep = typing && view.contains(focused)
      ? { name: focused.className.split(' ').pop(), start: focused.selectionStart, end: focused.selectionEnd, top: focused.scrollTop }
      : null;
    noticeScroll();
    // 飛んだ先に留まっている間と、行を長押ししている・メニューを開いている・字を選んでいる間は、一番下へ動かさない
    if (holding) holding.flowed(nearBottom());
    const atBottom = nearBottom() && !parked && !holding;
    const scrollY = window.scrollY;
    const params = route();
    // 会話の画面で、同じ会話の部品が出ていれば、作り直さずに変わった所だけ直す
    const patching = opened() && !inPanel() && shellFits();
    // 直す前に、読んでいる所の件（画面の上の端にかかる件）の位置を控える（上の件が減って高さが変わっても、読んでいる所を動かさない）
    const anchor = patching && !atBottom ? readingAnchor() : null;
    if (!patching) {
      document.body.classList.remove('typing');
      leaveRows();
      view.replaceChildren();
      shell = null;
    }
    // ターミナル・ファイル・変更・ブラウザの入口は、チャンネル・スレッド・エージェントとの会話の上のバーに出す（チャンネルと
    // スレッドでは、チャンネルの作業フォルダと、チャンネルのターミナル・ブラウザのタブを開く）
    const works = opened() && !isView(opened());
    for (const id of ['terminal', 'files', 'changes', 'web']) $(id).hidden = !works || inPanel();
    drawTabs();
    $('back').hidden = !inPanel() && atRoot();
    if (opened() && params.has('w')) { if (web) (web.target ? renderMirror : renderWebList)(view); }
    else if (opened() && params.has('t')) { if (term) (term.id ? renderTerm : renderTermList)(view); }
    else if (opened() && params.has('g')) { if (scm) (scm.diff ? renderDiff : renderScm)(view); }
    else if (opened() && params.has('f')) { if (file) renderFile(view); }
    else if (opened() && params.has('d')) { if (folder) renderFolder(view); }
    else if (inFind()) renderFind(view);
    else if (opened() && params.has('i')) (inWalk() ? renderWalk : inRoomForm() ? renderRoom : inMemo() ? renderMemo : inTools() ? renderTools : inAddFolder() ? renderFolders : inAdd() ? renderAdd : inArchived() ? renderArchived : inAgentInfo() ? renderAgentInfo : renderInfo)(view);
    else if (opened()) renderConversation(view);
    else if (inDefs()) (params.get('v') === 'def' ? renderDef : renderDefs)(view);
    else if (inRoomForm()) renderRoom(view);
    else if (inRoomArchive()) renderArchived(view);
    else if (inMe()) renderMe(view);
    else if (inUsage()) renderUsage(view);
    else if (inSettings()) renderSettings(view);
    else if (inImport()) renderImport(view);
    else if (params.get('v') === 'drafts') renderDrafts(view);
    else if (params.get('v') === 'agents') renderAgents(view);
    else if (params.get('v') === 'search') renderSearch(view);
    else renderHome(view);
    if (loader && !loader.node.isConnected) stopLoading();
    // バーは幅を測るので、中身を入れ終えてから（空のまま測ると、ページが縮んだとみなされてスクロールが先頭へ飛ぶ）
    layoutBar();
    drawAwaiting();
    // 打っていた欄が作り直されたときだけ、同じ欄の同じ位置に戻す（直しただけなら欄はそのまま）
    if (keep && !focused.isConnected) {
      const again = view.querySelector(`.${keep.name}`);
      if (again) {
        again.focus();
        again.setSelectionRange(keep.start, keep.end);
        again.scrollTop = keep.top;
      }
    }
    if (readsDown() && (!inPanel() || inDefs())) {
      // 戻って来たら、前に見ていた所（中身が届くまで待つ）
      if (comeBack !== null && (inDefs() ? defsShown() : opened() ? conversation : list)) {
        window.scrollTo(0, comeBack);
        comeBack = null;
      } else if (inDefs()) window.scrollTo(0, scrollY);
    } else if (inPanel()) window.scrollTo(0, scrollY);
    else if (opened() && atBottom) window.scrollTo(0, document.body.scrollHeight);
    else if (anchor && anchor.node.isConnected) {
      const { top } = anchor.node.getBoundingClientRect();
      // 会話の中での位置の差で見る（ブラウザが自分でスクロールの位置を直した分も入る）
      if (holding) holding.slid(top + window.scrollY - anchor.top - scrollY);
      window.scrollBy(0, top - anchor.top);
    }
    keepPlace();
    if (opened() && params.has('f') && file && file.reveal && file.data) revealLine();
    if (!inPanel()) {
      land();
      settled();
    }
    if (onFilled && filled()) {
      onFilled();
      onFilled = null;
    }
  }

  // ---- 上のバー ----
  // 狭い画面では、ボタンをアイコンだけにし、入りきらない物とログアウトを「…」のメニューに入れて、題を必ず出す（割り当ては bar.js の
  // Bar）。広い画面では、全部を字つきで並べる。どの物も元のボタンが正本で、メニューの行はその絵・名前・様子を写し、押したら元の
  // ボタンを押す
  const BAR_IDS = ['terminal', 'files', 'changes', 'web', 'push'];
  function layoutBar() {
    const bar = document.querySelector('.bar');
    const narrow = Bar.narrow(window.innerWidth);
    bar.classList.toggle('narrow', narrow);
    const style = getComputedStyle(bar);
    const inner = bar.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    // 通知が使えない画面では、ベルは隠れていても、わけを読めるようにメニューには入れる
    const shown = BAR_IDS.filter((id) => !$(id).hidden || (id === 'push' && Bar.pushBlocked(pushState)));
    const { menu } = narrow ? Bar.split(inner, !$('back').hidden, shown, pushState) : { menu: [] };
    for (const id of BAR_IDS) $(id).classList.toggle('over', menu.includes(id));
    for (const id of ['me', 'usage', 'logout']) $(id).classList.toggle('over', narrow);
    $('more').hidden = !narrow;
    // ファイル・変更・ターミナル・ブラウザの画面では、題の頭にその絵を出す（ボタンは出ないので、どの画面にいるかが分かるように）
    const where = inFiles() ? 'files' : inScm() ? 'changes' : inTerm() ? 'terminal' : inWeb() ? 'web' : '';
    const mark = $('bar-where');
    mark.hidden = !narrow || !where;
    if (mark.dataset.id !== where) {
      mark.dataset.id = where;
      mark.replaceChildren(...(where ? [$(where).querySelector('.icon').cloneNode(true)] : []));
    }
    const list = $('bar-menu');
    if (!narrow) return closeBarMenu(false);
    // 開いている間に様子が変わったら、変わった行だけでなく全部を作り直す（数が少ない）
    const rows = Bar.rows(menu);
    const sig = JSON.stringify(rows.map((id) => (id === Bar.LINE ? id : [id, $(id).getAttribute('aria-pressed'), $(id).disabled, $(id).getAttribute('aria-label'), $(id).title])));
    if (list.dataset.sig === sig) return undefined;
    const focused = list.contains(document.activeElement) ? document.activeElement.dataset.id : null;
    list.dataset.sig = sig;
    list.replaceChildren(...rows.map(barMenuRow));
    if (focused) {
      const to = Bar.focusAfter(rows, focused);
      (list.querySelector(`[data-id="${to}"]`) || $('more')).focus();
    }
    return undefined;
  }
  function barMenuRow(id) {
    if (id === Bar.LINE) {
      const line = el('div', 'bar-menu-line');
      line.setAttribute('role', 'separator');
      return line;
    }
    const source = $(id);
    const row = button('bar-menu-row', undefined, () => {
      if (source.disabled) return;
      closeBarMenu(true);
      source.click();
    });
    const pressed = source.getAttribute('aria-pressed');
    row.dataset.id = id;
    row.tabIndex = -1;
    // 押せない行にも、わけを読めるようにキーで止まれる（disabled にすると止まれない）
    row.setAttribute('aria-disabled', String(source.disabled));
    row.setAttribute('role', pressed === null ? 'menuitem' : 'menuitemcheckbox');
    const label = source.getAttribute('aria-label') || source.textContent;
    const name = el('span', 'bar-menu-name', label);
    // 名前と別の説明（通知を許可していないときの案内）は、触る画面ではツールチップが出ないので、行の中に出す
    if (source.title && source.title !== label) name.append(el('span', 'bar-menu-note', source.title));
    row.append(source.querySelector('.icon').cloneNode(true), name);
    // 入っている物は、色だけでなくチェックでも示す
    if (pressed !== null) row.setAttribute('aria-checked', pressed);
    if (pressed === 'true') row.append(icon('check'));
    return row;
  }
  function openBarMenu() {
    $('bar-menu').hidden = false;
    $('bar-cover').hidden = false;
    $('more').setAttribute('aria-expanded', 'true');
    $('bar-menu').querySelector('button').focus();
  }
  function closeBarMenu(back) {
    if ($('bar-menu').hidden) return;
    $('bar-menu').hidden = true;
    $('bar-cover').hidden = true;
    $('more').setAttribute('aria-expanded', 'false');
    if (back) $('more').focus();
  }
  // タブの一番上の画面では、「…」の代わりに自分の顔を出す（どちらを出すかは app.css）
  $('more').append(icon('more'), face('user', '', 'face small'));
  $('more').setAttribute('aria-label', M.more);
  $('more').title = M.more;
  $('more').addEventListener('click', () => ($('bar-menu').hidden ? openBarMenu() : closeBarMenu(true)));
  // 開いている間にフォーカスの行が消えると、フォーカスはここへ戻る（Bar.focusAfter）。ここからも Esc で閉じられるようにする
  $('more').addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || $('bar-menu').hidden) return;
    event.preventDefault();
    closeBarMenu(true);
  });
  $('bar-menu').setAttribute('aria-label', M.more);
  $('bar-menu').addEventListener('keydown', (event) => {
    if (event.key === 'Escape') { event.preventDefault(); return closeBarMenu(true); }
    if (event.key === 'Tab') return closeBarMenu(false);
    const rows = [...$('bar-menu').querySelectorAll('button')];
    const to = Bar.step(event.key, rows.indexOf(document.activeElement), rows.length);
    if (to === null) return undefined;
    event.preventDefault();
    return rows[to].focus();
  });
  // メニューの外は、開いている間だけ見えない覆いが受ける（閉じるための一押しで、下のボタンまで押さない）
  $('bar-cover').addEventListener('click', () => closeBarMenu(true));
  window.addEventListener('resize', layoutBar);

  // 書きかけのファイルを離れてよいか（同じファイルに留まるなら聞かない）
  function leaving(hash) {
    const next = new URLSearchParams(hash.replace(/^#/, ''));
    if (defUnsaved() && !(next.get('v') === 'def' && next.get('id') === def.at)) return window.confirm(M.file_unsaved);
    // 作業フォルダを選ぶ一覧との行き来では、書きかけを保つ
    if (roomUnsaved() && !(next.get('v') === 'channel' || (next.get('i') === 'edit' && next.get('a') === opened()))) return window.confirm(M.file_unsaved);
    const stays = file && next.get('a') === file.key && next.get('f') === file.path;
    if (stays || !unsaved()) return true;
    if (!window.confirm(M.file_unsaved)) return false;
    dropEdit();
    return true;
  }

  // URL が変わったあとに、画面をそれに合わせる
  let shownAgent = opened();
  function routed() {
    checkLink(false);
    wanted = '';
    comeBack = readsDown() ? scrolls.get(location.hash.slice(1)) || 0 : null;
    // 前の画面のメニューを開いたままにしない
    closeBarMenu(true);
    closeSheet();
    // 同じ会話の中で、会話とファイルを行き来するときは、会話を捨てない
    if (opened() !== shownAgent) {
      shownAgent = opened();
      conversation = null;
      missing = false;
      freshLine = null;
      seenUpTo = null;
      asked = null;
      editing = null;
      wholes.clear();
      conversationSeq = null;
      resyncing = false;
      openTools.clear();
      toolDetails.clear();
      sendOpen();
    } else if (covered() !== sentPanel) sendOpen();
    // 変更の一覧を離れたら、見張りをやめてもらう
    if (!inScm()) watchScm(false);
    // ターミナルの画面を離れたら、見るのをやめる（送り続けさせない）
    if (!inTerm() && term && term.id) {
      term.id = null;
      send({ type: 'term_watch', terminal: null });
    }
    if (route().get('v') !== 'def') def = null;
    if (route().get('v') !== 'defs') defs = null;
    if (!inAdd()) adding = null;
    if (!inArchived() && !inRoomArchive()) archived = null;
    if (!inRoomForm()) room = null;
    if (!inAgentInfo()) agentInfo = null;
    // ブラウザの映しの画面を離れたら、映すのをやめる
    if (!inWeb() && web && web.target) {
      web.target = null;
      send({ type: 'mirror_stop' });
    }
    if (inFiles()) load();
    else {
      folder = null;
      file = null;
      send({ type: 'watch', path: null });
      if (inScm()) enterScm();
      else if (inTerm()) enterTerm();
      else if (inWeb()) enterWeb();
      else if (inDefs()) enterDefs();
      else if (inMe()) enterMe();
      else if (inUsage()) enterUsage();
      else if (inSettings()) enterSettings();
      else if (inImport()) enterImport();
      else if (inAdd()) enterAdd();
      else if (inArchived() || inRoomArchive()) enterArchived();
      else if (inRoomForm()) enterRoom();
      else if (inAddFolder()) enterAddFolder();
      else if (inMemo()) enterMemo();
      else if (inTools()) enterTools();
      else if (inFind()) enterFind();
      else if (inWalk()) enterWalk();
      else if (inAgentInfo()) enterAgentInfo();
      else render();
    }
  }

  // ブラウザの戻る・進む（と、手で URL を変えたとき）。書きかけを聞いて「やめる」なら、同じ数だけ逆に動いて履歴を保つ
  let undoing = false;
  window.addEventListener('popstate', (event) => {
    if (undoing) { undoing = false; return; }
    const to = event.state && Number.isInteger(event.state.i) ? event.state.i : null;
    // 画像を開いた・閉じただけなら、後ろの画面には触らない（書きかけと読んでいる所を保つ）
    const wasViewer = onViewer;
    onViewer = Boolean(event.state && event.state.viewer);
    if (viewer) viewer.remove();
    if (to !== null && (wasViewer || onViewer) && Math.abs(to - place) === 1) {
      place = to;
      if (covered() !== sentPanel) sendOpen();
      return;
    }
    sliding = onFilled = null;
    if (!leaving(location.hash)) {
      undoing = true;
      if (to === null) history.back();
      else history.go(place - to);
      return;
    }
    if (to === null) {
      place += 1;
      history.replaceState({ i: place, trail: [] }, '');
    } else {
      place = to;
    }
    routed();
  });
  document.addEventListener('visibilitychange', () => {
    sendVisible();
    settled();
    if (document.visibilityState === 'visible') checkLink(true);
    if (document.visibilityState === 'visible' && !socket) { retries = 0; connect(); }
    // 変更の一覧は、戻ったらすぐ読み直す（裏の間は待ち受けが見張りを外し、戻ったら付け直す）
    if (document.visibilityState === 'visible' && inScm()) refreshScm();
    // ターミナルは、裏に回ったら送るのを止めてもらい、戻ったら見るのを頼み直す（中身を全部送り直す）
    if (document.visibilityState !== 'visible') { if (inTerm()) send({ type: 'term_watch', terminal: null }); }
    else if (inTerm() && socket) enterTerm();
    // ブラウザの映しは、裏に回ったら止め、戻ったら映し直す
    if (document.visibilityState !== 'visible') { if (inWeb()) send({ type: 'mirror_stop' }); }
    else if (inWeb() && socket) enterWeb();
  });
  // ---- プッシュ通知（画面を閉じている間の通知。tanacode の PushToggle と同じ） ----
  // iPhone では、ホーム画面に置いた PWA でだけ使える（Safari のタブには PushManager が無い）。許可を聞くのは、ベルを押したときだけ。
  // 状態: unsupported（ボタンを出さない。狭い画面では「…」のメニューにわけを出す）・off・on（紫）・denied（押せない。設定の案内をツールチップに出す）・busy（押せない）
  const SW_PATH = '/app/sw.js';
  const SW_SCOPE = '/app/';
  const OPEN_AGENT = 'tanacode-ex:open-agent';
  const pushSupported = 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
  let pushState = pushSupported ? 'busy' : 'unsupported';
  // 画面を開いたあと、購読を一度だけ Mac に送り直したか（つながってから行う）
  let pushSynced = false;

  function renderPush() {
    const node = $('push');
    node.hidden = pushState === 'unsupported';
    const label = { on: M.push_on, denied: M.push_denied, unsupported: M.push_unsupported }[pushState] || M.push_off;
    node.setAttribute('aria-label', label);
    // 使えないときは押せないので、案内をツールチップに出す（tanacode と同じ）。狭い画面では、メニューの行がこの文を写して出す
    node.title = { denied: M.push_denied_tip, unsupported: M.push_unsupported_tip }[pushState] || label;
    node.setAttribute('aria-pressed', String(pushState === 'on'));
    node.classList.toggle('on', pushState === 'on');
    node.disabled = pushState === 'busy' || Bar.pushBlocked(pushState);
    layoutBar();
  }
  function setPush(state) {
    pushState = state;
    renderPush();
  }
  // Service Worker の登録（無ければ null。ready は、登録が無いといつまでも返らないので使わない）
  async function workerRegistration() {
    return (await navigator.serviceWorker.getRegistration(SW_SCOPE)) || null;
  }
  // 送り主の公開鍵（base64url）を、バイト列にする（文字のまま渡すと受けないブラウザがある）
  function keyBytes(key) {
    const text = atob(key.replace(/-/g, '+').replace(/_/g, '/'));
    return Uint8Array.from(text, (c) => c.charCodeAt(0));
  }
  function sameKey(buffer, bytes) {
    if (!buffer || buffer.byteLength !== bytes.length) return false;
    const view = new Uint8Array(buffer);
    return view.every((byte, i) => byte === bytes[i]);
  }
  // 今の送り主の鍵で作った購読。今ある購読の鍵が違えば（Mac が鍵を作り直したなど）、外して作り直す
  async function subscriptionFor(registration, key, existing) {
    const bytes = keyBytes(key);
    if (existing && sameKey(existing.options && existing.options.applicationServerKey, bytes)) return existing;
    if (existing) await existing.unsubscribe();
    return registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: bytes });
  }
  // 開いたときに、購読を Mac に送り直す（Mac が外した・送り主の鍵が新しくなったときに、「オン」のまま届かなくならないように）
  async function syncPush() {
    if (!pushSupported || pushSynced) return;
    pushSynced = true;
    try {
      const registration = await workerRegistration();
      const subscription = registration ? await registration.pushManager.getSubscription() : null;
      if (Notification.permission === 'denied') return setPush('denied');
      if (!subscription) return setPush('off');
      // 鍵が取れない（Mac のキーチェーンが使えない）ときは「切」のまま出す（tanacode と同じ）
      const key = await call('push_key');
      if (!key) return setPush('off');
      const current = await subscriptionFor(registration, key, subscription);
      setPush((await call('push_subscribe', { subscription: current.toJSON() })) ? 'on' : 'off');
    } catch {
      // つながらなかったときは、次につないだときにもう一度送り直す
      pushSynced = false;
      setPush('off');
    }
  }
  async function turnPushOn() {
    setPush('busy');
    try {
      if ((await Notification.requestPermission()) !== 'granted') return setPush('denied');
      const key = await call('push_key');
      const registration = await workerRegistration();
      if (!key || !registration) return setPush('off');
      const subscription = await subscriptionFor(registration, key, await registration.pushManager.getSubscription());
      setPush((await call('push_subscribe', { subscription: subscription.toJSON() })) ? 'on' : 'off');
    } catch {
      setPush('off');
    }
  }
  // この端末のプッシュ通知の購読を解除する
  async function dropSubscription() {
    if (!pushSupported) return;
    const registration = await workerRegistration();
    const subscription = registration ? await registration.pushManager.getSubscription() : null;
    if (subscription) await subscription.unsubscribe();
  }
  async function turnPushOff() {
    setPush('busy');
    try {
      await call('push_unsubscribe');
      await dropSubscription();
    } catch {
      /* Mac に届かなければ、この端末の購読は外さずに「切」と出す（tanacode と同じ）。次に開いたとき、残った購読を送り直して「入」に戻る */
    } finally {
      setPush('off');
    }
  }
  $('push').append(icon('bell'));
  $('push').addEventListener('click', () => {
    if (pushState === 'on') turnPushOff();
    else if (pushState === 'off') turnPushOn();
  });
  if (pushSupported) {
    navigator.serviceWorker.register(SW_PATH, { scope: SW_SCOPE }).catch(() => {});
    // 画面を開いている間に通知を押したら、Service Worker が知らせる。その会話を開く
    navigator.serviceWorker.addEventListener('message', (event) => {
      const data = event.data || {};
      if (data.type !== OPEN_AGENT || typeof data.agent !== 'string') return;
      if (Place.leads({ key: opened(), panel: covered() }, data.agent)) go({ a: data.agent });
    });
  }

  $('awaiting').append(icon('warning'), el('span', '', M.waiting), icon('chevron'));
  $('awaiting').addEventListener('click', () => back({ a: opened() }));
  $('back').append(icon('back'));
  $('back').setAttribute('aria-label', M.back);
  const back = (params, trail = null) => go(params, trail, false, 'back');
  $('back').addEventListener('click', () => {
    const params = route();
    const key = params.get('a');
    if (params.has('w')) back(params.get('w') ? { a: key, w: '' } : { a: key });
    else if (params.has('t')) back(params.get('t') ? { a: key, t: '' } : { a: key });
    else if (params.has('g')) back(params.has('p') ? { a: key, g: '', ...withRoot(params.get('r')) } : { a: key });
    else if (params.has('f')) back({ a: key, d: parentOf(params.get('f')) });
    else if (params.has('d')) back(isWorkFolder(key, params.get('d')) ? { a: key } : { a: key, d: parentOf(params.get('d')) });
    else if (params.has('find')) back({ a: key, d: params.get('r') || '' });
    else if (params.has('i')) back(params.has('at') ? { a: key, i: params.get('i') === 'folders' ? '' : 'edit' } : params.get('i') ? { a: key, i: '' } : { a: key });
    else if (params.get('v') === 'def') leaveDef();
    else if (params.has('at')) go({ v: 'channel' }, trailNow(), false, 'back');
    else if (inRoomForm() || inRoomArchive()) back({}, []);
    else if (inDefs()) back({ v: 'agents' });
    else if (inImport()) back({ v: 'agents' }, []);
    else if (inSettings()) back(params.has('s') ? { v: 'settings' } : { v: 'me' });
    else if (route().get('v') === 'drafts' || inMe() || inUsage()) back({}, []);
    else goBack(key);
  });
  // 会話・場所から、開いて来た所へ戻る。来た道が分からなければ（通知から開いたなど）、スレッドはそのチャンネル、ほかはホームへ
  function goBack(key) {
    const trail = trailNow();
    if (trail.length) return back(Object.fromEntries(new URLSearchParams(trail[trail.length - 1])), trail.slice(0, -1));
    return back(key && key.startsWith('thread:') ? { a: `channel:${key.split(':')[1]}` } : {}, []);
  }
  for (const [id, to] of TABS) {
    const node = $(`tab-${id}`);
    const mark = el('span', 'tab-mark');
    mark.hidden = true;
    node.append(icon({ channels: 'hash', agents: 'chat', inbox: 'at', search: 'search' }[id]), el('span', 'tab-name', TAB_NAMES[id]), mark);
    // 今のタブをもう一度押したら、一番上へ
    node.addEventListener('click', () => {
      if (!atRoot() || tabOf(route()) !== id) return go(to, [], false, '');
      window.scrollTo(0, 0);
      if (id === 'search') searchBox.focus();
      return undefined;
    });
  }
  $('files').append(icon('folder'), el('span', '', M.files));
  $('files').addEventListener('click', () => go({ a: opened(), d: '' }));
  $('changes').append(icon('branch'), el('span', '', M.changes));
  $('changes').addEventListener('click', () => go({ a: opened(), g: '' }));
  $('terminal').append(icon('terminal'), el('span', '', M.terminal));
  $('terminal').addEventListener('click', () => go({ a: opened(), t: '' }));
  $('web').append(icon('globe'), el('span', '', M.browser));
  $('web').addEventListener('click', () => go({ a: opened(), w: '' }));
  $('me').append(icon('user'), el('span', '', M.me_title));
  $('me').addEventListener('click', () => go({ v: 'me' }));
  $('usage').append(icon('clock'), el('span', '', M.usage_title));
  $('usage').addEventListener('click', () => go({ v: 'usage' }));
  $('logout').append(icon('logout'), el('span', '', M.logout));
  const LOGOUT_MS = 10000;
  $('logout').addEventListener('click', async () => {
    keepDrafts();
    if ((unsaved() || Kept.any(localStorage)) && !window.confirm(M.logout_confirm)) return;
    forgetTexts();
    // 端末の購読は、Mac に届かなくても解除する（Mac に残った購読へ送っても、この端末には出ない）
    const dropped = dropSubscription().catch(() => {});
    const told = await Promise.race([
      post('/api/logout', {}).then(() => true, () => false),
      new Promise((resolve) => { setTimeout(resolve, LOGOUT_MS, false); }),
    ]);
    await Promise.race([dropped, new Promise((resolve) => { setTimeout(resolve, LOGOUT_MS); })]);
    if (!told) window.alert(M.logout_offline);
    signedOut('');
  });
  // 絵と名前がそろってから、バーに割り当てる
  renderPush();
  if (inFiles()) load();
  else if (inScm()) enterScm();
  else if (inTerm()) enterTerm();
  else if (inWeb()) enterWeb();
  else if (inDefs()) enterDefs();
  else if (inMe()) enterMe();
  else if (inUsage()) enterUsage();
  else if (inSettings()) enterSettings();
  else if (inImport()) enterImport();
  else render();
  // 前のページが取り消しの途中で消えていれば、つながったら続ける
  readBacks();
  connect();
  // 画像を開いたまま読み込み直した。画像のために増やした履歴を戻す
  if (onViewer) history.back();
})();
