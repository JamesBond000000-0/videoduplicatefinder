//! Desktop GUI (egui/eframe): scan a folder, review near-duplicate groups and
//! move unwanted copies into `<folder>/.duplicates/`.
//!
//! Build/run with: `cargo run --features gui --bin videoduplicate-gui -- <folder>`

mod app;
mod compare_view;
mod i18n;
mod metadata_view;
mod results_view;
mod settings_ui;
mod state;
mod widgets;

use std::path::PathBuf;

use eframe::{egui, egui_wgpu};

use app::GuiApp;

/// The app draws into the root UI, which has no panel background of its
/// own: the window background comes from `App::clear_color`. Returning the
/// panel fill keeps the background in sync with the active theme, so text
/// stays readable in both themes (the default clear color is dark, which
/// made light-theme text nearly invisible).
fn clear_color_for(visuals: &egui::Visuals) -> [f32; 4] {
    visuals.panel_fill.to_normalized_gamma_f32()
}

fn apply_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.text_styles = [
            (
                egui::TextStyle::Heading,
                egui::FontId::new(20.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Body,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Button,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Small,
                egui::FontId::new(12.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Monospace,
                egui::FontId::new(13.0, egui::FontFamily::Monospace),
            ),
        ]
        .into();
    });
    // Theme-specific fills: light mode gets a soft panel and white inputs.
    ctx.style_mut_of(egui::Theme::Light, |style| {
        style.visuals.panel_fill = egui::Color32::from_gray(245);
        style.visuals.window_fill = egui::Color32::WHITE;
        style.visuals.extreme_bg_color = egui::Color32::WHITE;
    });
}

fn main() -> eframe::Result {
    let root = std::env::args().nth(1).map(PathBuf::from);

    // The default adapter selection crashes on some Windows GPUs (Vulkan path);
    // DX12 is the reliable backend there.
    let mut wgpu_options = egui_wgpu::WgpuConfiguration::default();
    #[cfg(target_os = "windows")]
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 620.0])
            .with_min_inner_size([640.0, 400.0]),
        renderer: eframe::Renderer::Glow,
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native(
        "VideoDuplicate",
        options,
        Box::new(move |cc| {
            apply_style(&cc.egui_ctx);
            i18n::install_cjk_font(&cc.egui_ctx);
            Ok(Box::new(GuiApp::new(root, &cc.egui_ctx)) as Box<dyn eframe::App>)
        }),
    )
}
