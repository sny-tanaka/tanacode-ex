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
