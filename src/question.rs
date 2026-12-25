//! エージェントが利用者に選択肢で聞くツール（tanacode の AskUserQuestion の質問のカードを移したもの）。
//!
//! tanacode は Claude Code の組み込みの AskUserQuestion を画面で受けていました。tanacode-ex は Claude Code でも
//! 読み書き・コマンドと Web 検索のほかの組み込みを使わせないので、同じ形の入力を持つ `ask_user_question` を自分で持ちます。
//! 答えの文も Claude Code と同じ形（`"質問"="答え" notes: 補足`）にして、モデルが同じように読めるようにします。

use serde_json::{Value, json};

pub(crate) const TOOL: &str = "ask_user_question";
/// 1 回に聞ける質問の数と、1 つの質問の選択肢の数（Claude Code の AskUserQuestion と同じ）。
const MAX_QUESTIONS: usize = 4;
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 4;

/// 選択肢。`preview` は選んだときに見せる中身（コードや画面の案など）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub label: String,
    pub description: String,
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Question {
    pub question: String,
    /// 短い見出し（12 字ほど）。
    pub header: String,
    pub multi_select: bool,
    pub options: Vec<Choice>,
}

/// 1 つの質問への答え。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Answer {
    pub question: String,
    pub answer: String,
    /// 選んだ選択肢に添えて、利用者が書いた補足。
    pub notes: Option<String>,
    /// 選んだ選択肢のプレビュー（1 つだけ選んだとき）。
    pub preview: Option<String>,
    /// `answer` を人が打ったか（偽なら選択肢の名前で、エージェントの文）。
    pub typed: bool,
}

/// 質問への画面の返事。画面は、カードを出したら `Pending`（答えはあとで別の依頼として届く）か、
/// ほかの質問がまだ答えを待っていれば `Busy` をすぐ返し、利用者の答えは待ちません。
#[derive(Debug, PartialEq)]
pub(crate) enum Reply {
    Pending,
    Busy,
}

/// 画面に出す質問。画面は `answer` にすぐ返事をします。
pub(crate) struct QuestionRequest {
    /// どのエージェントからの質問か（Provider とモデル）。
    pub agent: String,
    pub questions: Vec<Question>,
    /// チャンネルマスターに聞いたが人に回ったとき、カードに添える 1 行（マスターに任せていなければ `None`）。
    pub master_note: Option<crate::master_ask::MasterNote>,
    pub answer: tokio::sync::oneshot::Sender<Reply>,
}

/// 画面に出している質問（どのエージェントからか、と質問）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub agent: String,
    pub questions: Vec<Question>,
}

pub(crate) fn definition() -> Value {
    json!({"type":"function","function":{
        "name": TOOL,
        "description": "Ask the user one to four questions with choices. The call returns right away and does not wait: the questions are shown to the user as a card, and their answers arrive later as a new message. Use it when you need the user's decision to go on: an ambiguous requirement, a choice between approaches, or a preference. Do not use it for things you can find out yourself, and do not ask whether to continue. Each question has 2 to 4 options; the user can also type their own answer or add notes to the chosen option. Put the option you recommend first and add \"(Recommended)\" to its label.",
        "parameters": {"type":"object","properties":{
            "questions":{"type":"array","minItems":1,"maxItems":MAX_QUESTIONS,"description":"The questions to ask (1-4).","items":{"type":"object","properties":{
                "question":{"type":"string","description":"The complete question, ending with a question mark."},
                "header":{"type":"string","description":"A very short label shown as a chip (max 12 characters), e.g. \"Auth method\"."},
                "multiSelect":{"type":"boolean","description":"Set to true to let the user choose more than one option."},
                "options":{"type":"array","minItems":MIN_OPTIONS,"maxItems":MAX_OPTIONS,"description":"The choices (2-4). The user can always answer in their own words instead.","items":{"type":"object","properties":{
                    "label":{"type":"string","description":"The short text of the choice (1-5 words)."},
                    "description":{"type":"string","description":"What this choice means or what it leads to."},
                    "preview":{"type":"string","description":"Optional content shown when the user looks at this choice, such as a code snippet or a mockup. Monospace text."}
                },"required":["label","description"],"additionalProperties":false}}
            },"required":["question","header","options"],"additionalProperties":false}}
        },"required":["questions"],"additionalProperties":false}
    }})
}

/// ツールの入力を確かめて、質問に直します。
pub(crate) fn parse(arguments: &Value) -> Result<Vec<Question>, String> {
    let list = arguments["questions"]
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or("questions に質問を 1 つ以上指定してください。")?;
    if list.len() > MAX_QUESTIONS {
        return Err(format!("質問は {MAX_QUESTIONS} 個までです。"));
    }
    let text = |value: &Value| value.as_str().map(str::trim).unwrap_or_default().to_owned();
    let mut questions = Vec::new();
    for item in list {
        let question = text(&item["question"]);
        if question.is_empty() {
            return Err("question が空の質問があります。".to_owned());
        }
        if questions
            .iter()
            .any(|known: &Question| known.question == question)
        {
            return Err(format!("同じ質問が 2 つあります: {question}"));
        }
        let options: Vec<Choice> = item["options"]
            .as_array()
            .map(|options| {
                options
                    .iter()
                    .map(|option| Choice {
                        label: text(&option["label"]),
                        description: text(&option["description"]),
                        preview: option["preview"]
                            .as_str()
                            .filter(|preview| !preview.trim().is_empty())
                            .map(str::to_owned),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&options.len()) {
            return Err(format!(
                "「{question}」の選択肢は {MIN_OPTIONS} から {MAX_OPTIONS} 個にしてください。"
            ));
        }
        if options.iter().any(|option| option.label.is_empty()) {
            return Err(format!("「{question}」に label が空の選択肢があります。"));
        }
        for (index, option) in options.iter().enumerate() {
            if options[..index]
                .iter()
                .any(|other| other.label == option.label)
            {
                return Err(format!(
                    "「{question}」の選択肢が重複しています: {}",
                    option.label
                ));
            }
        }
        questions.push(Question {
            question,
            header: text(&item["header"]),
            multi_select: item["multiSelect"].as_bool().unwrap_or(false),
            options,
        });
    }
    Ok(questions)
}

/// 画面での 1 つの質問の答えかけ（選んだ選択肢と、欄に書いた文）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Draft {
    pub picked: Vec<String>,
    pub text: String,
}

impl Draft {
    /// 答えたか。選択肢を選んだか、欄に書いたか。
    pub(crate) fn answered(&self) -> bool {
        !self.picked.is_empty() || !self.text.trim().is_empty()
    }

    /// 選択肢を選ぶ（複数選択なら付け外し）。
    pub(crate) fn pick(&mut self, question: &Question, label: &str) {
        if question.multi_select {
            if let Some(index) = self.picked.iter().position(|picked| picked == label) {
                self.picked.remove(index);
            } else {
                self.picked.push(label.to_owned());
            }
        } else {
            self.picked = vec![label.to_owned()];
        }
    }

    /// 答えにします。選んだ選択肢は選択肢の順に「, 」でつなぎ、書いた文は補足にします。
    /// 選択肢を選ばずに書いただけなら、書いた文を答えにします（選択肢に無い答え）。
    pub(crate) fn answer(&self, question: &Question) -> Answer {
        let picked: Vec<&Choice> = question
            .options
            .iter()
            .filter(|option| self.picked.contains(&option.label))
            .collect();
        let typed = self.text.trim();
        let labels = picked
            .iter()
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let by_hand = labels.is_empty();
        let (answer, notes) = if by_hand {
            (typed.to_owned(), None)
        } else {
            (labels, (!typed.is_empty()).then(|| typed.to_owned()))
        };
        Answer {
            question: question.question.clone(),
            answer,
            notes,
            preview: match picked.as_slice() {
                [only] => only.preview.clone(),
                _ => None,
            },
            typed: by_hand,
        }
    }
}

/// モデルに返す答えの文。Claude Code の AskUserQuestion の結果と同じ形にします。
pub(crate) fn reply_text(answers: &[Answer]) -> String {
    reply_with(
        answers,
        "User has answered your questions",
        "You can now continue with the user's answers in mind.",
    )
}

/// チャンネルマスターが代わりに答えたときに、モデルに返す文。答えの組み方は人が答えたとき（`reply_text`）と同じで、
/// 前置きと締めだけを変え、マスターが答えたことと理由を添えます。
pub(crate) fn master_reply_text(answers: &[Answer], reason: &str) -> String {
    reply_with(
        answers,
        "The channel master answered your questions on behalf of the user",
        &format!("Reason: {reason}. You can now continue with these answers in mind."),
    )
}

/// 答えの文を組みます（`"質問"="答え"`・選んだプレビュー・補足。Claude Code の AskUserQuestion の結果と同じ形）。
/// `head` は前置き、`tail` は締めの文。
fn reply_with(answers: &[Answer], head: &str, tail: &str) -> String {
    let parts: Vec<String> = answers
        .iter()
        .map(|answer| {
            let mut part = format!("\"{}\"=\"{}\"", answer.question, answer.answer);
            if let Some(preview) = &answer.preview {
                part.push_str(&format!(" selected preview:\n{preview}\n"));
            }
            if let Some(notes) = &answer.notes {
                part.push_str(&format!(" user notes: {notes}"));
            }
            part
        })
        .collect();
    format!("{head}: {}. {tail}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 人とマスターの答えの文は同じ組み方で_前置きと締めだけが違う() {
        let answers = vec![Answer {
            question: "端数は？".to_owned(),
            answer: "切り捨て".to_owned(),
            notes: Some("今と同じ".to_owned()),
            preview: None,
            typed: false,
        }];
        let part = "\"端数は？\"=\"切り捨て\" user notes: 今と同じ";
        let user = reply_text(&answers);
        let master = master_reply_text(&answers, "請求書に合わせる");
        assert!(user.starts_with(&format!("User has answered your questions: {part}. ")));
        assert!(master.starts_with(&format!(
            "The channel master answered your questions on behalf of the user: {part}. "
        )));
        assert!(master.contains("Reason: 請求書に合わせる."));
    }

    fn input() -> Value {
        json!({"questions":[
            {"question":"どの方式にしますか？","header":"方式","options":[
                {"label":"A (Recommended)","description":"速い","preview":"fn a() {}"},
                {"label":"B","description":"簡単"}
            ]},
            {"question":"どれを入れますか？","header":"機能","multiSelect":true,"options":[
                {"label":"検索","description":""},
                {"label":"通知","description":""},
                {"label":"書き出し","description":""}
            ]}
        ]})
    }

    #[test]
    fn 入力を質問に直す() {
        let questions = parse(&input()).unwrap();
        assert_eq!(questions.len(), 2);
        assert!(!questions[0].multi_select && questions[1].multi_select);
        assert_eq!(
            questions[0].options[0].preview.as_deref(),
            Some("fn a() {}")
        );
    }

    #[test]
    fn 形の違う入力は断る() {
        assert!(parse(&json!({"questions":[]})).is_err());
        let one_option = json!({"questions":[{"question":"?","header":"","options":[{"label":"A","description":""}]}]});
        assert!(parse(&one_option).is_err());
        let same = json!({"questions":[{"question":"?","header":"","options":[
            {"label":"A","description":""},{"label":"A","description":""}]}]});
        assert!(parse(&same).is_err());
    }

    #[test]
    fn 選んだ選択肢と補足と書いただけの答えを返す() {
        let questions = parse(&input()).unwrap();
        let mut first = Draft::default();
        first.pick(&questions[0], "B");
        first.pick(&questions[0], "A (Recommended)");
        first.text = "テストも".to_owned();
        let mut second = Draft::default();
        second.pick(&questions[1], "書き出し");
        second.pick(&questions[1], "検索");
        second.pick(&questions[1], "書き出し");
        second.pick(&questions[1], "通知");
        let answers = [first.answer(&questions[0]), second.answer(&questions[1])];
        assert_eq!(answers[0].answer, "A (Recommended)");
        assert_eq!(answers[0].notes.as_deref(), Some("テストも"));
        assert_eq!(answers[0].preview.as_deref(), Some("fn a() {}"));
        // 複数選択は、選んだ順でなく選択肢の順につなぐ。
        assert_eq!(answers[1].answer, "検索, 通知");
        assert_eq!(
            reply_text(&answers),
            "User has answered your questions: \"どの方式にしますか？\"=\"A (Recommended)\" selected preview:\nfn a() {}\n user notes: テストも, \"どれを入れますか？\"=\"検索, 通知\". You can now continue with the user's answers in mind."
        );
        let typed = Draft {
            picked: Vec::new(),
            text: " 自分で決める ".to_owned(),
        };
        assert!(typed.answered());
        assert_eq!(typed.answer(&questions[0]).answer, "自分で決める");
        assert!(!Draft::default().answered());
    }
}
