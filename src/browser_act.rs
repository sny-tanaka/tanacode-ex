//! 内蔵ブラウザの操作（クリック・入力など）で使う、ページに送る式とキーの表。
//!
//! tanacode は Electron の画面にブラウザを置いていたので、利用者の入力を奪わないよう、多くを JavaScript のクリックで済ませていました。
//! tanacode-ex も、いつも CDP の `Input`（本物のマウスとキー）で押します（ページの作りに左右されにくいため）。

use serde_json::{Value, json};

/// マウスと一緒に押すキー（CDP の modifiers のビット）。
pub(crate) fn modifiers(args: &Value) -> Result<i64, String> {
    let mut bits = 0;
    for key in args["modifiers"].as_array().into_iter().flatten() {
        bits |= match key.as_str().unwrap_or("") {
            "alt" => 1,
            "control" => 2,
            "meta" => 4,
            "shift" => 8,
            other => {
                return Err(format!(
                    "{other} という修飾キーはありません（shift・control・alt・meta）。"
                ));
            }
        };
    }
    Ok(bits)
}

/// 画面の大きさの決め方（CDP の `Emulation.setDeviceMetricsOverride`）。0 は「変えない」。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Viewport {
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    /// スマホとして振る舞う（タッチ・meta viewport）。
    pub mobile: bool,
}

/// set_viewport の device で選べる機種: 名前・幅・高さ（画面全体の CSS px）・画素密度。
pub(crate) const DEVICES: &[(&str, f64, f64, f64)] = &[
    ("iPhone SE", 375.0, 667.0, 2.0),
    ("iPhone 14", 390.0, 844.0, 3.0),
    ("iPhone 15", 393.0, 852.0, 3.0),
    ("iPhone 15 Pro Max", 430.0, 932.0, 3.0),
    ("iPhone 16 Pro", 402.0, 874.0, 3.0),
    ("iPhone 16 Pro Max", 440.0, 956.0, 3.0),
    ("Pixel 7", 412.0, 915.0, 2.625),
    ("Galaxy S24", 360.0, 780.0, 3.0),
    ("iPad mini", 768.0, 1024.0, 2.0),
    ("iPad Pro 11", 834.0, 1194.0, 2.0),
];

/// スマホの幅（CSS px）。set_viewport の width の mobile と、人のツールバーの「スマホ」。
pub(crate) const PHONE_WIDTH: f64 = 390.0;
/// タブレットの幅（CSS px）。set_viewport の width の tablet と、人のツールバーの「タブレット」。
pub(crate) const TABLET_WIDTH: f64 = 768.0;

/// 人がブラウザのツールバーで選ぶページの幅（tanacode の「全幅・スマホ・タブレット」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageWidth {
    Full,
    Phone,
    Tablet,
}

impl PageWidth {
    pub(crate) const ALL: [Self; 3] = [Self::Full, Self::Phone, Self::Tablet];

    /// スマホとやり取りする名前。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Phone => "phone",
            Self::Tablet => "tablet",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|width| width.id() == id)
    }

    /// この幅の画面の大きさ（全幅は元の大きさ。スマホとタブレットは幅だけを変える。set_viewport の width の
    /// full・mobile・tablet と同じ値）。
    pub(crate) fn viewport(self) -> Option<Viewport> {
        let width = match self {
            Self::Full => return None,
            Self::Phone => PHONE_WIDTH,
            Self::Tablet => TABLET_WIDTH,
        };
        Some(Viewport {
            width,
            height: 0.0,
            scale: 0.0,
            mobile: false,
        })
    }

    /// 今の画面の大きさが、選べる幅のどれか（エージェントが機種や数で決めた、どれでもない大きさなら None）。
    pub(crate) fn of(viewport: Option<Viewport>) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|width| width.viewport() == viewport)
    }
}

/// この大きさに当たる機種の名前（set_viewport の device の既定の値のままのときだけ）。
pub(crate) fn device_name(viewport: &Viewport) -> Option<&'static str> {
    DEVICES
        .iter()
        .find(|(_, width, height, scale)| {
            viewport.width == *width
                && viewport.height == *height
                && viewport.scale == *scale
                && viewport.mobile
        })
        .map(|device| device.0)
}

const SIZE_RANGE: std::ops::RangeInclusive<f64> = 100.0..=4000.0;
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.5..=5.0;

fn in_range(
    args: &Value,
    key: &str,
    range: &std::ops::RangeInclusive<f64>,
) -> Result<Option<f64>, String> {
    match &args[key] {
        Value::Null => Ok(None),
        value => match value.as_f64() {
            Some(n) if range.contains(&n) => Ok(Some(n)),
            _ => Err(format!(
                "{key} は {} から {} の数値を指定してください。",
                range.start(),
                range.end()
            )),
        },
    }
}

/// set_viewport の引数を読みます。`None` は元の大きさ（全幅）に戻すこと。
pub(crate) fn viewport(args: &Value) -> Result<Option<Viewport>, String> {
    if let Some(name) = args["device"].as_str() {
        let (_, width, height, scale) =
            DEVICES
                .iter()
                .find(|device| device.0 == name)
                .ok_or_else(|| {
                    let names: Vec<_> = DEVICES.iter().map(|device| device.0).collect();
                    format!("{name} という機種はありません（{}）。", names.join("・"))
                })?;
        return Ok(Some(Viewport {
            width: *width,
            height: *height,
            scale: in_range(args, "deviceScaleFactor", &SCALE_RANGE)?.unwrap_or(*scale),
            mobile: args["mobile"].as_bool().unwrap_or(true),
        }));
    }
    let width = match &args["width"] {
        Value::String(name) => match name.as_str() {
            "full" => return Ok(None),
            "mobile" => PHONE_WIDTH,
            "tablet" => TABLET_WIDTH,
            other => match other.trim().parse::<f64>() {
                Ok(n) => n,
                Err(_) => {
                    return Err(format!(
                        "width の {other} は読めません（full・mobile・tablet または数値）。"
                    ));
                }
            },
        },
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        _ => return Err("device か width を指定してください。".to_owned()),
    };
    if !SIZE_RANGE.contains(&width) {
        return Err(format!(
            "width は {} から {} の数値を指定してください。",
            SIZE_RANGE.start(),
            SIZE_RANGE.end()
        ));
    }
    Ok(Some(Viewport {
        width,
        height: in_range(args, "height", &SIZE_RANGE)?.unwrap_or(0.0),
        scale: in_range(args, "deviceScaleFactor", &SCALE_RANGE)?.unwrap_or(0.0),
        mobile: args["mobile"].as_bool().unwrap_or(false),
    }))
}

/// throttle の network で選べる回線（Chrome DevTools の「Slow 3G」「3G」「Fast 4G」と同じ値）。
pub(crate) const NETWORK_PRESETS: &[&str] = &["slow-3g", "3g", "4g", "offline"];

/// `Network.emulateNetworkConditions` に渡す値。off は元に戻す。
pub(crate) fn network(name: &str) -> Result<Value, String> {
    // 遅れはミリ秒、速さはバイト毎秒。
    let (latency, download, upload, offline) = match name {
        "off" => (0.0, -1.0, -1.0, false),
        "slow-3g" => (2000.0, 500_000.0 / 8.0 * 0.8, 500_000.0 / 8.0 * 0.8, false),
        "3g" => (562.5, 1_600_000.0 / 8.0 * 0.9, 750_000.0 / 8.0 * 0.9, false),
        "4g" => (
            165.0,
            9_000_000.0 / 8.0 * 0.9,
            1_500_000.0 / 8.0 * 0.9,
            false,
        ),
        "offline" => (0.0, -1.0, -1.0, true),
        other => {
            return Err(format!(
                "{other} という回線はありません（off・{}）。",
                NETWORK_PRESETS.join("・")
            ));
        }
    };
    Ok(json!({
        "offline": offline,
        "latency": latency,
        "downloadThroughput": download,
        "uploadThroughput": upload
    }))
}

/// 指の位置。2 本なら、横に `gap` 離して並べます。
pub(crate) fn fingers((x, y): (f64, f64), count: usize, gap: f64) -> Vec<(f64, f64)> {
    if count == 2 {
        vec![(x - gap / 2.0, y), (x + gap / 2.0, y)]
    } else {
        vec![(x, y)]
    }
}

/// 1Password から入れる、ユーザー名とパスワードのほかの欄。
pub(crate) struct ExtraFill {
    /// 結果に書く名前。
    pub label: String,
    pub selector: String,
    pub value: String,
    /// 隠す欄の値（パスワードの欄でない欄に入れたら、文字のまま見えるものとして読み取りを止める）。
    pub secret: bool,
    /// selector が値の文字数と同じ数の欄に当たれば、1 文字ずつ入れる（1 桁ずつ分かれたワンタイムパスワード）。
    pub split: bool,
}

/// 1Password の値を入れる先。
pub(crate) struct FillTarget {
    pub username_selector: Option<String>,
    pub password_selector: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub extra: Vec<ExtraFill>,
    /// 入れてよいページのオリジン（1Password を待つ間に移っていたら入れない）。
    pub origin: String,
}

/// 二段階認証のコードの欄に見える、id・name・data-testid・autocomplete の語（パスワードを入れない）。
pub(crate) const CODE_FIELD_WORDS: &str = "/code|otp|totp|security|2fa|mfa|one-?time|verif/i";

/// 欄を見つけて値を入れる式（tanacode の fillScript と同じ）。ページとは別の JavaScript の世界で動かします。
/// 値は欄に入れるだけで、結果には返しません（返すのは、入れた欄の名前か、入れられなかった訳）。
/// いちばん外の文書の欄だけに入れ、入れられない欄が 1 つでもあれば、どれにも入れません。
pub(crate) fn fill_script(target: &FillTarget) -> String {
    let values = json!({ "u": target.username, "p": target.password });
    let selectors = json!({ "u": target.username_selector, "p": target.password_selector });
    let extra: Vec<Value> = target
        .extra
        .iter()
        .map(|e| json!({ "l": e.label, "s": e.selector, "v": e.value, "secret": e.secret, "split": e.split }))
        .collect();
    let origin = json!(target.origin);
    let extra = json!(extra);
    format!(
        r#"(() => {{
  if (location.origin !== {origin}) return {{ error: 'the page changed' }};
  const values = {values};
  const sel = {selectors};
  const extra = {extra};
  const shown = (el) => {{ const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden'; }};
  const name = (e) => e.tagName.toLowerCase() + (e.id ? '#' + e.id : '') + (e.name ? '[name="' + e.name + '"]' : '');
  const codeLike = (el) => [el.id, el.getAttribute('name'), el.getAttribute('data-testid'), el.getAttribute('autocomplete')].some((v) => v && {CODE_FIELD_WORDS}.test(v));
  const pick = (s) => {{ try {{ return document.querySelector(s); }} catch (e) {{ return {{ error: 'bad selector: ' + s }}; }} }};
  let pass = null, user = null;
  if (values.p !== null || sel.p) {{
    if (sel.p) pass = pick(sel.p);
    else {{
      const visible = [...document.querySelectorAll('input[type=password]')].filter(shown);
      pass = visible.find((el) => !codeLike(el)) || null;
      if (!pass && visible.length > 0) return {{ error: name(visible[0]) + ' は二段階認証のコードの欄に見えるので、パスワードを入れませんでした。ワンタイムパスワードは oneTimePasswordSelector で入れてください' }};
    }}
    if (pass && pass.error) return {{ error: pass.error }};
    if (!pass) return {{ error: sel.p ? sel.p + ' に当たる要素がありません' : 'ページに見えているパスワードの欄がありません' }};
    if (pass.tagName !== 'INPUT' || pass.type !== 'password') return {{ error: name(pass) + ' はパスワードの欄（<input type=password>）ではありません' }};
  }}
  if (sel.u) {{
    user = pick(sel.u);
    if (user && user.error) return {{ error: user.error }};
    if (!user) return {{ error: sel.u + ' に当たる要素がありません' }};
  }} else if (values.u !== null) {{
    const scope = (pass && pass.form) || document;
    const inputs = [...scope.querySelectorAll('input')].filter((el) => shown(el) && /^(text|email|tel|)$/.test(el.getAttribute('type') || ''));
    user = inputs.find((el) => /username|email/.test(el.autocomplete || '')) ||
      (pass ? inputs.filter((el) => el.compareDocumentPosition(pass) & Node.DOCUMENT_POSITION_FOLLOWING).pop() : inputs[0]) || null;
  }}
  if (user && (user.tagName !== 'INPUT' || user.type === 'password' || user.type === 'hidden')) return {{ error: name(user) + ' はユーザー名の欄ではありません' }};
  for (const el of [user, pass]) if (el && el.disabled) return {{ error: name(el) + ' は使えない状態です' }};
  const groups = [];
  for (const e of extra) {{
    let els;
    try {{ els = [...document.querySelectorAll(e.s)]; }} catch (err) {{ return {{ error: 'bad selector: ' + e.s }}; }}
    if (els.length === 0) return {{ error: e.s + ' に当たる要素がありません' }};
    for (const el of els) {{
      if (!(el.tagName === 'INPUT' && !/^(hidden|file|checkbox|radio|submit|button|image|reset)$/.test(el.type)) && el.tagName !== 'TEXTAREA') return {{ error: name(el) + ' は ' + e.l + ' を入れる欄ではありません' }};
      if (el.disabled) return {{ error: name(el) + ' は使えない状態です' }};
    }}
    if (els.length === 1) groups.push({{ e, els, parts: [e.v] }});
    else if (e.split && els.length === e.v.length) groups.push({{ e, els, parts: [...e.v] }});
    else return {{ error: e.s + ' は ' + els.length + ' 個の要素に当たります（1 つの欄' + (e.split ? 'か、コードの 1 文字ずつの欄' : '') + 'に当たるセレクタを渡してください）' }};
  }}
  const put = (el, value) => {{
    el.focus();
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
    el.dispatchEvent(new InputEvent('input', {{ bubbles: true, composed: true, inputType: 'insertReplacementText' }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }};
  const filled = [];
  const keep = [];
  if (user && values.u !== null) {{ put(user, values.u); filled.push({{ field: 'ユーザー名', element: name(user) }}); }}
  if (pass && values.p !== null) {{ put(pass, values.p); filled.push({{ field: 'パスワード', element: name(pass) }}); keep.push(pass); }}
  if (pass) pass.blur();
  for (const g of groups) {{
    g.els.forEach((el, i) => put(el, g.parts[i]));
    g.els[g.els.length - 1].blur();
    if (g.e.secret) keep.push(...g.els);
    filled.push({{ field: g.e.l, element: g.els.length === 1 ? name(g.els[0]) : name(g.els[0]) + ' からの ' + g.els.length + ' 個の欄' }});
  }}
  window.__tanacodeFilled = [...(window.__tanacodeFilled || []).filter((el) => el.isConnected), ...keep];
  return {{ filled }};
}})()"#
    )
}

/// 入れたパスワード・隠す欄が、文字のまま見える形（type が password でない）で、値が残っているか（fill_script と同じ世界で動かす）。
pub(crate) const CHECK_FILLED_SCRIPT: &str = "(() => (window.__tanacodeFilled || []).some((el) => el.isConnected && el.type !== 'password' && el.value !== ''))()";

/// 同じオリジンの iframe の中へ降りて確かめる段の上限（tanacode の FRAMES と同じ 5 段）。
pub(crate) const FRAME_DEPTH: u32 = 5;

/// [`frame_at_script`] が、入れ子が上限より深いときに返す印。
pub(crate) const FRAME_TOO_DEEP: &str = "too-deep";

/// 見えている所の (x, y) が、別オリジンの iframe の中か（tanacode の pointAt の __hit と同じ考え）。ページとは
/// 別の世界（`Page.createIsolatedWorld`。1Password の値を入れる所と同じ）で動かし、ページのスクリプトに答えを
/// 書き換えさせない。同じオリジンの iframe は中へ降りて（[`FRAME_DEPTH`] 段まで）確かめ、中の見えない（別オリジン・
/// sandbox の）iframe に当たったら、その iframe の要素を返す（呼ぶ側が、そのフレームの今の URL を CDP で調べる）。
/// そうでなければ `null`、上限より深ければ [`FRAME_TOO_DEEP`] を返します。
pub(crate) fn frame_at_script(x: f64, y: f64) -> String {
    format!(
        r#"(() => {{
  let doc = document, x = {x}, y = {y};
  for (let depth = 0; depth < {FRAME_DEPTH}; depth++) {{
    const el = doc.elementFromPoint(x, y);
    if (!el || !/^(IFRAME|FRAME)$/.test(el.tagName)) return null;
    let inner = null;
    try {{ inner = el.contentDocument; }} catch (e) {{}}
    if (!inner) return el;
    const r = el.getBoundingClientRect();
    x -= r.left + el.clientLeft;
    y -= r.top + el.clientTop;
    doc = inner;
  }}
  return '{FRAME_TOO_DEEP}';
}})()"#
    )
}

/// 要素を探して見える所まで動かし、真ん中の位置（ページの左上からの CSS px）を返す式。
/// 見えている最初のものを選び、開いた shadow DOM と、同じオリジンの iframe の中も探します。
pub(crate) fn locate_script(selector: &str) -> String {
    format!(
        r#"(() => {{
  const selector = {selector};
  const visible = (el) => {{
    const r = el.getBoundingClientRect();
    const style = el.ownerDocument.defaultView.getComputedStyle(el);
    return r.width > 0 && r.height > 0 && style.visibility !== 'hidden' && style.display !== 'none';
  }};
  const search = (root) => {{
    let found;
    try {{ found = root.querySelectorAll(selector); }} catch (e) {{ return {{ invalid: String(e.message || e) }}; }}
    for (const el of found) if (visible(el)) return el;
    for (const el of root.querySelectorAll('*')) {{
      let inner = null;
      if (el.shadowRoot) inner = search(el.shadowRoot);
      else if (el.tagName === 'IFRAME') {{ try {{ if (el.contentDocument) inner = search(el.contentDocument); }} catch (e) {{}} }}
      if (inner) return inner;
    }}
    return null;
  }};
  const el = search(document);
  if (!el) return {{ missing: true }};
  if (el.invalid) return el;
  el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
  const r = el.getBoundingClientRect();
  let x = r.left + r.width / 2, y = r.top + r.height / 2;
  for (let w = el.ownerDocument.defaultView; w.frameElement; w = w.parent) {{
    const f = w.frameElement.getBoundingClientRect();
    x += f.left + w.frameElement.clientLeft;
    y += f.top + w.frameElement.clientTop;
  }}
  return {{ x, y, left: x - r.width / 2, top: y - r.height / 2, width: r.width, height: r.height, scrollX, scrollY }};
}})()"#,
        selector = serde_json::to_string(selector).unwrap_or_default()
    )
}

/// セレクタに当たる file の input（隠れていてもよい。開いた shadow DOM と同じオリジンの iframe の中も探す）を返す式。無ければ null。
pub(crate) fn file_input_script(selector: &str) -> String {
    format!(
        r#"(() => {{
  const selector = {selector};
  const search = (root) => {{
    let found;
    try {{ found = root.querySelectorAll(selector); }} catch (e) {{ return null; }}
    for (const el of found) if (el.tagName === 'INPUT' && el.type === 'file') return el;
    for (const el of root.querySelectorAll('*')) {{
      let inner = null;
      if (el.shadowRoot) inner = search(el.shadowRoot);
      else if (el.tagName === 'IFRAME') {{ try {{ if (el.contentDocument) inner = search(el.contentDocument); }} catch (e) {{}} }}
      if (inner) return inner;
    }}
    return null;
  }};
  return search(document);
}})()"#,
        selector = serde_json::to_string(selector).unwrap_or_default()
    )
}

/// 要素の HTML・位置と大きさ・計算されたスタイルを読む式（10 個まで）。
pub(crate) fn inspect_script(selector: &str, properties: &[String]) -> String {
    const DEFAULT: [&str; 16] = [
        "display",
        "position",
        "width",
        "height",
        "margin",
        "padding",
        "color",
        "background-color",
        "font-family",
        "font-size",
        "font-weight",
        "border",
        "z-index",
        "opacity",
        "visibility",
        "overflow",
    ];
    let properties: Vec<&str> = if properties.is_empty() {
        DEFAULT.to_vec()
    } else {
        properties.iter().map(String::as_str).collect()
    };
    format!(
        r#"(() => {{
  const selector = {selector}, properties = {properties};
  let found;
  try {{ found = [...document.querySelectorAll(selector)]; }} catch (e) {{ return {{ invalid: String(e.message || e) }}; }}
  return {{ count: found.length, elements: found.slice(0, 10).map((el) => {{
    const r = el.getBoundingClientRect();
    const style = getComputedStyle(el);
    const html = el.outerHTML;
    return {{
      html: html.length > 2000 ? html.slice(0, 2000) + '…' : html,
      rect: {{ x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) }},
      styles: Object.fromEntries(properties.map((p) => [p, style.getPropertyValue(p)])),
    }};
  }}) }};
}})()"#,
        selector = serde_json::to_string(selector).unwrap_or_default(),
        properties = serde_json::to_string(&properties).unwrap_or_default()
    )
}

/// アクセシビリティツリー（`Accessibility.getFullAXTree` の nodes）を、字下げした一覧にします。
/// 無視されたものや、名前の無い入れ物（generic など）は飛ばし、その子を一つ浅く並べます。
pub(crate) fn ax_outline(nodes: &[Value]) -> String {
    use std::collections::HashMap;
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
        .collect();
    let Some(root) = nodes.iter().find(|node| node.get("parentId").is_none()) else {
        return String::new();
    };
    let mut lines = Vec::new();
    let mut stack: Vec<(&Value, usize)> = vec![(root, 0)];
    while let Some((node, depth)) = stack.pop() {
        let role = node["role"]["value"].as_str().unwrap_or("");
        let name = node["name"]["value"].as_str().unwrap_or("").trim();
        let skip = node["ignored"] == true
            || (name.is_empty()
                && matches!(
                    role,
                    "generic" | "none" | "GenericContainer" | "LineBreak" | "InlineTextBox" | ""
                ))
            || role == "InlineTextBox";
        let child_depth = if skip { depth } else { depth + 1 };
        if !skip {
            let mut line = format!("{}{role}", "  ".repeat(depth));
            if !name.is_empty() {
                let name: String = name.chars().take(200).collect();
                line.push_str(&format!(" \"{name}\""));
            }
            for property in node["properties"].as_array().into_iter().flatten() {
                let key = property["name"].as_str().unwrap_or("");
                if matches!(
                    key,
                    "checked"
                        | "disabled"
                        | "expanded"
                        | "selected"
                        | "level"
                        | "pressed"
                        | "required"
                ) {
                    line.push_str(&format!(" {key}={}", property["value"]["value"]));
                }
            }
            if let Some(value) = node["value"]["value"].as_str().filter(|v| !v.is_empty()) {
                line.push_str(&format!(" value=\"{value}\""));
            }
            lines.push(line);
        }
        let children: Vec<_> = node["childIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| by_id.get(id.as_str()?).copied())
            .collect();
        for child in children.into_iter().rev() {
            stack.push((child, child_depth));
        }
    }
    lines.join("\n")
}

/// フォーカスのある欄の文字を、全部選ぶ式（このあと Backspace で消します）。
pub(crate) const SELECT_ALL_SCRIPT: &str = r#"(() => {
  let el = document.activeElement;
  while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
  if (!el) return { field: false };
  if (typeof el.select === 'function') { el.select(); return { field: true }; }
  if (el.isContentEditable) {
    const range = document.createRange();
    range.selectNodeContents(el);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    return { field: true };
  }
  return { field: false };
})()"#;

/// 見えている広さ（ホイールを回す位置に使います）。
pub(crate) const VIEWPORT_SCRIPT: &str = "({ width: innerWidth, height: innerHeight })";

/// 待つ条件が満たされたかを返す式（`{ done: true }`）。
pub(crate) fn wait_script(selector: Option<&str>, text: Option<&str>, state: &str) -> String {
    let selector = serde_json::to_string(&selector).unwrap_or_default();
    let text = serde_json::to_string(&text).unwrap_or_default();
    let state = serde_json::to_string(state).unwrap_or_default();
    format!(
        r#"(() => {{
  const selector = {selector}, text = {text}, state = {state};
  let present = false, shown = false;
  if (selector) {{
    for (const el of document.querySelectorAll(selector)) {{
      present = true;
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden') {{ shown = true; break; }}
    }}
  }} else {{
    present = document.documentElement.textContent.includes(text);
    shown = (document.body ? document.body.innerText : '').includes(text);
  }}
  const done = state === 'attached' ? present : state === 'hidden' ? !shown : shown;
  return {{ done }};
}})()"#
    )
}

/// キーの名前から、CDP の `Input.dispatchKeyEvent` に渡す中身（key・code・keyCode・打つ文字）を作ります。
pub(crate) fn key_event(name: &str) -> Result<Value, String> {
    let named = |code: &str, key_code: i64, text: &str| json!({ "key": name, "code": code, "windowsVirtualKeyCode": key_code, "text": text });
    let event = match name {
        "Enter" => named("Enter", 13, "\r"),
        "Tab" => named("Tab", 9, ""),
        "Escape" => named("Escape", 27, ""),
        "Backspace" => named("Backspace", 8, ""),
        "Delete" => named("Delete", 46, ""),
        "Insert" => named("Insert", 45, ""),
        "ArrowUp" => named("ArrowUp", 38, ""),
        "ArrowDown" => named("ArrowDown", 40, ""),
        "ArrowLeft" => named("ArrowLeft", 37, ""),
        "ArrowRight" => named("ArrowRight", 39, ""),
        "Home" => named("Home", 36, ""),
        "End" => named("End", 35, ""),
        "PageUp" => named("PageUp", 33, ""),
        "PageDown" => named("PageDown", 34, ""),
        " " | "Space" => {
            json!({ "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "text": " " })
        }
        "NumpadAdd" => named("NumpadAdd", 107, "+"),
        "NumpadSubtract" => named("NumpadSubtract", 109, "-"),
        "NumpadMultiply" => named("NumpadMultiply", 106, "*"),
        "NumpadDivide" => named("NumpadDivide", 111, "/"),
        "NumpadDecimal" => named("NumpadDecimal", 110, "."),
        "NumpadEnter" => named("NumpadEnter", 13, "\r"),
        _ => {
            if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<i64>().ok())
                && (1..=24).contains(&n)
            {
                named(name, 111 + n, "")
            } else if let Some(d) = name
                .strip_prefix("Numpad")
                .and_then(|d| d.parse::<i64>().ok())
                && (0..=9).contains(&d)
            {
                json!({ "key": d.to_string(), "code": name, "windowsVirtualKeyCode": 96 + d, "text": d.to_string() })
            } else {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => {
                        let upper = c.to_ascii_uppercase();
                        let (code, key_code) = if c.is_ascii_alphabetic() {
                            (format!("Key{upper}"), upper as i64)
                        } else if c.is_ascii_digit() {
                            (format!("Digit{c}"), c as i64)
                        } else {
                            (String::new(), 0)
                        };
                        json!({ "key": name, "code": code, "windowsVirtualKeyCode": key_code, "text": name })
                    }
                    _ => {
                        return Err(format!(
                            "{name} というキーはありません（Enter・Tab・Escape・ArrowDown・a・F5 など）。"
                        ));
                    }
                }
            }
        }
    };
    Ok(event)
}

// ---------------------------------------------------------------- 人が要素を選ぶ（ツールバーの「要素を選ぶ」）

/// 人がページの要素を 1 つ選ぶ間に、ページに差し込む式（tanacode の pickerScript と同じ）。
/// 乗せた要素を `accent` の枠と名前の札で示し、クリックした要素の情報を返します（Esc で null）。
/// 選んでいる間は、ページのクリックの処理を動かしません。`accent`・`on_accent` は `#rrggbb`（ページからは
/// アプリの色を読めないので埋め込む。枠の中の塗りは、下のページが見えるよう 15% の半透明）。
pub(crate) fn picker_script(accent: &str, on_accent: &str) -> String {
    PICKER_SCRIPT
        .replace("{accent}", accent)
        .replace("{on_accent}", on_accent)
        .replace("{text_max}", &PICK_TEXT_MAX.to_string())
        .replace("{html_max}", &PICK_HTML_MAX.to_string())
}

const PICKER_SCRIPT: &str = r#"(() => new Promise((resolve) => {
  window.__tanacodePickCancel?.();
  const box = document.createElement('div');
  const label = document.createElement('div');
  Object.assign(box.style, { position: 'fixed', zIndex: 2147483647, pointerEvents: 'none', border: '1.5px solid {accent}', background: '{accent}26', borderRadius: '3px', display: 'none' });
  Object.assign(label.style, { position: 'fixed', zIndex: 2147483647, pointerEvents: 'none', padding: '2px 6px', borderRadius: '4px', background: '{accent}', color: '{on_accent}', font: '11px/1.5 Menlo, monospace', whiteSpace: 'nowrap', display: 'none' });
  document.documentElement.append(box, label);
  const name = (el) => {
    let s = el.tagName.toLowerCase();
    if (el.id) return s + '#' + CSS.escape(el.id);
    const classes = [...el.classList].filter((c) => !/^(css|sc|jsx)-|[0-9a-f]{5,}/i.test(c)).slice(0, 2);
    if (classes.length) s += '.' + classes.map((c) => CSS.escape(c)).join('.');
    const parent = el.parentElement;
    if (parent) {
      const same = [...parent.children].filter((c) => c.tagName === el.tagName);
      if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(el) + 1) + ')';
    }
    return s;
  };
  const selectorOf = (el) => {
    const parts = [];
    for (let e = el; e && e.nodeType === 1 && e !== document.documentElement && parts.length < 6; e = e.parentElement) {
      parts.unshift(name(e));
      if (e.id || e === document.body) break;
    }
    return parts.join(' > ');
  };
  let current = null;
  const show = (el) => {
    current = el;
    const r = el.getBoundingClientRect();
    Object.assign(box.style, { display: 'block', left: r.left + 'px', top: r.top + 'px', width: r.width + 'px', height: r.height + 'px' });
    label.textContent = name(el) + '  ' + Math.round(r.width) + '×' + Math.round(r.height);
    Object.assign(label.style, { display: 'block', left: Math.max(0, r.left) + 'px', top: (r.top > 22 ? r.top - 22 : r.bottom + 4) + 'px' });
  };
  const block = (e) => { e.preventDefault(); e.stopPropagation(); };
  const move = (e) => {
    const el = document.elementFromPoint(e.clientX, e.clientY);
    if (el && el !== box && el !== label) show(el);
  };
  const cleanup = () => {
    removeEventListener('mousemove', move, true);
    for (const t of ['mousedown', 'mouseup', 'pointerdown', 'pointerup']) removeEventListener(t, block, true);
    removeEventListener('click', click, true);
    removeEventListener('keydown', key, true);
    box.remove();
    label.remove();
    delete window.__tanacodePickCancel;
  };
  const click = (e) => {
    block(e);
    const el = current || e.target;
    cleanup();
    const r = el.getBoundingClientRect();
    resolve({
      url: location.href,
      selector: selectorOf(el),
      text: (el.innerText || '').replace(/\s+/g, ' ').trim().slice(0, {text_max}),
      html: el.outerHTML.length > {html_max} ? el.outerHTML.slice(0, {html_max}) + '…' : el.outerHTML,
      rect: { x: r.left, y: r.top, width: r.width, height: r.height },
      viewport: { width: innerWidth, height: innerHeight },
    });
  };
  const key = (e) => {
    if (e.key !== 'Escape') return;
    block(e);
    cleanup();
    resolve(null);
  };
  window.__tanacodePickCancel = () => { cleanup(); resolve(null); };
  addEventListener('mousemove', move, true);
  for (const t of ['mousedown', 'mouseup', 'pointerdown', 'pointerup']) addEventListener(t, block, true);
  addEventListener('click', click, true);
  addEventListener('keydown', key, true);
}))()"#;

/// 選ぶのをやめる式（選んでいる途中のページに送る。選んでいなければ何もしない）。
pub(crate) const CANCEL_PICKER_SCRIPT: &str = "window.__tanacodePickCancel?.()";

/// 選んだ要素の文字と HTML の長さの上限（字の数。tanacode と同じ）。ページの式が書き換えられても、
/// 読むときにもう一度この長さで切ります。
const PICK_TEXT_MAX: usize = 300;
const PICK_HTML_MAX: usize = 1500;
/// URL とセレクタの長さの上限（字の数。入力欄に巨大な文を入れないため）。
const PICK_LINE_MAX: usize = 500;
/// 選んだ要素の画像を切り出すときに、まわりに足す余白（CSS px。tanacode と同じ）。
const PICK_PAD: f64 = 8.0;

/// 人が選んだ要素。値はページの中で作られる（ページの式が書き換えられる）ので、読むときに 1 行にそろえ、
/// 制御文字を消し、長さを切ります。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PickedElement {
    pub url: String,
    pub selector: String,
    /// 見えている文字（1 行。空のこともある）。
    pub text: String,
    /// 要素の HTML（改行は残し、制御文字は消す）。
    pub html: String,
    /// 要素の、見えている所の左上からの位置と大きさ（CSS px。ページの言う値なので、切り出す所はブラウザが測った
    /// 見えている所の大きさで切る。[`clip`](Self::clip)）。
    pub rect: [f64; 4],
}

/// ブラウザが測った、今の見えている所（`Page.getLayoutMetrics` の `cssVisualViewport`。CSS px）。
/// 要素の画像を切り出す所は、ページの言う大きさではなく、これで決めます。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisibleArea {
    /// 見えている所の左上の、ページの中の位置（スクロールの量）。
    pub page_x: f64,
    pub page_y: f64,
    pub width: f64,
    pub height: f64,
}

impl VisibleArea {
    /// `Page.getLayoutMetrics` の返事から読みます（読めなければ None。そのときは画像を撮らない）。
    pub(crate) fn from_metrics(metrics: &Value) -> Option<Self> {
        let view = &metrics["cssVisualViewport"];
        let number = |key: &str| view[key].as_f64().filter(|n| n.is_finite() && *n >= 0.0);
        Some(Self {
            page_x: number("pageX")?,
            page_y: number("pageY")?,
            width: number("clientWidth")?,
            height: number("clientHeight")?,
        })
    }
}

/// 切り出す画像の、1 辺の長さの上限（CSS px）。見えている所が大きくても、これより大きくは撮らない
/// （添付の 5 MB の上限を超えにくくするため）。
const PICK_CLIP_MAX: f64 = 2000.0;

impl PickedElement {
    /// ページの式の返事（`picker_script` の resolve の値）から読みます。選ばずにやめた（null）・形が違うなら None。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let number = |outer: &str, key: &str| {
            object
                .get(outer)
                .and_then(|inner| inner[key].as_f64())
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        };
        let text = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or("");
        let selector = one_line(text("selector"), PICK_LINE_MAX);
        if selector.is_empty() {
            return None;
        }
        Some(Self {
            url: one_line(text("url"), PICK_LINE_MAX),
            selector,
            text: one_line(text("text"), PICK_TEXT_MAX),
            html: keep_lines(text("html"), PICK_HTML_MAX),
            rect: [
                number("rect", "x"),
                number("rect", "y"),
                number("rect", "width"),
                number("rect", "height"),
            ],
        })
    }

    /// 画像を切り出す所（ページの座標の CSS px。`Page.captureScreenshot` の clip）。要素のまわりに余白を足し、
    /// ブラウザが測った見えている所（`area`）からはみ出さないよう切り、1 辺は `PICK_CLIP_MAX` までにします。
    /// 見えている所に重ならなければ None。
    pub(crate) fn clip(&self, area: VisibleArea) -> Option<[f64; 4]> {
        let [x, y, width, height] = self.rect;
        let left = (x - PICK_PAD).max(0.0);
        let top = (y - PICK_PAD).max(0.0);
        let right = (x + width + PICK_PAD)
            .min(area.width)
            .min(left + PICK_CLIP_MAX);
        let bottom = (y + height + PICK_PAD)
            .min(area.height)
            .min(top + PICK_CLIP_MAX);
        (right > left && bottom > top).then_some([
            left + area.page_x,
            top + area.page_y,
            right - left,
            bottom - top,
        ])
    }
}

/// 1 行にそろえます（見えない制御文字を `control_chars::strip` で除いてから、改行・タブを含む空白の続きを
/// 1 つの空白にし、長さを切る）。
fn one_line(text: &str, max: usize) -> String {
    let joined = crate::control_chars::strip(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    crate::tools::truncate_chars(&joined, max)
}

/// 改行とタブは残し、見えない制御文字を `control_chars::strip` で除いて、長さを切ります（HTML）。
fn keep_lines(text: &str, max: usize) -> String {
    crate::tools::truncate_chars(&crate::control_chars::strip(text), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 選んだ要素はページの値を_1_行にそろえて長さを切り_画像の所は見えている所に収める() {
        let value = json!({
            "url": "http://localhost:3000/\ncart",
            "selector": "main > button.buy\u{7}",
            "text": "  買う \n\n 今すぐ  ",
            "html": "<button class=\"buy\">\r\n  買う\u{1b}[31m\u{202e}\n</button>",
            "rect": { "x": 4, "y": 100, "width": 120, "height": 32 },
            // ページの言う大きさとスクロールは使わない（嘘でも、切り出す所はブラウザが測った値で決める）
            "viewport": { "width": 99999, "height": 99999 },
            "scroll": { "x": 5000, "y": 5000 },
        });
        let picked = PickedElement::from_value(&value).unwrap();
        assert_eq!(picked.url, "http://localhost:3000/ cart");
        assert_eq!(picked.selector, "main > button.buy");
        assert_eq!(picked.text, "買う 今すぐ");
        // 制御文字は control_chars::strip と同じ決まりで除く（CR は改行に、双方向の制御文字も除く）
        assert_eq!(picked.html, "<button class=\"buy\">\n  買う[31m\n</button>");
        let area = VisibleArea {
            page_x: 0.0,
            page_y: 600.0,
            width: 390.0,
            height: 844.0,
        };
        // 左は見えている所の端で止め、上下と右は余白 8 を足す。スクロールの分だけページの座標にずらす
        assert_eq!(picked.clip(area), Some([0.0, 692.0, 132.0, 48.0]));
        // 要素が見えている所より大きいと言っても、見えている所までしか撮らない
        let huge = PickedElement {
            rect: [0.0, 0.0, 1.0e9, 1.0e9],
            ..picked.clone()
        };
        assert_eq!(huge.clip(area), Some([0.0, 600.0, 390.0, 844.0]));
        // 見えている所が大きくても、1 辺は上限まで
        let wide = VisibleArea {
            width: 1.0e6,
            height: 1.0e6,
            ..area
        };
        assert_eq!(
            huge.clip(wide),
            Some([0.0, 600.0, PICK_CLIP_MAX, PICK_CLIP_MAX])
        );
        // 測った値の読み方（読めなければ撮らない）
        let metrics = json!({ "cssVisualViewport": { "pageX": 0, "pageY": 600, "clientWidth": 390, "clientHeight": 844 } });
        assert_eq!(VisibleArea::from_metrics(&metrics), Some(area));
        assert_eq!(VisibleArea::from_metrics(&json!({})), None);
        // 長い値は切る（ページの式が書き換えられても）
        let long = json!({ "selector": "x".repeat(PICK_LINE_MAX * 2), "text": "y".repeat(PICK_TEXT_MAX * 2),
            "html": "z".repeat(PICK_HTML_MAX * 2) });
        let picked = PickedElement::from_value(&long).unwrap();
        assert_eq!(picked.selector.chars().count(), PICK_LINE_MAX);
        assert_eq!(picked.text.chars().count(), PICK_TEXT_MAX);
        assert_eq!(picked.html.chars().count(), PICK_HTML_MAX);
        // 見えている所の外なら画像は撮らない
        let outside =
            json!({ "selector": "p", "rect": { "x": 500, "y": 10, "width": 10, "height": 10 } });
        assert_eq!(
            PickedElement::from_value(&outside).unwrap().clip(area),
            None
        );
        // 選ばずにやめた（null）・セレクタの無い値は読まない
        assert_eq!(PickedElement::from_value(&Value::Null), None);
        assert_eq!(PickedElement::from_value(&json!({ "url": "x" })), None);
    }

    #[test]
    fn 要素を選ぶ式は色と長さの上限を埋め込み_やめる口を持つ() {
        let script = picker_script("#9083cf", "#111111");
        assert!(script.contains("border: '1.5px solid #9083cf'"));
        assert!(script.contains("background: '#9083cf26'"));
        assert!(script.contains("color: '#111111'"));
        assert!(script.contains(&format!(".slice(0, {PICK_TEXT_MAX})")));
        assert!(script.contains(&format!("> {PICK_HTML_MAX}")));
        for slot in ["{accent}", "{on_accent}", "{text_max}", "{html_max}"] {
            assert!(!script.contains(slot), "{slot}");
        }
        assert!(script.contains("window.__tanacodePickCancel = "));
        assert!(CANCEL_PICKER_SCRIPT.contains("__tanacodePickCancel"));
    }

    #[test]
    fn 人の幅の選択はエージェントの_full_mobile_tablet_と同じ大きさで_読み戻せる() {
        for (width, name) in [
            (PageWidth::Full, "full"),
            (PageWidth::Phone, "mobile"),
            (PageWidth::Tablet, "tablet"),
        ] {
            let agent = viewport(&json!({ "width": name })).unwrap();
            assert_eq!(width.viewport(), agent, "{name}");
            assert_eq!(PageWidth::of(agent), Some(width), "{name}");
        }
        // 機種・高さ・画素密度・タッチを足した大きさは、どの幅でもない
        for args in [
            json!({ "device": "iPad mini" }),
            json!({ "width": "mobile", "height": 844 }),
            json!({ "width": "tablet", "deviceScaleFactor": 2 }),
            json!({ "width": "mobile", "mobile": true }),
        ] {
            assert_eq!(PageWidth::of(viewport(&args).unwrap()), None, "{args}");
        }
        // 機種の名前は、機種の既定の値のままのときだけ分かる
        let ipad = viewport(&json!({ "device": "iPad mini" }))
            .unwrap()
            .unwrap();
        assert_eq!(device_name(&ipad), Some("iPad mini"));
        let not_touch = viewport(&json!({ "device": "iPad mini", "mobile": false }))
            .unwrap()
            .unwrap();
        assert_eq!(device_name(&not_touch), None);
    }

    #[test]
    fn 画面の大きさは機種か数で決め_full_で元に戻す() {
        let phone = viewport(&json!({ "device": "iPhone 15" }))
            .unwrap()
            .unwrap();
        assert_eq!(
            phone,
            Viewport {
                width: 393.0,
                height: 852.0,
                scale: 3.0,
                mobile: true
            }
        );
        let numbers = viewport(&json!({ "width": 500, "height": 700 }))
            .unwrap()
            .unwrap();
        assert_eq!(
            (numbers.width, numbers.height, numbers.scale, numbers.mobile),
            (500.0, 700.0, 0.0, false)
        );
        assert_eq!(
            viewport(&json!({ "width": "tablet" }))
                .unwrap()
                .unwrap()
                .width,
            768.0
        );
        assert_eq!(viewport(&json!({ "width": "full" })).unwrap(), None);
        assert!(viewport(&json!({ "device": "Nokia" })).is_err());
        assert!(viewport(&json!({ "width": 50 })).is_err());
        assert!(viewport(&json!({ "width": 500, "deviceScaleFactor": 9 })).is_err());
        assert!(viewport(&json!({})).is_err());
    }

    #[test]
    fn 回線の遅さは名前で選ぶ() {
        assert_eq!(network("offline").unwrap()["offline"], true);
        assert_eq!(network("3g").unwrap()["latency"], 562.5);
        assert_eq!(network("off").unwrap()["downloadThroughput"], -1.0);
        assert!(network("5g").is_err());
        assert_eq!(
            fingers((100.0, 50.0), 2, 40.0),
            [(80.0, 50.0), (120.0, 50.0)]
        );
    }

    #[test]
    fn キーの名前から押す中身を作る() {
        assert_eq!(key_event("Enter").unwrap()["windowsVirtualKeyCode"], 13);
        assert_eq!(key_event("a").unwrap()["code"], "KeyA");
        assert_eq!(key_event("a").unwrap()["windowsVirtualKeyCode"], 65);
        assert_eq!(key_event("7").unwrap()["code"], "Digit7");
        assert_eq!(key_event("F13").unwrap()["windowsVirtualKeyCode"], 124);
        assert_eq!(key_event("Numpad5").unwrap()["key"], "5");
        assert!(key_event("Hyper").is_err());
        assert_eq!(
            modifiers(&json!({ "modifiers": ["shift", "meta"] })).unwrap(),
            12
        );
        assert!(modifiers(&json!({ "modifiers": ["super"] })).is_err());
    }

    #[test]
    fn アクセシビリティツリーを字下げした一覧にし_名前の無い入れ物は飛ばす() {
        let nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "見本" }, "childIds": ["2"] }),
            json!({ "nodeId": "2", "parentId": "1", "role": { "value": "generic" }, "childIds": ["3", "4", "5"] }),
            json!({ "nodeId": "3", "parentId": "2", "role": { "value": "heading" }, "name": { "value": "題" },
                    "properties": [{ "name": "level", "value": { "value": 1 } }], "childIds": [] }),
            json!({ "nodeId": "4", "parentId": "2", "role": { "value": "button" }, "name": { "value": "送る" }, "childIds": [] }),
            json!({ "nodeId": "5", "parentId": "2", "ignored": true, "role": { "value": "none" }, "childIds": [] }),
        ];
        assert_eq!(
            ax_outline(&nodes),
            "RootWebArea \"見本\"\n  heading \"題\" level=1\n  button \"送る\""
        );
    }
}
