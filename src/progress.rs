use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

/// A small progress bar for long running steps.
///
/// The bar is drawn on stderr, and only when stderr is a terminal: piped
/// output stays clean, so scripts can parse it.
pub struct Progress {
    label: String,
    total: usize,
    done: usize,
    started: Instant,
    last_draw: Instant,
    enabled: bool,
}

impl Progress {
    pub fn new(label: &str, total: usize) -> Self {
        let now = Instant::now();
        Self {
            label: label.to_string(),
            total,
            done: 0,
            started: now,
            last_draw: now,
            enabled: std::io::stderr().is_terminal() && total > 0,
        }
    }

    /// A bar that never draws anything.
    pub fn disabled(label: &str, total: usize) -> Self {
        let mut progress = Self::new(label, total);
        progress.enabled = false;
        progress
    }

    /// Count one finished item and redraw the bar.
    pub fn advance(&mut self, count: usize) {
        self.done = (self.done + count).min(self.total);
        self.draw(false);
    }

    /// Draw the final state and close the line.
    pub fn finish(&mut self) {
        self.draw(true);
        if self.enabled {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr);
            let _ = stderr.flush();
        }
    }

    fn draw(&mut self, force: bool) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        // Redrawing on every single item would flood the terminal.
        if !force && now.duration_since(self.last_draw) < Duration::from_millis(80) {
            return;
        }
        self.last_draw = now;

        let mut stderr = std::io::stderr().lock();
        let _ = write!(stderr, "\r{}", self.render());
        let _ = stderr.flush();
    }

    fn render(&self) -> String {
        let percent = self
            .done
            .saturating_mul(100)
            .checked_div(self.total)
            .unwrap_or(100);
        let mut line = format!("{} {}/{} ({}%)", self.label, self.done, self.total, percent);
        let elapsed = self.started.elapsed();
        if self.done > 0 && self.done < self.total {
            line.push_str(&format!(" {} elapsed", format_duration(elapsed)));
            // A rest time is only worth guessing once the step has been
            // running for a moment; before that the rate is meaningless.
            if elapsed.as_secs_f64() >= 1.0 {
                let rate = self.done as f64 / elapsed.as_secs_f64();
                let remaining = (self.total - self.done) as f64 / rate;
                line.push_str(&format!(
                    ", {} left",
                    format_duration(Duration::from_secs_f64(remaining))
                ));
            }
        } else if self.done == self.total && self.total > 0 {
            line.push_str(&format!(" {}", format_duration(elapsed)));
        }
        line
    }
}

/// Format a duration as `M:SS` (or `H:MM:SS` for an hour or more).
fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(Duration::from_secs(0)), "0:00");
        assert_eq!(format_duration(Duration::from_secs(9)), "0:09");
        assert_eq!(format_duration(Duration::from_secs(65)), "1:05");
        assert_eq!(format_duration(Duration::from_secs(3661)), "1:01:01");
    }

    #[test]
    fn the_bar_counts_up_to_the_total() {
        // Without a terminal the bar stays quiet, but the counters still work.
        let mut progress = Progress::new("index", 3);
        progress.advance(1);
        progress.advance(2);
        progress.finish();
        assert_eq!(progress.done, 3);
    }

    #[test]
    fn an_empty_bar_never_advances_past_the_total() {
        let mut progress = Progress::new("index", 2);
        progress.advance(5);
        assert_eq!(progress.done, 2);
    }
}
