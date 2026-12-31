//! The Settings dialog: a list of pages on the left, one page on the right.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;

use downpour_core::settings::CONNECTION_RANGE;
use downpour_core::stream::mux::locate_ffmpeg;
use downpour_core::stream::VideoQuality;
use eframe::egui::{self, pos2, vec2, Align, Layout, Rect, Sense, Ui};

use super::dialogs::{
    dialog_scroll_area, folder_picker, footer, hint, path_picker, theme_picker, title, typed_path,
    DialogCommand, SETTINGS_CARD,
};
use super::icons::Icon;
use super::widgets::{
    button, choice_list, dropdown, nav_item, segmented, setting_row, stepper, stepper_width,
    toggle_row, ButtonKind, Choice, NavEntry,
};
use super::{hotkeys, theme};
use crate::app_settings::{
    AppSettings, Appearance, CloseAction, ColorTheme, DownloadNotifications, MinimizeAction,
    NewDownloadMode, SignInStart, SleepWhileDownloading,
};
use crate::site::Site;

pub const WIDTH: f32 = 780.0;
const PAGE_LIST_WIDTH: f32 = 164.0;
const PAGE_LIST_GAP: f32 = 20.0;
/// The same for every page, so the dialog keeps its size between them.
const PAGE_HEIGHT: f32 = 490.0;
/// What the dialog needs around a page: its margins, title, and buttons.
const DIALOG_CHROME_HEIGHT: f32 = 200.0;
/// Room for the scroll bar. It lies in the dialog's margin, so the cards end
/// in line with the buttons below them.
const SCROLL_BAR_GUTTER: f32 = 14.0;
/// Space between two settings on one card.
const ROW_GAP: f32 = 14.0;
const WINDOW_CHOICE_WIDTH: f32 = 230.0;
const APPEARANCE_CHOICE_WIDTH: f32 = 360.0;
const QUALITY_WIDTH: f32 = 190.0;
const DEFAULT_SPEED_LIMIT_KIB: u32 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    General,
    Appearance,
    Folders,
    Downloads,
    Video,
    Browser,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 6] = [
        SettingsPage::General,
        SettingsPage::Appearance,
        SettingsPage::Folders,
        SettingsPage::Downloads,
        SettingsPage::Video,
        SettingsPage::Browser,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsPage::General => "General",
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Folders => "Folders",
            SettingsPage::Downloads => "Downloads",
            SettingsPage::Video => "Video",
            SettingsPage::Browser => "Browser",
        }
    }

    fn icon(self) -> Icon {
        match self {
            SettingsPage::General => Icon::Gear,
            SettingsPage::Appearance => Icon::Moon,
            SettingsPage::Folders => Icon::Folder,
            SettingsPage::Downloads => Icon::Download,
            SettingsPage::Video => Icon::Video,
            SettingsPage::Browser => Icon::Program,
        }
    }
}

pub struct SettingsForm {
    base: AppSettings,
    download_dir: String,
    temp_dir: String,
    organize_by_category: bool,
    connections: u8,
    limit_speed: bool,
    limit_kib: u32,
    new_downloads: NewDownloadMode,
    appearance: Appearance,
    color_theme: ColorTheme,
    on_close: CloseAction,
    on_minimize: MinimizeAction,
    start_with_windows: bool,
    notify: bool,
    keep_awake: bool,
    quiet_sites: BTreeSet<Site>,
    video_quality: VideoQuality,
    ffmpeg_path: String,
    /// The ffmpeg that `ffmpeg_path` leads to. Looked up only when the path
    /// changes, as it searches the disk.
    located_ffmpeg: Option<PathBuf>,
    pub integration_result: Option<Result<String, String>>,
    page: SettingsPage,
}

impl SettingsForm {
    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    pub fn color_theme(&self) -> ColorTheme {
        self.color_theme
    }

    pub fn new(settings: &AppSettings, page: SettingsPage) -> Self {
        let engine = &settings.engine;
        Self {
            base: settings.clone(),
            download_dir: engine.download_dir.display().to_string(),
            temp_dir: engine
                .temp_dir
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            organize_by_category: engine.organize_by_category,
            connections: engine.connections_per_download,
            limit_speed: engine.speed_limit_kib_per_second.is_some(),
            limit_kib: engine
                .speed_limit_kib_per_second
                .map_or(DEFAULT_SPEED_LIMIT_KIB, NonZeroU32::get),
            new_downloads: settings.new_downloads,
            appearance: settings.appearance,
            color_theme: settings.color_theme,
            on_close: settings.on_close,
            on_minimize: settings.on_minimize,
            start_with_windows: settings.sign_in_start == SignInStart::StartInTray,
            notify: settings.notifications == DownloadNotifications::Show,
            keep_awake: settings.sleep == SleepWhileDownloading::KeepAwake,
            quiet_sites: settings.quiet_sites.clone(),
            video_quality: engine.video_quality,
            ffmpeg_path: engine
                .ffmpeg_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            located_ffmpeg: locate_ffmpeg(engine.ffmpeg_path.as_deref()),
            integration_result: None,
            page,
        }
    }

    fn to_settings(&self) -> AppSettings {
        let mut settings = self.base.clone();
        if let Some(folder) = typed_path(&self.download_dir) {
            settings.engine.download_dir = folder;
        }
        settings.engine.temp_dir = typed_path(&self.temp_dir);
        settings.engine.organize_by_category = self.organize_by_category;
        settings.engine.connections_per_download = self.connections;
        settings.engine.speed_limit_kib_per_second = if self.limit_speed {
            NonZeroU32::new(self.limit_kib)
        } else {
            None
        };
        settings.engine.video_quality = self.video_quality;
        settings.engine.ffmpeg_path = typed_path(&self.ffmpeg_path);
        settings.new_downloads = self.new_downloads;
        settings.appearance = self.appearance;
        settings.color_theme = self.color_theme;
        settings.on_close = self.on_close;
        settings.on_minimize = self.on_minimize;
        settings.sign_in_start = if self.start_with_windows {
            SignInStart::StartInTray
        } else {
            SignInStart::Manual
        };
        settings.notifications = if self.notify {
            DownloadNotifications::Show
        } else {
            DownloadNotifications::Off
        };
        settings.sleep = if self.keep_awake {
            SleepWhileDownloading::KeepAwake
        } else {
            SleepWhileDownloading::Allow
        };
        settings.quiet_sites = self.quiet_sites.clone();
        settings
    }
}

pub fn show(ui: &mut Ui, form: &mut SettingsForm) -> Option<DialogCommand> {
    title(
        ui,
        "Settings",
        "Changes apply to new connections right away.",
    );
    // A hidden or tiny window can leave less room than the dialog needs.
    let room = ui.ctx().screen_rect().height() - DIALOG_CHROME_HEIGHT;
    let height = room.clamp(0.0, PAGE_HEIGHT);
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let page_list = Rect::from_min_size(area.min, vec2(PAGE_LIST_WIDTH, height));
    let page = Rect::from_min_max(
        pos2(page_list.right() + PAGE_LIST_GAP, area.top()),
        pos2(area.right() + SCROLL_BAR_GUTTER, area.bottom()),
    );
    // Children, not scopes: a scope would move the buttons up to the end of
    // the page list, and widen the dialog by the gutter.
    choose_page(&mut ui.new_child(column(page_list)), &mut form.page);
    let from_page = scrolled_page(&mut ui.new_child(column(page)), form);
    buttons(ui, form).or(from_page)
}

fn column(rect: Rect) -> egui::UiBuilder {
    egui::UiBuilder::new()
        .max_rect(rect)
        .layout(Layout::top_down(Align::Min))
}

fn choose_page(ui: &mut Ui, current: &mut SettingsPage) {
    let ink = theme::plain_nav_ink();
    ui.spacing_mut().item_spacing.y = 4.0;
    for page in SettingsPage::ALL {
        let entry = NavEntry {
            icon: page.icon(),
            icon_color: ink.ink_soft,
            label: page.label(),
            count: None,
            selected: page == *current,
        };
        if nav_item(ui, &ink, entry).clicked() {
            *current = page;
        }
    }
}

/// The chosen page, which scrolls when it is taller than the dialog.
fn scrolled_page(ui: &mut Ui, form: &mut SettingsForm) -> Option<DialogCommand> {
    let card_width = (ui.available_width() - SCROLL_BAR_GUTTER).max(0.0);
    dialog_scroll_area(ui)
        // Each page keeps its own scroll position.
        .id_salt(form.page)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(card_width);
            // Raised cards are lit past their left and top edges. The page
            // never scrolls sideways, so the clip can reach into the gap on
            // the left; at the top, space makes room.
            let reach = theme::control_shadow_reach();
            if reach > 0.0 {
                let mut clip = ui.clip_rect();
                clip.min.x -= reach;
                ui.set_clip_rect(clip);
                ui.add_space(reach);
            }
            page_contents(ui, form)
        })
        .inner
}

fn page_contents(ui: &mut Ui, form: &mut SettingsForm) -> Option<DialogCommand> {
    match form.page {
        SettingsPage::General => general_page(ui, form),
        SettingsPage::Appearance => appearance_page(ui, form),
        SettingsPage::Folders => folders_page(ui, form),
        SettingsPage::Downloads => downloads_page(ui, form),
        SettingsPage::Video => video_page(ui, form),
        SettingsPage::Browser => return browser_page(ui, form),
    }
    None
}

fn general_page(ui: &mut Ui, form: &mut SettingsForm) {
    settings_card(ui, "Window", |ui| {
        setting_row(
            ui,
            "Close button",
            "Downloads keep running in the tray.",
            WINDOW_CHOICE_WIDTH,
            |ui| {
                segmented(
                    ui,
                    &mut form.on_close,
                    &[
                        (CloseAction::HideToTray, "Hide to tray"),
                        (CloseAction::Quit, "Quit"),
                    ],
                );
            },
        );
        ui.add_space(ROW_GAP);
        setting_row(
            ui,
            "Minimize button",
            "Where the window goes when you minimize it.",
            WINDOW_CHOICE_WIDTH,
            |ui| {
                segmented(
                    ui,
                    &mut form.on_minimize,
                    &[
                        (MinimizeAction::Taskbar, "Taskbar"),
                        (MinimizeAction::HideToTray, "Hide to tray"),
                    ],
                );
            },
        );
    });
    settings_card(ui, "System", |ui| {
        toggle_row(
            ui,
            &mut form.start_with_windows,
            "Start with Windows",
            "Starts quietly in the tray when you sign in.",
        );
        ui.add_space(ROW_GAP);
        toggle_row(
            ui,
            &mut form.keep_awake,
            "Keep the PC awake while downloading",
            "The screen may still turn off.",
        );
        ui.add_space(ROW_GAP);
        toggle_row(
            ui,
            &mut form.notify,
            "Notify when downloads finish or fail",
            "Only while Downpour is in the tray or in the background.",
        );
    });
    settings_card(ui, "About", |ui| {
        hint(ui, concat!("Downpour ", env!("CARGO_PKG_VERSION")))
    });
}

fn appearance_page(ui: &mut Ui, form: &mut SettingsForm) {
    settings_card(ui, "Light or dark", |ui| {
        setting_row(ui, "Mode", "", APPEARANCE_CHOICE_WIDTH, |ui| {
            segmented(
                ui,
                &mut form.appearance,
                &[
                    (Appearance::MatchSystem, "Match Windows"),
                    (Appearance::Light, "Light"),
                    (Appearance::Dark, "Dark"),
                ],
            );
        });
    });
    settings_card(ui, "Colors", |ui| theme_picker(ui, &mut form.color_theme));
}

fn folders_page(ui: &mut Ui, form: &mut SettingsForm) {
    settings_card(ui, "Finished downloads", |ui| {
        folder_picker(ui, "Download folder", &mut form.download_dir, "");
        ui.add_space(ROW_GAP);
        toggle_row(
            ui,
            &mut form.organize_by_category,
            "Save into each category's folder",
            "Edit categories and their folders from the sidebar.",
        );
    });
    settings_card(ui, "Unfinished downloads", |ui| {
        folder_picker(
            ui,
            "Temporary folder",
            &mut form.temp_dir,
            "App data folder",
        );
        ui.add_space(4.0);
        hint(
            ui,
            "Files move to the download folder when they are complete.",
        );
    });
}

fn downloads_page(ui: &mut Ui, form: &mut SettingsForm) {
    settings_card(ui, "New downloads from the browser", |ui| {
        choice_list(
            ui,
            &mut form.new_downloads,
            &[
                Choice {
                    value: NewDownloadMode::AskFirst,
                    title: "Ask first",
                    detail: "Show the file name, folder, and queue before it starts.",
                },
                Choice {
                    value: NewDownloadMode::StartRightAway,
                    title: "Start right away (auto-start)",
                    detail: "Each queue still runs only as many at once as its limit allows.",
                },
            ],
        );
    });
    settings_card(ui, "Speed", |ui| {
        let mut connections = u32::from(form.connections);
        setting_row(
            ui,
            "Connections per download",
            "Parts of a file downloaded at the same time.",
            stepper_width(ui, ""),
            |ui| {
                let (least, most) = (*CONNECTION_RANGE.start(), *CONNECTION_RANGE.end());
                stepper(
                    ui,
                    &mut connections,
                    u32::from(least)..=u32::from(most),
                    1,
                    "",
                );
            },
        );
        form.connections = u8::try_from(connections).unwrap_or(*CONNECTION_RANGE.end());
        ui.add_space(ROW_GAP);
        toggle_row(
            ui,
            &mut form.limit_speed,
            "Limit total download speed",
            "Shared by all running downloads.",
        );
        if form.limit_speed {
            ui.add_space(ROW_GAP);
            setting_row(ui, "Speed limit", "", stepper_width(ui, "KB/s"), |ui| {
                stepper(ui, &mut form.limit_kib, 1..=1_000_000, 128, "KB/s");
            });
        }
    });
    if !form.quiet_sites.is_empty() {
        settings_card(ui, "Sites without a \"download again\" warning", |ui| {
            quiet_site_list(ui, &mut form.quiet_sites);
        });
    }
}

fn video_page(ui: &mut Ui, form: &mut SettingsForm) {
    settings_card(ui, "Video streams", |ui| {
        setting_row(
            ui,
            "Preferred quality",
            "Used when a video comes in several.",
            QUALITY_WIDTH,
            |ui| {
                let selected = form.video_quality.label();
                dropdown(ui, "settings-quality", QUALITY_WIDTH, &selected, |ui| {
                    for quality in VideoQuality::CHOICES {
                        ui.selectable_value(&mut form.video_quality, quality, quality.label());
                    }
                });
            },
        );
    });
    settings_card(ui, "Merging video and audio", |ui| {
        ffmpeg_picker(ui, form);
    });
}

fn ffmpeg_picker(ui: &mut Ui, form: &mut SettingsForm) {
    let changed = path_picker(
        ui,
        "ffmpeg",
        &mut form.ffmpeg_path,
        "Found automatically",
        || {
            rfd::FileDialog::new()
                .add_filter("ffmpeg", &["exe"])
                .pick_file()
        },
    );
    if changed {
        form.located_ffmpeg = locate_ffmpeg(typed_path(&form.ffmpeg_path).as_deref());
    }
    ui.add_space(4.0);
    match &form.located_ffmpeg {
        Some(found) => hint(ui, &format!("Using {}", found.display())),
        None => colored_text(
            ui,
            "ffmpeg not found. Streams with separate video and audio need it to be merged.",
            theme::warning(),
        ),
    }
}

fn browser_page(ui: &mut Ui, form: &SettingsForm) -> Option<DialogCommand> {
    let mut command = None;
    settings_card(ui, "Add-on", |ui| {
        hint(
            ui,
            "Sends downloads and videos from the browser to Downpour.",
        );
        ui.add_space(8.0);
        if button(
            ui,
            ButtonKind::Secondary,
            Some(Icon::Plus),
            "Add to Firefox",
        )
        .clicked()
        {
            command = Some(DialogCommand::AddToFirefox);
        }
    });
    settings_card(ui, "Connection to the browser", |ui| {
        hint(
            ui,
            "Use this if the add-on cannot reach Downpour. It adds a registry key for your user only, and a file next to downpour-host.",
        );
        ui.add_space(8.0);
        let label = "Register browser integration";
        if button(ui, ButtonKind::Secondary, Some(Icon::Program), label).clicked() {
            command = Some(DialogCommand::RegisterBrowserIntegration);
        }
    });
    match &form.integration_result {
        Some(Ok(output)) => colored_text(ui, output, theme::success()),
        Some(Err(error)) => colored_text(ui, error, theme::danger()),
        None => {}
    }
    command
}

fn buttons(ui: &mut Ui, form: &SettingsForm) -> Option<DialogCommand> {
    let mut command = None;
    footer(ui, |ui| {
        if button(ui, ButtonKind::Primary, Some(Icon::Check), "Save").clicked() {
            command = Some(DialogCommand::SaveSettings(form.to_settings()));
        }
        let cancel = hotkeys::CANCEL.label("Cancel");
        if button(ui, ButtonKind::Secondary, None, &cancel).clicked() {
            command = Some(DialogCommand::Close);
        }
    });
    command
}

fn colored_text(ui: &mut Ui, text: &str, color: egui::Color32) {
    let text = egui::RichText::new(text)
        .font(theme::regular(12.5))
        .color(color);
    ui.add(egui::Label::new(text).wrap());
}

/// Each site with a button that brings its warning back.
fn quiet_site_list(ui: &mut Ui, sites: &mut BTreeSet<Site>) {
    let mut warn_again = None;
    for site in sites.iter() {
        ui.horizontal(|ui| {
            if button(ui, ButtonKind::Secondary, None, "Warn again").clicked() {
                warn_again = Some(site.clone());
            }
            hint(ui, site.name());
        });
    }
    if let Some(site) = warn_again {
        sites.remove(&site);
    }
}

/// A titled group of related settings on a softly tinted card.
fn settings_card(ui: &mut Ui, title: &str, add_contents: impl FnOnce(&mut Ui)) {
    SETTINGS_CARD.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new(title)
                .font(theme::semibold(14.5))
                .color(theme::ink()),
        );
        ui.add_space(10.0);
        add_contents(ui);
    });
    ui.add_space(10.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_an_untouched_form_changes_nothing() {
        let settings = AppSettings::default();
        assert_eq!(
            SettingsForm::new(&settings, SettingsPage::General).to_settings(),
            settings
        );
    }
}
