use super::{PackageMetadata, char_display_width, display_width, getcols, human_size, i18n, package_display_name, package_filename};
use std::io::{self, Write};
use std::time::{Duration, Instant};

struct Bar {
    size: u64,
    started: Instant,
    last: Instant,
    bytes: u64,
    rate: f64,
    seconds: u64,
}

impl Bar {
    fn new(size: u64) -> Self {
        let now = Instant::now();
        Self { size, started: now, last: now, bytes: 0, rate: 0.0, seconds: 0 }
    }

    fn update(&mut self, bytes: u64, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last);
        if elapsed < Duration::from_millis(200) { return false; }
        let rate = bytes.saturating_sub(self.bytes) as f64 * 1000.0 / elapsed.as_millis() as f64;
        self.rate = (rate + 2.0 * self.rate) / 3.0;
        self.seconds = if self.rate > 0.0 {
            (self.size.saturating_sub(bytes) as f64 / self.rate) as u64
        } else {
            u64::MAX
        };
        self.bytes = bytes;
        self.last = now;
        true
    }

    fn finish(&mut self) {
        let ms = self.started.elapsed().as_millis().max(1) as u64;
        self.bytes = self.size;
        self.rate = self.size as f64 * 1000.0 / ms as f64;
        self.seconds = (ms + 500) / 1000;
    }

    // pacman callback.c: draw_pacman_progress_bar and fill_progress.
    fn line(&self, name: &str, cols: usize) -> String {
        let info = (cols * 6 / 10).max(50);
        let width = info - 30;
        let mut label = String::new();
        if display_width(name) > width {
            let mut remaining = width - 3;
            for ch in name.chars() {
                let cells = char_display_width(ch);
                if cells >= remaining { break; }
                remaining -= cells;
                label.push(ch);
            }
            label.push_str("...");
        } else {
            label.push_str(name);
        }
        label.push_str(&" ".repeat(width - display_width(&label)));
        let (size, unit) = human_size(self.bytes);
        let (rate, speed_unit) = human_size(self.rate as u64);
        let precision = if rate < 9.995 { 2 } else if rate < 99.95 { 1 } else { 0 };
        let eta = if self.seconds < 6000 {
            format!("{:02}:{:02}", self.seconds / 60, self.seconds % 60)
        } else {
            "--:--".to_owned()
        };
        let mut line = format!(" {label} {size:6.1} {unit:>3}  {rate:4.precision$} {speed_unit:>3}/s {eta}");
        let space = cols.saturating_sub(info);
        let percent = (self.bytes as u128 * 100 / self.size.max(1) as u128).min(100) as usize;
        if space > 8 {
            let length = space - 8;
            let filled = percent * length / 100;
            line.push_str(&format!(" [{}{}]", "#".repeat(filled), "-".repeat(length - filled)));
        }
        if space >= 5 { line.push_str(&format!(" {percent:3}%")); }
        line.push('\r');
        line
    }
}

// GHCR transfers are sequential. Keep the cursor on the active file, with
// the aggregate bar one line below it until the last file is verified.
pub(super) struct Downloads {
    enabled: bool,
    name: String,
    file: Bar,
    total: Option<Bar>,
    count: usize,
    completed: usize,
    bytes: u64,
}

impl Downloads {
    pub(super) fn new(enabled: bool, count: usize, size: u64) -> Self {
        Self {
            enabled, count, name: String::new(), file: Bar::new(0), completed: 0, bytes: 0,
            total: (enabled && count > 1).then(|| Bar::new(size)),
        }
    }

    fn total_line(&self) -> String {
        let digits = self.count.to_string().len();
        let title = format!("{} ({:digits$}/{:digits$})", tr!(DownloadTotal), self.completed, self.count);
        self.total.as_ref().unwrap().line(&title, getcols())
    }

    pub(super) fn start(&mut self, metadata: &PackageMetadata) -> io::Result<()> {
        self.name = package_display_name(metadata);
        if !self.enabled {
            println!("{}", tr!(DownloadItem, name = self.name));
            return Ok(());
        }
        self.file = Bar::new(metadata.layer.size);
        println!(" {}\x1b[K", self.name);
        if self.total.is_some() {
            println!("{}", self.total_line());
            print!("\x1b[2F");
        } else {
            print!("\x1b[1F");
        }
        io::stdout().flush()
    }

    pub(super) fn update(&mut self, copied: u64) -> io::Result<()> {
        if !self.enabled { return Ok(()); }
        let now = Instant::now();
        if !self.file.update(copied, now) { return Ok(()); }
        print!("{}", self.file.line(&self.name, getcols()));
        if let Some(total) = &mut self.total {
            total.update(self.bytes + copied, now);
            print!("\x1b[1E{}\x1b[1F", self.total_line());
        }
        io::stdout().flush()
    }

    pub(super) fn finish(&mut self, metadata: &PackageMetadata, success: bool) -> io::Result<()> {
        if !self.enabled { return Ok(()); }
        if !success {
            print!("{}\x1b[K\x1b[1E", tr!(DownloadFailed, name = package_filename(metadata)));
            if self.total.is_some() { print!("\x1b[K"); }
            return io::stdout().flush();
        }
        self.file.finish();
        self.completed += 1;
        self.bytes += self.file.size;
        print!("{}\x1b[1E", self.file.line(&self.name, getcols()));
        if self.completed == self.count && let Some(total) = &mut self.total {
            total.finish();
            println!("{}", self.total_line());
        }
        io::stdout().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_uses_terminal_width_and_pacman_rate_precision() {
        let mut bar = Bar::new(8192);
        bar.bytes = 4096;
        bar.rate = 3072.0;
        bar.seconds = 61;
        let line = bar.line("demo", 80);
        assert_eq!(line.trim_end().len(), 80);
        assert!(line.ends_with("4.0 KiB  3.00 KiB/s 01:01 [###########-----------]  50%\r"));
        assert!(!bar.line("demo", 54).contains('%'));
        bar.seconds = 6000;
        assert!(bar.line("demo", 55).ends_with("--:--  50%\r"));
    }
}
