//! エージェントと自分のアイコンの選び方（同梱の番号か、取り込んだ画像のファイル名）。絵を描く処理は `avatar` にあります。

/// テンプレートの数。
pub(crate) const TEMPLATES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Avatar {
    /// 同梱のテンプレート（0〜9）。
    Template(usize),
    /// 取り込んだ画像（`avatars/` の中のファイル名）。
    Image(String),
}

impl Avatar {
    /// 保存に使う文字列（`template:3`、`image:….png`）。
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Template(index) => format!("template:{index}"),
            Self::Image(file) => format!("image:{file}"),
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        if let Some(index) = id.strip_prefix("template:") {
            let index: usize = index.parse().ok()?;
            return (index < TEMPLATES).then_some(Self::Template(index));
        }
        let file = id.strip_prefix("image:")?;
        // ほかの場所を指せないよう、ファイル名だけを受け付ける。
        let plain = !file.is_empty()
            && file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
            && !file.starts_with('.');
        plain.then(|| Self::Image(file.to_owned()))
    }

    /// 何も選んでいないときのアイコン。エージェントは ID から決め、同じエージェントはいつも同じになります。
    pub(crate) fn default_for(key: &str) -> Self {
        let sum = key.bytes().fold(0usize, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(byte as usize)
        });
        Self::Template(sum % TEMPLATES)
    }
}
