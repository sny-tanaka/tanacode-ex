//! Claude Code のバージョンの印（tanacode のステータスバーの「v2.1.358」と同じ）。
//!
//! 接続に使う Claude Code CLI の版（`claude --version`）を、tanacode-ex で動作を確かめた版（`VERIFIED`）と
//! 比べます。CLI は低い版でも高い版でも引数や出力の形が違うことがあるので、同じ版でなければステータスバーの
//! 印の色とツールチップで知らせます。
//!
//! 版は `Watch` が 1 つだけ持ちます（CLI はどの Claude Code の接続でも同じ）。接続の状態を読んだとき
//! （`provider::cli_status`）と、`RECHECK_SECS` ごとの確かめ直し（`provider::claude_version`。`--version`
//! だけを動かす）で覚え直し、接続を読み直している間も前の版を出し続けます。

use crate::{ProviderKind, icons::Icon, provider::CliStatus, theme};
use eframe::egui::Color32;
use std::cmp::Ordering;

/// tanacode-ex で動作を確かめた Claude Code の版。版の数の正本はここだけです（`docs/architecture.md` の
/// 「確かめたこと」と一致することをテストで確かめます）。確かめ直したら、アプリの版と一緒に上げます。
pub(crate) const VERIFIED: &str = "2.1.358";

/// CLI の版を確かめ直す間隔（秒）。tanacode と同じ 10 分。
pub(crate) const RECHECK_SECS: f64 = 10.0 * 60.0;

/// 動作を確かめた版と比べた結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VersionMatch {
    /// 確かめた版と同じ。
    Same,
    /// 確かめた版より新しい。
    Newer,
    /// 確かめた版より古い（同じ数のプレリリースも、semver どおり古い）。
    Older,
    /// CLI が見つからないか、版が読めない。
    Missing,
}

impl VersionMatch {
    /// 入っている CLI のバージョン（`claude --version` の出力。例 `2.1.358 (Claude Code)`）を、`verified` と比べます。
    pub(crate) fn of(installed: Option<&str>, verified: &str) -> Self {
        let installed = installed.and_then(number).and_then(Version::parse);
        let (Some(installed), Some(verified)) = (installed, Version::parse(verified)) else {
            return Self::Missing;
        };
        match installed.cmp(&verified) {
            Ordering::Equal => Self::Same,
            Ordering::Greater => Self::Newer,
            Ordering::Less => Self::Older,
        }
    }

    /// 印のアイコン。同じならチェック、新しいときは ↑、古いときは ↓、見つからないときは !（どれも丸で囲む）。
    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::Same => Icon::CheckCircle,
            Self::Newer => Icon::ArrowUpCircle,
            Self::Older => Icon::ArrowDownCircle,
            Self::Missing => Icon::AlertCircle,
        }
    }

    /// 印の色。同じなら成功の色、新しいときは注意、古いときと見つからないときは危ない色（tanacode と同じ）。
    pub(crate) fn color(self) -> Color32 {
        match self {
            Self::Same => theme::OK,
            Self::Newer => theme::WARN,
            Self::Older | Self::Missing => theme::DANGER,
        }
    }

    /// ツールチップの理由の文言のキー（`{version}`・`{verified}` を差し込む）。
    pub(crate) fn reason_key(self) -> &'static str {
        match self {
            Self::Same => "claude_version_same",
            Self::Newer => "claude_version_newer",
            Self::Older => "claude_version_older",
            Self::Missing => "claude_version_missing",
        }
    }
}

/// 比べられる形の版。`major.minor.patch` と、あればプレリリース（`-beta.1`）。
/// プレリリースは同じ数の正式な版より古く、プレリリースどうしは semver どおり、点で区切った部分ごとに比べます。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    core: (u64, u64, u64),
    /// 正式な版は `Release` で、どのプレリリースより新しい。
    stage: Stage,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// プレリリースの部分（`beta.10` なら `[Text("beta"), Number(10)]`）。部分の数が多いほうが新しい（並びの比べ方と同じ）。
    Pre(Vec<PreId>),
    Release,
}

/// プレリリースの 1 つの部分。数だけの部分は数として比べ、字を含む部分より古い（semver どおり）。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PreId {
    Number(u64),
    Text(String),
}

impl PreId {
    fn parse(part: &str) -> Option<Self> {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        Some(if part.chars().all(|c| c.is_ascii_digit()) {
            Self::Number(part.parse().ok()?)
        } else {
            Self::Text(part.to_owned())
        })
    }
}

impl Version {
    /// `2.1.358`・`v2.1.358`・`2.1.358-beta.1` を読みます。形が違えば（`2.1`・`2.1.358.`・`2.1.358-`）`None`。
    fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let (core, stage) = match text.split_once('-') {
            Some((core, pre)) => {
                let ids = pre
                    .split('.')
                    .map(PreId::parse)
                    .collect::<Option<Vec<_>>>()?;
                (core, Stage::Pre(ids))
            }
            None => (text, Stage::Release),
        };
        let mut parts = core.split('.');
        let mut next = || {
            let part = parts.next()?;
            if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            part.parse::<u64>().ok()
        };
        let core = (next()?, next()?, next()?);
        parts.next().is_none().then_some(Self { core, stage })
    }
}

/// 出力の中の版の語（空白で区切った語のうち、最初に版として読めるもの。前の `v` は外す）。
/// 語の前後の括弧や読点などの記号（`(2.1.358)`・`2.1.358,`）は外してから読みます。バージョンの中に使う点と `-` は
/// 外さないので、`2.1.358.` のような形は読めないままです。
/// `2.1.358 (Claude Code)` なら `2.1.358`。
pub(crate) fn number(text: &str) -> Option<&str> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        })
        .find(|word| Version::parse(word).is_some())
        .map(|word| word.strip_prefix('v').unwrap_or(word))
}

/// 接続の CLI の状態から、版の出力を取ります。CLI が見つからなければ、版があっても `None`（見つからない）。
pub(crate) fn installed(status: &CliStatus) -> Option<&str> {
    status.path.as_ref().and(status.version.as_deref())
}

/// Claude Code の CLI の版の覚えと、確かめ直しの時刻。
#[derive(Debug, Default)]
pub(crate) struct Watch {
    /// 覚えている版の出力（`None` はまだ知らない、`Some(None)` は見つからない・読めない）。
    known: Option<Option<String>>,
    /// 最後に確かめ直しを始めた時刻（画面の時計）。
    checked_at: Option<f64>,
    /// 確かめ直している最中（終わるまで重ねて起こさない）。
    checking: bool,
    /// 版を覚えた回数の番号。確かめ直しは始めたときの番号を持ち、そのあとに `learn` で覚え直していたら
    /// （CLI の場所を変えたなど）、届いた結果は古いものとして捨てます。
    generation: u64,
}

impl Watch {
    /// 接続の状態を読んだときに、その版を覚えます（確かめ直しの最中の印は変えない）。
    pub(crate) fn learn(&mut self, status: &CliStatus) {
        self.known = Some(installed(status).map(str::to_owned));
        self.generation += 1;
    }

    /// 確かめ直しが終わったときに、その版を覚えます。`ticket` は `start_due` が返した番号で、そのあとに
    /// 覚え直していれば、結果は捨てます（最中の印はどちらでも外す）。
    pub(crate) fn finish(&mut self, ticket: u64, version: Option<String>) {
        self.checking = false;
        if ticket == self.generation {
            self.known = Some(version);
        }
    }

    /// 確かめ直しを始めるときなら、始めた印を付けて番号を返します（`finish` に渡す）。最初に呼ばれたときは、
    /// 起動時の読み込みに任せて時刻だけ置きます。`RECHECK_SECS` たつまでと、前の確かめ直しが終わるまでは始めません。
    pub(crate) fn start_due(&mut self, now: f64) -> Option<u64> {
        let Some(at) = self.checked_at else {
            self.checked_at = Some(now);
            return None;
        };
        if self.checking || now - at < RECHECK_SECS {
            return None;
        }
        self.checked_at = Some(now);
        self.checking = true;
        Some(self.generation)
    }

    /// 接続の種類に出す印（比べた結果と、版の語）。Claude Code の接続でないか、まだ版を知らなければ `None`。
    pub(crate) fn mark(&self, kind: ProviderKind) -> Option<(VersionMatch, Option<&str>)> {
        if kind != ProviderKind::Claude {
            return None;
        }
        let output = self.known.as_ref()?.as_deref();
        Some((VersionMatch::of(output, VERIFIED), output.and_then(number)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn status(path: bool, version: Option<&str>) -> CliStatus {
        CliStatus {
            path: path.then(|| PathBuf::from("/usr/local/bin/claude")),
            version: version.map(str::to_owned),
            ..CliStatus::default()
        }
    }

    #[test]
    fn 版は数として比べる() {
        let of = |installed: &str| VersionMatch::of(Some(installed), "2.1.358");
        assert_eq!(of("2.1.358 (Claude Code)"), VersionMatch::Same);
        assert_eq!(of("2.1.358"), VersionMatch::Same);
        // 字の順なら 2.1.1000 < 2.1.358 になるが、数として比べる
        assert_eq!(of("2.1.1000 (Claude Code)"), VersionMatch::Newer);
        assert_eq!(of("2.2.0"), VersionMatch::Newer);
        assert_eq!(of("2.1.99"), VersionMatch::Older);
        assert_eq!(of("1.9.999"), VersionMatch::Older);
    }

    #[test]
    fn プレリリースは同じ数の確かめた版より古い() {
        let of = |installed: &str| VersionMatch::of(Some(installed), "2.1.358");
        assert_eq!(of("2.1.358-beta.1 (Claude Code)"), VersionMatch::Older);
        assert_eq!(of("2.1.358-rc.2"), VersionMatch::Older);
        // 数が大きければ、プレリリースでも新しい
        assert_eq!(of("2.1.359-beta.1"), VersionMatch::Newer);
    }

    #[test]
    fn 読めない形は見つからない() {
        assert_eq!(VersionMatch::of(None, VERIFIED), VersionMatch::Missing);
        for output in [
            "Claude Code",
            "2.1",
            "2.1.358.",
            "2.1.358. (Claude Code)",
            "2.1.358-",
            "2.1.358-beta.",
            "2..346",
        ] {
            assert_eq!(
                VersionMatch::of(Some(output), VERIFIED),
                VersionMatch::Missing,
                "{output}"
            );
        }
    }

    #[test]
    fn 出力から版の語だけを取り出す() {
        assert_eq!(number("2.1.358 (Claude Code)"), Some("2.1.358"));
        assert_eq!(number("claude v2.1.358"), Some("2.1.358"));
        assert_eq!(
            number("2.1.358-beta.1 (Claude Code)"),
            Some("2.1.358-beta.1")
        );
        assert_eq!(number("Claude Code"), None);
    }

    #[test]
    fn cliの場所が無ければ_版があっても見つからない() {
        let mut watch = Watch::default();
        watch.learn(&status(false, Some("2.1.358 (Claude Code)")));
        assert_eq!(
            watch.mark(ProviderKind::Claude),
            Some((VersionMatch::Missing, None))
        );
        watch.learn(&status(true, Some("2.1.358 (Claude Code)")));
        assert_eq!(
            watch.mark(ProviderKind::Claude),
            Some((VersionMatch::Same, Some("2.1.358")))
        );
    }

    #[test]
    fn claude_code_の接続でなければ_印を出さない() {
        let mut watch = Watch::default();
        // まだ版を知らなければ、Claude Code でも出さない
        assert_eq!(watch.mark(ProviderKind::Claude), None);
        watch.learn(&status(true, Some("2.1.358 (Claude Code)")));
        for kind in [
            ProviderKind::Codex,
            ProviderKind::OpenAI,
            ProviderKind::Gemini,
            ProviderKind::Ollama,
            ProviderKind::Compatible,
        ] {
            assert_eq!(watch.mark(kind), None, "{kind:?}");
        }
    }

    #[test]
    fn 確かめ直しは10分たつまで始めず_最中は重ねない() {
        let mut watch = Watch::default();
        // 最初は起動時の読み込みに任せて、時刻だけ置く
        assert_eq!(watch.start_due(100.0), None);
        assert_eq!(watch.start_due(100.0 + RECHECK_SECS - 1.0), None);
        let ticket = watch.start_due(100.0 + RECHECK_SECS).unwrap();
        // 終わるまでは、時間がたっても重ねて起こさない
        assert_eq!(watch.start_due(100.0 + RECHECK_SECS * 3.0), None);
        watch.finish(ticket, Some("2.1.359 (Claude Code)".to_owned()));
        assert_eq!(
            watch.mark(ProviderKind::Claude),
            Some((VersionMatch::Newer, Some("2.1.359")))
        );
        // 終わったあとは、始めた時刻から 10 分たてば、また始める
        assert!(watch.start_due(100.0 + RECHECK_SECS * 3.0).is_some());
    }

    #[test]
    fn 接続の状態を読み直しても_確かめ直しの最中の印は残る() {
        let mut watch = Watch::default();
        watch.learn(&status(true, Some("2.1.358 (Claude Code)")));
        watch.start_due(0.0);
        assert!(watch.start_due(RECHECK_SECS).is_some());
        watch.learn(&status(true, Some("2.1.358 (Claude Code)")));
        assert_eq!(watch.start_due(RECHECK_SECS * 2.0), None);
    }

    #[test]
    fn 確かめ直しの最中に覚え直したら_あとから届いた古い結果は捨てる() {
        let mut watch = Watch::default();
        watch.learn(&status(true, Some("2.1.200 (Claude Code)")));
        watch.start_due(0.0);
        let ticket = watch.start_due(RECHECK_SECS).unwrap();
        // 確かめ直しの最中に CLI の場所を変え、新しい場所の版を読んだ
        watch.learn(&status(true, Some("2.1.358 (Claude Code)")));
        // 古い場所の結果があとから届いても、新しい場所の版を残す
        watch.finish(ticket, Some("2.1.200 (Claude Code)".to_owned()));
        assert_eq!(
            watch.mark(ProviderKind::Claude),
            Some((VersionMatch::Same, Some("2.1.358")))
        );
        // 最中の印は外れているので、次の確かめ直しは始められる
        assert!(watch.start_due(RECHECK_SECS * 2.0).is_some());
    }

    #[test]
    fn プレリリースどうしは部分ごとに_数は数として比べる() {
        let parse = |text: &str| Version::parse(text).unwrap();
        // 字の順なら beta.10 < beta.2 になるが、数として比べる
        assert!(parse("2.1.358-beta.10") > parse("2.1.358-beta.2"));
        // 数だけの部分は、字を含む部分より古い
        assert!(parse("2.1.358-1") < parse("2.1.358-alpha"));
        // 字の部分は字の順
        assert!(parse("2.1.358-alpha") < parse("2.1.358-beta"));
        // 前の部分が同じなら、部分の多いほうが新しい
        assert!(parse("2.1.358-alpha") < parse("2.1.358-alpha.1"));
        assert!(parse("2.1.358-rc.1") < parse("2.1.358"));
    }

    #[test]
    fn 語の前後の記号は外して読む() {
        assert_eq!(number("Claude Code (2.1.358)"), Some("2.1.358"));
        assert_eq!(number("2.1.358, Claude Code"), Some("2.1.358"));
        assert_eq!(number("[v2.1.358-beta.1]"), Some("2.1.358-beta.1"));
        assert_eq!(
            VersionMatch::of(Some("Claude Code (2.1.358)"), VERIFIED),
            VersionMatch::Same
        );
        // 版の中に使う点は外さないので、末尾の点は読めないまま
        assert_eq!(number("(2.1.358.)"), None);
    }

    #[test]
    fn 確かめた版は文書の確かめたことと同じ() {
        let doc = include_str!("../docs/architecture.md");
        assert!(
            doc.contains(&format!("確かめたこと: Claude Code CLI {VERIFIED} が")),
            "docs/architecture.md の「確かめたこと」の版を VERIFIED と合わせてください"
        );
    }
}
