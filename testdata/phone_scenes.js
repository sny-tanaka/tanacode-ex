// スマホの画面を実際に操作する場面（テスト専用。土台は phone_page.js、確かめるのは remote_server.rs）。
// APP・LOGIN は本物のスクリプト、APP_HTML・LOGIN_HTML は待ち受けが配るページ。
const Scenes = (() => {
  const LIST = {
    me: { name: 'tana', status: '' }, unread: { awaits: 0, mentions: 0, threads: { new: false, mentions: 0 }, later: 0 }, archived: 0,
    channels: [{ id: 'c1', key: 'channel:c1', name: 'app', archived: 0, agents: [{ key: 'a1', name: 'a1', title: '' }, { key: 'a2', name: 'a2', title: '' }] }],
  };
  const PERMISSION = { id: 'p', title: '確認', agent: 'x', description: null, body: 'git push', session: null, cut: false, too_long: false };
  let seq = 0;
  const talk = (key, more = {}) => Page.tell({ type: 'conversation', agent: key, seq: (seq += 1), data: { key, name: key, title: '', omitted: 0, items: [], permission: null, question: null, ...more } });
  async function start(hash, more) {
    Page.open(APP_HTML, hash, more);
    (0, eval)(APP);
    await Page.accept();
    await Page.tell({ type: 'list', data: LIST });
  }
  // 画面の中の移動（下のタブと一覧の行を押す代わり）
  async function move(hash) {
    window.history.pushState({ i: 0, trail: [] }, '', hash || '/app/');
    window.dispatchEvent(new Event('popstate', { state: { i: 0 } }));
    await Page.advance(10);
  }
  const card = () => Page.find('.card.ask');
  const allow = () => card().querySelector('.primary');
  const allowed = () => Page.calls('ask_permission').map((call) => call.agent);
  // 続けて押した 2 回目とみなされないよう、場所を変えて押す
  let spot = 0;
  const press = (node) => Page.tap(node, (spot += 100), 100);
  const titleNow = (first) => {
    const node = Page.find('#bar-title');
    const image = node.querySelector('img');
    return [node.textContent, image && image.alt, image === first];
  };
  const button = (text) => Page.all('button').find((node) => node.textContent === text);

  return {
    // バックグラウンドのコマンドを待つエージェントの顔とラベル。作業中と返事待ちがあれば、そちらを出す
    async background_agents() {
      const agent = (name, more) => ({ key: name, name, title: '', ...more });
      const listOf = (agents) => ({ ...LIST, channels: [{ ...LIST.channels[0], agents }] });
      const busy = agent('b', { busy: true, background: true });
      const waiting = agent('w', { waiting: true, busy: true, background: true });
      const faces = () => Page.all('.lively').map((node) => `${node.className.replace('lively', '').trim()}:${node.querySelector('.face').dataset.face}`);
      const text = (selector) => { const node = Page.find(selector); return node ? node.textContent : null; };
      await start('');
      await Page.tell({ type: 'list', data: listOf([agent('x', { background: true }), busy, agent('y', { background: true, unread: true }), waiting]) });
      const seen = { faces: faces(), more: text('.lively-more'), said: Page.find('.channel-faces').querySelector('.sr-only').textContent };
      await move('#v=agents');
      seen.badges = Page.all('.badge').map((node) => node.textContent);
      await move('');
      await Page.tell({ type: 'list', data: listOf([agent('x'), busy, agent('y'), waiting]) });
      seen.ended = [faces(), text('.lively-more')];
      return seen;
    },
    // 確認のカードが、画面に出直すたびに、出た直後の押しを受けない
    async fresh_cards() {
      const seen = {};
      await start('#a=a1');
      await talk('a1', { permission: PERMISSION });
      await press(allow());
      seen.first = allowed();
      await Page.advance(900);
      // 一覧へ行って戻る
      await move('#v=agents');
      await move('#a=a1');
      await talk('a1', { permission: PERMISSION });
      await press(allow());
      seen.returned = allowed();
      // 同じ中身の確認が、別の会話にもある
      await Page.advance(900);
      await move('#a=a2');
      await talk('a2', { permission: PERMISSION });
      await press(allow());
      seen.other = allowed();
      // 画面を開いたまま、消えて同じ中身でまた出た。拒否の理由の書きかけも残らない
      await Page.advance(900);
      await Page.type(card().querySelector('.other'), '理由');
      await talk('a2');
      await talk('a2', { permission: PERMISSION });
      await press(allow());
      seen.again = allowed();
      seen.note = card().querySelector('.other').value;
      await Page.advance(900);
      await press(allow());
      seen.read = allowed();
      return seen;
    },
    // ターミナルの画面を開いている間に、その会話の通知を押す
    async notice_from_panel() {
      await start('#a=a1&t=');
      const at = [window.location.hash];
      navigator.serviceWorker.dispatchEvent(new Event('message', { data: { type: 'tanacode-ex:open-agent', agent: 'a1' } }));
      await Page.advance(10);
      return [...at, window.location.hash];
    },
    // 切って届いた確認は、全文が出るまで許可できない
    async long_permission() {
      const seen = {};
      const cut = { ...PERMISSION, id: 'long', body: '頭…', cut: true, session: '今後は聞かない' };
      const blocked = () => card().querySelectorAll('button').filter((node) => node.disabled).map((node) => node.textContent);
      await start('#a=a1');
      await talk('a1', { permission: cut });
      await Page.advance(900);
      await press(allow());
      seen.loading = [blocked(), allowed()];
      // もらえなかったら理由と再読み込みを出す
      const [first] = Page.calls('ask_text');
      await Page.tell({ type: 'reply', id: first.id, ok: false, error: 'failed' });
      seen.missed = [blocked(), Boolean(card().querySelector('.ask-again'))];
      await press(card().querySelector('.ask-again'));
      const asks = Page.calls('ask_text');
      seen.asked = asks.map((call) => [call.agent, call.card]);
      await Page.reply(asks[1], { state: 'text', description: '説明の全文', body: '頭から終わりまで' });
      seen.whole = [blocked(), card().querySelector('.ask-body').textContent, card().querySelector('.lead').textContent];
      await press(allow());
      seen.sent = Page.calls('ask_permission').map((call) => [call.reply, call.whole]);
      // 長すぎる確認は、全文を頼まず、拒否だけできる
      await talk('a1');
      await talk('a1', { permission: { ...cut, id: 'huge', too_long: true } });
      seen.huge = [blocked(), Page.calls('ask_text').length];
      return seen;
    },
    // チャンネルの投稿のカードも同じ
    async long_permission_in_channel() {
      await start('#a=channel%3Ac1');
      const post = { kind: 'post', row: 'p1', from: { key: 'a1', name: 'a1' }, time: 1, text: '', card: { ...PERMISSION, state: 'permission', cut: true, body: '頭…' } };
      await talk('channel:c1', { kind: 'channel', items: [post] });
      await Page.advance(900);
      await press(allow());
      const before = Page.calls('post_permission').length;
      const [ask] = Page.calls('post_card_text');
      await Page.reply(ask, { state: 'text', description: null, body: '頭から終わりまで' });
      await press(allow());
      return [before, [ask.post, ask.card], card().querySelector('.ask-body').textContent, Page.calls('post_permission').map((call) => [call.reply, call.whole])];
    },
    // 質問の選択肢と、切断中に押した回答
    async question() {
      const seen = {};
      const option = (label) => ({ label, description: '' });
      const question = { id: 'q', agent: 'x', questions: [{ header: '', question: '1 つ', multi: false, options: [option('甲'), option('乙')] }, { header: '', question: '複数', multi: true, options: [option('丙')] }] };
      const chosen = () => Page.all('.choice').filter((node) => node.getAttribute('aria-pressed') === 'true' && node.querySelector('.icon')).map((node) => node.textContent);
      await start('#a=a1');
      await talk('a1', { question });
      await Page.advance(900);
      seen.multi = Page.all('.choice').map((node) => Boolean(node.querySelector('.multi')));
      await press(Page.all('.choice')[1]);
      await press(Page.all('.choice')[2]);
      seen.chosen = chosen();
      Page.socket().onclose();
      await Page.advance(10);
      await press(allow());
      seen.offline = [chosen(), Boolean(card().querySelector('.field-error'))];
      await Page.accept();
      await talk('a1', { question });
      seen.joined = [chosen(), Boolean(card().querySelector('.field-error'))];
      await press(allow());
      await Page.reply(Page.calls('ask_question')[0], { state: 'done' });
      seen.answered = chosen();
      return seen;
    },
    // Mac が応答しない: 送った依頼は 15 秒で手放せるようになり、接続は 50 秒で切ってつなぎ直す
    async silence() {
      const seen = {};
      await start('#a=a1');
      await talk('a1');
      await Page.type(Page.find('.request'), '直して');
      await press(Page.find('.composer').querySelectorAll('button').find((node) => node.className.includes('send')));
      seen.sent = Page.calls('send').length;
      const release = () => Boolean(button(M.send_let_go));
      seen.release = [release()];
      await Page.advance(16000);
      seen.release.push(release());
      // Mac が生きていれば（beat が届けば）切らない
      for (let i = 0; i < 6; i += 1) { await Page.tell({ type: 'beat' }); await Page.advance(20000); }
      seen.alive = Page.sockets.length;
      await Page.advance(60000);
      seen.reconnected = Page.sockets.length > 1 && Page.sockets[0].readyState === 3;
      return seen;
    },
    // 中身を待っている間の表示。1 秒より短い待ちでは出さず、届くか失敗したら消え、切れている間は出さない
    async loading() {
      const seen = {};
      const text = () => Page.all('.loading').map((node) => node.textContent).join();
      const count = () => Page.all('.loading').length;
      const view = (words) => Page.find('#view').textContent.includes(words);
      await start('#v=agents');
      await move('#a=view%3Athreads');
      await Page.advance(900);
      seen.early = text();
      await Page.advance(100);
      seen.shown = [text(), Page.all('.loading-bar').length, Page.find('.loading').getAttribute('role')];
      // 待つ間に一覧が変わって描き直しても、数え直さない
      await Page.tell({ type: 'list', data: LIST });
      seen.redrawn = text();
      await talk('view:threads', { kind: 'view' });
      seen.arrived = [count(), view(M.threads_empty)];
      // すぐ届けば出さない
      await move('#a=channel%3Ac1');
      await talk('channel:c1', { kind: 'channel' });
      await Page.advance(2000);
      seen.quick = count();
      // 会話も、届くまでは無い会話とみなさない
      await move('#a=a1');
      await Page.advance(1000);
      seen.agent = [text(), view(M.not_found)];
      await Page.tell({ type: 'conversation', agent: 'a1', seq: 900, data: null });
      seen.gone = [count(), view(M.not_found)];
      // 切れている間は、上の帯が様子を伝える
      await move('#a=a2');
      await Page.advance(1000);
      Page.socket().onclose();
      await Page.advance(3000);
      seen.offline = [text(), Boolean(Page.find('#connection').textContent)];
      await Page.accept();
      await Page.tell({ type: 'list', data: LIST });
      seen.rejoined = [text()];
      await Page.advance(1000);
      seen.rejoined.push(text());
      // ファイルの画面。失敗したら理由だけを出す
      await move('#a=a2&d=');
      await Page.advance(1000);
      seen.files = text();
      const lists = Page.calls('list_dir');
      await Page.tell({ type: 'reply', id: lists[lists.length - 1].id, ok: false, error: 'failed' });
      seen.failed = [count(), view(M.error_failed)];
      // ターミナルは、中身だけが後から届く
      await move('#a=a2&t=t1');
      await Page.advance(1000);
      seen.terminal = [text()];
      await Page.tell({ type: 'term_screen', terminal: 't1', drop: 0, keep: 0, lines: ['$'], exit_code: null, cols: 80 });
      seen.terminal.push(count());
      return seen;
    },
    // 開いたままに見えて応答の無い接続は、画面を開いたときと前に出たときに数秒で見つけ、つなぎ直して中身を受け取る
    async dead_link() {
      const seen = {};
      const checks = () => Page.socket().sent.filter((message) => message.type === 'check').length;
      const show = async (state) => { document.visibilityState = state; document.dispatchEvent(new Event('visibilitychange')); await Page.advance(0); };
      const alive = () => Page.tell({ type: 'alive' });
      await start('#v=agents');
      seen.checks = checks();
      await alive();
      // 答える Mac なら切らない
      await move('#a=a1');
      await alive();
      await Page.advance(10000);
      seen.answered = Page.sockets.length;
      // 画面を開いたのに、何も届かない
      await move('#a=view%3Athreads');
      await Page.advance(3900);
      seen.before = Page.sockets.length;
      await Page.accept();
      seen.after = Page.sockets.length === 2 && Page.sockets[0].readyState === 3;
      seen.reopened = Page.socket().sent.filter((message) => message.type === 'open').map((message) => message.agent);
      await alive();
      await Page.tell({ type: 'list', data: LIST });
      await talk('view:threads', { kind: 'view' });
      seen.shown = Page.find('#view').textContent.includes(M.threads_empty);
      // 裏に回っている間に切れていた
      await show('hidden');
      await Page.advance(120000);
      await show('visible');
      await Page.advance(3900);
      seen.resumed = [Page.sockets.length - 1];
      await Page.advance(3000);
      seen.resumed.push(Page.sockets.length === 3);
      // 確認に答えない以前のバージョンの Mac は、画面を開いても切らない
      await Page.accept();
      await Page.tell({ type: 'list', data: LIST });
      const before = Page.sockets.length;
      seen.old_mac = [checks()];
      await move('#a=a2');
      await Page.advance(20000);
      seen.old_mac.push(Page.sockets.length - before + 1);
      return seen;
    },
    // 保存していない編集は、セッションが切れても端末に残り、開き直すと戻る
    async unsaved_edit() {
      const seen = {};
      const localStorage = Page.storage();
      const file = (text, version) => ({ kind: 'text', text, version, eol: 'lf', name: 'a.txt' });
      await start('#a=a1&f=a.txt', { localStorage });
      await Page.reply(Page.calls('read_file')[0], file('元', 'v1'));
      await press(button(M.file_edit));
      await Page.type(Page.find('.file-editor'), '元と追記');
      await Page.advance(500);
      seen.kept = JSON.parse(localStorage.getItem('tanacode-ex-edits')).map(([, edit]) => edit);
      // 入力した直後にセッションが切れた
      await Page.type(Page.find('.file-editor'), '元と追記 2');
      globalThis.fetch = async () => ({ ok: false, status: 401, json: async () => ({ error: 'unauthorized' }) });
      Page.socket().onclose();
      await Page.advance(3000);
      seen.signed_out = [Page.left, Page.asked.length, JSON.parse(localStorage.getItem('tanacode-ex-edits'))[0][1].text];
      // 破棄すると、端末からも消える
      await move('#a=a1&d=');
      seen.discarded = [Page.asked.length, localStorage.getItem('tanacode-ex-edits')];
      return seen;
    },
    // 保存の返事を待つ間に入力を続けた
    async typed_while_saving() {
      const seen = {};
      const localStorage = Page.storage();
      const kept = () => (JSON.parse(localStorage.getItem('tanacode-ex-edits')) || []).map(([, edit]) => edit);
      await start('#a=a1&f=a.txt', { localStorage });
      await Page.reply(Page.calls('read_file')[0], { kind: 'text', text: '元', version: 'v1', eol: 'lf', name: 'a.txt' });
      await press(button(M.file_edit));
      await Page.type(Page.find('.file-editor'), '一');
      await press(button(M.file_save));
      await Page.type(Page.find('.file-editor'), '一二');
      await Page.reply(Page.calls('write_file')[0], { version: 'v2' });
      await Page.advance(500);
      seen.typed = [Page.find('.file-editor') && Page.find('.file-editor').value, kept()];
      if (!Page.find('.file-editor')) return seen;
      // 続きも、新しいバージョンをもとに保存できる
      await press(button(M.file_save));
      seen.next = Page.calls('write_file').slice(1).map((call) => [call.text, call.base]);
      await Page.reply(Page.calls('write_file')[1], { version: 'v3' });
      seen.saved = [Boolean(Page.find('.file-editor')), kept()];
      return seen;
    },
    // ログアウトは、端末に残した書きかけがあるときだけ確認する
    async logout() {
      const seen = {};
      const localStorage = Page.storage();
      const kept = () => localStorage.getItem('tanacode-ex-drafts') !== null;
      let subscribed = 1;
      const subscription = { unsubscribe: async () => { subscribed -= 1; } };
      localStorage.setItem('tanacode-ex-drafts', '[["a1","書きかけ"]]');
      await start('#a=a1', { localStorage });
      navigator.serviceWorker.getRegistration = async () => ({ pushManager: { getSubscription: async () => (subscribed ? subscription : null) } });
      const now = () => [Page.asked.length, kept(), [...Page.left], subscribed];
      Page.agree = false;
      await press(Page.find('#logout'));
      seen.refused = now();
      Page.agree = true;
      await press(Page.find('#logout'));
      await Page.advance(10);
      seen.agreed = now();
      // 書きかけが無ければ聞かない。Mac に届かなくても端末の購読は解除し、届かなかったことを知らせる
      Page.asked.length = 0;
      subscribed = 1;
      globalThis.fetch = () => new Promise(() => {});
      await press(Page.find('#logout'));
      await Page.advance(11000);
      seen.offline = now();
      seen.offline[1] = Page.asked[0] === M.logout_offline;
      return seen;
    },
    // 上のバーの題: [文字, ロゴの読み上げの名前, ページに最初からある画像か]
    async title_logo() {
      const seen = {};
      Page.open(APP_HTML, '');
      const first = Page.find('#title-logo');
      const title = () => titleNow(first);
      seen.first = title();
      (0, eval)(APP);
      await Page.accept();
      await Page.tell({ type: 'list', data: LIST });
      seen.home = title();
      await move('#v=agents');
      seen.agents = title();
      await move('');
      seen.back = title();
      // ロゴの前と同じ画面へ移っても、ロゴを残さない
      await move('#v=agents');
      seen.agents_again = title();
      await move('');
      await move('#a=channel%3Ac1');
      seen.channel = title();
      await move('');
      seen.again = title();
      first.dispatchEvent(new Event('error'));
      seen.failed = title();
      await move('#v=agents');
      seen.away = title();
      await move('');
      seen.failed_again = title();
      return seen;
    },
    async title_logo_failed_away() {
      Page.open(APP_HTML, '#v=agents');
      const first = Page.find('#title-logo');
      (0, eval)(APP);
      await Page.accept();
      await Page.tell({ type: 'list', data: LIST });
      first.dispatchEvent(new Event('error'));
      const away = titleNow(first);
      await move('');
      return [away, titleNow(first)];
    },
    async title_logo_failed_early() {
      Page.open(APP_HTML, '');
      const first = Page.find('#title-logo');
      Object.assign(first, { complete: true, naturalWidth: 0 });
      (0, eval)(APP);
      await Page.advance(10);
      const early = titleNow(first);
      // 失敗の知らせは、スクリプトが動いた後に届くことがある
      first.dispatchEvent(new Event('error'));
      return [early, titleNow(first)];
    },
    // 残高の画面。「…」のメニューから開き、開くたびとつなぎ直したときに読み直す
    async usage() {
      const seen = {};
      const FIVE = { name: '5 時間枠', short: '5h', level: 'normal', reset: 'あと 1 時間 でリセット', time: '13:00' };
      const account = (percent, ...more) => ({ accounts: [{ name: 'Claude Code', limits: [{ ...FIVE, percent }, ...more], hue: { stops: ['#111111', '#222222', '#333333'], text: '#444444' }, note: '12:00 時点' }] });
      const texts = (selector) => Page.all(selector).map((node) => node.textContent);
      const used = () => texts('.usage-percent');
      const last = () => Page.calls('me_usage').pop();
      await start('');
      const menu = () => Page.find('#bar-menu').querySelectorAll('button');
      seen.menu = menu().map((node) => node.dataset.id);
      window.innerWidth = 1200;
      window.dispatchEvent(new Event('resize'));
      seen.wide = ['me', 'usage', 'logout'].map((id) => Page.find(`#${id}`).classList.contains('over'));
      window.innerWidth = 393;
      window.dispatchEvent(new Event('resize'));
      await press(menu().find((node) => node.dataset.id === 'usage'));
      await Page.advance(10);
      seen.opened = [location.hash, Page.find('#bar-title').textContent];
      await Page.reply(last(), account(
        62,
        { name: '週間の枠', short: '週', level: 'near', percent: 80, reset: '12/29 9:00 にリセット', time: '12/29 9:00' },
        { name: '30 日の枠', short: '30日', level: 'full', percent: 100, reset: '', time: '' },
      ));
      seen.lead = texts('.usage-lead');
      // 余裕があるときはグラデーション、それ以外は単色の弧
      const shareOf = (node) => {
        const fill = node.querySelector('.usage-fill');
        const arc = node.querySelector('.usage-arc');
        return [fill && fill.style.getPropertyValue('--used'), arc && arc.getAttribute('stroke-dasharray')];
      };
      seen.hue = ['from', 'mid', 'to', 'text'].map((key) => Page.find('.usage-rings').style.getPropertyValue(`--ring-${key}`));
      seen.shown = [...texts('.usage-name'), ...texts('.usage-note')];
      seen.cells = Page.all('.usage-cell').map((node) => [
        node.className, node.querySelector('.usage-percent').textContent, shareOf(node),
        node.querySelector('.usage-short').textContent, node.querySelectorAll('.icon').length, node.querySelector('.usage-time').textContent, node.getAttribute('aria-label'),
      ]);
      // 開き直して失敗したら、理由だけを出す
      await move('');
      await move('#v=usage');
      await Page.tell({ type: 'reply', id: last().id, ok: false, error: 'timeout' });
      seen.failed = [texts('.lead').join(), Page.all('.usage-card').length];
      await move('');
      await move('#v=usage');
      await Page.reply(last(), account(70));
      seen.refreshed = used();
      Page.socket().readyState = 3;
      Page.socket().onclose({});
      await Page.accept();
      await Page.reply(last(), account(71));
      seen.rejoined = used();
      await move('');
      await move('#v=usage');
      await Page.reply(last(), { accounts: [] });
      seen.empty = [texts('.empty').join(), Page.all('.usage-card').length];
      await press(Page.find('#back'));
      await Page.advance(10);
      seen.back = location.hash;
      return seen;
    },
    // 人が触っていない間に画面がひとりでに送る頼みには、印が付く
    async idle_calls() {
      await start('#a=a1&g=');
      const last = () => Page.calls('git_state').pop().idle;
      const seen = [last()];
      await Page.reply(Page.calls('git_state')[0], { repo: false });
      for (let i = 0; i < 3; i += 1) { await Page.tell({ type: 'beat' }); await Page.advance(25000); }
      await Page.tell({ type: 'scm_changed' });
      seen.push(last());
      await Page.reply(Page.calls('git_state').pop(), { repo: false });
      await press(Page.find('#view'));
      await Page.tell({ type: 'scm_changed' });
      seen.push(last());
      return seen;
    },
    // ファイルの画面のボタン
    async file_tools() {
      const labels = (nodes) => nodes.map((node) => node.textContent);
      await start('#a=a1&f=a.txt');
      await Page.reply(Page.calls('read_file')[0], { kind: 'text', text: '元', version: 'v1', eol: 'lf', name: 'a.txt', paths: { abs: '/w/a.txt', rel: 'a.txt' } });
      const tools = () => labels(Page.find('.file-tools').querySelectorAll('button'));
      const seen = { reading: tools() };
      await press(Page.find('.file-tools').querySelector('.row-action'));
      seen.more = labels(Page.all('.bar-menu-row').filter((node) => node.closest('.sheet-dialog')));
      Page.find('.sheet-dialog').close();
      await press(button(M.file_edit));
      seen.editing = tools();
      Page.agree = true;
      await move('#a=a1&f=a.zip');
      await Page.reply(Page.calls('read_file').pop(), { kind: 'binary', name: 'a.zip' });
      const outside = tools();
      await press(Page.find('.file-tools').querySelector('.row-action'));
      seen.binary = [outside, labels(Page.all('.bar-menu-row').filter((node) => node.closest('.sheet-dialog')))];
      return seen;
    },
    // Mac で端末の登録が解除された: 端末に残した書きかけを、確認せずに全部消す
    async unregistered() {
      const localStorage = Page.storage();
      await start('#a=a1&f=a.txt', { localStorage });
      await Page.reply(Page.calls('read_file')[0], { kind: 'text', text: '元', version: 'v1', eol: 'lf', name: 'a.txt' });
      await press(button(M.file_edit));
      await Page.type(Page.find('.file-editor'), '秘密');
      await Page.advance(500);
      localStorage.setItem('tanacode-ex-backs', '[]');
      const names = () => ['tanacode-ex-drafts', 'tanacode-ex-edits', 'tanacode-ex-backs'].filter((name) => localStorage.getItem(name) !== null);
      const before = names();
      globalThis.fetch = async () => ({ ok: false, status: 401, json: async () => ({ error: 'unregistered' }) });
      Page.socket().onclose();
      await Page.advance(3000);
      window.dispatchEvent(new Event('pagehide'));
      return [before, names(), Page.left, Page.asked.length];
    },
    // ログインの画面でも、登録の解除がわかったら消す。ただのセッション切れでは消さない
    async unregistered_at_login() {
      const localStorage = Page.storage();
      localStorage.setItem('tanacode-ex-drafts', '[["a1","書きかけ"]]');
      let error = 'unauthorized';
      Page.open(LOGIN_HTML, '', { localStorage, fetch: async () => ({ ok: false, status: 401, json: async () => ({ error }) }) });
      const left = [];
      for (error of ['unauthorized', 'unregistered']) {
        (0, eval)(LOGIN);
        await Page.advance(100);
        left.push(localStorage.getItem('tanacode-ex-drafts') !== null);
      }
      return left;
    },
    // 投稿の画像を全画面で開いて閉じる。後ろの画面と書きかけには触らない
    async picture() {
      const seen = {};
      const images = ['1.png', '2.png'].map((name) => ({ path: `/x/${name}`, name, note: '', image: true }));
      const post = (row, more = {}) => ({ kind: 'post', row, from: { key: 'a1', name: 'a1' }, time: 1, text: '', ...more });
      const room = (...more) => talk('channel:c1', { kind: 'channel', channel: 'c1', items: [post('p1', { files: images }), ...more] });
      const viewer = () => Page.find('.viewer');
      const opens = () => Page.sockets.flatMap((one) => one.sent).filter(({ type }) => type === 'open').map(({ agent, panel }) => [agent, panel]);
      const look = () => [Boolean(viewer()), window.location.hash, Boolean(window.history.state.viewer), Page.find('.request') && Page.find('.request').value];
      const image = () => viewer().querySelectorAll('.viewer-pane').find((pane) => pane.getAttribute('aria-hidden') === 'false').querySelector('.viewer-image');
      // 前の画面がある所から始める（戻りすぎたら気づけるように）
      await start('');
      await move('#a=channel:c1');
      await room();
      await Page.type(Page.find('.request'), '書きかけ');
      const composer = Page.find('.request');
      const before = opens().length;

      await press(Page.all('.picture')[0]);
      const first = Page.calls('read_file');
      await Page.reply(first[0], { kind: 'image', mime: 'image/png', data: 'AAAA', size: 3 });
      seen.opened = [...look(), first.map(({ path }) => path), viewer().querySelector('.viewer-count').textContent, image().src];
      // 開いている間は会話が見えないと知らせる（プッシュ通知が届く）
      seen.covered = opens().slice(before);
      seen.waits = [!viewer().querySelector('.awaiting').hidden];
      // 会話が変わっても閉じず、確認が来たら帯を出す
      await room(post('p2', { card: { ...PERMISSION, state: 'permission' } }));
      seen.waits.push(!viewer().querySelector('.awaiting').hidden, Boolean(viewer()));
      // × を続けて 2 回押しても、戻るのは 1 つだけ
      const close = viewer().querySelectorAll('.icon-button')[0];
      close.click();
      close.click();
      await Page.advance(50);
      seen.closed = [...look(), Page.find('.request') === composer, opens().slice(before + 1)];

      // ブラウザの戻る操作
      await press(Page.all('.picture')[1]);
      seen.again = [look()[0], viewer().querySelector('.viewer-count').textContent];
      window.history.back();
      await Page.advance(50);
      seen.back = [...look(), Page.find('.request') === composer];

      // ブラウザが先にダイアログを閉じたときも、履歴を戻す
      await press(Page.all('.picture')[0]);
      viewer().close();
      await Page.advance(50);
      seen.dismissed = look();

      // 帯を押すと、会話に戻る
      await press(Page.all('.picture')[0]);
      await press(viewer().querySelector('.awaiting'));
      await Page.advance(50);
      seen.band = look();

      // 開いたまま同じ会話の通知を押すと、閉じるだけ（履歴を増やさない）
      const notice = async (agent) => {
        window.navigator.serviceWorker.dispatchEvent(new Event('message', { data: { type: 'tanacode-ex:open-agent', agent } }));
        await Page.advance(500);
      };
      await press(Page.all('.picture')[0]);
      await notice('channel:c1');
      seen.same = [...look(), window.history.state.i];
      // 開いたまま通知から別の会話へ移っても、戻ると元の会話に着く
      await press(Page.all('.picture')[0]);
      await notice('a2');
      seen.moved = look();
      window.history.back();
      await Page.advance(50);
      seen.home = look();
      seen.asked = Page.asked.length;
      return seen;
    },
    // タップの効力が切れて再生を拒否され、しかも再生できない動画。1 度だけ開き直し、勝手に再生せず、文を出して止まる
    async video_refused() {
      const video = () => Page.find('.viewer-video');
      const opens = () => Page.calls('media_open');
      await start('#a=a1');
      await talk('a1', { items: [{ kind: 'files', title: '', caption: '', files: [{ path: '/x/a.mp4', name: 'a.mp4', note: '', video: true }] }] });
      Page.refusesPlay = true;
      await press(Page.find('.file-open'));
      const node = video();
      let tried = 0;
      for (; tried < 5 && video(); tried += 1) {
        const call = opens()[tried];
        if (!call) break;
        await Page.reply(call, { id: `m${tried}`, url: `/media/m${tried}` });
        // 2 回目からは拒否されない。開き直しが勝手に再生しないかを見る
        Page.refusesPlay = false;
        video().dispatchEvent(new Event('error'));
        await Page.advance(10);
      }
      const note = Page.find('.viewer-note');
      return [tried, opens().length, note && note.textContent, node.played || []];
    },
    // 画像を開いたまま読み込み直した。画像のための履歴を戻し、会話を出す
    async picture_reloaded() {
      const at = '#a=a1';
      Page.past([{ state: { i: 3, trail: [''] }, hash: at }, { state: { i: 4, trail: [''], viewer: true }, hash: at }]);
      await start(at);
      await talk('a1', { items: [{ kind: 'user', text: '依頼' }] });
      const { i, viewer } = window.history.state;
      return [i, Boolean(viewer), window.location.hash, Boolean(Page.find('.viewer')), Page.find('#view').textContent.includes('依頼')];
    },
    // エージェントが投稿に付けたファイル。画像は拡大、動画は再生、ほかと開けない物はファイルの画面で理由を出す
    async post_files() {
      const seen = {};
      const file = (name, more = {}) => ({ path: `/x/${name}`, name, note: '', image: false, video: false, ...more });
      const files = [file('a.png', { image: true }), file('b.mp4', { video: true }), file('c.md', { note: 'テキスト · 1 KB' }), file('d.md', { note: '見つかりません' })];
      await start('');
      await move('#a=channel:c1');
      await talk('channel:c1', { kind: 'channel', channel: 'c1', items: [{ kind: 'post', row: 'p1', from: { key: 'a1', name: 'a1' }, time: 1, text: 'できました', files }] });
      seen.rows = [Page.all('.picture').length, Page.all('.file-card-name').map((node) => node.textContent)];
      await press(Page.all('.picture')[0]);
      await Page.reply(Page.calls('read_file')[0], { kind: 'image', mime: 'image/png', data: 'AAAA', size: 3 });
      seen.picture = [Boolean(Page.find('.viewer')), Page.calls('read_file').map(({ agent, path }) => [agent, path])];
      window.history.back();
      await Page.advance(50);
      await press(Page.all('.file-open')[0]);
      seen.video = [Boolean(Page.find('.viewer-video')), Page.calls('media_open').map(({ agent, path }) => [agent, path])];
      window.history.back();
      await Page.advance(50);
      await press(Page.all('.file-open')[2]);
      await Page.advance(500);
      seen.missing = [window.location.hash, Page.calls('read_file').at(-1).path];
      await Page.tell({ type: 'reply', id: Page.calls('read_file').at(-1).id, ok: false, error: 'not_found' });
      seen.reason = Page.find('#view').textContent.includes(M.error_not_found);
      return seen;
    },
    // 覚えた画像は、中身が変わったら（version が変わったら）読み直す。出せなかった画像も同じ
    async picture_versions() {
      const show = (more) => talk('channel:c1', { kind: 'channel', channel: 'c1', items: [{ kind: 'post', row: 'p1', from: { key: 'a1', name: 'a1' }, time: 1, text: '', files: [{ path: '/x/a.png', name: 'a.png', note: '', image: true, ...more }] }] });
      const look = () => {
        const node = Page.find('.picture');
        const image = node.querySelector('img');
        return [image ? image.src : '', node.textContent.includes(M.post_image_missing), Page.calls('read_file').length];
      };
      const load = async (value) => {
        await press(Page.find('.picture'));
        await Page.reply(Page.calls('read_file').at(-1), value);
        window.history.back();
        await Page.advance(50);
      };
      const image = (data) => ({ kind: 'image', mime: 'image/png', data, size: 3 });
      const seen = [];
      await start('');
      await move('#a=channel:c1');
      await show({ version: '1' });
      await load(image('AAAA'));
      await show({ version: '1', note: '同じ中身' });
      seen.push(look());
      await show({ version: '2' });
      seen.push(look());
      await load(image('BBBB'));
      await show({ version: '2', note: '同じ中身' });
      seen.push(look());
      await show({ version: '3' });
      await load({ kind: 'binary', size: 3 });
      await show({ version: '3', note: '同じ中身' });
      seen.push(look());
      await show({ version: '4' });
      seen.push(look());
      return seen;
    },
    // ファイルの画面の画像と PDF。帯を押すと、ファイルの画面からも会話へ戻る
    async picture_in_files() {
      const seen = {};
      const viewer = () => Page.find('.viewer');
      await start('#a=a1&f=a.pdf');
      await talk('a1');
      await Page.reply(Page.calls('read_file')[0], { kind: 'pdf', size: 1 });
      const page = (number) => ({ state: 'ready', page: number, pages: 3, data: `P${number}`, warning: false });
      await Page.reply(Page.calls('pdf_page')[0], page(1));
      await press(Page.find('.zoomable'));
      const next = viewer().querySelectorAll('.icon-button')[2];
      await press(next);
      await Page.reply(Page.calls('pdf_page')[1], page(2));
      seen.pages = [Page.calls('pdf_page').map((call) => [call.agent, call.page]), viewer().querySelector('.viewer-count').textContent];
      window.history.back();
      await Page.advance(50);
      seen.left = [Boolean(viewer()), window.location.hash, Page.find('.pdf-bar').textContent, Page.calls('read_file').length];
      await press(Page.find('.zoomable'));
      await Page.tell({ type: 'list', data: { ...LIST, channels: [{ ...LIST.channels[0], agents: [{ key: 'a1', name: 'a1', title: '', waiting: true }] }] } });
      await talk('a1', { permission: PERMISSION });
      seen.band = !viewer().querySelector('.awaiting').hidden;
      await press(viewer().querySelector('.awaiting'));
      await Page.advance(500);
      seen.talk = [Boolean(viewer()), window.location.hash, Boolean(card())];
      return seen;
    },
    // 動画は押すまで頼まず、止まったら 1 度だけ開き直し、閉じたら読み込みをやめる
    async video() {
      const seen = {};
      const files = [{ path: '/x/a.mp4', name: 'a.mp4', note: '動画 · 1 MB · 0:09', video: true }, { path: '/x/b.txt', name: 'b.txt', note: '', video: false }];
      const viewer = () => Page.find('.viewer');
      const video = () => Page.find('.viewer-video');
      const kinds = () => ['media_open', 'media_close', 'media_touch'].map((kind) => Page.calls(kind).map(({ agent, path, media }) => [agent, path || media || '']));
      const made = (id) => ({ id, url: `/media/${id}` });
      const broke = async (at) => { video().currentTime = at; video().dispatchEvent(new Event('error')); await Page.advance(10); };
      await start('#a=a1');
      await talk('a1', { items: [{ kind: 'files', title: '', caption: '', files }] });
      seen.quiet = kinds();
      await press(Page.all('.file-open')[0]);
      seen.asked = [kinds()[0], video().src, video().preload, video().hasAttribute('playsinline'), window.location.hash];
      await Page.reply(Page.calls('media_open')[0], made('m1'));
      seen.playing = [video().src, video().played];
      // 続けて操作しても、知らせるのは 10 秒に 1 回
      const touches = () => Page.calls('media_touch').length;
      video().dispatchEvent(new Event('play'));
      seen.touched = [touches()];
      await Page.advance(11000);
      // 再生が進むだけでは数えない
      video().dispatchEvent(new Event('timeupdate'));
      seen.touched.push(touches());
      for (const kind of ['pause', 'seeked', 'play']) video().dispatchEvent(new Event(kind));
      seen.touched.push(touches());
      await Page.advance(11000);
      video().ended = true;
      video().dispatchEvent(new Event('pause'));
      video().ended = false;
      video().dispatchEvent(new Event('seeked'));
      seen.touched.push(touches(), Page.calls('media_touch').map(({ idle }) => idle));
      // 一時停止している間に Mac が送るのをやめた。再生は始めず、続きの位置だけを用意する
      video().paused = true;
      // 長く止めておくと、同じ位置で何度も起きる
      for (const [index, id] of [[1, 'p0'], [2, 'p1']]) {
        for (let i = 0; i < 3; i += 1) { await Page.advance(20000); await Page.tell({ type: 'beat' }); }
        await broke(3);
        await Page.reply(Page.calls('media_open')[index], made(id));
      }
      seen.paused = [video().src, video().currentTime, video().paused];
      video().paused = false;
      // Mac との接続も切れたら、つながるのを待って続きから開く
      const line = () => viewer().querySelector('.connection');
      Page.socket().onclose();
      await broke(4);
      seen.offline = [Boolean(video()), line().textContent === M.disconnected, Page.calls('media_open').length];
      await Page.accept();
      await Page.reply(Page.calls('media_open')[3], made('p2'));
      seen.joined = [video().src, video().currentTime, line() === null, video().paused];
      // 途中で切れたら、続きから開き直す。同じ所でまた止まれば、再生できないと出す
      await broke(5);
      await Page.reply(Page.calls('media_open')[4], made('m2'));
      seen.again = [video().src, video().currentTime];
      await broke(5);
      seen.failed = [viewer().querySelector('.viewer-note').textContent, Boolean(viewer().querySelector('.viewer-keep').querySelector('.tool-button')), kinds()[0].length, kinds()[1].map(([, id]) => id)];
      window.history.back();
      await Page.advance(50);
      // 開くのを待つ間に閉じたら、届いた物もすぐ閉じる
      await press(Page.all('.file-open')[0]);
      const node = video();
      window.history.back();
      await Page.advance(50);
      await Page.reply(Page.calls('media_open')[5], made('m3'));
      seen.late = [Boolean(viewer()), node.src, kinds()[1].map(([, id]) => id)];
      // 再生中に閉じる
      await press(Page.all('.file-open')[0]);
      await Page.reply(Page.calls('media_open')[6], made('m4'));
      const last = video();
      window.history.back();
      await Page.advance(50);
      seen.closed = [last.src, last.played, kinds()[1].map(([, id]) => id)];
      // 動画でないファイルは、ファイルの画面で開く
      await press(Page.all('.file-open')[1]);
      await Page.advance(500);
      seen.file = [Boolean(viewer()), window.location.hash];
      return seen;
    },
    // 指の動き（大きさは 0 のページなので、どの操作とみなすかと、閉じるかだけを見る）
    async picture_by_finger() {
      const seen = [];
      const images = ['1.png', '2.png'].map((name) => ({ path: `/x/${name}`, name, note: '', image: true }));
      await start('#a=channel:c1');
      await talk('channel:c1', { kind: 'channel', channel: 'c1', items: [{ kind: 'post', row: 'p1', from: { key: 'a1', name: 'a1' }, time: 1, text: '', files: images }] });
      await press(Page.all('.picture')[0]);
      const stage = Page.find('.viewer-stage');
      const touch = async (type, x, y, wait = 10) => {
        stage.dispatchEvent(new Event(type, { pointerId: 1, pointerType: 'touch', clientX: x, clientY: y }));
        await Page.advance(wait);
      };
      const drag = async (x, y) => {
        await touch('pointerdown', 0, 0);
        for (const part of [0.3, 0.6, 1]) await touch('pointermove', x * part, y * part);
        await touch('pointerup', x, y, 50);
      };
      const look = () => { const node = Page.find('.viewer'); return node ? [node.querySelector('.viewer-count').textContent, node.classList.contains('bare')] : null; };
      await drag(-100, 0); seen.push(look());
      await drag(-100, 0); seen.push(look());
      await drag(100, 0); seen.push(look());
      // 1 回のタップはバーを隠し、続けて 2 回なら隠さない
      await touch('pointerdown', 0, 0); await touch('pointerup', 0, 0, 400); seen.push(look());
      await touch('pointerdown', 0, 0); await touch('pointerup', 0, 0, 400); seen.push(look());
      for (let i = 0; i < 2; i += 1) { await touch('pointerdown', 0, 0); await touch('pointerup', 0, 0, 60); }
      await Page.advance(400); seen.push(look());
      await drag(0, -100); seen.push(look());
      await drag(0, 100); seen.push(look());
      return seen;
    },
    // 遅い回線で大きな一覧を受け取る。途中で圏外に出たら、大きさによらず同じ時間でつなぎ直す
    async slow_download() {
      const seen = {};
      await start('#v=agents');
      const text = JSON.stringify({ type: 'list', data: LIST });
      const part = (mark, from, to) => Page.socket().onmessage({ data: mark + text.slice(from, to) });
      for (let i = 0; i < 9; i += 1) { part('+', i * 10, i * 10 + 10); await Page.advance(40000); }
      seen.during = Page.sockets.length;
      part('=', 90);
      await Page.advance(10);
      seen.whole = ['a1', 'a2'].filter((name) => Page.find('#view').textContent.includes(name));
      part('+', 0, 10);
      await Page.advance(45000);
      seen.stalled = [Page.sockets.length];
      await Page.advance(12000);
      seen.stalled.push(Page.sockets.length);
      return seen;
    },
    // 開き直した（Mac でファイルが変わっている）
    async restored_edit() {
      const seen = {};
      const localStorage = Page.storage();
      const kept = (path) => [Edits.file('a1', path), { text: '続き', version: 'v1' }];
      localStorage.setItem('tanacode-ex-edits', JSON.stringify([kept('a.txt'), [Edits.commit('a1'), { text: 'メッセージ' }]]));
      await start('#a=a1&f=a.txt', { localStorage });
      await Page.reply(Page.calls('read_file')[0], { kind: 'text', text: 'Mac で変わった', version: 'v2', eol: 'lf', name: 'a.txt' });
      seen.draft = Page.find('.file-editor').value;
      await press(button(M.file_save));
      seen.base = Page.calls('write_file').map((call) => [call.text, call.base]);
      await Page.reply(Page.calls('write_file')[0], { version: 'v3' });
      seen.left = JSON.parse(localStorage.getItem('tanacode-ex-edits')).length;
      return seen;
    },
    // 変更の画面: プッシュとブランチの切り替えは確認し、終わったら知らせる
    async git() {
      const seen = {};
      const state = { repo: true, branch: 'fix', upstream: 'origin/fix', ahead: 2, behind: 0, staged: [], changed: [], base: null, branch_files: [] };
      const runs = () => Page.calls('git_run').map((call) => call.action);
      await start('#a=a1&g=');
      await Page.reply(Page.calls('git_state')[0], state);
      Page.agree = false;
      await press(button(M.scm_push));
      await press(button(M.scm_latest_default));
      seen.refused = [runs(), [...Page.asked]];
      Page.agree = true;
      await press(button(M.scm_push));
      seen.running = Page.find('.scm-status').textContent;
      await Page.reply(Page.calls('git_run')[0], {});
      seen.done = [runs(), Page.find('.scm-status').textContent];
      return seen;
    },
    // ターミナルの終了は確認する
    async terminal() {
      const seen = {};
      const tab = (id, exit_code) => ({ id, title: id, tag: '', exit_code });
      await start('#a=a1&t=');
      await Page.reply(Page.calls('term_list')[0], { places: [], tabs: [tab('zsh', null), tab('終わった', 0)], keys: [] });
      const [running, exited] = Page.all('.row-action');
      Page.agree = false;
      await press(running);
      seen.refused = [Page.calls('term_close').length, [...Page.asked]];
      await press(exited);
      seen.exited = Page.calls('term_close').map((call) => call.terminal);
      return seen;
    },

    // ---- ログインの画面 ----
    async pairing() {
      const seen = { statuses: 0, passkey: null, allowed: [] };
      let next = () => { throw new TypeError('offline'); };
      const answer = (status, value) => ({ ok: status === 200, status, json: async () => value });
      const more = {
        fetch: async (path) => {
          if (path === '/api/pair/begin') return answer(200, { pairingId: 'p', userId: 'dQ', challenge: 'c', rpId: 'mac' });
          if (path === '/api/pair/finish') return answer(200, { requestId: 'r', number: '482913' });
          if (path === '/api/pair/status') { seen.statuses += 1; return next(); }
          if (path === '/api/login/begin') return answer(200, { challenge: 'c', rpId: 'mac' });
          return answer(200, {});
        },
      };
      Page.keys.clear();
      more.localStorage = Page.storage();
      more.localStorage.setItem('tanacode-ex-edits', '[]');
      Page.open(LOGIN_HTML, '#pair=12345678', more);
      Object.assign(crypto.subtle, { generateKey: async () => ({ privateKey: {}, publicKey: {} }), exportKey: async () => ({ x: 'x', y: 'y' }) });
      const response = { clientDataJSON: [], attestationObject: [], authenticatorData: [], signature: [] };
      navigator.credentials = {
        create: async ({ publicKey }) => { seen.passkey = publicKey.user.name; return { rawId: [1, 2, 3], response }; },
        get: async ({ publicKey }) => { seen.allowed.push(publicKey.allowCredentials.length); return { rawId: [1, 2, 3], response }; },
      };
      (0, eval)(LOGIN);
      await Page.advance(10);
      const step = () => Page.all('section').filter((node) => !node.hidden).map((node) => node.dataset.step);
      await Page.type(Page.find('#name'), 'iPhone');
      await press(Page.find('#pair'));
      await Page.advance(100);
      // 通信が続けて失敗しても、数字を出したまま待つ
      await Page.advance(6000);
      seen.offline = [step(), Page.find('#number').textContent, seen.statuses];
      seen.kept = Page.keys.has('pending');
      seen.forgotten = more.localStorage.getItem('tanacode-ex-edits') === null;
      next = () => answer(200, { state: 'approved' });
      await Page.advance(2100);
      seen.approved = [step(), Page.keys.has('pending'), Page.keys.has('binding')];
      await press(Page.find('#login'));
      await Page.advance(1000);
      seen.left = Page.left;
      return seen;
    },
    // 承認を待つ間に画面を閉じて開き直した
    async pairing_reopened() {
      let state = 'pending';
      const answer = (value) => ({ ok: true, status: 200, json: async () => value });
      Page.keys.clear();
      Page.keys.set('pending', { privateKey: {}, requestId: 'r', number: '482913' });
      Page.open(LOGIN_HTML, '', { fetch: async () => answer({ state }) });
      (0, eval)(LOGIN);
      await Page.advance(100);
      const step = () => Page.all('section').filter((node) => !node.hidden).map((node) => node.dataset.step);
      const seen = [step(), Page.find('#number').textContent];
      state = 'approved';
      await Page.advance(2100);
      return [...seen, step(), Page.keys.has('binding')];
    },
  };
})();
