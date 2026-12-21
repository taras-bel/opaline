//! cpui wizard: welcome → options → progress → done. The install runs on
//! a worker thread; log lines stream back through a channel and the
//! summary through a shared slot (the channel can't carry it — it's not
//! a Log line).

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Mutex;

use cpui::{App, Ui, Waker};

use crate::install::{self, Log, Options, Summary};
use crate::theme;
use crate::widgets;

#[derive(PartialEq)]
enum Page {
    Welcome,
    Options,
    Progress,
    Done,
}

#[derive(Clone, Copy)]
enum Kind {
    Step,
    Ok,
    Warn,
    Err,
}

struct Line {
    text: String,
    kind: Kind,
}

static SUMMARY_SLOT: Mutex<Option<Summary>> = Mutex::new(None);

pub struct Installer {
    page: Page,
    dir: String,
    shortcuts: bool,
    add_path: bool,
    tool_browser: bool,
    tool_ffmpeg: bool,
    tool_tensorhive: bool,
    lines: Vec<Line>,
    rx: Option<Receiver<Log>>,
    waker: Option<Waker>,
}

impl Installer {
    pub fn new() -> Self {
        // The managed bin dir is the canonical home: opaline.exe resolution
        // everywhere (editor extensions, serve, tools) looks there first.
        let dir = std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("opaline").join("bin"))
            .unwrap_or_else(|| PathBuf::from("C:\\opaline"));
        Self {
            page: Page::Welcome,
            dir: dir.display().to_string(),
            shortcuts: true,
            add_path: true,
            tool_browser: true,
            tool_ffmpeg: true,
            tool_tensorhive: true,
            lines: Vec::new(),
            rx: None,
            waker: None,
        }
    }

    fn start_install(&mut self, ui: &mut Ui<'_>) {
        self.page = Page::Progress;
        self.lines.clear();
        let opts = Options {
            dir: PathBuf::from(self.dir.trim()),
            shortcuts: self.shortcuts,
            add_to_path: self.add_path,
            tool_browser: self.tool_browser,
            tool_ffmpeg: self.tool_ffmpeg,
            tool_tensorhive: self.tool_tensorhive,
        };
        let (tx, rx) = channel::<Log>();
        self.rx = Some(rx);
        let w = self.waker.clone().or_else(|| Some(ui.waker()));
        std::thread::spawn(move || {
            let w2 = w.clone();
            let summary = install::run(&opts, &mut |l| {
                if tx.send(l).is_err() {
                    return;
                }
                if let Some(w) = &w2 {
                    w.wake();
                }
            });
            *SUMMARY_SLOT.lock().unwrap() = Some(summary);
            // channel drops here → receiver sees Disconnected after drain
            if let Some(w) = &w {
                w.wake();
            }
        });
    }

    fn drain(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(l) => {
                        let (text, kind) = match l {
                            Log::Step(s) => (s.to_string(), Kind::Step),
                            Log::Ok(s) => (s, Kind::Ok),
                            Log::Warn(s) => (s, Kind::Warn),
                            Log::Err(s) => (s, Kind::Err),
                        };
                        self.lines.push(Line { text, kind });
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
        }
        if finished && self.page == Page::Progress {
            self.page = Page::Done;
        }
    }
}

impl App for Installer {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.waker.is_none() {
            self.waker = Some(ui.waker());
        }
        self.drain();

        let t = ui.theme();
        ui.column().fill().bg(t.background).p(24).gap(16).children(|ui| {
            ui.row().gap(10).items_center().children(|ui| {
                widgets::logo(ui, 26.0);
                ui.text("Opaline").text_size(19).font_bold().text_color(t.foreground);
                ui.text("установщик").text_size(13).text_color(t.muted_foreground);
            });
            ui.row().w_fill().h(1).bg(t.border).children(|_| {});

            match self.page {
                Page::Welcome => self.welcome(ui),
                Page::Options => self.options(ui),
                Page::Progress => self.progress(ui),
                Page::Done => self.done(ui),
            }
        });
    }
}

impl Installer {
    fn welcome(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.column().fill().gap(14).children(|ui| {
            ui.text("Агентный контрольный центр разработки")
                .text_size(15)
                .font_bold()
                .text_color(t.foreground);
            ui.text(
                "Одно нажатие: CLI и десктоп распакуются куда скажете вместе \
                 со студиями, ярлыки появятся в меню «Пуск» и на рабочем столе, \
                 PATH допишется — а managed-инструменты (браузер, ffmpeg, \
                 tensorhive) скачаются с GitHub уже свежим опалином.",
            )
            .text_size(12.5)
            .text_color(t.muted_foreground)
            .line_height(19);
            ui.spacer();
            ui.row().w_fill().justify_end().children(|ui| {
                if ui.button("Далее").primary().clicked() {
                    self.page = Page::Options;
                }
            });
        });
    }

    fn options(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.column().fill().gap(10).children(|ui| {
            ui.text("Куда ставим").text_size(13).font_bold().text_color(t.foreground);
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.textarea(&mut self.dir).placeholder("папка установки").multiline(1).w_fill();
                if ui.button("Обзор…").clicked() {
                    #[cfg(windows)]
                    if let Some(p) = crate::browse::pick_folder("Куда установить Opaline") {
                        self.dir = p;
                    }
                }
            });
            ui.checkbox(&mut self.shortcuts, "Ярлыки: меню «Пуск» и рабочий стол");
            ui.checkbox(&mut self.add_path, "Добавить папку в PATH пользователя");
            ui.text("Managed-инструменты (скачиваются с GitHub):").text_size(12).text_color(t.muted_foreground);
            ui.checkbox(&mut self.tool_browser, "obscura — браузер для web-инструментов агента");
            ui.checkbox(&mut self.tool_ffmpeg, "ffmpeg — рендер-бэкенд видео-студии (~110 MB)");
            ui.checkbox(&mut self.tool_tensorhive, "tensorhive — локальный inference-движок");
            ui.text("Бинарные файлы опалина уже внутри установщика — сеть нужна только для инструментов.")
                .text_size(11)
                .text_color(t.muted_foreground);
            ui.spacer();
            ui.row().w_fill().justify_end().gap(8).children(|ui| {
                if ui.button("Назад").clicked() {
                    self.page = Page::Welcome;
                }
                if ui.button("Установить").primary().clicked() {
                    self.start_install(ui);
                }
            });
        });
    }

    fn progress(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.column().fill().gap(10).children(|ui| {
            ui.text("Установка…").text_size(13).font_bold().text_color(t.foreground);
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column().w_fill().bg(t.surface).rounded_md().p(12).gap(4).children(|ui| {
                    if self.lines.is_empty() {
                        ui.text("запуск…").text_size(12).text_color(t.muted_foreground);
                    }
                    for l in &self.lines {
                        let (mark, col) = match l.kind {
                            Kind::Step => ("▸", t.accent),
                            Kind::Ok => ("✓", t.success),
                            Kind::Warn => ("!", t.warning),
                            Kind::Err => ("✗", t.danger),
                        };
                        ui.row().w_fill().gap(8).children(|ui| {
                            ui.text(mark).text_size(12).text_color(col).w(14);
                            ui.text(&l.text).text_size(12).text_color(t.foreground);
                        });
                    }
                });
            });
        });
    }

    fn done(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let errors = {
            let g = SUMMARY_SLOT.lock().unwrap();
            g.as_ref().map(|s| s.errors.len()).unwrap_or(0)
        };
        ui.column().fill().gap(10).children(|ui| {
            if errors == 0 {
                ui.text("Готово").text_size(15).font_bold().text_color(t.success);
            } else {
                ui.text(format!("Готово с замечаниями: {errors}"))
                    .text_size(15)
                    .font_bold()
                    .text_color(t.warning);
            }
            for l in self.lines.iter().rev().take(8) {
                ui.text(&l.text).text_size(11).text_color(t.muted_foreground);
            }
            ui.spacer();
            let dir = self.dir.clone();
            ui.row().w_fill().justify_end().gap(8).children(|ui| {
                if ui.button("Открыть папку").clicked() {
                    #[cfg(windows)]
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                }
                if ui.button("Запустить Opaline").primary().clicked() {
                    let _ = std::process::Command::new(PathBuf::from(&dir).join("opaline-desktop.exe")).spawn();
                }
            });
        });
    }
}
