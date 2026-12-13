//! Background threads, so the window never waits for the VM.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use cabin_core::config::Config;
use cabin_core::control;
use cabin_core::input::Point;
use cabin_core::report::{Reports, Step};
use cabin_core::vm::{self, State, Vm};
use eframe::egui;

/// What the window shows.
#[derive(Default)]
pub struct Info {
    /// The VM picked in the window.
    pub vm: Option<State>,
    /// Every VM that runs, for the picker.
    pub running: Vec<State>,
    /// Every VM there is, running or not.
    pub names: Vec<String>,
    pub ram_used: u32,
    pub cpu: u32,
    pub paused: bool,
    pub action: Option<(String, Duration)>,
    pub steps: Vec<Step>,
    pub snapshots: Vec<(String, u64)>,
    /// What the window itself is doing, such as starting the VM.
    pub busy: Option<String>,
    pub message: Option<Result<String, String>>,
    pub frame: Option<egui::ColorImage>,
}

/// Mouse and keyboard input while the owner has taken over.
pub enum Event {
    Move(Point),
    Button(&'static str, bool),
    Scroll(Point, i32),
    Key(String),
    Text(String),
}

#[derive(Clone)]
pub struct Worker {
    pub home: PathBuf,
    info: Arc<Mutex<Info>>,
    /// The VM the window shows and controls.
    selected: Arc<Mutex<String>>,
    /// Whether the live picture is on screen.
    pub watching: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Worker {
    pub fn start(home: PathBuf, ctx: egui::Context) -> (Self, Sender<Event>) {
        let worker = Self {
            home,
            info: Arc::default(),
            selected: Arc::new(Mutex::new(vm::MAIN.to_owned())),
            watching: Arc::default(),
            ctx,
        };
        let (send, receive) = channel();
        let (a, b, c) = (worker.clone(), worker.clone(), worker.clone());
        thread::spawn(move || a.poll());
        thread::spawn(move || b.watch());
        thread::spawn(move || c.forward(&receive));
        (worker, send)
    }

    pub fn info(&self) -> MutexGuard<'_, Info> {
        // Info stays usable even if a thread stopped while holding it.
        self.info.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn selected(&self) -> String {
        self.selected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Shows and controls another VM from now on.
    pub fn select(&self, name: &str) {
        *self.selected.lock().unwrap_or_else(|e| e.into_inner()) = name.to_owned();
        let mut info = self.info();
        info.vm = None;
        info.frame = None;
        info.ram_used = 0;
        info.cpu = 0;
    }

    /// The VM picked in the window.
    pub fn vm(&self) -> Result<Vm> {
        Vm::named(&self.home, Config::load(&self.home)?, &self.selected())
    }

    /// Runs one slow task at a time and shows its result.
    pub fn job(&self, label: &str, task: impl FnOnce(&Vm) -> Result<String> + Send + 'static) {
        {
            let mut info = self.info();
            if info.busy.is_some() {
                return;
            }
            info.busy = Some(label.to_owned());
            info.message = None;
        }
        let worker = self.clone();
        thread::spawn(move || {
            let result = worker.vm().and_then(|vm| task(&vm));
            let mut info = worker.info();
            info.busy = None;
            info.message = Some(result.map_err(|e| format!("{e:#}")));
            drop(info);
            worker.ctx.request_repaint();
        });
    }

    fn poll(&self) {
        let mut last = None;
        let mut round = 0_u32;
        let mut shown = self.selected();
        loop {
            if shown != self.selected() {
                shown = self.selected();
                last = None;
            }
            let state = self.vm().and_then(|vm| vm.state()).ok();
            // Asking Debian costs more than looking at files, so do it less often.
            if state.is_none() {
                last = None;
            } else if round.is_multiple_of(3)
                && let Ok((used, now)) = self.vm().and_then(|vm| usage(&vm))
            {
                let mut info = self.info();
                info.ram_used = used;
                if let Some(before) = last {
                    info.cpu = cpu_percent(before, now);
                }
                last = Some(now);
            }
            let steps = latest_report(&self.home)
                .and_then(|dir| Reports::steps(&dir).ok())
                .unwrap_or_default();
            let snapshots = self.vm().and_then(|vm| vm.snapshots()).unwrap_or_default();
            let running = Vm::running(&self.home);
            let names = Vm::names(&self.home).unwrap_or_default();
            let mut info = self.info();
            if shown != self.selected() {
                // The owner picked another VM while this one was asked.
                continue;
            }
            info.running = running;
            info.names = names;
            if state.is_none() {
                info.frame = None;
                info.cpu = 0;
                info.ram_used = 0;
            }
            info.vm = state;
            info.steps = steps;
            info.snapshots = snapshots;
            info.paused = control::is_paused(&self.home);
            info.action = control::last_action(&self.home);
            drop(info);
            self.ctx.request_repaint();
            round = round.wrapping_add(1);
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn watch(&self) {
        loop {
            if self.watching.load(Ordering::Relaxed) {
                // Ends when the VM stops or another tab is opened.
                let _ = self.show_screen();
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    fn show_screen(&self) -> Result<()> {
        let shown = self.selected();
        let mut screen = self.vm()?.screen()?;
        let keep = || self.watching.load(Ordering::Relaxed) && shown == self.selected();
        while screen.update_while(keep)? {
            let size = [screen.width, screen.height];
            let image = egui::ColorImage::from_rgba_premultiplied(size, &screen.pixels);
            if shown != self.selected() {
                break;
            }
            self.info().frame = Some(image);
            self.ctx.request_repaint();
            thread::sleep(Duration::from_millis(60));
        }
        Ok(())
    }

    fn forward(&self, events: &Receiver<Event>) {
        while let Ok(first) = events.recv() {
            // One connection per burst of input.
            let mut next = Some(first);
            let Ok(mut input) = self.vm().and_then(|vm| vm.window_input()) else {
                continue;
            };
            while let Some(event) = next {
                let sent = match event {
                    Event::Move(to) => input.move_to(to),
                    Event::Button(button, down) => input.button(button, down),
                    Event::Scroll(at, notches) => input.scroll(at, notches),
                    Event::Key(combo) => input.key(&combo),
                    Event::Text(text) => input.type_text(&text),
                };
                if let Err(error) = sent {
                    self.info().message = Some(Err(format!("{error:#}")));
                }
                next = events.recv_timeout(Duration::from_secs(2)).ok();
            }
        }
    }
}

/// RAM in use, and the CPU's idle and total time so far.
fn usage(vm: &Vm) -> Result<(u32, (u64, u64))> {
    let text = vm.output("free -m | awk '/^Mem/ { print $3 }'; head -1 /proc/stat")?;
    let mut lines = text.lines();
    let used = lines.next().unwrap_or_default().trim().parse()?;
    let times: Vec<u64> = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    let idle = times.iter().skip(3).take(2).sum();
    Ok((used, (idle, times.iter().sum())))
}

fn cpu_percent(before: (u64, u64), now: (u64, u64)) -> u32 {
    let total = now.1.saturating_sub(before.1).max(1);
    let idle = now.0.saturating_sub(before.0).min(total);
    u32::try_from((total - idle) * 100 / total).unwrap_or(100)
}

/// The report that is being recorded, or else the newest one.
fn latest_report(home: &Path) -> Option<PathBuf> {
    Reports::new(home).active().or_else(|| {
        // Names start with the time, so the last one is the newest.
        std::fs::read_dir(home.join(".cabin").join("reports"))
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .max()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_cpu_load() {
        assert_eq!(cpu_percent((100, 200), (150, 300)), 50);
        assert_eq!(cpu_percent((100, 200), (100, 200)), 100);
        assert_eq!(cpu_percent((100, 200), (0, 0)), 100);
    }
}
