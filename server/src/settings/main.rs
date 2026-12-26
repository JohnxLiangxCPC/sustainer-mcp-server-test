#![cfg_attr(windows, windows_subsystem = "windows")]
mod editor;
mod tray;
mod view;
use editor::Editor;
use eframe::egui::{self, *};
use std::path::{Path, PathBuf};
use view::*;

fn icon() -> IconData {
    let mut rgba = Vec::with_capacity(4096);
    for y in 0i32..32 {
        for x in 0i32..32 {
            let corner = (x.clamp(7, 24) - x).pow(2) + (y.clamp(7, 24) - y).pow(2) > 49;
            let band = (7..=24).contains(&x)
                && ((6..10).contains(&y) || (14..18).contains(&y) || (22..26).contains(&y));
            let joint = ((7..11).contains(&x) && (9..15).contains(&y))
                || ((21..25).contains(&x) && (17..23).contains(&y));
            rgba.extend_from_slice(if corner {
                &[0, 0, 0, 0]
            } else if joint || band {
                &[236, 255, 249, 255]
            } else {
                &[8, 133, 117, 255]
            });
        }
    }
    IconData {
        rgba,
        width: 32,
        height: 32,
    }
}

fn fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    #[cfg(windows)]
    let candidates = {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join("Fonts");
        [
            "msjh.ttc",
            "msyh.ttc",
            "mingliu.ttc",
            "simsun.ttc",
            "YuGothM.ttc",
        ]
        .map(|f| (root.join(f), 0))
    };
    #[cfg(target_os = "linux")]
    let candidates = [
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 3),
        (
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            3,
        ),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 3),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
        ("/usr/share/fonts/truetype/arphic/uming.ttc", 0),
    ];
    for (path, index) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut data = FontData::from_owned(bytes);
            data.index = index;
            fonts.font_data.insert("tc".into(), data.into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.get_mut(&family).unwrap().push("tc".into());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    style.visuals = Visuals::light();
    style.visuals.override_text_color = Some(INK);
    style.visuals.selection.bg_fill = Color32::from_rgb(161, 228, 215);
    style.visuals.text_cursor.stroke.color = ACCENT;
    style.visuals.window_fill = Color32::WHITE;
    style.visuals.extreme_bg_color = Color32::WHITE;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0f32, EDGE);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0f32, ACCENT);
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(15.));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(15.));
    style.spacing.item_spacing = vec2(9., 8.);
    style.spacing.button_padding = vec2(12., 7.);
    ctx.set_style(style);
}

// The Linux portal shares Tokio with the tray. Poll it inside an actual
// runtime even though the eframe event loop itself is synchronous.
#[cfg(target_os = "linux")]
fn browse() -> Option<PathBuf> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        rfd::AsyncFileDialog::new()
            .add_filter("TOML", &["toml"])
            .pick_file()
            .await
            .map(|f| f.path().to_owned())
    })
}
#[cfg(windows)]
fn browse() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("TOML", &["toml"])
        .pick_file()
}

enum Prompt {
    Save,
    Close,
    Open,
}
struct Settings {
    editor: Option<Editor>,
    path: PathBuf,
    selection: String,
    browse_hint: bool,
    page: usize,
    group: usize,
    query: String,
    message: String,
    error: bool,
    prompt: Option<Prompt>,
    quitting: bool,
    tray: tray::Tray,
}
impl Settings {
    fn load(&mut self, p: &Path) {
        match Editor::load(p) {
            Ok(e) => {
                self.path = e.path.clone();
                self.editor = Some(e);
                self.query.clear();
                self.group = 0;
                self.error = false;
                self.message = "變更設定後需重新啟動 MCP 服務".into();
            }
            Err(e) => {
                self.error = true;
                self.message = e;
            }
        }
    }
    fn dirty(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::dirty)
    }
    fn choose(&mut self) {
        self.selection = self.path.display().to_string();
        self.browse_hint = false;
        self.prompt = Some(Prompt::Open);
    }
    fn report(&mut self, r: Result<(), String>, success: &str) {
        self.error = r.is_err();
        self.message = r.err().unwrap_or_else(|| success.into())
    }
    fn dialog(&mut self, ctx: &Context) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let (heading, detail, action) = match prompt {
            Prompt::Save => (
                "儲存設定變更？",
                if self.editor.as_ref().is_some_and(|e| e.draft.risks()) {
                    "權限包含可變更工作站狀態的工具。終端機可使用服務帳號的全部系統權限，請確認環境已隔離。"
                } else {
                    "將寫入目前的 TOML 檔案。重新啟動服務後才會套用新設定。"
                },
                "確認儲存",
            ),
            Prompt::Open => (
                "開啟工作站設定",
                if self.dirty() {
                    "開啟成功後會捨棄目前未儲存的變更。"
                } else {
                    "請輸入 TOML 檔案路徑，或按「瀏覽」選取檔案。"
                },
                "開啟檔案",
            ),
            Prompt::Close => (
                "關閉設定工具？",
                "您有尚未儲存的變更。若繼續關閉，這些變更會被捨棄。",
                "捨棄並關閉",
            ),
        };
        let mut choice = None;
        let response = Modal::new(Id::new("confirm")).show(ctx, |ui| {
            ui.set_width(430.);
            ui.add_space(10.);
            ui.heading(heading);
            ui.label(detail);
            if matches!(prompt, Prompt::Open) {
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.selection)
                            .desired_width(335.)
                            .margin(Margin::symmetric(7, 7)),
                    );
                    if button(ui, "瀏覽", false) {
                        if let Some(p) = browse() {
                            self.selection = p.display().to_string();
                            self.browse_hint = false;
                        } else {
                            self.browse_hint = true;
                        }
                    }
                });
                if self.browse_hint {
                    ui.colored_label(MUTED, "尚未選取檔案。若無法瀏覽，請直接輸入檔案路徑。");
                }
            } else {
                ui.label(
                    RichText::new(self.path.display().to_string())
                        .size(12.)
                        .color(MUTED),
                );
            }
            ui.add_space(10.);
            ui.horizontal(|ui| {
                if button(ui, "取消", false) {
                    choice = Some(false)
                }
                if button(ui, action, true) {
                    choice = Some(true)
                }
            });
        });
        match choice {
            Some(true) => match prompt {
                Prompt::Close => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close)
                }
                Prompt::Open => self.load(&PathBuf::from(&self.selection)),
                Prompt::Save => {
                    if let Some(editor) = &mut self.editor {
                        let r = editor.save();
                        self.report(r, "已儲存，請重新啟動 MCP 服務以套用變更");
                    }
                }
            },
            None if !response.should_close() => self.prompt = Some(prompt),
            _ => {}
        }
    }
}

impl eframe::App for Settings {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.dirty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.prompt = Some(Prompt::Close);
        }
        self.sidebar(ctx);
        TopBottomPanel::top("top")
            .frame(
                Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(Margin::symmetric(24, 13)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if button(ui, "開啟設定檔", false) {
                            self.choose()
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let file = self.path.file_name().unwrap_or_default().to_string_lossy();
                            ui.label(RichText::new(file).strong())
                                .on_hover_text(self.path.display().to_string());
                            if self.dirty() {
                                ui.label(RichText::new("● 未儲存").size(13.).color(AMBER));
                            }
                        });
                    });
                });
            });
        TopBottomPanel::bottom("actions")
            .frame(
                Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(Margin::symmetric(24, 14)),
            )
            .show(ctx, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let hotkey = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
                    if self.editor.is_some() {
                        let save = ui
                            .add_enabled_ui(self.dirty(), |ui| button(ui, "儲存變更", true))
                            .inner;
                        let check = button(ui, "驗證", false);
                        let undo = ui
                            .add_enabled_ui(self.dirty(), |ui| button(ui, "復原", false))
                            .inner;
                        if let Some(editor) = &mut self.editor {
                            if undo {
                                editor.reset();
                                self.error = false;
                                self.message = "已復原至載入時的設定".into();
                            } else if check
                                || save
                                || (hotkey && editor.dirty() && self.prompt.is_none())
                            {
                                let r = editor.render().map(|_| ());
                                if r.is_ok() && !check {
                                    self.prompt = Some(Prompt::Save)
                                }
                                self.report(r, "格式與工具條件通過，啟動時另驗證路徑及權限");
                            }
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(RichText::new(&self.message).size(13.).color(if self.error {
                            RED
                        } else {
                            MUTED
                        }));
                    });
                });
            });
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BACK)
                    .inner_margin(Margin::symmetric(26, 20)),
            )
            .show(ctx, |ui| {
                if let Some(editor) = &mut self.editor {
                    match self.page {
                        0 => permissions(ui, &mut editor.draft, &mut self.query, &mut self.group),
                        1 => paths(ui, &mut editor.draft),
                        _ => general(ui, &mut editor.draft),
                    }
                } else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(100.);
                        ui.heading("開啟工作站設定");
                        ui.label("選擇既有的 config.toml 或從範例設定檔開始。");
                        if button(ui, "選擇 TOML 檔案", true) {
                            self.choose()
                        }
                    });
                }
            });
        self.dialog(ctx);
    }
}
fn main() -> eframe::Result {
    let p = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| "config.toml".into());
    let opts = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Sustainer · 工作站設定")
            .with_icon(icon())
            .with_inner_size([1050., 750.])
            .with_min_inner_size([880., 580.]),
        ..Default::default()
    };
    eframe::run_native(
        "Sustainer",
        opts,
        Box::new(move |cc| {
            fonts(&cc.egui_ctx);
            let mut app = Settings {
                editor: None,
                path: p.clone(),
                selection: String::new(),
                browse_hint: false,
                page: 0,
                group: 0,
                query: String::new(),
                message: String::new(),
                error: false,
                prompt: None,
                quitting: false,
                tray: tray::Tray::new(cc),
            };
            app.load(&p);
            Ok(Box::new(app))
        }),
    )
}
