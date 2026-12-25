//! 許すオプションの一覧で引数を分けます。
//!
//! 一覧に無いオプションは `strange` にし、安全とみなしません（断る一覧にすると知らない抜け道を通すため）。

use std::collections::BTreeSet;

/// 許すオプション。
#[derive(Clone, Copy)]
pub(super) struct Options {
    /// 値を取らない 1 文字のオプション（`#` は `-20` のような数）。
    pub short: &'static str,
    /// 値を取る 1 文字のオプション。
    pub valued: &'static str,
    /// 値を取らない長いオプション（終わりが `=` なら `=値` を付けられる）。
    pub long: &'static [&'static str],
    /// 値を必ず取る長いオプション。
    pub long_valued: &'static [&'static str],
}

pub(super) const NONE: Options = short("", "");

pub(super) const fn short(short: &'static str, valued: &'static str) -> Options {
    Options {
        short,
        valued,
        long: &[],
        long_valued: &[],
    }
}

/// 引数を分けた物。
#[derive(Default)]
pub(super) struct Split {
    pub flags: BTreeSet<String>,
    pub values: Vec<(String, String)>,
    pub rest: Vec<String>,
    /// 一覧に無いオプションがあった。
    pub strange: bool,
}

impl Split {
    pub fn has(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }

    pub fn has_any(&self, flags: &[&str]) -> bool {
        flags.iter().any(|flag| self.has(flag))
    }

    /// 付いたオプションが `allowed` の中だけか（数の `-20` は数えない）。
    pub fn only(&self, allowed: &[&str]) -> bool {
        !self.strange
            && self
                .flags
                .iter()
                .chain(self.values.iter().map(|(name, _)| name))
                .all(|name| allowed.contains(&name.as_str()))
    }

    /// 同じ働きのオプションの値を全部。
    pub fn all(&self, options: &[&str]) -> Vec<&String> {
        self.values
            .iter()
            .filter(|(name, _)| options.contains(&name.as_str()))
            .map(|(_, value)| value)
            .collect()
    }

    pub fn has_value(&self, options: &[&str]) -> bool {
        self.value(options).is_some()
    }

    pub fn value(&self, options: &[&str]) -> Option<&String> {
        self.values
            .iter()
            .find(|(name, _)| options.contains(&name.as_str()))
            .map(|(_, value)| value)
    }
}

impl Options {
    pub fn split(&self, args: &[String]) -> Split {
        let mut split = Split::default();
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            at += 1;
            if arg == "--" {
                split.rest.extend_from_slice(&args[at..]);
                break;
            }
            if arg.starts_with("--") {
                at += self.long_option(arg, args.get(at), &mut split);
                continue;
            }
            let Some(cluster) = arg.strip_prefix('-').filter(|cluster| !cluster.is_empty()) else {
                split.rest.push(arg.clone());
                continue;
            };
            if self.short.contains('#') && cluster.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            at += self.cluster(cluster, args.get(at), &mut split);
        }
        split
    }

    /// 長いオプション。次の語を値として使った数を返す。
    fn long_option(&self, arg: &str, next: Option<&String>, split: &mut Split) -> usize {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let optional = self
            .long
            .iter()
            .any(|known| known.strip_suffix('=') == Some(name));
        let valued = self.long_valued.contains(&name);
        match value {
            None if optional || self.long.contains(&name) => {
                split.flags.insert(name.to_owned());
            }
            None if valued => return take(name.to_owned(), next, split),
            Some(value) if optional || valued => {
                split.values.push((name.to_owned(), value.to_owned()));
            }
            _ => {
                split.strange = true;
                split.flags.insert(name.to_owned());
                split.rest.extend(value.map(str::to_owned));
            }
        }
        0
    }

    /// `-la` のように並べた 1 文字のオプション。次の語を値として使った数を返す。
    fn cluster(&self, cluster: &str, next: Option<&String>, split: &mut Split) -> usize {
        let mut chars = cluster.chars();
        while let Some(c) = chars.next() {
            let name = format!("-{c}");
            if c != '#' && self.short.contains(c) {
                split.flags.insert(name);
            } else if self.valued.contains(c) {
                let attached = chars.as_str();
                if attached.is_empty() {
                    return take(name, next, split);
                }
                split.values.push((name, attached.to_owned()));
                return 0;
            } else {
                split.strange = true;
                split.flags.insert(name);
            }
        }
        0
    }
}

/// 次の語を値として取る。`-` で始まる語は取らない（別のオプションを値と読み違えないため）。
fn take(name: String, next: Option<&String>, split: &mut Split) -> usize {
    match next {
        Some(value) if !value.starts_with('-') || value == "-" => {
            split.values.push((name, value.clone()));
            1
        }
        _ => {
            split.strange = true;
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(options: Options, args: &[&str]) -> Split {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        options.split(&args)
    }

    #[test]
    fn 一覧に無いオプションと値の無いオプションは安全とみなさない() {
        let options = Options {
            short: "la#",
            valued: "n",
            long: &["--all", "--color="],
            long_valued: &["--max"],
        };
        for args in [
            &["-la", "x"][..],
            &["-n5", "-n", "5"],
            &["-20"],
            &["--color=auto", "--color", "--all"],
            &["--max=3", "--max", "3"],
            &["--", "-z", "--output=x"],
        ] {
            assert!(!split(options, args).strange, "{args:?}");
        }
        for args in [
            &["-lz"][..],
            &["-n", "--output=x"],
            &["--all=x"],
            &["--maxi=3"],
            &["--output=x"],
        ] {
            assert!(split(options, args).strange, "{args:?}");
        }
    }
}
