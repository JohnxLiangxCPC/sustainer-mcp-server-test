use super::{
    Settings,
    editor::{self, Form},
};
use eframe::egui::*;
use mcp_registry::Operation as Op;

pub const INK: Color32 = Color32::from_rgb(27, 43, 59);
pub const MUTED: Color32 = Color32::from_rgb(89, 109, 126);
pub const EDGE: Color32 = Color32::from_rgb(218, 226, 231);
pub const BACK: Color32 = Color32::from_rgb(244, 247, 249);
pub const ACCENT: Color32 = Color32::from_rgb(6, 119, 103);
pub const RED: Color32 = Color32::from_rgb(174, 53, 39);
pub const AMBER: Color32 = Color32::from_rgb(152, 89, 22);
const MINT: Color32 = Color32::from_rgb(221, 245, 236);
const NAV: Color32 = Color32::from_rgb(21, 38, 54);
const WHITE: Color32 = Color32::WHITE;
pub fn button(ui: &mut Ui, label: &str, primary: bool) -> bool {
    ui.add(
        Button::new(RichText::new(label).color(if primary { WHITE } else { INK }))
            .fill(if primary { ACCENT } else { WHITE })
            .stroke(Stroke::new(1.0f32, if primary { ACCENT } else { EDGE }))
            .min_size(vec2(65., 34.))
            .corner_radius(7),
    )
    .clicked()
}
fn card() -> Frame {
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0f32, EDGE))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(16, 13))
}
fn small(s: &str) -> RichText {
    RichText::new(s).size(13.).color(MUTED)
}
fn toggle(ui: &mut Ui, b: &mut bool, label: &str) {
    let (rect, r) = ui.allocate_exact_size(vec2(40., 23.), Sense::click());
    if r.clicked() {
        *b = !*b
    }
    r.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), *b, label));
    let x = ui.ctx().animate_bool_with_time(r.id, *b, 0.1);
    let p = ui.painter();
    p.rect_filled(
        rect,
        12,
        if *b {
            ACCENT
        } else {
            Color32::from_rgb(179, 194, 204)
        },
    );
    p.circle_filled(rect.left_center() + vec2(11.5 + x * 17., 0.), 8.4, WHITE);
    if r.has_focus() || r.hovered() {
        p.rect_stroke(
            rect.expand(2.),
            14,
            Stroke::new(1.0f32, ACCENT),
            StrokeKind::Outside,
        );
    }
    r.on_hover_cursor(CursorIcon::PointingHand);
}
impl Settings {
    pub fn sidebar(&mut self, ctx: &Context) {
        SidePanel::left("nav")
            .resizable(false)
            .exact_width(192.)
            .frame(
                Frame::new()
                    .fill(NAV)
                    .inner_margin(Margin::symmetric(14, 23)),
            )
            .show(ctx, |ui| {
                let bright = Color32::from_rgb(99, 221, 192);
                let muted = Color32::from_rgb(170, 192, 208);
                ui.horizontal(|ui| {
                    ui.add_space(2.);
                    let (r, _) = ui.allocate_exact_size(vec2(31., 32.), Sense::hover());
                    let p = ui.painter();
                    let at = |x: f32, y: f32| r.min + vec2(x, y);
                    p.add(Shape::line(
                        vec![
                            at(27., 5.),
                            at(4., 5.),
                            at(4., 16.),
                            at(27., 16.),
                            at(27., 27.),
                            at(4., 27.),
                        ],
                        Stroke::new(4.6f32, bright),
                    ));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        ui.label(RichText::new("Sustainer").size(21.).color(WHITE).strong());
                        ui.label(
                            RichText::new("MCP SERVER")
                                .size(11.)
                                .color(muted)
                                .extra_letter_spacing(1.4),
                        );
                    });
                });
                ui.add_space(34.);
                ui.label(RichText::new("  工作站設定").color(muted).size(13.));
                ui.add_space(3.);
                for (i, label) in ["工具權限", "路徑與隔離", "一般設定"]
                    .into_iter()
                    .enumerate()
                {
                    let (r, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 44.), Sense::click());
                    if resp.clicked() {
                        self.page = i
                    }
                    let active = self.page == i;
                    let p = ui.painter();
                    let color = if active { WHITE } else { muted };
                    if active || resp.hovered() {
                        p.rect_filled(
                            r,
                            8,
                            if active {
                                Color32::from_rgb(32, 73, 82)
                            } else {
                                Color32::from_rgb(35, 54, 70)
                            },
                        );
                    }
                    if active {
                        p.rect_filled(
                            Rect::from_min_size(r.left_center() + vec2(0., -9.), vec2(3., 18.)),
                            2,
                            bright,
                        );
                    }
                    let at = |x: f32, y: f32| r.left_center() + vec2(25. + x, y);
                    let stroke = Stroke::new(1.6f32, if active { bright } else { muted });
                    match i {
                        0 => {
                            p.add(Shape::closed_line(
                                vec![
                                    at(0., -9.),
                                    at(8., -6.),
                                    at(7., 3.),
                                    at(0., 9.),
                                    at(-7., 3.),
                                    at(-8., -6.),
                                ],
                                stroke,
                            ));
                            p.add(Shape::line(
                                vec![at(-3., 0.), at(-1., 2.), at(4., -3.)],
                                stroke,
                            ));
                        }
                        1 => {
                            p.add(Shape::closed_line(
                                vec![
                                    at(-9., -7.),
                                    at(-2., -7.),
                                    at(1., -4.),
                                    at(9., -4.),
                                    at(9., 7.),
                                    at(-9., 7.),
                                ],
                                stroke,
                            ));
                        }
                        _ => {
                            for (x, y) in [(-3., -6.), (4., 0.), (-2., 6.)] {
                                p.line_segment([at(-9., y), at(9., y)], stroke);
                                p.circle(at(x, y), 2.5, NAV, stroke);
                            }
                        }
                    }
                    p.text(
                        at(22., 0.),
                        Align2::LEFT_CENTER,
                        label,
                        FontId::proportional(16.),
                        color,
                    );
                    resp.on_hover_cursor(CursorIcon::PointingHand);
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    let label = if self.tray.available() {
                        "縮到系統匣"
                    } else {
                        "最小化視窗"
                    };
                    if ui
                        .add(
                            Button::new(RichText::new(format!("−    {label}")).color(WHITE))
                                .fill(Color32::from_rgb(39, 61, 78))
                                .min_size(vec2(ui.available_width(), 36.))
                                .corner_radius(7),
                        )
                        .clicked()
                    {
                        self.tray.minimize(ctx)
                    }
                    ui.add_space(6.);
                    if let Some(e) = &self.editor {
                        ui.add(
                            Label::new(
                                RichText::new(&e.draft.device)
                                    .color(WHITE)
                                    .monospace()
                                    .size(14.),
                            )
                            .truncate(),
                        );
                        ui.label(RichText::new("裝置 ID").size(12.).color(muted));
                    }
                });
            });
    }
}

fn label(name: &str) -> &'static str {
    use Op::*;
    match editor::operation(name) {
        None if name == editor::READ => "讀取文字檔案",
        None => "擷取主螢幕",
        Some(op) => match op {
            Create => "建立文字檔案",
            Edit => "編輯檔案內容",
            Copy => "複製檔案",
            Rename => "移動或重新命名",
            List => "列出目錄內容",
            Search => "搜尋目錄",
            Tree => "查看目錄樹",
            ReadLines => "分行讀取文字",
            TextSearch => "跨檔搜尋文字",
            ProjectCreate => "建立專案文字檔",
            Replace => "預覽或替換指定文字",
            ApplyChanges => "批次預覽或替換多檔文字",
            Info => "檢視檔案資訊",
            UploadBegin => "開始上傳",
            UploadChunk => "上傳檔案區塊",
            UploadFinish => "確認並寫入檔案",
            UploadAbort => "放棄上傳",
            Download => "分段下載檔案",
            Digest => "查驗大小及 SHA-256",
            SessionCreate => "開啟終端機",
            SessionList => "列出終端機工作階段",
            SessionClose => "關閉終端機",
            Execute => "執行指令",
            Async => "在背景執行指令",
            JobStatus => "查詢執行狀態",
            Output => "讀取指令輸出",
            Cancel => "取消指令",
            GetDir => "查詢工作目錄",
            SetDir => "切換工作目錄",
            Observe => "觀察螢幕與游標",
            Region => "擷取指定區域",
            Display => "擷取指定顯示器",
            Windows => "列出視窗",
            Capture => "擷取視窗",
            Focus => "切換焦點",
            Move => "移動滑鼠",
            Click => "滑鼠點擊",
            Scroll => "滑鼠捲動",
            Drag => "拖曳",
            Type => "輸入文字",
            Press => "按下按鍵",
            Hotkey => "使用組合鍵",
            Actions => "執行批次動作",
            UiTree => "取得元件樹",
            UiSearch => "搜尋元件",
            UiExpand => "列出子元件",
            UiInspect => "檢視元件狀態",
            UiRead => "讀取元件文字",
            UiAction => "操作介面元件",
            Launch => "啟動應用程式",
            Status => "查詢應用程式狀態",
            Run => "執行固定指令",
        },
    }
}
fn category(name: &str) -> usize {
    match name.split('.').next() {
        Some("filesystem") => 1,
        Some("transfer") => 2,
        Some("terminal") => 3,
        Some("desktop") if name.starts_with("desktop.ui.") => 5,
        Some("desktop") => 4,
        _ => 6,
    }
}
fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(25.).strong());
}
pub fn permissions(ui: &mut Ui, f: &mut Form, query: &mut String, group: &mut usize) {
    ui.horizontal(|ui| {
        title(ui, "工具權限");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format!(
                    "已勾選 {} / {}",
                    f.functions.len(),
                    editor::tools().count()
                ))
                .color(ACCENT)
                .strong(),
            );
        });
    });
    ui.add_space(5.);
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.label(RichText::new("Common 模組").strong().size(16.));
                ui.label(small(if f.common {
                    "用戶端只能呼叫已允許且工作站支援的工具"
                } else {
                    "目前僅提供任務管理，已勾選的權限會保留"
                }));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                toggle(ui, &mut f.common, "啟用 Common")
            });
        });
    });
    ui.add_space(5.);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.;
        for (i, tag) in ["全部", "檔案", "傳檔", "終端機", "桌面", "UIA", "系統"]
            .iter()
            .enumerate()
        {
            let active = i == *group;
            if ui
                .add(
                    Button::new(
                        RichText::new(*tag)
                            .color(if active { WHITE } else { INK })
                            .size(14.),
                    )
                    .fill(if active { ACCENT } else { BACK })
                    .stroke(Stroke::NONE)
                    .corner_radius(7),
                )
                .clicked()
            {
                *group = i
            }
        }
        ui.add_space(3.);
        ui.add(
            TextEdit::singleline(query)
                .hint_text("搜尋工具名稱或 ID")
                .desired_width(ui.available_width())
                .margin(Margin::symmetric(10, 7)),
        );
    });
    ui.add_space(3.);
    let q = query.trim().to_lowercase();
    let mut list = editor::tools()
        .filter(|n| {
            (*group == 0 || category(n) == *group)
                && (n.contains(&q) || label(n).to_lowercase().contains(&q))
        })
        .collect::<Vec<_>>();
    list.sort_by_key(|n| category(n));
    if list.is_empty() {
        ui.label("查無符合條件的工具");
        return;
    }
    ScrollArea::vertical()
        .id_salt(("tools", *group, &q))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card()
                .inner_margin(Margin::symmetric(17, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.;
                    for (i, name) in list.into_iter().enumerate() {
                        if i > 0 {
                            let y = ui.cursor().top();
                            ui.painter().hline(
                                ui.min_rect().x_range(),
                                y,
                                Stroke::new(1.0f32, EDGE),
                            );
                        }
                        let mut selected = f.functions.contains(name);
                        let before = selected;
                        let risk = editor::operation(name).is_some_and(|op| op.mutates());
                        ui.push_id(name, |ui| {
                            ui.horizontal(|ui| {
                                ui.set_height(63.);
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width() - 168.);
                                    ui.add_space(10.);
                                    ui.label(RichText::new(label(name)).strong().size(15.));
                                    ui.add_space(3.);
                                    ui.label(
                                        RichText::new(name).monospace().color(MUTED).size(12.),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    toggle(ui, &mut selected, name);
                                    ui.add_space(5.);
                                    let (badge, _) =
                                        ui.allocate_exact_size(vec2(60., 24.), Sense::hover());
                                    let (text, fg, bg) = if risk {
                                        ("可操作", AMBER, Color32::from_rgb(254, 243, 221))
                                    } else {
                                        ("唯讀", ACCENT, MINT)
                                    };
                                    ui.painter().rect_filled(badge, 6, bg);
                                    ui.painter().text(
                                        badge.center(),
                                        Align2::CENTER_CENTER,
                                        text,
                                        FontId::proportional(12.),
                                        fg,
                                    );
                                });
                            });
                        });
                        if selected != before {
                            if selected {
                                f.functions.insert(name.to_owned());
                            } else {
                                f.functions.remove(name);
                            }
                        }
                    }
                });
        });
}

fn field(ui: &mut Ui, label: &str, v: &mut String, multi: bool) {
    ui.horizontal(|ui| {
        ui.add_sized([168., 31.], Label::new(label).halign(Align::Min));
        let edit = if multi {
            TextEdit::multiline(v).desired_rows(2)
        } else {
            TextEdit::singleline(v)
        };
        ui.add(
            edit.desired_width(ui.available_width())
                .margin(Margin::symmetric(9, 6)),
        );
    });
}
fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(ACCENT).strong().size(16.));
    ui.add_space(2.);
}
pub fn paths(ui: &mut Ui, f: &mut Form) {
    title(ui, "路徑與隔離");
    ui.label(small("請填寫工作站的絕對路徑。多個路徑請分行輸入。"));
    ui.add_space(4.);
    ScrollArea::vertical()
        .id_salt("paths")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                heading(ui, "檔案存取");
                field(ui, "工作區", &mut f.workspace, false);
                field(ui, "允許讀取的根目錄", &mut f.roots, true);
                field(ui, "讀取上限（位元組）", &mut f.max_read, false);
            });
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                heading(ui, "終端機");
                ui.label(
                    RichText::new("動態指令具有服務帳號的完整權限，工作區無法限制 Shell。")
                        .size(14.)
                        .color(AMBER),
                );
                ui.checkbox(&mut f.terminal, "已在作業系統層隔離終端機執行環境");
                for key in editor::SHELLS {
                    field(ui, key, f.shells.get_mut(key).unwrap(), false);
                }
            });
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                heading(ui, "桌面控制");
                ui.checkbox(&mut f.desktop, "已準備隔離的互動式桌面");
                field(ui, "允許操作的執行檔", &mut f.programs, true);
            });
        });
}
pub fn general(ui: &mut Ui, f: &mut Form) {
    title(ui, "一般設定");
    ui.label(small("設定這台工作站的識別方式、排程容量和逾時限制。"));
    ui.add_space(4.);
    ScrollArea::vertical()
        .id_salt("general")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                heading(ui, "工作站");
                field(ui, "裝置 ID", &mut f.device, false);
                for (label, key, values) in [
                    (
                        "日誌層級",
                        &mut f.level,
                        ["error", "warn", "info", "debug", "trace"],
                    ),
                    (
                        "桌面後端",
                        &mut f.backend,
                        ["auto", "windows", "none", "x11", "wayland"],
                    ),
                ] {
                    ui.horizontal(|ui| {
                        ui.add_sized([168., 31.], Label::new(label).halign(Align::Min));
                        ComboBox::from_id_salt(label)
                            .width(180.)
                            .selected_text(key.as_str())
                            .show_ui(ui, |ui| {
                                for s in values {
                                    ui.selectable_value(key, s.into(), s);
                                }
                            });
                    });
                }
                ui.label(small(
                    "Linux 服務目前支援無桌面操作，後端選項不會新增平台能力。",
                ));
            });
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                heading(ui, "任務排程");
                for ((_, name), input) in editor::LIMITS.into_iter().zip(&mut f.limits) {
                    field(ui, name, input, false)
                }
                ui.label(small(
                    "預設一次一個任務。提高上限後，桌面與工作區仍會依資源使用狀態互斥。",
                ));
            });
        });
}
