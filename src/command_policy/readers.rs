//! 読むだけのコマンドの表。

use super::Role;
use super::options::{NONE, Options, short};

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
/// 入力の行を選ぶか並べ替えて、そのまま出すコマンド。
pub(super) const FILTERS: [&str; 8] = [
    "sort", "uniq", "head", "tail", "grep", "egrep", "rg", "cat",
];
