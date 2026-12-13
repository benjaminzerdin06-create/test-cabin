//! The Test Cabin window: watch Claude test, stop it, or take over.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod worker;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use cabin_core::config::{self, Config};
use cabin_core::input::Point;
use cabin_core::report::Kind;
use cabin_core::vm::{Disk, State, Vm};
use cabin_core::{control, lan, process};
use eframe::egui::{self, Color32, RichText};

use worker::{Event, Worker};

const GREEN: Color32 = Color32::from_rgb(74, 201, 126);
const RED: Color32 = Color32::from_rgb(226, 85, 85);
const AMBER: Color32 = Color32::from_rgb(232, 173, 72);
/// Claude counts as active for this long after its newest command.
const ACTIVE: Duration = Duration::from_secs(20);

/// The window and taskbar icon. The same picture is embedded in the .exe by build.rs.
fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .expect("assets/icon.png is a valid PNG")
}

fn main() -> eframe::Result {
    process::HIDE_CONSOLES.store(true, Ordering::Relaxed);
    // The private network between VMs started from this window.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [arg, dir] = args.as_slice()
        && arg == lan::SWITCH_ARG
    {
        let _ = lan::serve(std::path::Path::new(dir));
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Test Cabin")
            .with_inner_size([1240.0, 780.0])
            .with_min_inner_size([860.0, 520.0])
            .with_icon(app_icon()),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Test Cabin",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            let home = locate_home().ok_or("cabin.toml was not found next to Test Cabin")?;
            Ok(Box::new(Window::new(home, &cc.egui_ctx)?))
        }),
    );
    // The window is gone by now, so the owner does not have to wait for this.
    stop_vm();
    result
}

/// Closing the window also turns every VM off, so nothing keeps running.
fn stop_vm() {
    let Some(home) = locate_home() else {
        return;
    };
    let Ok(config) = Config::load(&home) else {
        return;
    };
    let stopping: Vec<_> = Vm::names(&home)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| Vm::named(&home, config.clone(), &name).ok())
        .map(|vm| {
            thread::spawn(move || {
                // Fails while the VM is just being started or stopped, so try again.
                let start = Instant::now();
                while vm.down().is_err() && start.elapsed() < Duration::from_secs(30) {
                    thread::sleep(Duration::from_millis(300));
                }
            })
        })
        .collect();
    for thread in stopping {
        let _ = thread.join();
    }
}

fn locate_home() -> Option<PathBuf> {
    [std::env::current_exe(), std::env::current_dir()]
        .into_iter()
        .flatten()
        .find_map(|start| config::find_home(&start))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Live,
    Terminal,
    Log,
    Snapshots,
    Settings,
}

struct Window {
    worker: Worker,
    events: Sender<Event>,
    config: Config,
    tab: Tab,
    app: String,
    take_over: bool,
    picture: Option<egui::TextureHandle>,
    snapshot_name: String,
    /// The name typed for a new VM.
    new_vm: String,
    confirm_reset: bool,
    /// A setting that is still being dragged.
    unsaved: Option<([String; 3], u32)>,
}

impl Window {
    fn new(home: PathBuf, ctx: &egui::Context) -> anyhow::Result<Self> {
        let config = Config::load(&home)?;
        let (worker, events) = Worker::start(home, ctx.clone());
        Ok(Self {
            worker,
            events,
            app: config.apps.keys().next().cloned().unwrap_or_default(),
            config,
            tab: Tab::Live,
            take_over: false,
            picture: None,
            snapshot_name: String::new(),
            new_vm: String::new(),
            confirm_reset: false,
            unsaved: None,
        })
    }

    fn ram(&self) -> u32 {
        let app = self.config.apps.get(&self.app);
        app.map_or(768, |app| self.config.ram_for(app))
    }

    fn set_paused(&self, paused: bool) {
        let result = control::set_paused(&self.worker.home, paused);
        let mut info = self.worker.info();
        match result {
            Ok(()) => info.paused = paused,
            Err(error) => info.message = Some(Err(format!("{error:#}"))),
        }
    }

    /// Picks the VM that the window shows and controls.
    fn vm_picker(&mut self, ui: &mut egui::Ui) {
        let (names, running) = {
            let info = self.worker.info();
            (info.names.clone(), info.running.clone())
        };
        let selected = self.worker.selected();
        let label = |name: &str| match running.iter().find(|s| s.name == name) {
            Some(state) => match state.lan {
                Some(lan) => format!("{name}  •  {}", lan.address()),
                None => format!("{name}  •"),
            },
            None => name.to_owned(),
        };
        let mut picked = None;
        egui::ComboBox::from_id_salt("vm")
            .selected_text(label(&selected))
            .show_ui(ui, |ui| {
                for name in &names {
                    if ui
                        .selectable_label(*name == selected, label(name))
                        .clicked()
                    {
                        picked = Some(name.clone());
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut self.new_vm)
                        .hint_text("new VM name")
                        .desired_width(110.0);
                    ui.add(edit);
                    let name = self.new_vm.trim().to_lowercase();
                    let valid = !name.is_empty()
                        && name.len() <= 20
                        && name
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                    if ui.add_enabled(valid, egui::Button::new("Add")).clicked() {
                        picked = Some(name);
                        self.new_vm.clear();
                    }
                });
            })
            .response
            .on_hover_text("Which VM this window shows. All VMs share a private network, 10.0.0.x");
        if let Some(name) = picked
            && name != selected
        {
            self.worker.select(&name);
            self.picture = None;
            self.take_over = false;
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui, vm: Option<&State>, busy: bool) {
        let ram = self.ram();
        ui.horizontal(|ui| {
            self.vm_picker(ui);
            let (color, text) = match vm {
                Some(vm) => (GREEN, format!("Running, {} MB", vm.ram_mb)),
                None => (Color32::GRAY, "Off".to_owned()),
            };
            let dot = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.0.center(), 5.0, color);
            ui.label(RichText::new(text).strong());
            ui.separator();
            let start = egui::Button::new("Start");
            if ui.add_enabled(vm.is_none() && !busy, start).clicked() {
                self.worker.job("Starting the VM", move |vm| {
                    vm.up(ram, Disk::Work)?;
                    Ok("The VM is running.".into())
                });
            }
            let stop = egui::Button::new("Stop");
            if ui.add_enabled(vm.is_some() && !busy, stop).clicked() {
                self.worker.job("Stopping the VM", |vm| {
                    vm.down()?;
                    Ok("The VM is off.".into())
                });
            }
            if self.worker.info().running.len() > 1 {
                let stop_all = egui::Button::new("Stop all");
                if ui.add_enabled(!busy, stop_all).clicked() {
                    let home = self.worker.home.clone();
                    self.worker.job("Stopping every VM", move |_| {
                        for state in Vm::running(&home) {
                            Vm::named(&home, Config::load(&home)?, &state.name)?.down()?;
                        }
                        Ok("Every VM is off.".into())
                    });
                }
            }
            let reset = if self.confirm_reset {
                "Erase changes?"
            } else {
                "Reset"
            };
            let reset = ui
                .add_enabled(!busy, egui::Button::new(reset))
                .on_hover_text("Undo every change in the VM since setup");
            if reset.clicked() {
                if self.confirm_reset {
                    self.worker.job("Resetting the VM", |vm| {
                        vm.reset()?;
                        Ok("The VM is clean again, and off.".into())
                    });
                }
                self.confirm_reset = !self.confirm_reset;
            } else if self.confirm_reset && ui.input(|i| i.pointer.any_click()) {
                self.confirm_reset = false;
            }
            if let Some(vm) = vm {
                ui.separator();
                let mut online = vm.online;
                if ui.checkbox(&mut online, "Internet").changed() {
                    self.worker.job("Switching the network", move |vm| {
                        vm.set_online(online)?;
                        let state = if online { "on" } else { "off" };
                        Ok(format!("The VM's internet is {state}."))
                    });
                }
            }
        });
    }

    fn claude_bar(&self, ui: &mut egui::Ui) {
        let (paused, action) = {
            let info = self.worker.info();
            (info.paused, info.action.clone())
        };
        ui.horizontal(|ui| {
            if paused {
                if ui.button("Resume Claude").clicked() {
                    self.set_paused(false);
                }
                ui.label(RichText::new("Claude is paused and cannot use the VM.").color(AMBER));
                return;
            }
            let stop =
                egui::Button::new(RichText::new("STOP CLAUDE").color(Color32::WHITE).strong());
            if ui
                .add(stop.fill(RED))
                .on_hover_text("Blocks Claude's next commands until you press Resume")
                .clicked()
            {
                self.set_paused(true);
            }
            match action {
                Some((text, age)) if age < ACTIVE => {
                    let text: String = text.chars().take(110).collect();
                    ui.label(RichText::new(format!("Claude is working: {text}")).color(GREEN));
                }
                _ => {
                    ui.label("Claude is not using the VM right now.");
                }
            }
        });
    }

    fn apps(&mut self, ui: &mut egui::Ui, vm: Option<&State>, busy: bool) {
        ui.add_space(6.0);
        ui.heading("Your apps");
        for (name, app) in &self.config.apps {
            let text = format!("{name}  ({} MB)", self.config.ram_for(app));
            ui.selectable_value(&mut self.app, name.clone(), text);
        }
        ui.add_space(8.0);
        let ram = self.ram();
        let running = vm.is_some();
        // Builds run on the main VM, so that is the one that must be off.
        let main_running = self
            .worker
            .info()
            .running
            .iter()
            .any(|state| state.name == cabin_core::vm::MAIN);
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("Open")).clicked() {
                let name = self.app.clone();
                self.worker.job(&format!("Opening {name}"), move |vm| {
                    if !running {
                        vm.up(ram, Disk::Work)?;
                    }
                    vm.open(&name)?;
                    Ok(format!("Opened {name}."))
                });
                self.tab = Tab::Live;
            }
            let build = ui
                .add_enabled(!busy && !main_running, egui::Button::new("Build"))
                .on_hover_text("Build the newest source. Uses more RAM for a few minutes.")
                .on_disabled_hover_text("Stop the main VM first");
            if build.clicked() {
                let name = self.app.clone();
                let home = self.worker.home.clone();
                self.worker.job(&format!("Building {name}"), move |_| {
                    Vm::new(&home, Config::load(&home)?)?.build(&name)?;
                    Ok(format!("Built {name}."))
                });
            }
        });
        if let Some(vm) = vm {
            let info = self.worker.info();
            ui.add_space(16.0);
            ui.heading("Usage");
            let share = info.ram_used as f32 / vm.ram_mb as f32;
            let text = format!("RAM {} / {} MB", info.ram_used, vm.ram_mb);
            ui.add(egui::ProgressBar::new(share).text(text));
            let text = format!("CPU {}%", info.cpu);
            ui.add(egui::ProgressBar::new(info.cpu as f32 / 100.0).text(text));
        }
    }

    fn live(&mut self, ui: &mut egui::Ui, vm: Option<&State>) {
        let Some(vm) = vm else {
            self.picture = None;
            self.take_over = false;
            ui.centered_and_justified(|ui| ui.label("The VM is off. Press Start or open an app."));
            return;
        };
        ui.horizontal(|ui| {
            let changed = ui
                .checkbox(&mut self.take_over, "Take over mouse and keyboard")
                .changed();
            if changed && self.take_over {
                // Two people on one mouse would break the test.
                self.set_paused(true);
            }
            ui.label(if self.take_over {
                "Click the picture, then use it like a PC. Claude is paused until you press Resume."
            } else {
                "You are watching. Your mouse and keyboard do not reach the VM."
            });
        });
        if let Some(frame) = self.worker.info().frame.take() {
            let options = egui::TextureOptions::LINEAR;
            match &mut self.picture {
                Some(picture) => picture.set(frame, options),
                None => self.picture = Some(ui.ctx().load_texture("vm", frame, options)),
            }
        }
        let Some(picture) = &self.picture else {
            ui.centered_and_justified(|ui| ui.label("Connecting to the screen"));
            return;
        };
        let size = picture.resolution_vec2();
        let space = ui.available_size();
        let scale = (space.x / size.x).min(space.y / size.y).min(1.0);
        let image = egui::Image::new((picture.id(), size * scale));
        let view = ui.add(image.sense(egui::Sense::click_and_drag()));
        if self.take_over {
            self.send_input(ui, &view, vm);
        }
    }

    fn send_input(&self, ui: &egui::Ui, view: &egui::Response, vm: &State) {
        let to_vm = |pos: egui::Pos2| {
            let part = (pos - view.rect.min) / view.rect.size();
            let pixel = |part: f32, size: u32| ((part * size as f32).max(0.0) as u32).min(size - 1);
            Point {
                x: pixel(part.x, vm.width),
                y: pixel(part.y, vm.height),
            }
        };
        if view.contains_pointer() && ui.input(|i| i.pointer.any_pressed()) {
            view.request_focus();
        }
        let focused = view.has_focus();
        if focused {
            let all = egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(view.id, all));
        }
        // Only fails when the window is closing.
        let send = |event| drop(self.events.send(event));
        for event in ui.input(|i| i.events.clone()) {
            match event {
                egui::Event::PointerMoved(pos) if view.contains_pointer() || view.dragged() => {
                    send(Event::Move(to_vm(pos)));
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } if view.contains_pointer() || !pressed => {
                    let button = match button {
                        egui::PointerButton::Primary => "left",
                        egui::PointerButton::Secondary => "right",
                        egui::PointerButton::Middle => "middle",
                        _ => continue,
                    };
                    if view.contains_pointer() {
                        send(Event::Move(to_vm(pos)));
                    }
                    send(Event::Button(button, pressed));
                }
                egui::Event::MouseWheel { delta, .. } => {
                    if let Some(pos) = view.hover_pos()
                        && delta.y != 0.0
                    {
                        let notches = if delta.y > 0.0 { -1 } else { 1 };
                        send(Event::Scroll(to_vm(pos), notches));
                    }
                }
                egui::Event::Text(text) if focused => send(Event::Text(text)),
                egui::Event::Copy if focused => send(Event::Key("ctrl+c".into())),
                egui::Event::Cut if focused => send(Event::Key("ctrl+x".into())),
                // The PC's clipboard is typed in, as the VM has its own.
                egui::Event::Paste(text) if focused => send(Event::Text(text)),
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if focused => {
                    if let Some(combo) = combo(key, modifiers) {
                        send(Event::Key(combo));
                    }
                }
                _ => {}
            }
        }
    }

    fn terminal(&self, ui: &mut egui::Ui, vm: Option<&State>) {
        ui.heading("Linux terminal");
        ui.label("Opens a real Debian terminal in its own window. Nothing you do there can harm your PC's files, and Reset undoes it all.");
        ui.add_space(8.0);
        let open = ui
            .add_enabled(vm.is_some(), egui::Button::new("Open terminal"))
            .on_disabled_hover_text("Start the VM first");
        if open.clicked() {
            self.worker.job("Opening a terminal", |vm| {
                vm.open_terminal()?;
                Ok("The terminal is open.".into())
            });
        }
        ui.add_space(12.0);
        ui.label("Good first commands:");
        for (command, meaning) in [
            ("ls", "list the files here"),
            ("pwd", "show which folder you are in"),
            ("cd apps", "go into a folder"),
            ("man ls", "read the manual for a command, q to leave"),
            ("free -h", "show how much RAM is in use"),
            ("top", "show running programs, q to leave"),
            ("sudo apt install htop", "install a program"),
        ] {
            ui.horizontal(|ui| {
                ui.monospace(format!("{command:<22}"));
                ui.label(meaning);
            });
        }
    }

    fn log(&self, ui: &mut egui::Ui) {
        let info = self.worker.info();
        let Some(first) = info.steps.first() else {
            ui.label("No tests yet. Claude's tests show up here.");
            return;
        };
        ui.heading(&first.text);
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for step in info.steps.iter().skip(1) {
                    let time = step.time.saturating_sub(first.time);
                    let (mark, color) = match (step.kind, step.ok) {
                        (Kind::Check, true) => ("PASS", GREEN),
                        (_, false) => ("FAIL", RED),
                        _ => ("", Color32::GRAY),
                    };
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{time:>5}s"));
                        ui.label(RichText::new(format!("{mark:<4}")).monospace().color(color));
                        ui.label(&step.text);
                    });
                }
            });
    }

    fn snapshots(&mut self, ui: &mut egui::Ui, vm: Option<&State>, busy: bool) {
        ui.heading("Snapshots");
        ui.label("Save the VM's disk and return to it later. Stop the VM first.");
        ui.add_space(8.0);
        let ready = vm.is_none() && !busy;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.snapshot_name).hint_text("name"));
            let save = egui::Button::new("Save");
            let named = !self.snapshot_name.is_empty();
            if ui.add_enabled(ready && named, save).clicked() {
                let name = std::mem::take(&mut self.snapshot_name);
                self.worker.job("Saving", move |vm| {
                    vm.save_snapshot(&name)?;
                    Ok(format!("Saved {name}."))
                });
            }
        });
        let list = self.worker.info().snapshots.clone();
        for (name, size) in list {
            ui.horizontal(|ui| {
                ui.label(format!("{name} ({size} MB)"));
                let restore = ui
                    .add_enabled(ready, egui::Button::new("Restore"))
                    .on_hover_text("Replaces the VM's current state");
                if restore.clicked() {
                    self.worker.job("Restoring", move |vm| {
                        vm.restore_snapshot(&name)?;
                        Ok(format!("Restored {name}."))
                    });
                }
            });
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.label("Changes apply the next time the VM starts.");
        ui.add_space(8.0);
        let mut change = None;
        let mut slider = |ui: &mut egui::Ui, label: &str, keys: [&str; 3], value: u32, range| {
            let mut new = value;
            let slider = egui::Slider::new(&mut new, range).text(label);
            ui.add(slider.update_while_editing(false));
            if new != value {
                change = Some((keys.map(str::to_owned), new));
            }
        };
        let vm = &self.config.vm;
        slider(ui, "CPU cores", ["vm", "cores", ""], vm.cores, 1..=16);
        let build = ["vm", "build_mb", ""];
        slider(ui, "MB while building", build, vm.build_mb, 2048..=12288);
        ui.add_space(8.0);
        ui.label("RAM for each app, on top of Debian's:");
        for (name, app) in &self.config.apps {
            let label = format!("MB for {name}");
            slider(ui, &label, ["apps", name, "app_mb"], app.app_mb, 128..=8192);
        }
        ui.add_space(8.0);
        let mut size = (vm.width, vm.height);
        ui.horizontal(|ui| {
            ui.label("Screen");
            for (width, height) in [(1280, 800), (1366, 768), (1600, 900), (1920, 1080)] {
                ui.selectable_value(&mut size, (width, height), format!("{width}×{height}"));
            }
        });
        if size != (vm.width, vm.height) {
            self.save("vm", "width", "", size.0);
            self.save("vm", "height", "", size.1);
        }
        if let Some((keys, value)) = change {
            match keys[2].as_str() {
                "" if keys[1] == "cores" => self.config.vm.cores = value,
                "" => self.config.vm.build_mb = value,
                _ => {
                    if let Some(app) = self.config.apps.get_mut(&keys[1]) {
                        app.app_mb = value;
                    }
                }
            }
            self.unsaved = Some((keys, value));
        }
        // Save once the mouse is released, not on every step of a drag.
        if !ui.input(|i| i.pointer.any_down())
            && let Some(([a, b, c], value)) = self.unsaved.take()
        {
            self.save(&a, &b, &c, value);
        }
        ui.add_space(12.0);
        ui.label("Claude builds from copies of these sources, never in them:");
        for (name, app) in &self.config.apps {
            let path = app.path.as_ref().map(|p| p.display().to_string());
            let source = path.or_else(|| app.repo.clone()).unwrap_or_default();
            ui.monospace(format!("{name:<14} {source}"));
        }
        ui.add_space(8.0);
        ui.label(format!(
            "More settings and new apps: {}",
            self.worker.home.join(config::FILE_NAME).display()
        ));
    }

    fn save(&mut self, a: &str, b: &str, c: &str, value: u32) {
        let keys: Vec<_> = [a, b, c].into_iter().filter(|k| !k.is_empty()).collect();
        match config::set_number(&self.worker.home, &keys, value) {
            Ok(config) => self.config = config,
            Err(error) => self.worker.info().message = Some(Err(format!("{error:#}"))),
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let (vm, busy, message) = {
            let info = self.worker.info();
            (info.vm.clone(), info.busy.clone(), info.message.clone())
        };
        let vm = vm.as_ref();
        let visible = !ui.input(|i| i.viewport().minimized.unwrap_or(false));
        self.worker
            .watching
            .store(self.tab == Tab::Live && visible, Ordering::Relaxed);

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui, vm, busy.is_some());
            self.claude_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| match (&busy, &message) {
                (Some(task), _) => {
                    ui.spinner();
                    ui.label(task);
                }
                (None, Some(Ok(text))) => drop(ui.label(text)),
                (None, Some(Err(text))) => drop(ui.colored_label(RED, text)),
                (None, None) => drop(ui.label("Ready")),
            });
        });
        egui::Panel::left("apps")
            .default_size(210.0)
            .show(ui, |ui| {
                self.apps(ui, vm, busy.is_some());
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                for (tab, name) in [
                    (Tab::Live, "Live view"),
                    (Tab::Terminal, "Terminal"),
                    (Tab::Log, "Test log"),
                    (Tab::Snapshots, "Snapshots"),
                    (Tab::Settings, "Settings"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, name);
                }
            });
            ui.separator();
            match self.tab {
                Tab::Live => self.live(ui, vm),
                Tab::Terminal => self.terminal(ui, vm),
                Tab::Log => self.log(ui),
                Tab::Snapshots => self.snapshots(ui, vm, busy.is_some()),
                Tab::Settings => self.settings(ui),
            }
        });
    }
}

/// The VM's name for a key. Plain characters arrive as text instead.
fn combo(key: egui::Key, modifiers: egui::Modifiers) -> Option<String> {
    use egui::Key;
    let special = match key {
        Key::Enter => "enter",
        Key::Tab => "tab",
        Key::Escape => "esc",
        Key::Backspace => "backspace",
        Key::Delete => "delete",
        Key::Insert => "insert",
        Key::Home => "home",
        Key::End => "end",
        Key::PageUp => "pgup",
        Key::PageDown => "pgdn",
        Key::ArrowUp => "up",
        Key::ArrowDown => "down",
        Key::ArrowLeft => "left",
        Key::ArrowRight => "right",
        _ => "",
    };
    let name = key.name().to_lowercase();
    let function = name.len() > 1 && name.starts_with('f') && name[1..].parse::<u8>().is_ok();
    let name = if !special.is_empty() {
        special.to_owned()
    } else if function || ((modifiers.ctrl || modifiers.alt) && name.len() == 1) {
        name
    } else {
        return None;
    };
    let mut combo = String::new();
    for (held, modifier) in [
        (modifiers.ctrl, "ctrl+"),
        (modifiers.alt, "alt+"),
        (modifiers.shift, "shift+"),
    ] {
        if held {
            combo.push_str(modifier);
        }
    }
    Some(combo + &name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};

    #[test]
    fn names_keys_for_the_vm() {
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(combo(Key::S, ctrl_shift).unwrap(), "ctrl+shift+s");
        assert_eq!(combo(Key::F4, Modifiers::ALT).unwrap(), "alt+f4");
        assert_eq!(combo(Key::Enter, Modifiers::NONE).unwrap(), "enter");
        assert_eq!(combo(Key::F, Modifiers::NONE), None);
        assert_eq!(combo(Key::A, Modifiers::SHIFT), None);
    }
}
