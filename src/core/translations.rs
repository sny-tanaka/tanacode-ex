//! 訳文の受け取りと保存。訳すのは `translate.rs` です。

use super::Core;

impl Core {
    /// 訳せるようにし、前に訳して残した文と、自動で訳すかの設定を読み込みます（起動したとき）。訳すのは画面が日本語のときだけです。
    pub(crate) fn load_translations(&mut self, is_ja: bool) {
        let saved = self
            .db
            .as_ref()
            .and_then(|db| db.translations().ok())
            .unwrap_or_default();
        let mut translations = self.translations.lock();
        translations.set_enabled(is_ja);
        translations.preload(saved);
        translations.set_auto(self.settings.auto_translate);
    }

    /// 届いた訳を受け取り、新しく訳したものをデータベースに残します。
    pub(crate) fn receive_translations(&mut self) {
        let fresh = {
            let mut translations = self.translations.lock();
            translations.receive();
            translations.take_fresh()
        };
        if !fresh.is_empty()
            && let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_translations(&fresh)
        {
            self.fail("save_failed", error);
        }
    }
}
