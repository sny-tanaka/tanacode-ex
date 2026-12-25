//! 読むだけのコマンドの表。

use super::Role;
use super::options::{NONE, Options, Split, short};

/// 表の 1 行。
pub(super) struct Reader {
    pub name: &'static str,
    pub options: Options,
    pub role: Role,
    /// 先頭で飛ばす引数の数（検索の言葉など）。
    pub skip: usize,
    /// 引数の数の上限（書き出し先を取れるコマンドで使う）。
    pub most: usize,
}

const ANY: usize = usize::MAX;

const fn row(name: &'static str, options: Options, role: Role) -> Reader {
    Reader {
        name,
        options,
        role,
        skip: 0,
        most: ANY,
    }
}

const fn read(name: &'static str, flags: &'static str, valued: &'static str) -> Reader {
    row(name, short(flags, valued), Role::Read)
}

/// 引数がパスでないコマンド。
const fn plain(name: &'static str, flags: &'static str, valued: &'static str) -> Reader {
    row(name, short(flags, valued), Role::Ignore)
}

const fn meta(name: &'static str, flags: &'static str, valued: &'static str) -> Reader {
    row(name, short(flags, valued), Role::Meta)
}

const fn most(most: usize, reader: Reader) -> Reader {
    Reader { most, ..reader }
}

const fn search(name: &'static str, options: Options) -> Reader {
    Reader {
        skip: 1,
        ..row(name, options, Role::Walk)
    }
}

const GREP: Options = Options {
    short: "aEFGPHhIiLlnoqRrsvwxc",
    valued: "eABCm",
    long: &[
        "--recursive",
        "--line-number",
        "--ignore-case",
        "--files-with-matches",
        "--files-without-match",
        "--count",
        "--invert-match",
        "--word-regexp",
        "--line-regexp",
        "--fixed-strings",
        "--extended-regexp",
        "--perl-regexp",
        "--only-matching",
        "--with-filename",
        "--no-filename",
        "--quiet",
        "--color=",
        "--context=",
    ],
    long_valued: &[
        "--include",
        "--exclude",
        "--exclude-dir",
        "--regexp",
        "--after-context",
        "--before-context",
        "--max-count",
    ],
};

/// 前処理でコマンドを動かす `--pre`・`--hostname-bin` と、圧縮を解く道具を動かす `-z` は入れない。
const RG: Options = Options {
    short: "nNiIsSvwxlcHhqFUoPpau0",
    valued: "gtTABCemrMdj",
    long: &[
        "--hidden",
        "--no-ignore",
        "--no-ignore-vcs",
        "--files",
        "--files-with-matches",
        "--files-without-match",
        "--count",
        "--count-matches",
        "--fixed-strings",
        "--ignore-case",
        "--smart-case",
        "--case-sensitive",
        "--word-regexp",
        "--line-regexp",
        "--line-number",
        "--no-line-number",
        "--heading",
        "--no-heading",
        "--json",
        "--multiline",
        "--multiline-dotall",
        "--only-matching",
        "--invert-match",
        "--vimgrep",
        "--with-filename",
        "--no-filename",
        "--quiet",
        "--column",
        "--trim",
        "--stats",
        "--no-messages",
        "--no-config",
        "--pcre2",
        "--pretty",
        "--type-list",
        "--null",
        "--text",
    ],
    long_valued: &[
        "--glob",
        "--iglob",
        "--type",
        "--type-not",
        "--max-count",
        "--max-columns",
        "--context",
        "--after-context",
        "--before-context",
        "--regexp",
        "--replace",
        "--max-depth",
        "--sort",
        "--sortr",
        "--max-filesize",
        "--color",
        "--threads",
    ],
};

pub(super) const READERS: &[Reader] = &[
    row(
        "ls",
        Options {
            long: &["--color=", "--all", "--almost-all", "--recursive"],
            ..short("1aAbBcCdeFfgGhHiIklLmnopPqrRsStTuUvwxX@O", "")
        },
        Role::Meta,
    ),
    read("cat", "AbeEnstTuv", ""),
    row(
        "head",
        Options {
            long_valued: &["--lines", "--bytes"],
            ..short("#qv", "nc")
        },
        Role::Read,
    ),
    // 終わらない `-f` は入れない。
    row(
        "tail",
        Options {
            long_valued: &["--lines", "--bytes"],
            ..short("#qrv", "nbc")
        },
        Role::Read,
    ),
    row(
        "wc",
        Options {
            long: &["--lines", "--words", "--bytes", "--chars"],
            ..short("clLmw", "")
        },
        Role::Read,
    ),
    read("nl", "p", "bfhnsvwild"),
    read("tac", "", ""),
    read("rev", "", ""),
    read("column", "tx", "csN"),
    read("fold", "bs", "w"),
    read("expand", "i", "t"),
    read("paste", "s", "d"),
    row(
        "cut",
        Options {
            long: &["--complement", "--only-delimited"],
            long_valued: &["--delimiter", "--fields", "--characters"],
            ..short("sn", "bcdf")
        },
        Role::Read,
    ),
    plain("tr", "cCdsu", ""),
    // 2 つ目の引数へ書き出す。
    most(1, read("uniq", "cdiuD", "fsw")),
    // 書き出す `-o` は入れない。
    row(
        "sort",
        Options {
            long: &[
                "--reverse",
                "--numeric-sort",
                "--unique",
                "--version-sort",
                "--human-numeric-sort",
                "--ignore-case",
            ],
            long_valued: &["--key", "--field-separator"],
            ..short("bCcdfghiMmnrRsuVz", "kt")
        },
        Role::Read,
    ),
    read("comm", "123i", ""),
    read("join", "i", "aejotv12"),
    row(
        "diff",
        Options {
            long: &[
                "--unified=",
                "--brief",
                "--recursive",
                "--color=",
                "--side-by-side",
                "--new-file",
                "--ignore-all-space",
            ],
            long_valued: &["--exclude"],
            ..short("abBcdeEiNpqrstTuwy#", "UCxIW")
        },
        Role::Walk,
    ),
    read("cmp", "bls", "n"),
    plain("basename", "a", "s"),
    plain("dirname", "z", ""),
    meta("realpath", "emsq", ""),
    meta("readlink", "efmnq", ""),
    meta("stat", "FLlnqrsx", "ftc"),
    row(
        "file",
        Options {
            long: &["--brief", "--mime", "--mime-type", "--mime-encoding"],
            ..short("bhIikLrsz", "")
        },
        Role::Read,
    ),
    row(
        "du",
        Options {
            long_valued: &["--max-depth", "--exclude"],
            ..short("aAcDHhklLmPsxg", "dI")
        },
        Role::Meta,
    ),
    plain("df", "aghHiklmPt", ""),
    meta("tree", "adfhilpsuDCFQ", "LIP"),
    read("md5", "qr", ""),
    read("md5sum", "bct", ""),
    read("shasum", "bcpt", "a"),
    read("sha1sum", "bct", ""),
    read("sha256sum", "bct", ""),
    read("cksum", "", ""),
    // 2 つ目の引数へ書き出す。
    most(1, read("xxd", "bEeipu", "clgos")),
    read("od", "abcCdovx", "AjNtw"),
    read("hexdump", "bcCdovx", "nse"),
    read("strings", "a", "n"),
    most(1, read("base64", "dDi", "bw")),
    read("zcat", "", ""),
    read("gzcat", "", ""),
    search("grep", GREP),
    search("egrep", GREP),
    search("fgrep", GREP),
    search("rg", RG),
    // コマンドを動かす `-x`・`-X` は入れない。
    Reader {
        skip: 1,
        ..row(
            "fd",
            Options {
                long: &["--hidden", "--no-ignore", "--absolute-path", "--glob"],
                long_valued: &["--extension", "--type", "--max-depth", "--exclude"],
                ..short("HIapsgulL01", "edtEcjS")
            },
            Role::Meta,
        )
    },
    plain("sleep", "", ""),
    plain("seq", "w", "fst"),
    plain("expr", "", ""),
    plain("date", "uRjn", "rvfI"),
    plain("cal", "3jy", ""),
    most(0, plain("uname", "amnprsv", "")),
    most(0, plain("whoami", "", "")),
    plain("id", "gGnpru", ""),
    most(0, plain("hostname", "fs", "")),
    most(0, plain("uptime", "", "")),
    most(0, plain("nproc", "", "")),
    most(
        0,
        row(
            "sw_vers",
            Options {
                long: &["--productVersion", "--productName", "--buildVersion"],
                ..NONE
            },
            Role::Ignore,
        ),
    ),
    plain("which", "as", ""),
    plain("type", "afpt", ""),
    plain("whereis", "", ""),
    plain("pgrep", "afilnqvx", "PuUgGt"),
    meta("lsof", "nPtlaU", "ipc"),
    plain("wait", "", ""),
    plain("jobs", "lp", ""),
    plain("umask", "", ""),
    plain("ulimit", "anSH", ""),
    plain("mdfind", "0", ""),
];

/// 出力が、引数の下のファイルの名前の並びになるコマンド。
pub(super) const LISTERS: [&str; 2] = ["ls", "fd"];
/// ファイルの中身でなく、数や照らした結果だけを出すコマンド。
pub(super) const SUMMARIES: [&str; 9] = [
    "wc",
    "md5",
    "md5sum",
    "shasum",
    "sha1sum",
    "sha256sum",
    "cksum",
    "file",
    "cmp",
];
/// 名前だけを出すオプションを持つ検索のコマンド。
pub(super) const SEARCHERS: [&str; 3] = ["rg", "grep", "egrep"];
/// 名前だけを出すオプション。
pub(super) const NAMES_ONLY: [&str; 5] = [
    "-l",
    "-L",
    "--files",
    "--files-with-matches",
    "--files-without-match",
];

/// 入力の行を選ぶか並べ替えて、そのまま出すか。行の一部や番号を出すオプションがあれば偽。
pub(super) fn passes_lines(name: &str, split: &Split) -> bool {
    let allowed: &[&str] = match name {
        "cat" => &[],
        "sort" => &[
            "-r",
            "-n",
            "-u",
            "-V",
            "-h",
            "-f",
            "-g",
            "-k",
            "-t",
            "--reverse",
            "--unique",
            "--numeric-sort",
            "--version-sort",
        ],
        "uniq" => &["-u", "-d", "-i"],
        "head" | "tail" => &["-n", "-q", "-r", "--lines"],
        "grep" | "egrep" | "fgrep" | "rg" => &[
            "-v",
            "-i",
            "-E",
            "-F",
            "-w",
            "-x",
            "-m",
            "-e",
            "-P",
            "-S",
            "-s",
            "--invert-match",
            "--ignore-case",
            "--smart-case",
            "--extended-regexp",
            "--fixed-strings",
            "--word-regexp",
            "--line-regexp",
            "--max-count",
            "--regexp",
        ],
        _ => return false,
    };
    split.only(allowed)
}

/// 数や日付のような、パスにもオプションにもならない物だけを出すか。
pub(super) fn prints_number(name: &str, split: &Split, operands: &[String]) -> bool {
    const FORMATS: [&str; 9] = ["%z", "%s", "%m", "%a", "%i", "%l", "%p", "%Lp", "%OLp"];
    match name {
        // ファイルを渡すと名前も出す。
        "wc" => operands.is_empty(),
        "grep" | "egrep" => {
            operands.len() <= 1
                && split.has_any(&["-c", "--count"])
                && split.only(&["-c", "--count", "-i", "-v", "-E", "-F", "-w", "-x", "-e"])
        }
        "seq" => {
            split.only(&["-w"])
                && operands
                    .iter()
                    .all(|arg| arg.chars().all(|c| c.is_ascii_digit() || "-.".contains(c)))
        }
        "date" => operands.iter().all(|arg| {
            arg.strip_prefix('+')
                .is_some_and(|format| plain_date(format))
        }),
        "stat" => {
            split
                .all(&["-f", "-c"])
                .iter()
                .all(|format| FORMATS.contains(&format.as_str()))
                && split.has_value(&["-f", "-c"])
        }
        "whoami" | "uname" | "nproc" => true,
        "id" => split.only(&["-u", "-n", "-g", "-r"]),
        _ => false,
    }
}

/// 日付の書式が、`%` の記号と数と区切りだけか。
fn plain_date(format: &str) -> bool {
    if format.contains("..") {
        return false;
    }
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        let ok = if c == '%' {
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        } else {
            c.is_ascii_digit() || "-_:.,+TZ ".contains(c)
        };
        if !ok {
            return false;
        }
    }
    true
}
