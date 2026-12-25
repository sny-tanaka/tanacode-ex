//! ディスクを読むバックグラウンドのスレッドの数を抑える仕組み。
//!
//! 応答しないドライブのファイルは、読み込みが戻ってきません。同時に動かす数だけを決めると、止まった数件がほかのファイルを
//! 待たせ続けます。そのため、時間のかかっている物は同時に動かす数（`busy`）から外します。止まった物も含めた数にも上限
//! （`total`）を置き、同じドライブで止まっている物があれば、そのドライブの物は新しく始めません。

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// これより長く戻らない読み込みを、止まったとみなす時間。
pub(crate) const STALL: Duration = Duration::from_secs(2);
/// 空きを待つ間に見直す間隔。
const RETRY: Duration = Duration::from_millis(100);

struct Running {
    id: u64,
    /// 読み始めた時刻。読み終えて計算だけが残っていれば `None`（止まったとはみなさない）。
    reading_since: Option<Instant>,
    drive: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    last_id: u64,
    running: Vec<Running>,
}

pub(crate) struct Gate {
    busy: usize,
    total: usize,
    stall: Duration,
    state: Mutex<State>,
}

/// 動かしてよい印。落とすと空きが戻ります。
pub(crate) struct Ticket {
    gate: Arc<Gate>,
    id: u64,
}

impl Gate {
    pub(crate) fn new(busy: usize, total: usize, stall: Duration) -> Arc<Self> {
        Arc::new(Self {
            busy,
            total,
            stall,
            state: Mutex::default(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// `path` を読み始めてよければ印を返します。だめなら、次に見直すまでの時間を返します。
    pub(crate) fn start(self: &Arc<Self>, path: &Path) -> Result<Ticket, Duration> {
        let drive = drive(path);
        let mut state = self.state();
        let stalled = |one: &Running| {
            one.reading_since
                .is_some_and(|since| since.elapsed() >= self.stall)
        };
        let blocked = drive.is_some()
            && state
                .running
                .iter()
                .any(|one| one.drive == drive && stalled(one));
        if blocked || state.running.len() >= self.total {
            return Err(self.stall);
        }
        if state.running.iter().filter(|one| !stalled(one)).count() >= self.busy {
            return Err(RETRY);
        }
        state.last_id += 1;
        let id = state.last_id;
        state.running.push(Running {
            id,
            reading_since: Some(Instant::now()),
            drive,
        });
        drop(state);
        Ok(Ticket {
            gate: self.clone(),
            id,
        })
    }
}

#[cfg(test)]
impl Gate {
    /// 動いている（止まった物も含む）数。
    pub(crate) fn running(&self) -> usize {
        self.state().running.len()
    }
}

impl Ticket {
    /// 読み終えた。このあとの計算に時間がかかっても、止まったとはみなしません。
    pub(crate) fn read(&self) {
        let mut state = self.gate.state();
        if let Some(one) = state.running.iter_mut().find(|one| one.id == self.id) {
            one.reading_since = None;
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.gate.state().running.retain(|one| one.id != self.id);
    }
}

/// 外付けやネットワークのドライブ（`/Volumes/<名前>`）の上なら、その場所。
fn drive(path: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    let on_volume = parts.next() == Some(Component::RootDir)
        && parts.next() == Some(Component::Normal("Volumes".as_ref()));
    let name = parts.next().filter(|_| on_volume)?;
    Some(Path::new("/Volumes").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 止まった読み込みはほかを待たせず_全体の数と同じドライブは抑える() {
        // 止まったとみなすまでの時間を 0 にし、読んでいる物をすべて止まった扱いにする。
        let gate = Gate::new(1, 3, Duration::ZERO);
        let start = |path: &str| gate.start(Path::new(path));
        let first = start("/Volumes/dead/a.png").unwrap();
        // 止まっているドライブの物は始めず、ほかの場所の物は始める。
        assert!(start("/Volumes/dead/b.png").is_err());
        let _second = start("/Volumes/live/a.png").unwrap();
        let _third = start("/Users/me/a.png").unwrap();
        assert!(start("/Users/me/b.png").is_err(), "全体の上限");
        drop(first);
        assert!(start("/Volumes/dead/b.png").is_ok());
    }

    #[test]
    fn 止まっていない物と計算中の物は_同時に動かす数に入れる() {
        let gate = Gate::new(1, 3, Duration::from_secs(3600));
        let first = gate.start(Path::new("/a.png")).unwrap();
        assert!(gate.start(Path::new("/b.png")).is_err());
        drop(first);
        let gate = Gate::new(1, 3, Duration::ZERO);
        let first = gate.start(Path::new("/a.png")).unwrap();
        first.read();
        assert!(gate.start(Path::new("/b.png")).is_err());
    }
}
