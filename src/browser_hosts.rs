//! 内蔵ブラウザで、エージェントが確認なしに開いて・読んで・操作してよい先（tanacode の DEFAULT_BROWSER_HOSTS・
//! normalizeHostPattern・isClaudeAllowedUrl・isLocalUrl と同じ決まり）。
//!
//! 先の書き方と照らし方の正本はここ 1 か所です。開くときの判断（`browser::Browsers::trusted`）は、ここの既定の先・
//! 設定で人が足した先と、人が 1Password のアイテムを控えたサイトを合わせます。JavaScript の実行・ファイルの添付の
//! 確認を省くのは、この Mac の中の先（[`is_this_mac`]）だけです（同じネットワークの別の機械かもしれない `*.local` や、
//! 人が足した先は含めない）。

/// この Mac の中だけで動いているページの先（localhost・*.localhost・127.0.0.1・[::1]）。
const THIS_MAC: [&str; 4] = ["localhost", "*.localhost", "127.0.0.1", "[::1]"];
/// [`THIS_MAC`] のうち、番地でなく名前の物（名前を引くと外の番地になりうるので、引かずに loopback に向ける側が見る）。
const THIS_MAC_NAMES: [&str; 2] = ["localhost", "*.localhost"];

/// この Mac の中を指す名前（`localhost`・`*.localhost`）か。Chromium と同じく、名前を引かずに loopback の番地へ
/// 向けるときに使います（`web_fetch` が外の番地へ向かわないため）。
pub(crate) fn is_this_mac_name(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    THIS_MAC_NAMES.iter().any(|pattern| matches(pattern, &host))
}

/// この Mac の中の先に加えて、既定で確認なしに開いてよい先（同じネットワークの Bonjour の名前。tanacode と同じ）。
const DEFAULT_EXTRA: [&str; 1] = ["*.local"];

/// 既定で確認なしに開いてよい先（設定の一覧に「既定」として出す。外せない）。
pub(crate) fn defaults() -> impl Iterator<Item = &'static str> {
    THIS_MAC.into_iter().chain(DEFAULT_EXTRA)
}

/// URL を（スキーム, ホスト名, ポート）に読みます（URL の読み方の正本。1Password のサイトの照合もこれを使う）。
/// URL の決まり（WHATWG。url クレート）どおりに読むので、ホスト名は小文字・国際化ドメインは `xn--`・IPv4 は
/// 10 進・8 進・16 進の書き方を `127.0.0.1` の形に、IPv6 は省略した `[::1]` の形にそろい、ユーザー名・`%2e`・
/// バックスラッシュも URL の決まりどおりに読みます。ポートは既定（http 80・https 443）なら None。
pub(crate) fn url_parts(url: &str) -> Option<(String, String, Option<u16>)> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str().filter(|host| !host.is_empty())?;
    Some((
        parsed.scheme().to_owned(),
        host.to_ascii_lowercase(),
        parsed.port(),
    ))
}

/// 人が打った文（設定の欄・アドレス）の形。スキームがあるかの見分けの正本（許す先の欄・1Password のサイトの欄・
/// 1Password のサイトの照合で同じ物を使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// `scheme:` の後ろが `/` か `\`（`https://a.test`。`http:\\a.test` も URL の決まりでは http の URL）。
    Url,
    /// スキームの無いホスト（`a.test`・`localhost:3000/x`・`[::1]:5173`）。呼ぶ側が既定のスキームを付けて読む。
    Host,
    /// http(s) のように `/` が続かないスキーム（`mailto:a@b.com`・`javascript:…`・`data:…`）。ホストとして読まない。
    OtherScheme,
}

/// 人が打った文の形を見分けます（[`Written`]）。`scheme:` の後ろが数字だけ（とその後ろの `/…`）なら、ホストとポート。
pub(crate) fn written(text: &str) -> Written {
    let Some((scheme, after)) = text.trim().split_once(':') else {
        return Written::Host;
    };
    let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
    if !is_scheme {
        return Written::Host;
    }
    if after.starts_with(['/', '\\']) {
        return Written::Url;
    }
    let port = after.split(['/', '?', '#']).next().unwrap_or("");
    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
        Written::Host
    } else {
        Written::OtherScheme
    }
}

/// URL（かオリジン）のホスト名（[`url_parts`] で読む）。http・https のものだけ。
fn host_of(url: &str) -> Option<String> {
    url_parts(url)
        .filter(|(scheme, _, _)| matches!(scheme.as_str(), "http" | "https"))
        .map(|(_, host, _)| host)
}

/// 既定の先か（設定に足しても意味が無いので、足すときに「既定に含まれています」と知らせる）。
pub(crate) fn is_default(host: &str) -> bool {
    defaults().any(|default| default == host)
}

/// 先の書き方（`example.test` か `*.example.test`）に、ホスト名が当てはまるか。`*.` は、その下の名前だけに当たる
/// （`example.test` そのものには当たらない）。
fn matches(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(base) => host
            .strip_suffix(base)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
        None => host == pattern,
    }
}

/// この Mac の中だけで動いているページか（JavaScript の実行・ファイルの添付・暗号化されていない通信の確認を省く先）。
pub(crate) fn is_this_mac(url: &str) -> bool {
    host_of(url).is_some_and(|host| THIS_MAC.iter().any(|pattern| matches(pattern, &host)))
}

/// 既定の先か、人が設定で足した先（`extra`。[`normalize`] でそろえた物）のページか。
pub(crate) fn listed(url: &str, extra: &[String]) -> bool {
    host_of(url).is_some_and(|host| {
        defaults().any(|pattern| matches(pattern, &host))
            || extra.iter().any(|pattern| matches(pattern, &host))
    })
}

/// 設定に足す先の書き方をそろえます。`example.com`・`*.example.com`・`http://example.com:8080/path` → ホスト名
/// （と `*.`）だけ。書き方が違う・広すぎる（`*` だけ・`*.com`）なら None（tanacode の normalizeHostPattern と同じ）。
pub(crate) fn normalize(input: &str) -> Option<String> {
    let text = input.trim().to_ascii_lowercase();
    if text.is_empty() {
        return None;
    }
    let (wildcard, rest) = match text.strip_prefix("*.") {
        Some(rest) => (true, rest.to_owned()),
        None => (false, text),
    };
    // URL はそのまま、ホスト（`localhost:3000` など）は http を付けて読む。ほかのスキームは断る。
    let with_scheme = match written(&rest) {
        Written::Url => rest,
        Written::Host => format!("http://{rest}"),
        Written::OtherScheme => return None,
    };
    let host = host_of(&with_scheme)?;
    let name = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    });
    let ipv6 = host.starts_with('[') && host.ends_with(']');
    if !name && !ipv6 {
        return None;
    }
    if wildcard {
        // IP アドレスの下の名前は無い（`*.192.168.0.1` も `*.[::1]` も断る）。
        let ipv4 = host.parse::<std::net::Ipv4Addr>().is_ok();
        // 「*.com」のような広すぎるもの（点の無い名前）は断る。既定の先にある `*.local`・`*.localhost` だけは書ける。
        let wide = !host.contains('.') && !is_default(&format!("*.{host}"));
        if ipv6 || ipv4 || wide {
            return None;
        }
    }
    Some(if wildcard { format!("*.{host}") } else { host })
}

/// 設定に足した先の一覧をそろえます（書き方をそろえ、既定の先と重なりを除き、並べる）。書き方の違うものがあれば、
/// その入力を返して断ります（保存しない）。
pub(crate) fn clean(list: &[String]) -> Result<Vec<String>, Vec<String>> {
    let bad: Vec<String> = list
        .iter()
        .filter(|input| !input.trim().is_empty() && normalize(input).is_none())
        .map(|input| input.trim().to_owned())
        .collect();
    if bad.is_empty() {
        Ok(keep_valid(list))
    } else {
        Err(bad)
    }
}

/// 一覧のうち、書き方の合う物だけをそろえて残します（既定の先と重なりを除き、並べる）。保存した一覧を読み戻すとき
/// （手で書き換えた・前の決まりの物は落とす）。
pub(crate) fn keep_valid(list: &[String]) -> Vec<String> {
    list.iter()
        .filter_map(|input| {
            let host = normalize(input);
            if host.is_none() && !input.trim().is_empty() {
                // 落とした行は、気づけるようログに残す（手で書き換えた・前の決まりの物）。
                eprintln!("内蔵ブラウザに許す先の、書き方の違う行を読み飛ばしました: {input}");
            }
            host
        })
        .filter(|host| !is_default(host))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn この_mac_の名前は_この_mac_の先の一覧の名前だけ() {
        for name in THIS_MAC_NAMES {
            assert!(THIS_MAC.contains(&name), "{name}");
        }
        assert!(is_this_mac_name("localhost"));
        assert!(is_this_mac_name("App.Localhost"));
        assert!(!is_this_mac_name("127.0.0.1"));
        assert!(!is_this_mac_name("localhost.example.com"));
        assert!(!is_this_mac_name("notlocalhost"));
    }

    #[test]
    fn 書き方はホスト名と_星付きの下の名前だけにそろえ_広すぎるものは断る() {
        assert_eq!(normalize(" Example.COM ").as_deref(), Some("example.com"));
        assert_eq!(
            normalize("http://myapp.test:8080/path?q").as_deref(),
            Some("myapp.test")
        );
        assert_eq!(
            normalize("*.Example.test").as_deref(),
            Some("*.example.test")
        );
        assert_eq!(normalize("192.168.0.10").as_deref(), Some("192.168.0.10"));
        assert_eq!(normalize("[::1]:5173").as_deref(), Some("[::1]"));
        assert_eq!(normalize("*.local").as_deref(), Some("*.local"));
        for bad in [
            "",
            "  ",
            "*",
            "*.com",
            "*.[::1]",
            "exa mple.com",
            "-bad.com",
            "a..b",
            "file:///x",
            "javascript:alert(1)",
        ] {
            assert_eq!(normalize(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn スキームがあるかの見分けは_後ろが斜線か_ポートの数字か_それ以外か() {
        for (text, form) in [
            ("https://a.test", Written::Url),
            ("http:\\\\a.test", Written::Url),
            ("a.test", Written::Host),
            ("localhost:3000", Written::Host),
            ("localhost:3000/a?b", Written::Host),
            ("[::1]:5173", Written::Host),
            ("2130706433", Written::Host),
            ("mailto:a@b.com", Written::OtherScheme),
            ("javascript:alert(1)", Written::OtherScheme),
            ("data:text/html,x", Written::OtherScheme),
            ("localhost:", Written::OtherScheme),
        ] {
            assert_eq!(written(text), form, "{text}");
        }
        // 許す先の欄も、http(s) でないスキームは断る
        assert_eq!(normalize("mailto:a@b.com"), None);
        assert!(!listed("mailto:a@b.com", &["b.com".to_owned()]));
    }

    #[test]
    fn まぎらわしい書き方も_url_の決まりどおりに読んでから決める() {
        // 足すときの書き方（入力 → そろえた形。None は断る）
        for (input, normalized) in [
            // 末尾の点は、空の名前があるので断る（tanacode と同じ）
            ("example.test.", None),
            // 10 進・8 進・16 進の IPv4 は、ふつうの形にそろう
            ("2130706433", Some("127.0.0.1")),
            ("0177.0.0.1", Some("127.0.0.1")),
            ("0x7f.1", Some("127.0.0.1")),
            // IPv6 の省略は、短い形にそろう
            ("[0:0:0:0:0:0:0:1]", Some("[::1]")),
            // 国際化ドメインは xn-- にそろう
            ("例え.テスト", Some("xn--r8jz45g.xn--zckzah")),
            // ユーザー名は捨て、@ の後ろのホストを読む
            ("http://user@evil.test/", Some("evil.test")),
            ("http://good.test@evil.test/", Some("evil.test")),
            // %2e は点として読む
            ("a%2eb.test", Some("a.b.test")),
            // バックスラッシュはスラッシュとして読む（http の URL の決まり）
            ("http:\\\\evil.test\\path", Some("evil.test")),
            // *. 付きの IP アドレスは断る
            ("*.192.168.0.1", None),
            ("*.127.0.0.1", None),
        ] {
            assert_eq!(normalize(input).as_deref(), normalized, "{input:?}");
        }
        // 照らすときも同じ読み方（10 進や大文字の localhost も、この Mac の中）
        for url in [
            "http://2130706433/",
            "http://0x7f.1/",
            "http://LOCALHOST:3000/",
            "http://[0:0:0:0:0:0:0:1]/",
            "http://user@localhost/",
        ] {
            assert!(is_this_mac(url), "{url}");
        }
        assert!(!is_this_mac("http://localhost@evil.test/"));
        // 末尾の点の localhost は、既定の先と同じ名前ではないので、この Mac の中とみなさない（聞く側に倒す）
        assert!(!is_this_mac("http://localhost.:3000/"));
        // 既定の先と重なるか
        assert!(is_default("localhost"));
        assert!(is_default("*.local"));
        assert!(!is_default("myapp.test"));
        // URL の読み手（1Password のサイトの照合も同じ物）
        assert_eq!(
            url_parts("https://Login.Example.com:443/a"),
            Some(("https".to_owned(), "login.example.com".to_owned(), None))
        );
        assert_eq!(
            url_parts("http://localhost:3000/"),
            Some(("http".to_owned(), "localhost".to_owned(), Some(3000)))
        );
    }

    #[test]
    fn 既定の先と足した先に当てはまるか_星付きは下の名前だけ() {
        let extra = vec!["myapp.test".to_owned(), "*.example.test".to_owned()];
        for url in [
            "http://localhost:3000/",
            "http://app.localhost/",
            "http://127.0.0.1:8080/",
            "http://[::1]:5173/",
            "http://printer.local/",
            "https://myapp.test/a",
            "https://api.example.test/",
            "https://a.b.example.test/",
        ] {
            assert!(listed(url, &extra), "{url}");
        }
        for url in [
            "https://example.test/",
            "https://evilexample.test/",
            "https://localhost.evil.example/",
            "https://myapp.test.evil.example/",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "https://other.example/",
        ] {
            assert!(!listed(url, &extra), "{url}");
        }
        // この Mac の中だけ（*.local と足した先は含めない）
        assert!(is_this_mac("http://localhost:3000"));
        assert!(is_this_mac("http://app.localhost"));
        assert!(is_this_mac("http://[::1]:5173"));
        assert!(!is_this_mac("http://printer.local/"));
        assert!(!is_this_mac("https://myapp.test/"));
        assert!(!is_this_mac("http://localhost.evil.example"));
    }

    #[test]
    fn 足した先の一覧は_そろえて既定と重なりを除き_書き方の違うものがあれば断る() {
        let list = vec![
            "B.test".to_owned(),
            "http://a.test/x".to_owned(),
            "b.test".to_owned(),
            "localhost".to_owned(),
            "*.local".to_owned(),
            " ".to_owned(),
        ];
        assert_eq!(
            clean(&list),
            Ok(vec!["a.test".to_owned(), "b.test".to_owned()])
        );
        assert_eq!(
            clean(&["a.test".to_owned(), "*.com".to_owned(), "x y".to_owned()]),
            Err(vec!["*.com".to_owned(), "x y".to_owned()])
        );
        // 読み戻すときは、読めない物だけを落として残す
        assert_eq!(
            keep_valid(&["a.test".to_owned(), "*.com".to_owned(), "A.TEST".to_owned()]),
            vec!["a.test".to_owned()]
        );
    }
}
