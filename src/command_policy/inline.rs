//! コマンドの引数に書いた短いプログラム（`sed`・`awk`・`python3 -c`）が画面に出すだけかを見ます。
//!
//! 書き出しとほかのコマンドの起動ができる書き方が 1 つでもあれば安全とみなしません。

use super::UNKNOWN;

/// 調べる式の長さの上限（文字）。
const MAX_PROGRAM: usize = 10_000;

fn too_long(program: &str) -> bool {
    program.chars().nth(MAX_PROGRAM).is_some()
}

/// `sed` の式が出す行を選ぶか直すだけか（ファイルに書く `w`・読む `r`・コマンドを動かす `e` が無い）。
pub(super) fn harmless_sed(script: &str) -> bool {
    if too_long(script) {
        return false;
    }
    let chars: Vec<char> = script.chars().collect();
    // ファイルとコマンドを使う命令になりうる文字が 1 つも無ければ、どう読まれても害が無い。
    let calm = !script.contains(['w', 'W', 'e', 'r', 'R']);
    // `at` から次の区切りの後ろまで進む。
    let skip = |mut at: usize, end: char| -> Option<usize> {
        while let Some(c) = chars.get(at) {
            match *c {
                '\\' => at += 2,
                c if c == end => return Some(at + 1),
                '[' => {
                    // `[…]` の中の区切りを文字として読むかは、sed によって違う。
                    let first = match chars.get(at + 1) {
                        Some('^') => at + 2,
                        _ => at + 1,
                    };
                    // 始めの `]` は文字で、`[:alpha:]` の中の `]` では閉じない。
                    let mut close = first + 1;
                    while *chars.get(close)? != ']' || opens_class(&chars, first, close) {
                        close += 1;
                    }
                    if chars[at..close].contains(&end) && !calm {
                        return None;
                    }
                    at = close + 1;
                }
                _ => at += 1,
            }
        }
        None
    };
    let mut at = 0;
    while at < chars.len() {
        // 行の指定。
        loop {
            match chars.get(at) {
                Some(c) if c.is_ascii_digit() || "$,!~+ \t;\n{}".contains(*c) => at += 1,
                Some('/') => {
                    let Some(next) = skip(at + 1, '/') else {
                        return false;
                    };
                    at = next;
                    if chars.get(at) == Some(&'I') {
                        at += 1;
                    }
                }
                _ => break,
            }
        }
        match chars.get(at) {
            None => return true,
            Some(c) if "pdqQnNgGhHxDPl=".contains(*c) => at += 1,
            Some('s' | 'y') => {
                let Some(end) = chars.get(at + 1).copied() else {
                    return false;
                };
                if end.is_alphanumeric() || end == '\\' || end == '\n' {
                    return false;
                }
                // 置き換える文の `[` は普通の文字。
                let plain = |from: usize| {
                    let mut at = from;
                    while let Some(c) = chars.get(at) {
                        match *c {
                            '\\' => at += 2,
                            c if c == end => return Some(at + 1),
                            _ => at += 1,
                        }
                    }
                    None
                };
                let pattern = if chars[at] == 's' {
                    skip(at + 2, end)
                } else {
                    plain(at + 2)
                };
                let Some(next) = pattern.and_then(plain) else {
                    return false;
                };
                at = next;
                while chars.get(at).is_some_and(|c| "gpiI0123456789".contains(*c)) {
                    at += 1;
                }
            }
            _ => return false,
        }
        // 命令の後ろに来るのは区切りだけ。
        if chars.get(at).is_some_and(|c| !";\n} \t".contains(*c)) {
            return false;
        }
    }
    true
}

/// `at` の `]` が、`first` から後ろの `[:alpha:]` のような組の終わりか。
fn opens_class(chars: &[char], first: usize, at: usize) -> bool {
    let mut from = first;
    while from < at {
        let mark = chars.get(from + 1).copied().unwrap_or_default();
        if chars[from] != '[' || !":.=".contains(mark) {
            from += 1;
            continue;
        }
        let end = (from + 2..chars.len())
            .find(|end| chars[*end] == mark && chars.get(end + 1) == Some(&']'));
        match end {
            Some(end) if end + 1 < at => from = end + 2,
            // 閉じない組は読み違えのもとなので、閉じたとみなさない。
            _ => return true,
        }
    }
    false
}

/// `awk` の式がコマンドの起動とファイルへの書き出しをしないか。
pub(super) fn harmless_awk(program: &str) -> bool {
    const REFUSED: [&str; 6] = ["system", "getline", "@", "ENVIRON", "ARGV", "close"];
    if too_long(program)
        || program.contains(UNKNOWN)
        || REFUSED.iter().any(|word| program.contains(word))
    {
        return false;
    }
    let chars: Vec<char> = program.chars().collect();
    let mut quoted = false;
    let mut at = 0;
    while let Some(c) = chars.get(at).copied() {
        let next = chars.get(at + 1).copied();
        at += 1;
        match c {
            '\\' => at += 1,
            '"' => quoted = !quoted,
            _ if quoted => {}
            // コメントの中の引用符は数えられない。
            '#' => return false,
            // 正規表現か割り算か分からないので、次の `/` までに引用符があれば安全としない。
            '/' => {
                let mut ahead = at;
                while let Some(c) = chars.get(ahead).filter(|c| !matches!(c, '/' | '\n')) {
                    if *c == '"' && chars[ahead..].iter().any(|c| *c == '/') {
                        return false;
                    }
                    ahead += if *c == '\\' { 2 } else { 1 };
                }
            }
            '|' if next == Some('|') => at += 1,
            // コマンドへ渡すのは `print` の後ろだけ。ほかは正規表現の中。
            '|' => {
                if chars[..at].iter().collect::<String>().contains("print") {
                    return false;
                }
            }
            '>' if next == Some('=') => {}
            '>' => {
                let number = chars[at..]
                    .iter()
                    .find(|c| **c != ' ')
                    .is_some_and(char::is_ascii_digit);
                // `print > 1` は書き出しで、`$3 > 100 { print }` は比べるだけ。
                let printed = chars[..at - 1]
                    .rsplit(|c| "{};\n".contains(*c))
                    .next()
                    .is_some_and(|part| part.iter().collect::<String>().contains("print"));
                if !number || printed {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// 埋め込んだ Python の文が計算と標準入出力だけか。使うモジュールと名前を一覧で確かめる。
pub(super) fn harmless_python(code: &str) -> bool {
    const MODULES: [&str; 11] = [
        "json",
        "sys",
        "re",
        "math",
        "collections",
        "itertools",
        "functools",
        "datetime",
        "textwrap",
        "statistics",
        "html",
    ];
    // ファイル・コマンド・ほかのモジュールへ届く名前。
    const REFUSED: [&str; 33] = [
        "open",
        "exec",
        "eval",
        "compile",
        "globals",
        "locals",
        "vars",
        "getattr",
        "setattr",
        "delattr",
        "dir",
        "input",
        "breakpoint",
        "help",
        "modules",
        "builtins",
        "codecs",
        "os",
        "system",
        "popen",
        "subprocess",
        "importlib",
        "path",
        "meta_path",
        "settrace",
        "setprofile",
        "tool",
        "excepthook",
        "operator",
        // 文字列の名前から属性をたどる物と、ファイルを開くクラスに届く物。
        "Formatter",
        "raw",
        "detach",
        "attrgetter",
    ];
    // Python は英字に形の似た文字を英字と同じ名前として読むことがある。日本語の文字だけを通す。
    let odd = |c: char| {
        !(c.is_ascii()
            || ('\u{3000}'..='\u{30ff}').contains(&c)
            || ('\u{4e00}'..='\u{9fff}').contains(&c))
    };
    if too_long(code) || code.contains(UNKNOWN) || code.chars().any(odd) || hides_letters(code) {
        return false;
    }
    let mut words = code
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty());
    if words.any(|word| (word.starts_with('_') && word != "_") || REFUSED.contains(&word)) {
        return false;
    }
    let known = |module: &str| MODULES.contains(&module);
    code.split(['\n', ';', ':']).all(|line| {
        let line = line.trim();
        if let Some(list) = line.strip_prefix("import ") {
            list.split(',')
                .all(|module| known(module.split_whitespace().next().unwrap_or_default()))
        } else if let Some(rest) = line.strip_prefix("from ") {
            rest.split_once(" import ")
                .is_some_and(|(module, _)| known(module.trim()))
        } else {
            !line.split_whitespace().any(|word| word == "import")
        }
    })
}

/// 埋め込んだプログラムが、計算と今のフォルダの下のファイルの読み書きだけに見えるか。ほかのコマンド・通信・環境変数に
/// 届く名前と、外を指すパスがあれば偽です。安全とはみなさず、判定できなかったときの扱いを分けるのに使います。
pub(super) fn stays_local(code: &str) -> bool {
    const REFUSED: &[&str] = &[
        "subprocess",
        "system",
        "popen",
        "Popen",
        "child_process",
        "eval",
        "compile",
        "importlib",
        "import_module",
        "getattr",
        "globals",
        "builtins",
        "socket",
        "socketserver",
        "requests",
        "urllib",
        "http",
        "https",
        "net",
        "fetch",
        "axios",
        "httpx",
        "aiohttp",
        "ftplib",
        "smtplib",
        "paramiko",
        "boto3",
        "ssl",
        "ctypes",
        "pty",
        "rmtree",
        "rmSync",
        "environ",
        "getenv",
        "env",
        "home",
        "expanduser",
        "homedir",
        "HOME",
        "Function",
        "chr",
        "fromCharCode",
        "base64",
        "b64decode",
        "decode",
        "fromhex",
    ];
    if too_long(code) || code.contains(UNKNOWN) || hides_letters(code) || code.contains("../") {
        return false;
    }
    let mut words = code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    if words.any(|word| {
        ["__", "exec", "spawn", "posix_spawn"]
            .iter()
            .any(|start| word.starts_with(start))
            || REFUSED.contains(&word)
    }) {
        return false;
    }
    // 外のパスで始まる文字列。
    let chars: Vec<char> = code.chars().collect();
    let outward = chars
        .windows(2)
        .any(|pair| matches!(pair[0], '"' | '\'' | '`') && matches!(pair[1], '/' | '~'));
    !outward && !code.contains("'..'") && !code.contains("\"..\"")
}

/// 文字の番号で書いた文字（`\x5f`）か、行をまたぐ `\` があるか。名前の検査から隠れる。
fn hides_letters(code: &str) -> bool {
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && chars
                .next()
                .is_none_or(|next| next.is_ascii_digit() || "xuUN\r\n".contains(next))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sed_の式は選ぶ物と直す物だけを通す() {
        for script in [
            "1,20p",
            "$p",
            "/foo/,/bar/p",
            "s/a/b/g",
            "s|/x|/y|",
            "/^$/d; s/ *$//",
            "10q",
            "s/[a-z]*/x/g",
            "s/x/[y]/",
            "s/[^/]*$//",
        ] {
            assert!(harmless_sed(script), "{script}");
        }
        for script in [
            "w out",
            "1,5w out",
            "s/a/b/w out",
            "s/a/b/e",
            "e date",
            "1r x",
            "s/a/b",
            "1p w x",
            "s|[|]x|y|w out",
            "/[/]x/w out",
            "s|[[:space:]|]|p;s|w out\n#|x|",
        ] {
            assert!(!harmless_sed(script), "{script}");
        }
    }

    #[test]
    fn awk_の式は書き出しと起動の無い物だけを通す() {
        for program in [
            "{print $1}",
            "$3 > 100 {print $1}",
            "NR==1 || $2>=5",
            "{s+=$1} END {print s \" > a | b\"}",
            "/foo|bar/ {print $1}",
        ] {
            assert!(harmless_awk(program), "{program}");
        }
        for program in [
            "{print > \"x\"}",
            "{print > 1}",
            "{print | \"sh\"}",
            "BEGIN{system(\"x\")}",
            "{\"date\" | getline d}",
            "{print >> f}",
            "BEGIN{x=/\"/; print \"x\" | \"sh\"}",
            "# \"\nBEGIN{print \"x\" | \"sh\"}",
        ] {
            assert!(!harmless_awk(program), "{program}");
        }
    }

    #[test]
    fn 今のフォルダの下の読み書きだけのプログラムを見分ける() {
        for code in [
            "import json\nd = json.load(open('a.json'))\nopen('b.json', 'w').write(json.dumps(d))",
            "from pathlib import Path\nPath('src/a.rs').write_text('x')",
            "const fs = require('fs'); fs.writeFileSync('a.txt', 'x')",
        ] {
            assert!(stays_local(code), "{code}");
        }
        for code in [
            "import subprocess; subprocess.run(['ls'])",
            "import os; os.system('ls')",
            "open('/etc/hosts')",
            "open('~/x')",
            "open('../x', 'w')",
            "import os; print(os.environ)",
            "require('child_process')",
            "import urllib.request",
            "import os; os.execv('x', [])",
        ] {
            assert!(!stays_local(code), "{code}");
        }
    }

    #[test]
    fn python_の文は計算と標準入出力だけを通す() {
        for code in [
            "import json,sys; d=json.load(sys.stdin); print(d['名前'])",
            "import sys, json\nfor x in json.load(sys.stdin):\n    print(x.get('a'))",
            "from collections import Counter\nprint(1)",
        ] {
            assert!(harmless_python(code), "{code}");
        }
        for code in [
            "print(open('x').read())",
            "import os; os.remove('x')",
            "import json, subprocess",
            "import json; import shutil",
            "if True: import shutil",
            "__import__('os')",
            "import sys; sys.modules['x']",
            "from pathlib import Path",
            "\u{ff4f}pen('x')",
            "import json; print('\\x5f')",
            "import string; string.Formatter()",
            "import sys; type(sys.stdin.buffer.raw)('x', 'w')",
            "import\\\nshutil",
        ] {
            assert!(!harmless_python(code), "{code}");
        }
    }
}
