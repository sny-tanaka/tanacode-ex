//! 行単位の差分（unified 形式）。ツールのカードと書き込みの確認で、変えた行を赤と緑で出すのに使います。
//!
//! tanacode は Claude Code の `structuredPatch`（前後 3 行の文脈付きのかたまり）をそのまま出していました。
//! tanacode-ex はファイルを自分で書くので、書く前と後の中身から同じ形を作ります。

/// 1 つのかたまりの前後に付ける、変わっていない行の数（Claude Code と同じ 3 行）。
const CONTEXT: usize = 3;
/// 画面に持つ差分の行の上限（tanacode の `PATCH_LINES` と同じ）。超えた分は数だけ残します。
pub(crate) const MAX_LINES: usize = 300;
/// 差分を作る行の数の上限。これを超える書き換えは、足した行と消した行の数だけを出します。
const MAX_DIFF_LINES: usize = 20_000;

/// 差分。`lines` は `@@ -1,3 +1,4 @@`・`+足した行`・`-消した行`・` 変わらない行` の並びです。
/// `Eq` も付ける（`Arc<Patch>` を比べるとき、同じものを指していれば中身を比べずに済む）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Patch {
    pub lines: Vec<String>,
    pub added: usize,
    pub removed: usize,
    /// `MAX_LINES` を超えて省いた行の数。
    pub omitted: usize,
}

/// 差分の 1 行の種類（Mac の差分の行とスマホの画面で同じに見分ける）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffLine {
    Added,
    Removed,
    Hunk,
    Context,
}

impl DiffLine {
    pub(crate) fn of(line: &str) -> Self {
        if line.starts_with("@@") {
            Self::Hunk
        } else if line.starts_with('+') {
            Self::Added
        } else if line.starts_with('-') {
            Self::Removed
        } else {
            Self::Context
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Added => "add",
            Self::Removed => "remove",
            Self::Hunk => "hunk",
            Self::Context => "same",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Same,
    Add,
    Remove,
}

impl Patch {
    /// スマホの画面に返す形（行と、Mac の差分の行と同じ `DiffLine` の種類）。git の差分とツールの差分で同じ形にする。
    pub(crate) fn remote_value(&self) -> serde_json::Value {
        serde_json::json!({
            "lines": self
                .lines
                .iter()
                .map(|line| serde_json::json!({ "text": line, "kind": DiffLine::of(line).id() }))
                .collect::<Vec<_>>(),
            "added": self.added,
            "removed": self.removed,
            "omitted": self.omitted,
        })
    }

    /// 書いたあとのファイルで、最初に変わった行（1 から）。ファイルを開いてその行を見せるのに使う
    /// （tanacode の `firstChangedLine` と同じく、最初のかたまりの後の側の始まりから、変わった行まで数える）。
    /// 行の照らし合わせをしなかった大きな書き換えは `None`。
    pub(crate) fn first_changed_line(&self) -> Option<usize> {
        let head = self.lines.first()?;
        let start: usize = head
            .strip_prefix("@@ -")?
            .split_once(" +")?
            .1
            .split([',', ' '])
            .next()?
            .parse()
            .ok()?;
        let context = self.lines[1..]
            .iter()
            .take_while(|line| DiffLine::of(line) == DiffLine::Context)
            .count();
        Some((start + context).max(1))
    }
}

/// 書く前と後の中身から、差分を作ります。
pub(crate) fn unified(before: &str, after: &str) -> Patch {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    if old.len() + new.len() > MAX_DIFF_LINES {
        // 大きすぎる書き換えは、行ごとの照らし合わせをせず、全部を消して足したものとして数える。
        return Patch {
            added: new.len(),
            removed: old.len(),
            ..Patch::default()
        };
    }
    let ops = script(&old, &new, usize::MAX);
    let mut patch = Patch::default();
    for op in &ops {
        match op {
            Op::Add => patch.added += 1,
            Op::Remove => patch.removed += 1,
            Op::Same => {}
        }
    }
    let mut lines = Vec::new();
    // かたまりに分ける。変わった行の前後 CONTEXT 行までを 1 つにまとめる。
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| **op != Op::Same)
        .map(|(index, _)| index)
        .collect();
    let mut index = 0;
    while index < changed.len() {
        let start = changed[index].saturating_sub(CONTEXT);
        let mut end = changed[index];
        while index + 1 < changed.len() && changed[index + 1] <= end + 2 * CONTEXT + 1 {
            index += 1;
            end = changed[index];
        }
        let end = (end + CONTEXT + 1).min(ops.len());
        // かたまりの始まりの、前と後の行番号（1 から）。
        let (mut old_line, mut new_line) = (1, 1);
        for op in &ops[..start] {
            match op {
                Op::Same => {
                    old_line += 1;
                    new_line += 1;
                }
                Op::Add => new_line += 1,
                Op::Remove => old_line += 1,
            }
        }
        let (mut old_at, mut new_at) = (old_line - 1, new_line - 1);
        let mut body = Vec::new();
        let (mut old_count, mut new_count) = (0, 0);
        for op in &ops[start..end] {
            match op {
                Op::Same => {
                    body.push(format!(" {}", old[old_at]));
                    old_at += 1;
                    new_at += 1;
                    old_count += 1;
                    new_count += 1;
                }
                Op::Add => {
                    body.push(format!("+{}", new[new_at]));
                    new_at += 1;
                    new_count += 1;
                }
                Op::Remove => {
                    body.push(format!("-{}", old[old_at]));
                    old_at += 1;
                    old_count += 1;
                }
            }
        }
        // 空のファイルの側は、unified 形式に合わせて 0 行目から始まるとする。
        let old_start = if old_count == 0 {
            old_line - 1
        } else {
            old_line
        };
        let new_start = if new_count == 0 {
            new_line - 1
        } else {
            new_line
        };
        lines.push(format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        ));
        lines.extend(body);
        index += 1;
    }
    if lines.len() > MAX_LINES {
        patch.omitted = lines.len() - MAX_LINES;
        lines.truncate(MAX_LINES);
    }
    patch.lines = lines;
    patch
}

/// 行の印を作るときの、違いの数の上限。超えたら、間の行を全部「変えた」にします
/// （編集のたびに作り直すので、照らし合わせの手間を抑える）。
const MAX_MARK_EDITS: usize = 2_000;

/// エディタの行番号の左に出す、基点からの行の変わり方（足した行は `OK`、変えた行は `WARN`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineChange {
    Added,
    Modified,
}

/// 今の中身の行ごとの変わり方と、行を消した所。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineMarks {
    /// 今の中身の行ごと（0 から）。変わっていない行は `None`。
    pub lines: Vec<Option<LineChange>>,
    /// 行を消した所。その上にある今の行の数（0 なら 1 行目の上。`DANGER` の印を行の境に出す）。
    pub removed: Vec<usize>,
}

/// 基点の中身（`before`）と今の中身（`after`）から、行の印を作ります。
/// 足しただけのかたまりは「足した」、消して足したかたまりは「変えた」、消しただけのかたまりは「消した所」です。
pub(crate) fn line_marks(before: &str, after: &str) -> LineMarks {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let ops = if old.len() + new.len() > MAX_DIFF_LINES {
        script(&old, &new, 0)
    } else {
        script(&old, &new, MAX_MARK_EDITS)
    };
    let mut marks = LineMarks {
        lines: vec![None; new.len()],
        removed: Vec::new(),
    };
    let (mut at, mut index) = (0, 0);
    while index < ops.len() {
        if ops[index] == Op::Same {
            at += 1;
            index += 1;
            continue;
        }
        let (mut added, mut removed) = (0, 0);
        while index < ops.len() && ops[index] != Op::Same {
            match ops[index] {
                Op::Add => added += 1,
                Op::Remove => removed += 1,
                Op::Same => {}
            }
            index += 1;
        }
        if added == 0 {
            marks.removed.push(at);
            continue;
        }
        let change = if removed == 0 {
            LineChange::Added
        } else {
            LineChange::Modified
        };
        for line in &mut marks.lines[at..at + added] {
            *line = Some(change);
        }
        at += added;
    }
    marks
}

/// 2 つの行の並びを揃える手順（Myers の差分）。前と後で同じ行を飛ばしてから照らし合わせます。
/// 違いが `limit` を超えたら、間の行を全部消して足したものとします。
fn script(old: &[&str], new: &[&str], limit: usize) -> Vec<Op> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let mut ops = vec![Op::Same; prefix];
    ops.extend(myers(a, b, limit).unwrap_or_else(|| {
        let mut ops = vec![Op::Remove; a.len()];
        ops.extend(std::iter::repeat_n(Op::Add, b.len()));
        ops
    }));
    ops.extend(std::iter::repeat_n(Op::Same, suffix));
    ops
}

/// Myers の差分。違いが `limit` を超えたら照らし合わせをやめて `None` を返します。
fn myers(a: &[&str], b: &[&str], limit: usize) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 {
        return Some(vec![Op::Add; b.len()]);
    }
    if m == 0 {
        return Some(vec![Op::Remove; a.len()]);
    }
    let max = (n + m) as usize;
    let offset = max as isize;
    let mut v = vec![0isize; 2 * max + 2];
    // 回ごとの v のうち、さかのぼるときに読む -d-1..=d+1 だけを残す（頭の位置と一緒に）。
    // 全部を写すと、行が多く違いも多いときに、行の数 × 違いの数の大きさになるため。
    let mut trace: Vec<(usize, Vec<isize>)> = Vec::new();
    'outer: for d in 0..=max as isize {
        if d as usize > limit {
            return None;
        }
        let low = (offset - d - 1).max(0) as usize;
        let high = ((offset + d + 1) as usize).min(v.len() - 1);
        trace.push((low, v[low..=high].to_vec()));
        let mut k = -d;
        while k <= d {
            let index = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                break 'outer;
            }
            k += 2;
        }
    }
    // 道筋をさかのぼって、手順を組み立てる。
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for (d, (low, v)) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let k = x - y;
        let index = |k: isize| (k + offset) as usize - low;
        let prev_k = if k == -d || (k != d && v[index(k - 1)] < v[index(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[index(prev_k)];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op::Same);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == prev_x {
                ops.push(Op::Add);
            } else {
                ops.push(Op::Remove);
            }
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    Some(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 最初に変わった行を書いたあとのファイルの行で返す() {
        // 前に 3 行の文脈があるので、かたまりの始まり（2 行目）から 3 行進んだ 5 行目
        let patch = unified("a\nb\nc\nd\ne\nf\n", "a\nb\nc\nd\nE\nf\n");
        assert_eq!(patch.first_changed_line(), Some(5));
        // 先頭を変えた
        assert_eq!(unified("a\nb\n", "x\nb\n").first_changed_line(), Some(1));
        // 新しいファイル（前の側が 0 行）
        assert_eq!(unified("", "a\nb\n").first_changed_line(), Some(1));
        // 全部を消した（後の側が 0 行目から始まる）も 1 行目
        assert_eq!(unified("a\n", "").first_changed_line(), Some(1));
        // 変わらなかった・照らし合わせをしなかった
        assert_eq!(unified("a\n", "a\n").first_changed_line(), None);
        assert_eq!(Patch::default().first_changed_line(), None);
    }

    #[test]
    fn スマホに返す形は行と種類を並べる() {
        let value = unified("a\n", "b\n").remote_value();
        assert_eq!(
            value,
            serde_json::json!({
                "lines": [
                    { "text": "@@ -1,1 +1,1 @@", "kind": "hunk" },
                    { "text": "-a", "kind": "remove" },
                    { "text": "+b", "kind": "add" },
                ],
                "added": 1,
                "removed": 1,
                "omitted": 0,
            })
        );
    }

    #[test]
    fn 書き換えた行の前後3行を付けたかたまりにする() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nb\nc\nd\nE\nf\ng\nh\n";
        let patch = unified(before, after);
        assert_eq!(
            patch.lines,
            vec![
                "@@ -2,7 +2,7 @@",
                " b",
                " c",
                " d",
                "-e",
                "+E",
                " f",
                " g",
                " h"
            ]
        );
        assert_eq!((patch.added, patch.removed), (1, 1));
    }

    #[test]
    fn 新しいファイルは全部足した行になる() {
        let patch = unified("", "x\ny\n");
        assert_eq!(patch.lines, vec!["@@ -0,0 +1,2 @@", "+x", "+y"]);
        assert_eq!((patch.added, patch.removed), (2, 0));
    }

    #[test]
    fn 行の印は_足した行と変えた行と消した所に分ける() {
        let before = "a\nb\nc\nd\ne\n";
        // b を変え、c の後に 2 行足し、e を消した
        let after = "a\nB\nc\nx\ny\nd\n";
        let marks = line_marks(before, after);
        assert_eq!(
            marks.lines,
            vec![
                None,
                Some(LineChange::Modified),
                None,
                Some(LineChange::Added),
                Some(LineChange::Added),
                None
            ]
        );
        assert_eq!(marks.removed, vec![6]);
        // 先頭を消したら、1 行目の上（0）
        assert_eq!(line_marks("a\nb\n", "b\n").removed, vec![0]);
        // 新しいファイルは全部足した行
        assert_eq!(
            line_marks("", "x\ny").lines,
            vec![Some(LineChange::Added); 2]
        );
        assert_eq!(
            line_marks("same\n", "same\n"),
            LineMarks {
                lines: vec![None],
                removed: Vec::new()
            }
        );
    }

    #[test]
    fn 違いが多すぎるときは間の行を全部変えたにする() {
        let before: String = (0..MAX_MARK_EDITS * 2).map(|n| format!("{n}\n")).collect();
        let after: String = (0..MAX_MARK_EDITS * 2).map(|n| format!("x{n}\n")).collect();
        let marks = line_marks(&before, &after);
        assert!(
            marks
                .lines
                .iter()
                .all(|line| *line == Some(LineChange::Modified))
        );
        assert!(marks.removed.is_empty());
        // 照らし合わせを打ち切らない差分（unified）は、今までどおり
        assert_eq!(
            unified("a\nb\n", "a\nc\n").lines,
            vec!["@@ -1,2 +1,2 @@", " a", "-b", "+c"]
        );
    }

    #[test]
    fn 離れた変更は別のかたまりにする() {
        let before: String = (1..=20).map(|n| format!("{n}\n")).collect();
        let after: String = (1..=20)
            .map(|n| match n {
                2 => "two\n".to_owned(),
                18 => "eighteen\n".to_owned(),
                _ => format!("{n}\n"),
            })
            .collect();
        let patch = unified(&before, &after);
        let hunks: Vec<&String> = patch
            .lines
            .iter()
            .filter(|line| line.starts_with("@@"))
            .collect();
        assert_eq!(hunks, vec!["@@ -1,5 +1,5 @@", "@@ -15,6 +15,6 @@"]);
        assert_eq!((patch.added, patch.removed), (2, 2));
    }

    #[test]
    fn 行を足して消すと番号がずれても正しく数える() {
        let patch = unified("a\nb\nc\n", "a\nx\ny\nc\n");
        assert_eq!(
            patch.lines,
            vec!["@@ -1,3 +1,4 @@", " a", "-b", "+x", "+y", " c"]
        );
    }

    #[test]
    fn 変わらなければ差分は空() {
        assert_eq!(unified("a\nb\n", "a\nb\n"), Patch::default());
    }

    #[test]
    fn 長い差分は上限で切って数を残す() {
        let after: String = (0..400).map(|n| format!("{n}\n")).collect();
        let patch = unified("", &after);
        assert_eq!(patch.lines.len(), MAX_LINES);
        assert_eq!(patch.omitted, 401 - MAX_LINES);
        assert_eq!(patch.added, 400);
    }
}
