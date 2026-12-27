// スマホの画面のページを、ブラウザなしで動かすための土台（テスト専用。remote_server.rs が rquickjs で動かす）。
// 待ち受けが配る HTML を読んで要素を作り、本物のスクリプトをそのまま動かす。通信の相手（Mac）と時計はテストが決める。
// 見た目（配置・スクロール・アニメーション）は扱わない。大きさはどれも 0 になる。
const Page = (() => {
  // ---- 時計 ----
  let now = 0;
  let nextTimer = 1;
  const timers = new Map();
  const addTimer = (run, wait, every) => { timers.set(nextTimer, { run, at: now + (Number(wait) || 0), every }); return nextTimer++; };
  // 約束（Promise）の続きを全部済ませる
  const settle = async () => { for (let i = 0; i < 60; i += 1) await null; };
  // ms だけ時計を進め、その間のタイマーを順に動かす
  async function advance(ms) {
    const until = now + ms;
    await settle();
    for (;;) {
      const next = [...timers].filter(([, timer]) => timer.at <= until).sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
      if (!next) break;
      const [id, timer] = next;
      now = Math.max(now, timer.at);
      if (timer.every) timer.at = now + timer.every;
      else timers.delete(id);
      timer.run();
      await settle();
    }
    now = until;
  }

  // ---- 出来事 ----
  class Event {
    constructor(type, more = {}) {
      Object.assign(this, { type, bubbles: false, detail: 0, clientX: 0, clientY: 0, timeStamp: now, defaultPrevented: false, stopped: false }, more);
    }
    preventDefault() { this.defaultPrevented = true; }
    stopPropagation() { this.stopped = true; }
    stopImmediatePropagation() { this.stopped = true; }
  }
  class EventTarget {
    constructor() { this.listeners = []; }
    addEventListener(type, run, options) {
      this.listeners.push({ type, run, capture: options === true || Boolean(options && options.capture) });
    }
    removeEventListener(type, run) { this.listeners = this.listeners.filter((one) => one.type !== type || one.run !== run); }
    fire(event, capture) {
      for (const one of [...this.listeners]) if (one.type === event.type && (capture === null || one.capture === capture)) one.run.call(this, event);
    }
    dispatchEvent(event) {
      event.target = this;
      const path = [];
      for (let at = this; at; at = at.parentNode || (at === document ? window : null)) path.push(at);
      for (const at of [...path].reverse()) if (at !== this && !event.stopped) at.fire(event, true);
      if (!event.stopped) this.fire(event, null);
      if (event.bubbles) for (const at of path) if (at !== this && !event.stopped) at.fire(event, false);
      return !event.defaultPrevented;
    }
  }

  // ---- 要素 ----
  class Node extends EventTarget {
    constructor() { super(); this.childNodes = []; this.parentNode = null; }
    get firstChild() { return this.childNodes[0] || null; }
    get lastChild() { return this.childNodes[this.childNodes.length - 1] || null; }
    get nextSibling() { return this.beside(1); }
    get previousSibling() { return this.beside(-1); }
    beside(by) { const all = this.parentNode ? this.parentNode.childNodes : []; return all[all.indexOf(this) + by] || null; }
    get isConnected() { for (let at = this; at; at = at.parentNode) if (at === document) return true; return false; }
    contains(other) { for (let at = other; at; at = at.parentNode) if (at === this) return true; return false; }
    hasChildNodes() { return this.childNodes.length > 0; }
    remove() {
      if (!this.parentNode) return;
      this.parentNode.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1);
      this.parentNode = null;
    }
    insertBefore(node, before) {
      const nodes = node instanceof Fragment ? [...node.childNodes] : [node];
      for (const one of nodes) {
        one.remove();
        this.childNodes.splice(before ? this.childNodes.indexOf(before) : this.childNodes.length, 0, one);
        one.parentNode = this;
      }
      return node;
    }
    appendChild(node) { return this.insertBefore(node, null); }
    append(...nodes) { for (const node of nodes) this.insertBefore(node instanceof Node ? node : new Text(String(node)), null); }
    prepend(...nodes) { const first = this.firstChild; for (const node of nodes) this.insertBefore(node instanceof Node ? node : new Text(String(node)), first); }
    replaceWith(node) { if (!this.parentNode) return; this.parentNode.insertBefore(node, this); this.remove(); }
    replaceChildren(...nodes) { for (const node of [...this.childNodes]) node.remove(); this.append(...nodes); }
    get textContent() { return this.childNodes.map((node) => node.textContent).join(''); }
    set textContent(text) { this.replaceChildren(...(text === '' ? [] : [String(text)])); }
  }
  Node.TEXT_NODE = 3;
  class Text extends Node {
    constructor(data) { super(); this.data = data; }
    get nodeType() { return 3; }
    get textContent() { return this.data; }
    set textContent(text) { this.data = String(text); }
    appendData(text) { this.data += text; }
  }
  class Fragment extends Node {}

  const camel = (name) => name.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  const dashed = (name) => name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);
  // `.a.b[data-x="y"]:not(.c)` の形の 1 つ分。子孫の組み合わせは使えない（使ったら、気づかずに通らないよう止める）
  function fits(node, selector) {
    if (!(node instanceof Element)) return false;
    let rest = selector.trim();
    const take = (pattern) => { const found = rest.match(pattern); if (found) rest = rest.slice(found[0].length); return found; };
    const tag = take(/^[a-z][a-z0-9]*/i);
    if (tag && node.localName !== tag[0].toLowerCase()) return false;
    while (rest) {
      const name = take(/^\.([\w-]+)/);
      if (name) { if (!node.classList.contains(name[1])) return false; continue; }
      const id = take(/^#([\w-]+)/);
      if (id) { if (node.id !== id[1]) return false; continue; }
      const attr = take(/^\[([\w-]+)(?:="([^"]*)")?\]/);
      if (attr) { if (!node.hasAttribute(attr[1]) || (attr[2] !== undefined && node.getAttribute(attr[1]) !== attr[2])) return false; continue; }
      const not = take(/^:not\(([^)]*)\)/);
      if (not) { if (fits(node, not[1])) return false; continue; }
      throw new Error(`読めないセレクター: ${selector}`);
    }
    return true;
  }
  const PLAIN = new Set(['id', 'title', 'placeholder', 'src', 'href', 'type', 'alt', 'name', 'target', 'rel', 'download', 'role']);
  class Element extends Node {
    constructor(localName) {
      super();
      const values = {};
      Object.assign(this, {
        localName, tagName: localName.toUpperCase(), attributes: new Map(), value: '', checked: false, scrollTop: 0, scrollLeft: 0, scrollHeight: 0, clientHeight: 0, clientWidth: 0, offsetHeight: 0, offsetWidth: 0, naturalWidth: 1, naturalHeight: 1, selectionStart: 0, selectionEnd: 0,
        style: { setProperty: (name, value) => { values[name] = value; }, getPropertyValue: (name) => values[name] || '', removeProperty: (name) => { delete values[name]; } },
        dataset: new Proxy({}, {
          get: (_, name) => (typeof name === 'string' ? this.attributes.get(`data-${dashed(name)}`) : undefined),
          set: (_, name, value) => { this.attributes.set(`data-${dashed(name)}`, String(value)); return true; },
          deleteProperty: (_, name) => { this.attributes.delete(`data-${dashed(name)}`); return true; },
        }),
      });
      const list = () => this.className.split(/\s+/).filter(Boolean);
      const write = (names) => { this.className = names.join(' '); };
      this.classList = {
        contains: (name) => list().includes(name),
        add: (...names) => write([...new Set([...list(), ...names])]),
        remove: (...names) => write(list().filter((name) => !names.includes(name))),
        toggle: (name, on = !list().includes(name)) => { write(on ? [...new Set([...list(), name])] : list().filter((one) => one !== name)); return on; },
      };
    }
    get nodeType() { return 1; }
    get className() { return this.attributes.get('class') || ''; }
    set className(value) { this.attributes.set('class', String(value)); }
    getAttribute(name) { return this.attributes.has(name) ? this.attributes.get(name) : null; }
    setAttribute(name, value) { this.attributes.set(name, String(value)); }
    removeAttribute(name) { this.attributes.delete(name); }
    hasAttribute(name) { return this.attributes.has(name); }
    get children() { return this.childNodes.filter((node) => node instanceof Element); }
    // アイコンの絵は中身を見ない
    set innerHTML(html) { this.html = html; }
    get innerHTML() { return this.html || ''; }
    matches(selector) { return selector.split(',').some((one) => fits(this, one)); }
    closest(selector) { for (let at = this; at instanceof Element; at = at.parentNode) if (at.matches(selector)) return at; return null; }
    querySelectorAll(selector) {
      const found = [];
      const visit = (node) => { for (const child of node.childNodes) { if (child instanceof Element && child.matches(selector)) found.push(child); visit(child); } };
      visit(this);
      return found;
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    getBoundingClientRect() { return { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 }; }
    focus() { document.activeElement = this; }
    blur() { document.activeElement = document.body; }
    // 指で押す（場所の無い押し方はキーボードになる）
    click() { if (!this.disabled) this.dispatchEvent(new Event('click', { bubbles: true })); }
    setSelectionRange(start, end) { Object.assign(this, { selectionStart: start, selectionEnd: end }); }
    cloneNode(deep) {
      const copy = new Element(this.localName);
      for (const [name, value] of this.attributes) copy.setAttribute(name, value);
      if (deep) for (const node of this.childNodes) copy.append(node instanceof Element ? node.cloneNode(true) : node.textContent);
      return copy;
    }
    setPointerCapture() {}
    // 動画。操作は played に残し、中身は読まない
    play() {
      if (Page.refusesPlay) { this.paused = true; return Promise.reject(new Error('NotAllowedError')); }
      this.paused = false; (this.played ||= []).push('play');
      return Promise.resolve();
    }
    pause() { (this.played ||= []).push('pause'); }
    load() { (this.played ||= []).push('load'); }
    // ダイアログ
    showModal() { this.open = true; }
    close() { if (this.open) { this.open = false; addTimer(() => this.dispatchEvent(new Event('close')), 0, 0); } }
    scrollIntoView() {}
    animate() { return { finished: Promise.resolve(), cancel() {} }; }
  }
  for (const name of PLAIN) Object.defineProperty(Element.prototype, camel(name), { get() { return this.attributes.get(name) || ''; }, set(value) { this.attributes.set(name, String(value)); }, configurable: true });
  for (const name of ['hidden', 'disabled']) Object.defineProperty(Element.prototype, name, { get() { return this.attributes.has(name); }, set(on) { if (on) this.attributes.set(name, ''); else this.attributes.delete(name); }, configurable: true });

  // ---- ページ ----
  const document = new Element('#document');
  const VOID = new Set(['meta', 'link', 'input', 'img', 'br']);
  // 待ち受けの HTML（決まった形だけ）を読む
  function parse(html) {
    let at = document;
    const pattern = /<!doctype[^>]*>|<\/([a-z0-9]+)>|<([a-z0-9]+)((?:\s+[\w-]+(?:="[^"]*")?)*)\s*>|[^<]+/gi;
    let found;
    while ((found = pattern.exec(html))) {
      const [all, end, start, attributes] = found;
      if (end) at = at.parentNode;
      else if (start) {
        const node = new Element(start.toLowerCase());
        for (const [, name, value] of attributes.matchAll(/([\w-]+)(?:="([^"]*)")?/g)) node.setAttribute(name, value || '');
        at.append(node);
        if (!VOID.has(node.localName)) at = node;
      } else if (!all.startsWith('<') && all.trim()) at.append(all);
    }
  }
  const storage = () => {
    const kept = new Map();
    return { getItem: (name) => (kept.has(name) ? kept.get(name) : null), setItem: (name, value) => { kept.set(name, String(value)); }, removeItem: (name) => { kept.delete(name); } };
  };

  class URLSearchParams {
    constructor(from = '') {
      const plain = (text) => decodeURIComponent(text.replace(/\+/g, ' '));
      this.all = typeof from === 'string'
        ? from.replace(/^\?/, '').split('&').filter(Boolean).map((one) => { const cut = one.indexOf('='); return cut < 0 ? [plain(one), ''] : [plain(one.slice(0, cut)), plain(one.slice(cut + 1))]; })
        : (from[Symbol.iterator] ? [...from] : Object.entries(from)).map(([name, value]) => [String(name), String(value)]);
    }
    get(name) { const found = this.all.find(([one]) => one === name); return found ? found[1] : null; }
    has(name) { return this.all.some(([one]) => one === name); }
    set(name, value) { this.delete(name); this.all.push([name, String(value)]); }
    delete(name) { this.all = this.all.filter(([one]) => one !== name); }
    [Symbol.iterator]() { return this.all[Symbol.iterator](); }
    toString() { return this.all.map((pair) => pair.map((one) => encodeURIComponent(one).replace(/%20/g, '+')).join('=')).join('&'); }
  }

  const window = new EventTarget();
  const sockets = [];
  const left = [];
  const location = { hash: '', host: 'mac.example.ts.net', pathname: '/app/', replace: (url) => { left.push(url); } };
  const entries = [{ state: null, hash: '' }];
  const enter = (state, url) => { const mark = url.indexOf('#'); location.hash = mark < 0 ? '' : url.slice(mark); return { state, hash: location.hash }; };
  const history = {
    get state() { return entries[entries.length - 1].state; },
    pushState(state, _, url) { entries.push(enter(state, url)); },
    // 1 つ戻る。ブラウザと同じく、少しあとで知らせる
    back() {
      addTimer(() => {
        if (entries.length < 2) return;
        entries.pop();
        const now = entries[entries.length - 1];
        location.hash = now.hash;
        window.dispatchEvent(new Event('popstate', { state: now.state }));
      }, 0, 0);
    },
    replaceState(state, _, url) { entries[entries.length - 1] = url ? enter(state, url) : { state, hash: location.hash }; },
  };
  class WebSocket {
    constructor() { Object.assign(this, { readyState: 0, sent: [] }); sockets.push(this); }
    send(text) { this.sent.push(JSON.parse(text)); }
    close() { this.readyState = 3; }
  }
  WebSocket.OPEN = 1;

  // 待ち受けのページを開く。answers: 頼みの種類 → 返事（関数。null なら返事をしない）
  function open(html, hash, more = {}) {
    parse(html);
    document.documentElement = document.querySelector('html');
    document.body = document.querySelector('body');
    document.activeElement = document.body;
    Object.assign(document, { visibilityState: 'visible', hidden: false });
    location.hash = hash;
    entries[entries.length - 1].hash = hash;
    document.getElementById = (id) => document.querySelector(`#${id}`);
    document.createElement = (name) => new Element(name);
    document.createElementNS = (_, name) => new Element(name);
    document.createTextNode = (text) => new Text(text);
    document.createDocumentFragment = () => new Fragment();
    const response = (value) => ({ ok: true, status: 200, json: async () => value });
    const request = (result) => { const made = { result }; addTimer(() => made.onsuccess && made.onsuccess(), 0); return made; };
    const objects = {
      get: (name) => request(keys.get(name)),
      put: (value, name) => { keys.set(name, value); return request(name); },
      delete: (name) => { keys.delete(name); return request(undefined); },
    };
    const transaction = () => { const made = { objectStore: () => objects }; addTimer(() => made.oncomplete && made.oncomplete(), 0); return made; };
    const worker = new EventTarget();
    worker.register = async () => ({});
    worker.getRegistration = async () => null;
    const globals = {
      window, document, location, history, Node, Text, Element, Event, URLSearchParams, WebSocket,
      localStorage: storage(), sessionStorage: storage(),
      navigator: { serviceWorker: worker, clipboard: { writeText: async () => {} }, userAgent: '', maxTouchPoints: 5 },
      performance: { now: () => now },
      setTimeout: (run, wait, ...args) => addTimer(() => run(...args), wait, 0),
      setInterval: (run, wait) => addTimer(run, wait, wait),
      clearTimeout: (id) => { timers.delete(id); },
      clearInterval: (id) => { timers.delete(id); },
      requestAnimationFrame: (run) => addTimer(() => run(now), 16, 0),
      fetch: async (path) => response(path === '/api/ticket' ? { ticket: 't' } : { challenge: 'c' }),
      crypto: { randomUUID: () => `id-${nextTimer++}`, subtle: { sign: async () => new Uint8Array(4).buffer } },
      indexedDB: { open: () => request({ transaction }) },
      TextEncoder: class { encode(text) { return new Uint8Array(text.length); } },
      btoa: (text) => text,
      atob: (text) => text,
      // 動きを減らす設定にして、画面の移動をその場で済ませる
      matchMedia: (query) => Object.assign(new EventTarget(), { matches: query.includes('reduced-motion') }),
      getComputedStyle: () => ({ paddingLeft: '0', paddingRight: '0', getPropertyValue: () => '0ms', lineHeight: '20px' }),
      IntersectionObserver: class { observe() {} unobserve() {} disconnect() {} },
      ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
      PushManager: class {}, Notification: { permission: 'default' },
      ...more,
    };
    Object.assign(globalThis, globals);
    const began = Date.now();
    Date.now = () => began + now;
    Object.assign(window, globals, {
      innerWidth: 393, innerHeight: 852, scrollY: 0, devicePixelRatio: 1,
      scrollTo() {}, scrollBy() {}, getSelection: () => ({ rangeCount: 0, isCollapsed: true, removeAllRanges() {}, toString: () => '' }),
      confirm: (text) => { asked.push(text); return Page.agree; }, alert: (text) => { asked.push(text); }, prompt: () => null,
    });
  }
  const asked = [];
  // 端末の鍵の保存先（IndexedDB の中身）
  const keys = new Map([['binding', { privateKey: {} }]]);

  // ---- 架空の Mac ----
  const socket = () => sockets[sockets.length - 1];
  // 接続を受け付ける
  async function accept() {
    for (let i = 0; i < 200 && !(socket() && socket().readyState === 0); i += 1) await advance(100);
    socket().readyState = 1;
    socket().onopen({});
    await settle();
  }
  async function tell(message) { socket().onmessage({ data: JSON.stringify(message) }); await settle(); }
  // 種類 kind の頼み（送った順）
  const calls = (kind) => sockets.flatMap((one) => one.sent).filter((message) => message.type === 'call' && message.kind === kind);
  const reply = (call, value) => tell({ type: 'reply', id: call.id, ok: true, value });
  // 画面の (x, y) を指で押す
  async function tap(node, x = 100, y = 100) {
    if (!node) throw new Error('押す物がありません');
    if (!node.disabled) node.dispatchEvent(new Event('click', { bubbles: true, detail: 1, clientX: x, clientY: y }));
    await settle();
  }
  async function type(node, text) { node.value = text; node.dispatchEvent(new Event('input', { bubbles: true })); await settle(); }
  const find = (selector) => document.querySelector(selector);
  const all = (selector) => document.querySelectorAll(selector);

  // 開く前の履歴（読み込み直したとき）
  const past = (list) => { entries.splice(0, entries.length, ...list); };

  return { open, past, storage, keys, advance, accept, tell, calls, reply, tap, type, find, all, socket, sockets, asked, left, agree: true, refusesPlay: false };
})();
