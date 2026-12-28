use eframe::egui::{self, Color32, FontId, Stroke, TextStyle};

pub const BACKGROUND: Color32 = Color32::from_rgb(19, 23, 29);
pub const SURFACE: Color32 = Color32::from_rgb(28, 33, 41);
pub const CANVAS: Color32 = Color32::from_rgb(12, 15, 20);
/// Preview background behind an image the current user discarded.
pub const DISCARDED_CANVAS: Color32 = Color32::from_rgb(120, 24, 24);
pub const BORDER: Color32 = Color32::from_rgb(49, 58, 70);
pub const ACCENT: Color32 = Color32::from_rgb(105, 183, 238);
pub const MUTED: Color32 = Color32::from_rgb(157, 170, 187);
/// Unsaved decisions and unread diagnostics.
pub const WARNING: Color32 = Color32::from_rgb(239, 195, 115);
/// Alternate row stripe on dark panels.
pub const STRIPE: Color32 = Color32::from_rgb(25, 30, 38);

/// Frame for the dark review panels (image table and frame info), matching the
/// dark preview canvas with a subtle border.
/// Line colors of the frame-quality graphs, in `model::QUALITY_FIELDS` order:
/// ADUMedian, HFR, Eccentricity, DetectedStars, PSFSignalWeight. Okabe-Ito
/// colors, which stay distinguishable with red-green color blindness; each
/// two-line graph pairs a blue or yellow line with an orange or purple one,
/// and the second line is dashed. The signal weight has a graph of its own.
pub const QUALITY_COLORS: [Color32; 5] = [
    Color32::from_rgb(204, 121, 167), // reddish purple
    Color32::from_rgb(240, 228, 66),  // yellow
    Color32::from_rgb(230, 159, 0),   // orange
    Color32::from_rgb(86, 180, 233),  // sky blue
    Color32::from_rgb(0, 158, 115),   // bluish green
];
/// Discarded frames in the frame-quality graphs: a cross, recognisable by its
/// shape, in Okabe-Ito vermillion.
pub const DISCARDED_POINT: Color32 = Color32::from_rgb(213, 94, 0);

/// Background of the statistics row that belongs to the selected frame.
pub const ACTIVE_ROW: Color32 = Color32::from_rgb(33, 68, 100);
/// Selected row of the image table: a dark neutral grey, so the green ✔ and
/// red ✖ status symbols stay readable on it.
pub const TABLE_SELECTION: Color32 = Color32::from_rgb(56, 60, 66);

/// Text of finished (fully decided) rows in dark lists, clearly dimmer than
/// the white rows that still need work.
pub const DONE_TEXT: Color32 = Color32::from_rgb(105, 115, 130);

/// Frame of dark modal dialogs, such as Remote Open's project tree.
pub fn dark_dialog() -> egui::Frame {
    egui::Frame::new()
        .fill(BACKGROUND)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(6)
        .inner_margin(egui::Margin::same(14))
}

/// A modal dialog with the dark frame and the darkened backdrop of Remote
/// Open's project tree, which every modal dialog uses.
pub fn modal(id: &'static str) -> egui::Modal {
    egui::Modal::new(egui::Id::new(id))
        .frame(dark_dialog())
        .backdrop_color(Color32::from_black_alpha(170))
}

/// The button colors of every dialog (Remote Open's project tree is the
/// reference): a dark fill that lightens slightly on hover and press, light
/// text, a visible grey-blue frame, and an accent frame on hover. The
/// theme's default colors are too bright on the dark dialog background.
pub fn dialog_widgets(ui: &mut egui::Ui) {
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.inactive.weak_bg_fill = BACKGROUND;
    widgets.hovered.weak_bg_fill = STRIPE;
    widgets.hovered.bg_fill = STRIPE;
    widgets.active.weak_bg_fill = STRIPE;
    widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(236, 241, 247));
    widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(112, 128, 148));
    widgets.hovered.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
}

pub fn dark_panel() -> egui::Frame {
    egui::Frame::new()
        .fill(BACKGROUND)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .inner_margin(egui::Margin::symmetric(10, 8))
}

pub fn apply(ctx: &egui::Context) {
    let mut style = egui::Style {
        visuals: egui::Visuals::dark(),
        ..Default::default()
    };
    let visuals = &mut style.visuals;
    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = CANVAS;
    visuals.faint_bg_color = Color32::from_rgb(32, 38, 47);
    visuals.override_text_color = Some(Color32::from_rgb(224, 231, 240));
    visuals.selection.bg_fill = Color32::from_rgb(37, 76, 107);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(193, 225, 250));
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.hyperlink_color = ACCENT;
    for (widgets, fill) in [
        (&mut visuals.widgets.noninteractive, SURFACE),
        (&mut visuals.widgets.inactive, Color32::from_rgb(37, 44, 54)),
        (&mut visuals.widgets.hovered, Color32::from_rgb(48, 62, 78)),
        (&mut visuals.widgets.active, Color32::from_rgb(39, 78, 109)),
        (&mut visuals.widgets.open, Color32::from_rgb(39, 78, 109)),
    ] {
        widgets.bg_fill = fill;
        widgets.weak_bg_fill = fill;
        widgets.bg_stroke = Stroke::new(1.0_f32, BORDER);
        widgets.corner_radius = egui::CornerRadius::same(5);
    }
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(11.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(20.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(11.0));
    ctx.set_style(style);
}
