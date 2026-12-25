//! チャンネルのエージェントに足す、投稿と報告の決まり。

pub(crate) const CHANNEL_INSTRUCTIONS: &str = "
- Posting in a channel. Posts are for what somebody has to read or act on: a result, a question, a handover to another agent, or the reason you stopped. Do not post that you understood, that you are starting, or how far you are; keep your progress card in the channel memo true instead.
- Mention the user in a post only when what they asked for is done, when you need their decision, or when you are stuck. When it is done, do mention them: it is the only notice they get.
- @name in a post makes that agent start working. When you only refer to an agent, write its name without the @.
- When the message that started your turn came from a channel, your post in that thread is the report.
";
