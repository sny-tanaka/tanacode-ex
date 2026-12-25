// 遠隔操作の、認証の前の画面（端末の登録とログインだけ）。tanacode の remote-login-page.ts の画面をもとにしています。
// - 画面の文言は、Mac の画面の言語で、データの要素（type="application/json"）に入れて渡す
// - 束縛の鍵（取り出せない P-256 の鍵）は、ホーム画面に置いた PWA の IndexedDB に置く（Safari と PWA は保存先が別。登録は PWA で行う）
// - 登録のコードは、URL のフラグメント（#pair=<コード>）で受けるか、打ってもらう（クエリには入れない。履歴・記録に残さない）
// - 束縛の鍵には、作ったパスキーの ID を添えて保存する。同じ名前のパスキーが並んでも、この端末のものだけでログインする
// - パスキーの challenge と束縛の鍵に署名させる文字列は同じもの（サーバーが出す「期限.乱数.HMAC」の文字列の UTF-8）
(() => {
  const M = JSON.parse(document.getElementById('messages').textContent);
  const $ = (id) => document.getElementById(id);
  const standalone = navigator.standalone === true || matchMedia('(display-mode: standalone)').matches;
  const b64u = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  const fromB64u = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((s.length + 3) % 4)), (c) => c.charCodeAt(0));
  const utf8 = (text) => new TextEncoder().encode(text);
  const status = (text) => { $('status').textContent = text; };
  const notice = (text) => { $('notice').textContent = text; $('notice').hidden = !text; };
  const error = (text) => { $('error').textContent = text; $('error').hidden = !text; };
  let hasKey = false;
  let current = '';
  // 出す段を 1 つだけにする（install: ホーム画面に追加 / pair: 登録 / number: 確認の数字 / login: ログイン / done: ログインした）
  function show(step) {
    current = step;
    for (const section of document.querySelectorAll('[data-step]')) section.hidden = section.dataset.step !== step;
    $('to-pair').hidden = step !== 'login';
    $('to-login').hidden = !(step === 'pair' && hasKey);
    status('');
  }

  async function post(path, body) {
    const res = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), credentials: 'same-origin' });
    if (!res.ok) {
      const { error } = await res.json().catch(() => ({}));
      throw Object.assign(new Error(String(res.status)), { unregistered: error === 'unregistered' });
    }
    return res.json();
  }
  // Mac で登録が解除された端末なら、端末に残した書きかけを消す
  const forgetIf = (failure) => { if (failure.unregistered) Kept.forget(localStorage); };

  function store(mode, act) {
    return new Promise((resolve, reject) => {
      const open = indexedDB.open('tanacode-ex-remote', 1);
      open.onupgradeneeded = () => open.result.createObjectStore('keys');
      open.onerror = () => reject(open.error);
      open.onsuccess = () => {
        const tx = open.result.transaction('keys', mode);
        const req = act(tx.objectStore('keys'));
        tx.oncomplete = () => resolve(req.result);
        tx.onerror = () => reject(tx.error);
      };
    });
  }

  // 束縛の鍵。登録のたびに作り直す。承認されるまでは pending に置き、承認されてから binding に移す
  async function newBindingKey() {
    const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign']);
    const jwk = await crypto.subtle.exportKey('jwk', pair.publicKey);
    const key = { privateKey: pair.privateKey, jwk: { x: jwk.x, y: jwk.y } };
    await store('readwrite', (s) => s.put(key, 'pending'));
    return key;
  }
  const adoptBindingKey = (key) => store('readwrite', (s) => { s.put(key, 'binding'); return s.delete('pending'); });
  const bindingKey = () => store('readonly', (s) => s.get('binding'));
  const pendingKey = () => store('readonly', (s) => s.get('pending'));
  const sign = async (key, text) => b64u(await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, key.privateKey, utf8(text)));

  async function pair() {
    status(M.pairing);
    const begun = await post('/api/pair/begin', { code: $('code').value.trim() });
    const name = $('name').value.trim();
    const label = name ? `tanacode-ex (${name})` : 'tanacode-ex';
    const cred = await navigator.credentials.create({
      publicKey: {
        challenge: utf8(begun.challenge),
        rp: { id: begun.rpId, name: 'tanacode-ex' },
        user: { id: fromB64u(begun.userId), name: label, displayName: label },
        pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
        authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
        attestation: 'none',
        timeout: 5 * 60 * 1000,
      },
    });
    const key = await newBindingKey();
    const finished = await post('/api/pair/finish', {
      pairingId: begun.pairingId,
      clientDataJSON: b64u(cred.response.clientDataJSON),
      attestationObject: b64u(cred.response.attestationObject),
      bindingX: key.jwk.x,
      bindingY: key.jwk.y,
      bindingSignature: await sign(key, begun.challenge),
      name,
    });
    // 前の登録のときの書きかけは引き継がない
    Kept.forget(localStorage);
    // 画面を閉じても、開き直したら続きから待てるように残す
    Object.assign(key, { requestId: finished.requestId, number: finished.number, credentialId: b64u(cred.rawId) });
    await store('readwrite', (s) => s.put(key, 'pending'));
    return waitApproval(key);
  }

  // 登録の受付の様子: 'pending'・'approved'・'rejected'・'gone'（受付が終わった）。通信の失敗は投げる
  async function pairState(key) {
    if (!key.requestId) return 'gone';
    try {
      return (await post('/api/pair/status', { requestId: key.requestId })).state;
    } catch (failure) {
      if (failure.message === '400') return 'gone';
      throw failure;
    }
  }

  // 確認の数字を出して、Mac で承認されるのを待つ
  async function waitApproval(key) {
    $('number').textContent = key.number;
    show('number');
    for (;;) {
      await new Promise((resolve) => setTimeout(resolve, 2000));
      let state;
      try {
        state = await pairState(key);
      } catch {
        // 通信が切れただけなら、数字を出したまま待ち続ける
        continue;
      }
      if (state === 'gone') throw new Error(state);
      if (state === 'approved') {
        await adoptBindingKey(key);
        hasKey = true;
        notice(M.approved);
        return show('login');
      }
      if (state === 'rejected') {
        error(M.rejected);
        return show('pair');
      }
    }
  }

  // 承認の結果を読みそこねたときは、鍵が pending に残る。先にそれで試し、通ったら binding に移す。
  // まだ承認されていなければ、確認の数字に戻って待つ。サーバーが断り（400）、承認も受けていないときだけ pending を捨てて、binding で試す
  async function login() {
    const pending = await pendingKey();
    if (pending && await pairState(pending) === 'pending') return waitApproval(pending);
    const key = await bindingKey();
    if (!pending && !key) return error(M.noKey);
    status(M.loggingIn);
    if (pending) {
      try {
        await loginWith(pending);
        await adoptBindingKey(pending);
        return done();
      } catch (failure) {
        if (failure.message !== '400' || await pairState(pending) === 'approved') throw failure;
        await store('readwrite', (s) => s.delete('pending'));
        if (!key) throw failure;
      }
    }
    const credentialId = await loginWith(key);
    // 以前のバージョンで登録した鍵には ID が無い。ログインできたパスキーを覚える
    if (!key.credentialId) await store('readwrite', (s) => s.put({ ...key, credentialId }, 'binding'));
    done();
  }

  function done() {
    show('done');
    location.replace(Place.app(location.hash));
  }

  async function loginWith(key) {
    const begun = await post('/api/login/begin', {});
    const cred = await navigator.credentials.get({
      publicKey: { challenge: utf8(begun.challenge), rpId: begun.rpId, allowCredentials: key.credentialId ? [{ type: 'public-key', id: fromB64u(key.credentialId) }] : [], userVerification: 'required', timeout: 5 * 60 * 1000 },
    });
    const r = cred.response;
    const credentialId = b64u(cred.rawId);
    await post('/api/login/finish', {
      challenge: begun.challenge,
      credentialId,
      clientDataJSON: b64u(r.clientDataJSON),
      authenticatorData: b64u(r.authenticatorData),
      signature: b64u(r.signature),
      bindingSignature: await sign(key, begun.challenge),
    }).catch((failure) => {
      // ほかの端末のパスキーを選んだだけかもしれないので、この端末のものとわかっているときだけ
      if (key.credentialId) forgetIf(failure);
      throw failure;
    });
    return credentialId;
  }

  const showStart = () =>
    Promise.all([bindingKey(), pendingKey()])
      .then(([key, pending]) => {
        hasKey = Boolean(key || pending);
        show(hasKey ? 'login' : 'pair');
      })
      .catch(() => show('pair'));
  const setBusy = (busy) => {
    $('login').disabled = $('pair').disabled = busy || blocked;
    $('to-pair').disabled = $('to-login').disabled = busy;
  };
  const run = (fn) => () => {
    notice('');
    error('');
    setBusy(true);
    return fn()
      .catch(async () => {
        status('');
        if (current === 'number') await showStart();
        error(M.failed);
      })
      .finally(() => setBusy(false));
  };
  const text = { title: 'title', 'install-title': 'installTitle', 'install-lead': 'installLead', 'install-1': 'installStep1', 'install-2': 'installStep2', 'install-3': 'installStep3',
    'login-title': 'loginTitle', 'login-lead': 'loginLead', login: 'login', 'pair-title': 'pairTitle', 'pair-lead': 'pairLead', 'code-label': 'code', 'name-label': 'name', pair: 'pair',
    'number-title': 'numberTitle', 'number-lead': 'numberLead', waiting: 'waiting', 'logged-in': 'loggedIn', 'logged-in-lead': 'loggedInLead', 'to-pair': 'repair', 'to-login': 'backToLogin' };
  for (const [id, key] of Object.entries(text)) $(id).textContent = M[key];
  $('name').placeholder = M.namePlaceholder;
  // iPhone・iPad の Safari のままでは、登録もログインもさせない（束縛の鍵が Safari の側にでき、ホーム画面の PWA から使えないため）
  const ios = /iPad|iPhone|iPod/.test(navigator.userAgent) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  const blocked = ios && !standalone;
  $('login').disabled = $('pair').disabled = blocked;
  const fragment = new URLSearchParams(location.hash.slice(1)).get('pair');
  if (fragment) $('code').value = fragment;
  // ホーム画面から開き直すとコードは引き継がれないので、控えられるように出す
  $('install-code').textContent = fragment ? M.installCode.replace('{code}', fragment) : '';
  $('login').addEventListener('click', run(login));
  $('pair').addEventListener('click', run(pair));
  $('to-pair').addEventListener('click', () => { notice(''); error(''); show('pair'); });
  $('to-login').addEventListener('click', () => { notice(''); error(''); show('login'); });
  // ログインの画面に移された理由が、登録の解除かもしれない
  if (Kept.any(localStorage)) post('/api/ticket/begin', {}).catch(forgetIf);
  if (blocked) show('install');
  else {
    showStart().then(async () => {
      // 承認を待つ間に画面が閉じていたら、確認の数字に戻る
      const pending = await pendingKey();
      if (pending && await pairState(pending) === 'pending' && current === 'login') await run(() => waitApproval(pending))();
    }).catch(() => {});
  }
})();
