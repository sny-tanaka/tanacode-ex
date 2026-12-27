//! 画面の描画に頼らずに進む時計。

/// 画面から受け取った時刻（起動からの秒）を、ウィンドウが隠れている間も進める時計。
///
/// ウィンドウが隠れている間は描画が止まるので、画面の時刻は最後に表示したフレームのままになります。その間は、
/// 最後のフレームを見てから過ぎた時間を加えます。画面の時刻も起動からの時間なので、また表示したときの時刻と連続します。
pub(crate) struct Clock {
    /// 最後に受け取った画面の時刻。
    frame: f64,
    /// `frame` を見た時刻。
    pub since: std::time::Instant,
    /// 最後に進めた時刻。
    now: f64,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            // どの時刻とも等しくないので、最初の `advance` で必ず合わせる。
            frame: f64::NAN,
            since: std::time::Instant::now(),
            now: 0.0,
        }
    }
}

impl Clock {
    /// 時刻を進めます。`frame` は今の画面の時刻。
    pub(crate) fn advance(&mut self, frame: f64) -> f64 {
        if frame == self.frame {
            self.now = frame + self.since.elapsed().as_secs_f64();
        } else {
            *self = Self {
                frame,
                since: std::time::Instant::now(),
                now: frame,
            };
        }
        self.now
    }

    /// 最後に進めた時刻。そのあとに表示したフレームがあれば、その時刻。
    pub(crate) fn at(&self, frame: f64) -> f64 {
        if frame == self.frame { self.now } else { frame }
    }
}

/// 何も届かず、時刻で変わる物も無いときに、念のため描き直す間隔（`TanacodeApp::frame`。ずれの備え）。
///
/// 画面は出来事で描き直します。例外は、いつも 2 秒ごとに調べて描き直すステータスバーの CPU とメモリ（`system_stats`）です。
/// - 中身が変わる元（人の入力・エージェントの出来事・裏のコマンドの出力・ターミナル・ブラウザ・スマホ・共有の表）は、
///   送った側が画面を起こします（出来事の道は `crate::wake::WakeSender`、共有の表に書く所は書いたあとと取り下げたあとに
///   `crate::wake::wake`、egui の部品は `request_repaint`）。
/// - 時刻で変わる物は、その物が「次に変わる時刻」を自分で頼みます: 予約（`schedule_tick`）・使わない時間でのオフライン
///   （`close_idle_lives`）・取り込み中の期限（`sync_status`）・保存した投稿のリマインダー・利用枠（棒は戻る時刻、
///   「あと n 分」の字は出している間だけ分の境。`request_usage_repaint`）・日付の境（`until_next_day`）・経過の秒
///   （表示している間だけ。`until_next_second`・`TASK_TICK`）・トースト。
/// - 描き直したときに間を見て読み直す物（利用枠のファイル・PR のリンク・git の印・古いアーカイブの片付け）は、
///   描き直したフレームで間が過ぎていれば読み直します。
///
/// この間隔で 1 回描き直すと、毎フレーム読む物（共有の表・予約・受け箱・各部品の受け口）をすべて読み直し、上の
/// 「描き直したときに読み直す物」も読み直します。届けた側が起こし忘れた・ずれたときも、これで直ります。
pub(crate) const SYNC_TICK: std::time::Duration = std::time::Duration::from_secs(5 * 60);
