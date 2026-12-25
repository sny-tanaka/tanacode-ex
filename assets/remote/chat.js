// スマホのチャンネルとスレッドの、投稿の見せ方の決まり。Markdown の読み方・日付と「ここから未読」の線・続きの投稿のまとめ方・
// 書きかけのメンションの候補を決める。画面には触らない（Markdown も、HTML ではなく部品の並びで返す）。待ち受けが app.js の頭に
// つないで渡し、`cargo test`（remote_server.rs）が rquickjs で動かして確かめる。
const Chat = (() => {
  // 同じ人の投稿をまとめて見せる間隔（秒。Mac の GROUP_SECS と同じ）
  const GROUP_SECS = 300;
  // 一覧の字下げの深さの上限と、文の中の飾りの入れ子の上限
  const MAX_DEPTH = 5;
  const NAME = /[\p{L}\p{N}_-]/u;

  // ---- 文の中（太字・斜体・取り消し線・コード・リンク・メンション） ----
  // 返す部品: { t: 'text' | 'code' | 'at', text, me } か { t: 'bold' | 'italic' | 'strike', in: [部品] } か { t: 'link', href, in: [部品] }
  // リンクにするのは http と https だけ（ほかは字のまま）
  const URL_AT = /^https?:\/\/[^\s<>"'`、。「」（）]+/;
  const safeUrl = (href) => /^https?:\/\/[^\s]+$/.test(href);
  // 文の終わりの記号は、URL に入れない。閉じ括弧は、開いた分だけ残す
  function urlAt(text) {
    const found = URL_AT.exec(text);
    if (!found) return null;
    let url = found[0].replace(/[.,;:!?*_~]+$/, '');
    const count = (char) => url.split(char).length - 1;
    while (/[)\]]$/.test(url) && count(url.endsWith(')') ? '(' : '[') < count(url[url.length - 1])) url = url.slice(0, -1);
    return url;
  }
  function inline(text, { names = [], me = '' } = {}, depth = 0) {
    const out = [];
    let plain = '';
    const flush = () => {
      if (plain) out.push({ t: 'text', text: plain });
      plain = '';
    };
    const put = (part, length) => {
      flush();
      out.push(part);
      return length;
    };
    const nest = (inside) => (depth >= MAX_DEPTH ? [{ t: 'text', text: inside }] : inline(inside, { names, me }, depth + 1));
    // 印 mark で囲んだ所（中が空・空白で始まる／終わる物は、飾りにしない）
    const wrapped = (at, mark) => {
      const from = at + mark.length;
      if (!text.startsWith(mark, at) || !text[from] || /\s/.test(text[from])) return null;
      for (let end = text.indexOf(mark, from + 1); end > 0; end = text.indexOf(mark, end + 1)) {
        // 1 つの印は、2 つの印の片方で閉じない
        const doubled = mark.length === 1 && (text[end + 1] === mark || text[end - 1] === mark);
        if (!/\s/.test(text[end - 1]) && !doubled) return text.slice(from, end);
      }
      return null;
    };
    for (let at = 0; at < text.length;) {
      const char = text[at];
      const before = at ? text[at - 1] : '';
      let used = 0;
      if (char === '\\' && /[\\`*_{}[\]()#+\-.!~>|]/.test(text[at + 1] || '')) {
        plain += text[at + 1];
        used = 2;
      } else if (char === '`') {
        const ticks = /^`+/.exec(text.slice(at))[0];
        const end = text.indexOf(ticks, at + ticks.length);
        if (end > 0) used = put({ t: 'code', text: text.slice(at + ticks.length, end).replace(/^ (.+) $/, '$1') }, end + ticks.length - at);
      } else if (char === '*' || char === '~' || (char === '_' && !NAME.test(before))) {
        for (const [mark, t] of [['**', 'bold'], ['__', 'bold'], ['~~', 'strike'], ['*', 'italic'], ['_', 'italic']]) {
          if (used || mark[0] !== char) continue;
          const inside = wrapped(at, mark);
          const after = inside === null ? '' : text[at + inside.length + 2 * mark.length] || '';
          if (inside === null || (char === '_' && NAME.test(after))) continue;
          used = put({ t, in: nest(inside) }, inside.length + 2 * mark.length);
        }
      } else if (char === '[') {
        const link = /^\[([^\]\n]+)\]\(\s*<?([^\s()>]+(?:\([^\s()]*\)[^\s()>]*)*)>?(?:\s+"[^"]*")?\s*\)/.exec(text.slice(at));
        if (link && safeUrl(link[2])) used = put({ t: 'link', href: link[2], in: nest(link[1]) }, link[0].length);
      } else if (char === 'h' && !/[A-Za-z0-9]/.test(before)) {
        const url = urlAt(text.slice(at));
        if (url) used = put({ t: 'link', href: url, in: [{ t: 'text', text: url }] }, url.length);
      } else if (char === '@' && !NAME.test(before)) {
        // 名前の字が続く所までを 1 つの名前とみなす（Mac の `channel::parse_mentions` と同じ）
        let end = at + 1;
        for (const next of text.slice(at + 1)) {
          if (!NAME.test(next)) break;
          end += next.length;
        }
        const name = text.slice(at + 1, end);
        if (name && (name === me || names.includes(name))) used = put({ t: 'at', text: `@${name}`, me: name === me }, end - at);
      }
      if (!used) {
        plain += char;
        used = 1;
      }
      at += used;
    }
    flush();
    return out;
  }

  // ---- 段（段落・見出し・一覧・引用・コード・表・線） ----
  // 返す部品: { t: 'p' | 'head' | 'item' | 'quote', in, … } か { t: 'pre', text, lang } か { t: 'table', rows: [[[部品]]] } か { t: 'rule' }
  // 続いた 'item' は、画面が 1 つの一覧として並べる（mark: 番号か「•」、depth: 字下げの深さ、done: 済みの印）
  const cells = (line) => line.trim().replace(/^\||\|$/g, '').split('|').map((cell) => cell.trim());
  const LIST_ROW = /^(\s*)(?:([-*+])|(\d{1,9})[.)])\s+(.*)$/;
  function blocks(text, who = {}) {
    const lines = text.replace(/\r\n?/g, '\n').split('\n');
    const out = [];
    let para = [];
    const flush = () => {
      if (para.length) out.push({ t: 'p', in: inline(para.join('\n'), who) });
      para = [];
    };
    for (let index = 0; index < lines.length; index += 1) {
      const line = lines[index];
      const fence = /^\s*(`{3,}|~{3,})/.exec(line);
      if (fence) {
        flush();
        const body = [];
        const close = new RegExp(`^\\s*${fence[1][0]}{${fence[1].length},}\\s*$`);
        for (index += 1; index < lines.length && !close.test(lines[index]); index += 1) body.push(lines[index]);
        const lang = line.slice(fence[0].length).trim().split(/\s+/)[0];
        out.push({ t: 'pre', text: body.join('\n'), ...(lang ? { lang } : {}) });
        continue;
      }
      if (!line.trim()) { flush(); continue; }
      const head = /^\s{0,3}#{1,6}\s+(.+?)\s*#*$/.exec(line);
      if (head) { flush(); out.push({ t: 'head', in: inline(head[1], who) }); continue; }
      if (/^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line)) { flush(); out.push({ t: 'rule' }); continue; }
      if (/^\s*>/.test(line)) {
        flush();
        const body = [];
        for (; index < lines.length && /^\s*>/.test(lines[index]); index += 1) body.push(lines[index].replace(/^\s*>\s?/, ''));
        index -= 1;
        out.push({ t: 'quote', in: inline(body.join('\n'), who) });
        continue;
      }
      // 表は、すぐ下に区切りの行（|---|---|）があるときだけ
      if (line.includes('|') && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(lines[index + 1] || '') && (lines[index + 1] || '').includes('|')) {
        flush();
        const rows = [cells(line)];
        for (index += 2; index < lines.length && lines[index].includes('|') && lines[index].trim(); index += 1) rows.push(cells(lines[index]));
        index -= 1;
        out.push({ t: 'table', rows: rows.map((row) => row.map((cell) => inline(cell, who))) });
        continue;
      }
      const item = LIST_ROW.exec(line);
      if (item) {
        flush();
        const indent = item[1].replace(/\t/g, '    ').length;
        const task = /^\[([ xX])\]\s+(.*)$/.exec(item[4]);
        const body = [task ? task[2] : item[4]];
        // 次の行が字下げだけの続きなら、同じ項目に入れる
        while (index + 1 < lines.length && /^\s{2,}\S/.test(lines[index + 1]) && !LIST_ROW.test(lines[index + 1]) && !/^\s*(`{3,}|~{3,}|>)/.test(lines[index + 1])) {
          index += 1;
          body.push(lines[index].trim());
        }
        const entry = { t: 'item', mark: item[3] ? `${item[3]}.` : '•', depth: Math.min(MAX_DEPTH, Math.floor(indent / 2)), in: inline(body.join('\n'), who) };
        if (task) entry.done = task[1] !== ' ';
        out.push(entry);
        continue;
      }
      para.push(line);
    }
    flush();
    return out;
  }

  // ---- 投稿の並び ----
  // 日付の線・「ここから未読」の線を挟み、続きの投稿（同じ人・5 分以内・引用なし・線を挟まない）に joined を付ける。
  // day: 時刻（秒）から日の印を作る。fresh: 線を引く投稿の ID（無ければ null）。thread: スレッドの画面（根のあとに、返信の数の線）
  function arrange(items, { day, fresh = null, thread = null }) {
    const out = [];
    let last = null;
    items.forEach((entry, index) => {
      const date = day(entry.time);
      if (thread) {
        if (index === 1) out.push({ kind: 'split', row: 'split', count: thread.count, skipped: thread.skipped });
      } else if (!last || day(last.time) !== date) {
        out.push({ kind: 'day', row: `day:${date}`, time: entry.time });
        last = null;
      }
      if (fresh && entry.row === fresh) {
        out.push({ kind: 'fresh', row: 'fresh' });
        last = null;
      }
      const joined = Boolean(last) && !(thread && index === 1) && last.from.key === entry.from.key && !entry.quote && !entry.deleted && !last.deleted
        && entry.time >= last.time && entry.time - last.time <= GROUP_SECS;
      out.push(joined ? { ...entry, joined } : entry);
      last = entry;
    });
    return out;
  }
  // エージェントとの会話（時刻は無い）。前の件も同じ側なら続きとみなす。返事の見出し（アイコン・名前・モデル）は、ツールの行の
  // あとに続く返事でも、依頼のあとの最初の返事に付ける
  function arrangeDirect(items) {
    let last = null;
    let spoken = false;
    return items.map((entry) => {
      // ほかの場所から届いた依頼（mention）は、誰の発言とも続けない
      const side = entry.kind === 'user' ? 'user' : entry.kind === 'mention' ? null : 'agent';
      if (side !== 'agent') spoken = false;
      const joined = side === last && (entry.kind === 'user' || (entry.kind === 'assistant' && spoken));
      if (entry.kind === 'assistant') spoken = true;
      last = side;
      return joined ? { ...entry, joined } : entry;
    });
  }

  // 会話を描き直したとき、下に新しく足された件の番号（ふわっと出す物）。before は前に出していた件 { at: 会話の中の位置, row }、after は今の
  // 件 { at, row, kind }。開いたばかり（before が null）・上に読み足した件・一度に RISE_MAX より多く届いた物（つなぎ直しなど）は動かさない
  const RISE_MAX = 3;
  const RISING = ['post', 'user', 'assistant', 'mention', 'files'];
  function arrived(before, after) {
    if (!before) return [];
    const names = new Set(before.map(({ row }) => row).filter(Boolean));
    const end = Math.max(-1, ...before.map(({ at }) => at));
    const last = after.findLastIndex(({ at, row }) => at <= end || names.has(row));
    const fresh = after.map((entry, index) => ({ entry, index })).filter(({ entry, index }) => index > last && RISING.includes(entry.kind));
    return fresh.length > RISE_MAX || (last < 0 && before.length) ? [] : fresh.map(({ index }) => index);
  }

  // ---- メンションの候補 ----
  // 欄の文 text の、キャレット caret の前が書きかけの `@名前` なら { from: `@` の位置, partial }
  function partial(text, caret) {
    const from = text.lastIndexOf('@', caret - 1);
    if (from < 0 || caret <= from) return null;
    const typed = text.slice(from + 1, caret);
    const before = [...text.slice(0, from)].pop() || '';
    return [...typed].every((char) => NAME.test(char)) && !NAME.test(before) ? { from, partial: typed } : null;
  }
  // 書きかけに合うメンバー（Mac の `channel::mention_matches` と同じ順: そのもの・前方一致・途中）
  function matches(members, typed) {
    const wanted = typed.toLowerCase();
    const rank = ({ name }) => {
      const low = name.toLowerCase();
      return low === wanted ? 0 : low.startsWith(wanted) ? 1 : low.includes(wanted) ? 2 : 3;
    };
    return members.map((member, index) => ({ member, index, rank: rank(member) })).filter((one) => one.rank < 3)
      .sort((a, b) => a.rank - b.rank || a.index - b.index).map((one) => one.member);
  }
  // 書きかけを、選んだ名前に替える（後ろに空白を 1 つ）。{ text, caret }
  function mention(text, caret, from, name) {
    const head = `${text.slice(0, from)}@${name} `;
    return { text: head + text.slice(caret).replace(/^ /, ''), caret: head.length };
  }

  return { inline, blocks, arrange, arrangeDirect, arrived, partial, matches, mention };
})();
