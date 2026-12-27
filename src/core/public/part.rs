//! 担当ごとの公開する項目を作るマクロ。項目を 1 つ加えるだけで、作り直し、比較、公開漏れのテストに入ります。

/// 公開する項目のまとまりを作ります。
///
/// 1 つの項目は、名前と型、コアからの作り方（`make`）、前に公開した物がまだ同じか（`same`）です。`make` は、`same` が
/// 偽のときだけ呼ばれます。よく使う形は短く書けます。
///
/// - `kept(コアの項目)`: [`crate::shared::Kept`] で持つ物。
/// - `copied(コアの項目)`: 複製する小さな物。毎回、前の物と比べます。[`crate::shared::Shared`] のハンドルもこれで渡します。
macro_rules! public_part {
    (
        $(#[$doc:meta])* $name:ident {
            $($(#[$field_doc:meta])* $field:ident: $type:ty = $how:ident $args:tt,)*
        }
    ) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub(crate) struct $name {
            $($(#[$field_doc])* pub $field: $type,)*
        }

        impl $name {
            pub(super) fn of(_core: &$crate::core::Core) -> Self {
                Self { $($field: public_part!(@make _core, $how $args),)* }
            }

            /// 変わった項目だけを差し替えた物。どれも変わっていなければ `None`。
            pub(super) fn renewed(&self, _core: &$crate::core::Core) -> Option<Self> {
                #[allow(unused_mut, reason = "項目がまだ無い担当がある")]
                let mut next: Option<Self> = None;
                $(if !public_part!(@same &self.$field, _core, $how $args) {
                    next.get_or_insert_with(|| self.clone()).$field =
                        public_part!(@make _core, $how $args);
                })*
                next
            }

            /// `whole`（全部作り直した物）と違う項目の名前。
            #[cfg(all(test, debug_assertions))]
            pub(super) fn differs(&self, _whole: &Self) -> Option<&'static str> {
                $(if self.$field != _whole.$field {
                    return Some(stringify!($field));
                })*
                None
            }
        }
    };
    (@make $core:ident, kept($kept:ident)) => { $core.$kept.share() };
    (@same $old:expr, $core:ident, kept($kept:ident)) => { $core.$kept.is($old) };
    (@make $core:ident, copied($copied:ident)) => { $core.$copied.clone() };
    (@same $old:expr, $core:ident, copied($copied:ident)) => { $core.$copied == *$old };
    (@make $core:ident, with { make: $make:expr, same: $same:expr }) => { $make($core) };
    (@same $old:expr, $core:ident, with { make: $make:expr, same: $same:expr }) => {
        $same($old, $core)
    };
}

/// エージェント 1 人の項目のまとまりを作ります。
///
/// - `copied`: [`crate::core::Agent`] の同じ名前の項目を複製します。
/// - `made`: `Agent` の中だけで決まる値を計算します。
/// - `live`: `Agent` を書き換えなくても変わる値です。停止の合図、MCP の接続のように、ほかと共有する値
///   （`Arc` の中の `Atomic` や `Mutex`）を読む物は、必ずここに入れます。公開のたびに全員の分を比べるので、
///   軽い計算だけにします。
///
/// 会話の行のような大きい物は、どれにも入れません。
macro_rules! agent_part {
    (
        $(#[$doc:meta])* $name:ident {
            copied { $($(#[$copied_doc:meta])* $copied:ident: $copied_type:ty,)* }
            made { $($(#[$made_doc:meta])* $made:ident: $made_type:ty = $make:expr,)* }
            live { $($(#[$live_doc:meta])* $live:ident: $live_type:ty = $read:expr,)* }
        }
    ) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        pub(crate) struct $name {
            $($(#[$copied_doc])* pub $copied: $copied_type,)*
            $($(#[$made_doc])* pub $made: $made_type,)*
            $($(#[$live_doc])* pub $live: $live_type,)*
        }

        impl $name {
            pub(super) fn of(_agent: &$crate::core::Agent) -> Self {
                Self {
                    $($copied: _agent.$copied.clone(),)*
                    $($made: ($make as fn(&$crate::core::Agent) -> $made_type)(_agent),)*
                    $($live: ($read as fn(&$crate::core::Agent) -> $live_type)(_agent),)*
                }
            }

            /// `copied` と `made` が、`agent` の今の内容と同じか（複製せずに、項目ごとに比べる）。
            pub(super) fn shows(&self, _agent: &$crate::core::Agent) -> bool {
                $(self.$copied == _agent.$copied &&)*
                $(self.$made == ($make as fn(&$crate::core::Agent) -> $made_type)(_agent) &&)*
                true
            }

            /// `live` が、今の値と同じか。
            pub(super) fn shows_live(&self, _agent: &$crate::core::Agent) -> bool {
                $(self.$live == ($read as fn(&$crate::core::Agent) -> $live_type)(_agent) &&)*
                true
            }
        }
    };
}
