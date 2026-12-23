//! ステータスバーに出す CPU とメモリの使い方（tanacode の SystemMonitor と SystemStats）。
//! 2 秒ごとに別のスレッドで調べ、多く使っているプロセスも 5 つずつ並べます。
//! macOS は `ps` と `vm_stat`・`sysctl`、Linux は `/proc` と `ps` から読みます。

use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(2);
const TOP: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Process {
    pub name: String,
    /// 1 コアを 100 とした CPU の使用率。
    pub cpu: f64,
    pub mem_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Stats {
    /// 全体の CPU の使用率（0〜100）。
    pub cpu_percent: u32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub top_cpu: Vec<Process>,
    pub top_mem: Vec<Process>,
}

impl Stats {
    pub(crate) fn mem_percent(&self) -> u32 {
        if self.mem_total == 0 {
            0
        } else {
            (self.mem_used as f64 / self.mem_total as f64 * 100.0).round() as u32
        }
    }
}

/// `ps -Ao pcpu=,rss=,comm=` の出力を、同じ名前でまとめます（Chrome のタブなど）。
/// 名前はパスの最後だけにします。
pub(crate) fn parse_ps(out: &str) -> Vec<Process> {
    let mut list: Vec<Process> = Vec::new();
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        let (Some(cpu), Some(rss)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(cpu), Ok(rss)) = (cpu.parse::<f64>(), rss.parse::<u64>()) else {
            continue;
        };
        let command = parts.collect::<Vec<_>>().join(" ");
        if command.is_empty() {
            continue;
        }
        let name = command.rsplit('/').next().unwrap_or(&command).to_owned();
        match list.iter_mut().find(|process| process.name == name) {
            Some(process) => {
                process.cpu += cpu;
                process.mem_bytes += rss * 1024;
            }
            None => list.push(Process {
                name,
                cpu,
                mem_bytes: rss * 1024,
            }),
        }
    }
    list
}

/// アクティビティモニタの「使用済みメモリ」= アプリメモリ（匿名ページ − パージ可能）+ 確保されているメモリ + 圧縮されたメモリ。
pub(crate) fn parse_vm_stat(out: &str) -> Option<u64> {
    let page_size = out
        .split("page size of ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|size| size.parse::<u64>().ok())
        .unwrap_or(16384);
    let pages = |label: &str| -> u64 {
        out.lines()
            .find_map(|line| line.strip_prefix(label)?.strip_prefix(':'))
            .and_then(|rest| rest.trim().trim_end_matches('.').parse().ok())
            .unwrap_or(0)
    };
    if !out.contains("Pages wired down") {
        return None;
    }
    let app = pages("Anonymous pages").saturating_sub(pages("Pages purgeable"));
    Some((app + pages("Pages wired down") + pages("Pages occupied by compressor")) * page_size)
}

/// `/proc/meminfo` から（使っている量、全体）。使っている量は MemTotal − MemAvailable。
pub(crate) fn parse_meminfo(out: &str) -> Option<(u64, u64)> {
    let field = |name: &str| -> Option<u64> {
        out.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
            .map(|kb| kb * 1024)
    };
    let total = field("MemTotal")?;
    let available = field("MemAvailable")?;
    Some((total.saturating_sub(available), total))
}

/// `/proc/stat` の 1 行目から（使っている時間、全体の時間）。
pub(crate) fn parse_proc_stat(out: &str) -> Option<(u64, u64)> {
    let line = out.lines().find(|line| line.starts_with("cpu "))?;
    let numbers: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|n| n.parse().ok())
        .collect();
    if numbers.len() < 4 {
        return None;
    }
    let idle = numbers[3] + numbers.get(4).copied().unwrap_or(0);
    let total: u64 = numbers.iter().take(8).sum();
    Some((total - idle, total))
}

/// 多く使っているものから `TOP` 個。
fn top(list: &[Process], key: impl Fn(&Process) -> f64) -> Vec<Process> {
    let mut sorted = list.to_vec();
    sorted.sort_by(|a, b| key(b).total_cmp(&key(a)));
    sorted.truncate(TOP);
    sorted
}

fn run(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}

/// 調べ続けるスレッドを始めます。受け手がいなくなったら終わります。
pub(crate) fn start(tx: Sender<Stats>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1) as f64;
        let mut last_cpu = std::fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|out| parse_proc_stat(&out));
        loop {
            // macOS の `-c` は名前を実行ファイルの名前だけにします（tanacode と同じ）。
            let flags = if cfg!(target_os = "macos") {
                "-Aco"
            } else {
                "-Ao"
            };
            let processes = parse_ps(&run("ps", &[flags, "pcpu=,rss=,comm="]));
            let mut stats = Stats::default();
            // CPU: Linux は /proc/stat の差分、macOS はプロセスの使用率の合計をコア数で割ります。
            let now_cpu = std::fs::read_to_string("/proc/stat")
                .ok()
                .and_then(|out| parse_proc_stat(&out));
            stats.cpu_percent = match (last_cpu, now_cpu) {
                (Some((busy_a, total_a)), Some((busy_b, total_b))) if total_b > total_a => {
                    ((busy_b - busy_a) as f64 / (total_b - total_a) as f64 * 100.0).round() as u32
                }
                _ => (processes.iter().map(|p| p.cpu).sum::<f64>() / cores)
                    .round()
                    .min(100.0) as u32,
            };
            last_cpu = now_cpu;
            if let Some((used, total)) = std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|out| parse_meminfo(&out))
            {
                stats.mem_used = used;
                stats.mem_total = total;
            } else {
                stats.mem_used = parse_vm_stat(&run("vm_stat", &[])).unwrap_or(0);
                stats.mem_total = run("sysctl", &["-n", "hw.memsize"])
                    .trim()
                    .parse()
                    .unwrap_or(0);
            }
            stats.top_cpu = top(&processes, |p| p.cpu);
            stats.top_mem = top(&processes, |p| p.mem_bytes as f64);
            if tx.send(stats).is_err() {
                return;
            }
            ctx.request_repaint();
            std::thread::sleep(INTERVAL);
        }
    });
}

/// メモリの量。1 GB 以上は GB（小数 1 桁）、それより下は MB（整数）で。
pub(crate) fn size_text(bytes: u64) -> String {
    let gb = bytes as f64 / 1024f64.powi(3);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{} MB", (bytes as f64 / 1024f64.powi(2)).round())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psの出力を名前でまとめる() {
        let out = " 10.0  2048 /Applications/Chrome.app/Contents/MacOS/Google Chrome Helper\n  5.5  1024 Google Chrome Helper\n  1.0  512 kernel_task\nbroken line\n";
        let list = parse_ps(out);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Google Chrome Helper");
        assert_eq!(list[0].cpu, 15.5);
        assert_eq!(list[0].mem_bytes, 3072 * 1024);
        assert_eq!(top(&list, |p| p.cpu)[0].name, "Google Chrome Helper");
    }

    #[test]
    fn vm_statから使っているメモリを出す() {
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               1000.\nAnonymous pages:                          300.\nPages purgeable:                          100.\nPages wired down:                         50.\nPages occupied by compressor:             25.\n";
        assert_eq!(parse_vm_stat(out), Some((200 + 50 + 25) * 16384));
        assert_eq!(parse_vm_stat(""), None);
    }

    #[test]
    fn procから使っている量を出す() {
        let meminfo = "MemTotal:       16000 kB\nMemFree:  1000 kB\nMemAvailable:    6000 kB\n";
        assert_eq!(parse_meminfo(meminfo), Some((10000 * 1024, 16000 * 1024)));
        let stat = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3 4\n";
        assert_eq!(parse_proc_stat(stat), Some((150, 1000)));
        assert_eq!(size_text(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
        assert_eq!(size_text(300 * 1024 * 1024), "300 MB");
        // メモリの表示は前のまま（MB は整数）。
        assert_eq!(size_text(1536 * 1024), "2 MB");
        assert_eq!(size_text(512 * 1024), "1 MB");
    }
}
