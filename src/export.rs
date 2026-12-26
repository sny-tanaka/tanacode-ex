//! 作業の書き出し（tanacode の renderer/export の移植）。
//!
//! エージェントの会話を、ブラウザで読める 1 つの HTML にします。範囲（どの発言からどの発言まで）と、入れるもの（ツールの結果・
//! 差分）を選べ、ホームフォルダのパスは `~` に置き換えられます。書き出した中身は、どこにも送らずに人が選んだ場所に保存します。

use crate::{
    markdown_text::{Block, CellAlign, Span},
    store::Entry,
};
use std::fmt::Write as _;

/// 書き出しに入れるもの。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Options {
    pub tool_output: bool,
    pub diffs: bool,
    /// ホームフォルダのパスを `~` に置き換える。
    pub home_to_tilde: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            tool_output: true,
            diffs: true,
            home_to_tilde: true,
        }
    }
}

/// HTML の先頭と見出しに使う文（画面の言語で渡します）。
pub(crate) struct Texts {
    pub workspace: String,
    pub branch: String,
    pub range: String,
    pub omitted: String,
    pub files: String,
    pub exported_at: String,
    pub user: String,
    pub tool_output: String,
    /// 届いたファイルのカードの見出し（「@名前 から届いたファイル」）と、断ったときの言葉（わけごと）。
    pub sent_files: String,
    pub sent_failed: String,
    pub sent_failed_folder: String,
}

/// 書き出しの材料。
pub(crate) struct Source<'a> {
    pub title: &'a str,
    pub workspace: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub entries: &'a [Entry],
    pub home: Option<&'a str>,
    /// 書き出した時刻の表示（呼ぶ側で手元の時刻にしたもの）。
    pub exported_at: &'a str,
    /// 範囲の表示（例: 全体（発言 12 件））。
    pub range: &'a str,
    /// 入れなかったもの（例: ツールの結果）。無ければ空。
    pub omitted: &'a [String],
}

/// 範囲の選択肢にする、人の発言（`entries` の位置と、短い文）。
pub(crate) fn prompts(entries: &[Entry]) -> Vec<(usize, String)> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            Entry::User(text) | Entry::Mention { text, .. } => Some((index, text.clone())),
            _ => None,
        })
        .collect()
}

/// `from` 番目の発言から `to` 番目の発言（への応答の終わり）までの行。最初の発言からなら、その前の行も入れます。
pub(crate) fn slice(entries: &[Entry], from: usize, to: usize) -> &[Entry] {
    let prompts = prompts(entries);
    if prompts.is_empty() {
        return entries;
    }
    let to = to.min(prompts.len() - 1);
    let from = from.min(to);
    let start = if from == 0 { 0 } else { prompts[from].0 };
    let end = prompts
        .get(to + 1)
        .map(|(index, _)| *index)
        .unwrap_or(entries.len());
    &entries[start..end]
}

/// 範囲に入るものの数（確認の画面に出します）: 発言、返事、ツール、ツールの結果、差分。
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Counts {
    pub prompts: usize,
    pub replies: usize,
    pub tools: usize,
    pub outputs: usize,
    pub diffs: usize,
}

pub(crate) fn counts(entries: &[Entry]) -> Counts {
    let mut counts = Counts::default();
    for entry in entries {
        match entry {
            Entry::User(_) | Entry::Mention { .. } => counts.prompts += 1,
            Entry::Assistant { .. } => counts.replies += 1,
            Entry::Tools(rows) => {
                counts.tools += rows.len();
                counts.outputs += rows.iter().filter(|row| !row.output.is_empty()).count();
                counts.diffs += rows.iter().filter(|row| row.patch.is_some()).count();
            }
            Entry::Notice { .. }
            | Entry::Thinking(_)
            | Entry::Aside(_)
            | Entry::SentFiles(_)
            | Entry::AttachedFiles(_) => {}
        }
    }
    counts
}

/// 保存するファイルの名前（題から。パスの区切りなどを除き、先頭の `.` は外します）。
pub(crate) fn file_name(title: &str, fallback: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches(|c: char| c.is_whitespace() || c == '.');
    let name: String = trimmed.trim().chars().take(120).collect();
    let name = if name.is_empty() {
        fallback.to_owned()
    } else {
        name
    };
    format!("{name}.html")
}

/// 書き出す HTML を作ります。
pub(crate) fn render(source: &Source, options: Options, texts: &Texts) -> String {
    let tilde = |text: &str| -> String {
        match source
            .home
            .filter(|home| options.home_to_tilde && !home.is_empty())
        {
            Some(home) => text.replace(home, "~"),
            None => text.to_owned(),
        }
    };
    let mut body = String::new();
    let title = tilde(source.title);
    let _ = write!(body, "<h1>{}</h1>\n<dl class=\"meta\">", escape(&title));
    let mut meta = |label: &str, value: &str| {
        let _ = write!(body, "<dt>{}</dt><dd>{}</dd>", escape(label), escape(value));
    };
    if let Some(workspace) = source.workspace {
        meta(&texts.workspace, &tilde(workspace));
    }
    if let Some(branch) = source.branch {
        meta(&texts.branch, branch);
    }
    meta(&texts.range, source.range);
    if !source.omitted.is_empty() {
        meta(&texts.omitted, &source.omitted.join(" / "));
    }
    meta(&texts.exported_at, source.exported_at);
    body.push_str("</dl>\n");
    let files = changed_files(source.entries);
    if !files.is_empty() {
        let _ = write!(
            body,
            "<h2>{}</h2>\n<ul class=\"files\">",
            escape(&texts.files)
        );
        for (path, added, removed) in files {
            let _ = write!(
                body,
                "<li><code>{}</code> <span class=\"add\">+{added}</span> <span class=\"del\">-{removed}</span></li>",
                escape(&tilde(&path))
            );
        }
        body.push_str("</ul>\n");
    }
    body.push_str("<main>\n");
    for entry in source.entries {
        match entry {
            Entry::User(text) => {
                let _ = writeln!(
                    body,
                    "<section class=\"user\"><div class=\"who\">{}</div>{}</section>",
                    escape(&texts.user),
                    markdown(&tilde(text))
                );
            }
            Entry::Mention { header, text, .. } => {
                let _ = writeln!(
                    body,
                    "<section class=\"user\"><div class=\"who\">{}</div>{}</section>",
                    escape(&tilde(header)),
                    markdown(&tilde(text))
                );
            }
            Entry::Assistant { label, text } => {
                let _ = writeln!(
                    body,
                    "<section class=\"assistant\"><div class=\"who\">{}</div>{}</section>",
                    escape(label),
                    markdown(&tilde(text))
                );
            }
            Entry::Notice { text, kind } => {
                let class = if kind.is_error() {
                    "notice error"
                } else {
                    "notice"
                };
                let _ = writeln!(body, "<p class=\"{class}\">{}</p>", escape(&tilde(text)));
            }
            // 考えと補足の行は、画面だけの記録なので書き出さない（依頼・応答・ツールの記録を残す）。
            // 人が添えたファイルの名前は、呼ぶ側がすぐ前の依頼の文に足してある（`TanacodeApp::entries_with_notes`）ので、
            // 重ねて出さない。
            Entry::Thinking(_) | Entry::Aside(_) | Entry::AttachedFiles(_) => {}
            // 届いたファイルは、tanacode の書き出しと同じく、押せない名前だけのカード（絵は入れない）。
            Entry::SentFiles(sent) => {
                body.push_str("<div class=\"sent-files\">\n");
                let _ = writeln!(
                    body,
                    "<div class=\"who\">{}</div>",
                    escape(&texts.sent_files)
                );
                if let Some(refusal) = sent.refusal {
                    let reason = match refusal {
                        crate::store::SendRefusal::Missing => &texts.sent_failed,
                        crate::store::SendRefusal::Folder => &texts.sent_failed_folder,
                    };
                    let _ = writeln!(body, "<p class=\"notice error\">{}</p>", escape(reason));
                }
                if let Some(caption) = &sent.caption {
                    let _ = writeln!(body, "<p>{}</p>", escape(&tilde(caption)));
                }
                body.push_str("<ul>\n");
                for path in &sent.paths {
                    let _ = writeln!(body, "<li>{}</li>", escape(&tilde(&path.to_string_lossy())));
                }
                body.push_str("</ul>\n</div>\n");
            }
            Entry::Tools(rows) => {
                body.push_str("<div class=\"tools\">\n");
                for row in rows {
                    let state = match row.ok {
                        Some(true) => "ok",
                        Some(false) => "failed",
                        None => "stopped",
                    };
                    let _ = write!(
                        body,
                        "<details class=\"tool {state}\"><summary><b>{}</b> {}</summary>",
                        escape(&row.name),
                        escape(&tilde(&row.summary))
                    );
                    if options.diffs
                        && let Some(patch) = &row.patch
                    {
                        body.push_str("<pre class=\"diff\">");
                        for line in &patch.lines {
                            let class = match line.chars().next() {
                                Some('+') => "add",
                                Some('-') => "del",
                                Some('@') => "hunk",
                                _ => "same",
                            };
                            let _ = writeln!(
                                body,
                                "<span class=\"{class}\">{}</span>",
                                escape(&tilde(line))
                            );
                        }
                        body.push_str("</pre>");
                    }
                    if options.tool_output && !row.output.is_empty() {
                        let _ = write!(
                            body,
                            "<div class=\"label\">{}</div><pre>{}</pre>",
                            escape(&texts.tool_output),
                            escape(&tilde(&row.output))
                        );
                    }
                    body.push_str("</details>\n");
                }
                body.push_str("</div>\n");
            }
        }
    }
    body.push_str("</main>\n");
    format!(
        "<!DOCTYPE html>\n<html lang=\"ja\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"generator\" content=\"tanacode-ex\">\n<title>{}</title>\n<style>{CSS}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        escape(&title)
    )
}

/// 書いたファイル（パス、足した行、消した行）。同じファイルはまとめます。
fn changed_files(entries: &[Entry]) -> Vec<(String, usize, usize)> {
    let mut files: Vec<(String, usize, usize)> = Vec::new();
    for entry in entries {
        let Entry::Tools(rows) = entry else {
            continue;
        };
        for row in rows {
            let Some(patch) = &row.patch else {
                continue;
            };
            match files.iter_mut().find(|(path, ..)| *path == row.summary) {
                Some(file) => {
                    file.1 += patch.added;
                    file.2 += patch.removed;
                }
                None => files.push((row.summary.clone(), patch.added, patch.removed)),
            }
        }
    }
    files
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 画面と同じ読み方の Markdown を HTML にします。
fn markdown(text: &str) -> String {
    let mut out = String::new();
    let mut in_list = false;
    for block in crate::markdown_text::parse(text) {
        let item = matches!(block, Block::Item { .. });
        if in_list && !item {
            out.push_str("</ul>");
            in_list = false;
        }
        match block {
            Block::Paragraph(spans) => {
                let _ = write!(out, "<p>{}</p>", spans_html(&spans));
            }
            Block::Heading { spans, .. } => {
                let _ = write!(out, "<h3>{}</h3>", spans_html(&spans));
            }
            Block::Item {
                depth,
                marker,
                spans,
            } => {
                if !in_list {
                    out.push_str("<ul class=\"md\">");
                    in_list = true;
                }
                let _ = write!(
                    out,
                    "<li style=\"margin-left:{}em\"><span class=\"marker\">{}</span> {}</li>",
                    depth * 2,
                    escape(&marker),
                    spans_html(&spans)
                );
            }
            Block::Quote(spans) => {
                let _ = write!(out, "<blockquote>{}</blockquote>", spans_html(&spans));
            }
            Block::Rule => out.push_str("<hr>"),
            Block::Code { code, .. } => {
                let _ = write!(out, "<pre>{}</pre>", escape(&code));
            }
            Block::Table { aligns, head, rows } => {
                let align = |index: usize| match aligns.get(index) {
                    Some(CellAlign::Center) => " style=\"text-align:center\"",
                    Some(CellAlign::Right) => " style=\"text-align:right\"",
                    _ => "",
                };
                out.push_str("<table><thead><tr>");
                for (index, cell) in head.iter().enumerate() {
                    let _ = write!(out, "<th{}>{}</th>", align(index), spans_html(cell));
                }
                out.push_str("</tr></thead><tbody>");
                for row in &rows {
                    out.push_str("<tr>");
                    for (index, cell) in row.iter().enumerate() {
                        let _ = write!(out, "<td{}>{}</td>", align(index), spans_html(cell));
                    }
                    out.push_str("</tr>");
                }
                out.push_str("</tbody></table>");
            }
        }
    }
    if in_list {
        out.push_str("</ul>");
    }
    out
}

fn spans_html(spans: &[Span]) -> String {
    let mut out = String::new();
    for span in spans {
        match span {
            Span::Text(text) => out.push_str(&escape(text)),
            Span::Path(found) => out.push_str(&escape(&found.text)),
            Span::Bold(text) => {
                let _ = write!(out, "<strong>{}</strong>", escape(text));
            }
            Span::Italic(text) => {
                let _ = write!(out, "<em>{}</em>", escape(text));
            }
            Span::Code(text) => {
                let _ = write!(out, "<code>{}</code>", escape(text));
            }
            Span::Link { text, url } => {
                // 開いたときに動くもの（javascript: など）は、リンクにしない。
                if url.starts_with("https://") || url.starts_with("http://") {
                    let _ = write!(
                        out,
                        "<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                        escape(url),
                        escape(text)
                    );
                } else {
                    out.push_str(&escape(text));
                }
            }
            Span::Mention(name) => {
                let _ = write!(out, "<span class=\"mention\">@{}</span>", escape(name));
            }
        }
    }
    out
}

const CSS: &str = "
:root{color-scheme:light dark;--fg:#1f2328;--muted:#656d76;--bg:#fff;--panel:#f6f8fa;--border:#d0d7de;--add:#1a7f37;--del:#cf222e;--accent:#0969da}
@media (prefers-color-scheme:dark){:root{--fg:#e6edf3;--muted:#8d96a0;--bg:#0d1117;--panel:#161b22;--border:#30363d;--add:#3fb950;--del:#f85149;--accent:#4493f8}}
body{margin:0 auto;max-width:880px;padding:32px 20px;font:15px/1.7 -apple-system,BlinkMacSystemFont,'Hiragino Sans','Noto Sans JP',sans-serif;color:var(--fg);background:var(--bg)}
h1{font-size:22px;margin:0 0 12px}h2{font-size:15px;margin:20px 0 6px}h3{font-size:15px;margin:12px 0 4px}
.meta{display:grid;grid-template-columns:max-content 1fr;gap:2px 16px;color:var(--muted);font-size:13px;margin:0 0 16px}.meta dd{margin:0;color:var(--fg)}
.files{font-size:13px;padding-left:20px}.add{color:var(--add)}.del{color:var(--del)}.hunk{color:var(--muted)}
section{border-top:1px solid var(--border);padding:12px 0}.who{font-weight:600;font-size:13px;color:var(--muted);margin-bottom:4px}
section.user{background:var(--panel);border-radius:8px;padding:12px 16px;border:none;margin:12px 0}
section p{margin:4px 0}ul.md{list-style:none;padding:0;margin:4px 0}.marker{color:var(--muted)}
pre{background:var(--panel);border:1px solid var(--border);border-radius:6px;padding:10px 12px;overflow:auto;font:12px/1.5 ui-monospace,Menlo,monospace;white-space:pre-wrap;word-break:break-word}
code{font:13px ui-monospace,Menlo,monospace;background:var(--panel);border-radius:4px;padding:1px 4px}
pre.diff span{display:block}blockquote{border-left:3px solid var(--border);margin:4px 0;padding-left:12px;color:var(--muted)}
table{border-collapse:collapse;margin:6px 0}th,td{border:1px solid var(--border);padding:4px 8px}
.tools{margin:6px 0}.tool{font-size:13px;margin:2px 0}.tool summary{cursor:pointer;color:var(--muted)}.tool.failed summary b{color:var(--del)}
.label{font-size:12px;color:var(--muted);margin-top:6px}.notice{font-size:13px;color:var(--muted)}.notice.error{color:var(--del)}
.mention{color:var(--accent);font-weight:600}a{color:var(--accent)}
";

/// 書き出した HTML を保存します。会話には社内の情報や API キーが入ることがあるので、ほかのユーザーからは読めないようにします。
pub(crate) fn save(path: &std::path::Path, html: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let mut file = options.open(path)?;
        // mode は新しく作るときにしか効かないので、上書きしたときのために付け直す。
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        std::io::Write::write_all(&mut file, html.as_bytes())
    }
    #[cfg(not(unix))]
    {
        let mut file = options.open(path)?;
        std::io::Write::write_all(&mut file, html.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ToolEntry;

    fn entries() -> Vec<Entry> {
        vec![
            Entry::Notice {
                text: "始めました".to_owned(),
                kind: crate::store::NoticeKind::Info,
            },
            Entry::User("1 つ目 <b>".to_owned()),
            Entry::Assistant {
                label: "Claude".to_owned(),
                text: "**できました** [見る](javascript:alert(1)) /home/me/a.rs".to_owned(),
            },
            Entry::Tools(vec![ToolEntry {
                id: "t1".to_owned(),
                name: "write_workspace_file".to_owned(),
                summary: "src/a.rs".to_owned(),
                ok: Some(true),
                output: "書きました: /home/me/a.rs".to_owned(),
                patch: Some(crate::diff::unified("a\n", "b\n")),
                file: Some("src/a.rs".to_owned()),
                arguments: Default::default(),
                judged: Vec::new(),
            }]),
            Entry::User("2 つ目".to_owned()),
            Entry::Assistant {
                label: "Claude".to_owned(),
                text: "はい".to_owned(),
            },
        ]
    }

    fn texts() -> Texts {
        Texts {
            workspace: "Workspace".to_owned(),
            branch: "Branch".to_owned(),
            range: "Range".to_owned(),
            omitted: "Omitted".to_owned(),
            files: "Changed files".to_owned(),
            exported_at: "Exported".to_owned(),
            user: "You".to_owned(),
            tool_output: "Output".to_owned(),
            sent_files: "Files from @coder".to_owned(),
            sent_failed: "Failed to send".to_owned(),
            sent_failed_folder: "Failed to send (folders can't be sent)".to_owned(),
        }
    }

    #[test]
    fn 範囲は発言で区切り_最初からなら前の行も入れる() {
        let entries = entries();
        assert_eq!(prompts(&entries).len(), 2);
        assert_eq!(slice(&entries, 0, 0).len(), 4);
        assert_eq!(slice(&entries, 1, 1).len(), 2);
        assert_eq!(slice(&entries, 0, 9).len(), 6);
        let counts = counts(slice(&entries, 0, 1));
        assert_eq!(
            counts,
            Counts {
                prompts: 2,
                replies: 2,
                tools: 1,
                outputs: 1,
                diffs: 1
            }
        );
    }

    #[test]
    fn 届いたファイルは押せない名前だけのカードで書き出し_断ったわけも書く() {
        use crate::store::{SendRefusal, SentFiles};
        use std::path::PathBuf;
        let entries = vec![
            Entry::SentFiles(SentFiles {
                paths: vec![
                    PathBuf::from("/home/me/project/a<b>.png"),
                    PathBuf::from("/tmp/report.md"),
                ],
                caption: Some("結果 /home/me".to_owned()),
                refusal: None,
            }),
            Entry::SentFiles(SentFiles {
                paths: vec![PathBuf::from("/home/me/project/docs")],
                caption: None,
                refusal: Some(SendRefusal::Folder),
            }),
        ];
        let source = Source {
            title: "t",
            workspace: None,
            branch: None,
            entries: &entries,
            home: Some("/home/me"),
            exported_at: "2026-12-19 12:00",
            range: "全体",
            omitted: &[],
        };
        let html = render(&source, Options::default(), &texts());
        // 見出しが 2 枚、名前は逃がしてホームを ~ にし、絵とリンクは入れない
        assert_eq!(html.matches("<div class=\"sent-files\">").count(), 2);
        assert_eq!(html.matches("Files from @coder").count(), 2);
        assert!(html.contains("<li>~/project/a&lt;b&gt;.png</li>"));
        assert!(html.contains("<li>/tmp/report.md</li>"));
        assert!(html.contains("<p>結果 ~</p>"));
        assert!(!html.contains("<img") && !html.contains("<a "));
        // 断ったわけは、わけごとの言葉で 1 つだけ
        assert_eq!(
            html.matches(&escape("Failed to send (folders can't be sent)"))
                .count(),
            1
        );
        assert_eq!(counts(&entries), Counts::default());
    }

    #[test]
    fn 書き出しは中身を逃がし_選んだものだけ入れる() {
        let entries = entries();
        let source = Source {
            title: "直す /home/me",
            workspace: Some("/home/me/project"),
            branch: Some("main"),
            entries: &entries,
            home: Some("/home/me"),
            exported_at: "2026-12-13 21:30",
            range: "全体",
            omitted: &[],
        };
        let html = render(&source, Options::default(), &texts());
        assert!(html.contains("1 つ目 &lt;b&gt;"));
        assert!(html.contains("<strong>できました</strong>"));
        assert!(!html.contains("href=\"javascript"));
        assert!(html.contains("~/project") && !html.contains("/home/me"));
        assert!(html.contains("<span class=\"add\">+b</span>"));
        assert!(html.contains("書きました: ~/a.rs"));
        assert!(html.contains("<code>src/a.rs</code>"));
        let options = Options {
            tool_output: false,
            diffs: false,
            home_to_tilde: false,
        };
        let html = render(&source, options, &texts());
        assert!(!html.contains("書き込みました") && !html.contains("+b</span>"));
        assert!(html.contains("/home/me/project"));
        assert_eq!(file_name("../.秘密: メモ", "export"), "秘密  メモ.html");
        assert_eq!(file_name("  ", "export"), "export.html");
    }
}
