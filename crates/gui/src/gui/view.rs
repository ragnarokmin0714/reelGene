//! Drawing the main window. It reads the state and collects actions; `Gui::act`
//! carries them out afterwards. Colours, sizes and type come from `theme`, the
//! small pieces from `widgets`.

use super::model::{EpRow, JobRow};
use super::text::Text;
use super::theme::{self, Palette};
use super::widgets::{self, Icon, Kind};
use super::{Action, Dialog, Gui, dialogs};
use eframe::egui::{
    self, Align, CornerRadius, Frame, Label, Layout, Margin, RichText, Sense, Shape, TextEdit,
    Vec2, epaint::RectShape, vec2,
};
use reelgene_app::format;
use reelgene_core::detect::{self, LinkKind};
use reelgene_core::engine::{Command, Status, Target};
use reelgene_core::net;
use reelgene_core::resolver::pasted;

/// How long the fade-in of a new job and the pop of a finished episode take.
const ENTER: f64 = 0.35;
/// Fixed columns of an episode row; the title takes what is left.
/// The status column's width when there is room; it shrinks before the title
/// does in a narrow window.
const STATUS_W: f32 = 270.0;
/// Three icon buttons: a finished row's rename, folder and remove.
const ACTIONS_W: f32 = 102.0;
const ROW_H: f32 = 32.0;
/// Rows drawn past each end of what is in sight.
const OVERSCAN: f32 = 2.0;
/// A card's title keeps this much before the badge beside it goes.
const TITLE_MIN: f32 = 100.0;

pub(super) fn draw(g: &mut Gui, ui: &mut egui::Ui) {
    let mut actions = Vec::new();
    let p = theme::palette(ui);
    header(g, ui, &p, &mut actions);
    status_bar(g, ui, &p, &mut actions);
    let frame = Frame::new().fill(p.bg).inner_margin(Margin {
        left: 16,
        right: 16,
        top: 2,
        bottom: 12,
    });
    egui::CentralPanel::default()
        .frame(frame)
        .show(ui, |ui| body(g, ui, &p, &mut actions));
    dialogs::show(g, &ui.ctx().clone(), &mut actions);
    toasts(g, &ui.ctx().clone(), &p);
    for action in actions {
        g.act(action);
    }
}

/// The link field's right-click menu: what Ctrl+V, Ctrl+A and clearing do,
/// for those who reach for the mouse.
fn input_menu(t: &Text, field: &egui::Response, text: &str, actions: &mut Vec<Action>) {
    field.context_menu(|ui| {
        if ui.button(t.paste).clicked() {
            actions.push(Action::Paste { read: false });
            ui.close();
        }
        if ui.button(t.paste_playlist).clicked() {
            actions.push(Action::OpenPasted(None));
            ui.close();
        }
        ui.add_enabled_ui(!text.is_empty(), |ui| {
            if ui.button(t.select_all).clicked() {
                let ctx = ui.ctx().clone();
                if let Some(mut state) = TextEdit::load_state(&ctx, field.id) {
                    let all = egui::text_selection::CCursorRange::select_all_str(text);
                    state.cursor.set_char_range(Some(all));
                    state.store(&ctx, field.id);
                }
                field.request_focus();
                ui.close();
            }
            if ui.button(t.clear_input).clicked() {
                actions.push(Action::ClearInput);
                ui.close();
            }
        });
    });
}

fn header(g: &mut Gui, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let t = g.t;
    let frame = Frame::new().fill(p.bg).inner_margin(Margin {
        left: 16,
        right: 16,
        top: 14,
        bottom: 10,
    });
    egui::Panel::top("top")
        .frame(frame)
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 214.0).max(160.0);
                // Ctrl+V of a playlist's text: its own window, before the
                // one-line field flattens it into a row of piece links.
                let field = egui::Id::unique("link-field");
                if ui.memory(|m| m.has_focus(field)) {
                    let pasted = ui.input_mut(|i| {
                        let at = i.events.iter().position(|e| {
                            matches!(e, egui::Event::Paste(s) if pasted::looks_like_playlist(s))
                        })?;
                        match i.events.remove(at) {
                            egui::Event::Paste(text) => Some(text),
                            _ => None,
                        }
                    });
                    if let Some(text) = pasted {
                        actions.push(Action::OpenPasted(Some(text)));
                    }
                }
                let edit = TextEdit::singleline(&mut g.input)
                    .id(field)
                    .hint_text(t.input_hint)
                    .desired_width(width)
                    .margin(Margin::symmetric(12, 7));
                let response = ui.add(edit).on_hover_text(t.input_hint);
                input_menu(t, &response, &g.input, actions);
                if widgets::button(ui, Kind::Secondary, Some(Icon::Paste), t.paste_button)
                    .on_hover_text(t.paste_link)
                    .clicked()
                {
                    actions.push(Action::Paste { read: true });
                }
                let entered =
                    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = widgets::button(ui, Kind::Primary, Some(Icon::Plus), t.add).clicked();
                if (clicked || entered) && !g.input.trim().is_empty() {
                    let links = detect::find_links(&g.input);
                    if links.is_empty() {
                        g.toast(t.no_link(&g.input), true);
                    } else {
                        // Typed or pasted by hand: local-network links are the user's call.
                        actions.extend(links.into_iter().map(|l| Action::Read(l.url)));
                        g.input.clear();
                    }
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let (kind, icon, label, cmd) = if g.model.running {
                    (Kind::Secondary, Icon::Pause, t.stop, Command::Stop)
                } else {
                    (Kind::Primary, Icon::Play, t.start, Command::Start)
                };
                if widgets::button(ui, kind, Some(icon), label).clicked() {
                    actions.push(Action::Engine(cmd));
                }
                let finished = g.model.finished();
                ui.add_enabled_ui(!finished.is_empty(), |ui| {
                    if widgets::button(ui, Kind::Secondary, Some(Icon::Check), t.clear_done)
                        .clicked()
                    {
                        actions.extend(finished.iter().map(|id| {
                            Action::Engine(Command::Remove {
                                target: Target::Episode(*id),
                                delete_output: false,
                            })
                        }));
                    }
                });
                if g.reading() > 0 {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(RichText::new(t.reading).color(p.weak));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Settings are named and the themes stand side by side
                    // while there is room: two icons were taken for each
                    // other (Roger, 2026-12-24).
                    let gap = ui.spacing().item_spacing.x;
                    let watch = widgets::button_width(ui, t.watch_clipboard) + gap;
                    let room = ui.available_width() - watch - widgets::THEME_SWITCH - gap;
                    let settings = if room >= widgets::button_width(ui, t.settings) {
                        widgets::button(ui, Kind::Secondary, Some(Icon::Gear), t.settings)
                    } else {
                        widgets::icon_button(ui, Icon::Gear, t.settings, None)
                    };
                    if settings.clicked() {
                        let form = g.settings_form();
                        actions.push(Action::Open(Dialog::Settings(Box::new(form))));
                    }
                    // The other theme at once; Settings can go back to the system's.
                    let dark = ui.ctx().theme() == egui::Theme::Dark;
                    let (tip, next) = if dark {
                        (t.to_light, "light")
                    } else {
                        (t.to_dark, "dark")
                    };
                    let themes = if room >= widgets::ICON_BUTTON {
                        widgets::theme_switch(ui, dark, tip)
                    } else {
                        let icon = if dark { Icon::Sun } else { Icon::Moon };
                        widgets::icon_button(ui, icon, tip, None)
                    };
                    if themes.clicked() {
                        let mut s = g.settings.clone();
                        s.theme = next.to_owned();
                        actions.push(Action::SaveSettings(Box::new(s), false));
                    }
                    let mut watch = g.settings.clipboard;
                    if ui.checkbox(&mut watch, t.watch_clipboard).changed() {
                        let mut s = g.settings.clone();
                        s.clipboard = watch;
                        actions.push(Action::SaveSettings(Box::new(s), false));
                    }
                });
            });
        });
}

fn body(g: &Gui, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            if !g.grabbed.is_empty() || !g.pages.is_empty() || g.copied_playlist {
                grabbed(g, ui, p, actions);
                ui.add_space(12.0);
            }
            if g.model.jobs.is_empty() {
                empty(g, ui, p, actions);
                return;
            }
            let now = ui.input(|i| i.time);
            // Only what is in sight is drawn: a long queue took a frame's
            // time several times over. A card out of sight is as high as it
            // was when last seen; one never seen is drawn to find out.
            let clip = ui.clip_rect().expand(OVERSCAN * ROW_H);
            for job in &g.model.jobs {
                let id = egui::Id::unique(("card-height", job.id.0));
                let rows = job.episodes.len();
                let known: Option<(usize, f32)> = ui.data(|d| d.get_temp(id));
                let top = ui.cursor().top();
                match known {
                    Some((n, height))
                        if n == rows && (top + height < clip.top() || top > clip.bottom()) =>
                    {
                        ui.allocate_space(vec2(ui.available_width(), height));
                    }
                    _ => {
                        let card = job_card(g.t, g.animate, job, now, ui, p, actions);
                        ui.data_mut(|d| d.insert_temp(id, (rows, card.height())));
                    }
                }
                ui.add_space(10.0);
            }
        });
}

fn empty(g: &Gui, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let t = g.t;
    let space = ui.available_height();
    ui.vertical_centered(|ui| {
        ui.add_space((space * 0.24).max(16.0));
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(80.0), Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 40.0, p.accent.gamma_multiply(0.15));
        widgets::paint(ui.painter(), rect.shrink(24.0), Icon::Download, p.accent);
        ui.add_space(14.0);
        ui.label(
            RichText::new(t.empty_title)
                .font(theme::strong(18.0))
                .color(p.text),
        );
        ui.add_space(2.0);
        ui.label(RichText::new(t.empty).color(p.weak));
        ui.add_space(12.0);
        if widgets::button(ui, Kind::Secondary, Some(Icon::Info), t.tutorial).clicked() {
            actions.push(Action::Tutorial);
        }
        if g.settings.clipboard {
            ui.add_space(12.0);
            widgets::badge(ui, t.watching, p.accent);
        }
    });
}

fn grabbed(g: &Gui, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let t = g.t;
    widgets::card(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            widgets::icon(ui, Icon::Link, 16.0, p.accent);
            let count = g.grabbed.len() + g.pages.len() + usize::from(g.copied_playlist);
            ui.label(RichText::new((t.grabbed)(count)).font(theme::strong(14.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, Kind::Primary, Some(Icon::Plus), t.add_all).clicked() {
                    actions.push(Action::GrabAll);
                }
                if widgets::button(ui, Kind::Secondary, None, t.dismiss_all).clicked() {
                    actions.push(Action::DismissAll);
                }
            });
        });
        ui.add_space(4.0);
        if g.copied_playlist {
            ui.horizontal(|ui| {
                ui.set_min_height(ROW_H);
                widgets::badge(ui, "m3u8", p.weak);
                ui.label(RichText::new(t.playlist_copied).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, Icon::Close, t.dismiss, None).clicked() {
                        actions.push(Action::DismissCopied);
                    }
                    if widgets::button(ui, Kind::Secondary, None, t.playlist_open).clicked() {
                        actions.push(Action::OpenCopied);
                    }
                });
            });
        }
        let extension_missing = matches!(
            &g.desktop.browser_state().status,
            Some(Ok(status)) if !status.any_registered()
        );
        for (i, page) in g.pages.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.set_min_height(ROW_H);
                widgets::badge(ui, t.kind_page, p.weak);
                let url_w = (ui.available_width() - 420.0).max(100.0);
                ui.allocate_ui_with_layout(
                    vec2(url_w, ROW_H),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let url = RichText::new(net::redact(&page.url))
                            .monospace()
                            .color(p.text);
                        ui.add(Label::new(url).truncate());
                    },
                );
                let (note, color) = match (extension_missing, page.opened) {
                    (true, _) => (t.needs_extension, p.warning),
                    (false, true) => (t.page_waiting, p.accent),
                    (false, false) => (t.page_no_video, p.weak),
                };
                let note = ui
                    .add(
                        Label::new(RichText::new(note).color(color).size(12.0))
                            .truncate()
                            .sense(egui::Sense::click()),
                    )
                    .on_hover_text(t.failure_full(&page.error));
                if extension_missing && note.clicked() {
                    actions.push(Action::OpenSettings(dialogs::Tab::Browser));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::icon_button(ui, Icon::Close, t.dismiss, None).clicked() {
                        actions.push(Action::DismissPage(i));
                    }
                    let label = if page.opened {
                        t.open_again
                    } else {
                        t.open_in_browser
                    };
                    if widgets::button(ui, Kind::Secondary, Some(Icon::Link), label)
                        .on_hover_text(t.open_in_browser_help)
                        .clicked()
                    {
                        actions.push(Action::OpenInBrowser(i));
                    }
                });
            });
        }
        for (i, item) in g.grabbed.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.set_min_height(ROW_H);
                match (&item.from_browser, item.link.kind) {
                    (Some(_), _) => widgets::badge(ui, t.from_browser, p.accent),
                    // Added, it would be those few seconds: say so first.
                    _ if detect::looks_like_piece(&item.link.url) => {
                        widgets::badge(ui, t.piece, p.warning).on_hover_text(t.piece_help)
                    }
                    (None, LinkKind::Playlist) => widgets::badge(ui, "m3u8", p.weak),
                    (None, LinkKind::MediaFile) => widgets::badge(ui, t.kind_video, p.weak),
                    (None, LinkKind::Picture) => widgets::badge(ui, t.kind_picture, p.weak),
                    (None, LinkKind::Page) => widgets::badge(ui, t.kind_page, p.weak),
                };
                let url_w = (ui.available_width() - 260.0).max(120.0);
                ui.allocate_ui_with_layout(
                    vec2(url_w, ROW_H),
                    Layout::left_to_right(Align::Center),
                    |ui| match &item.from_browser {
                        // The page's name for it and how long it plays; the
                        // link (redacted) on hover.
                        Some(b) => {
                            let mut line = b
                                .title
                                .clone()
                                .unwrap_or_else(|| net::redact(&item.link.url));
                            if b.live {
                                line.push_str(" · ");
                                line.push_str(t.live);
                            } else if let Some(secs) = b.secs {
                                line.push_str(" · ");
                                line.push_str(&super::paste::clock(secs));
                            }
                            let color = if b.aside { p.weak } else { p.text };
                            ui.add(Label::new(RichText::new(line).color(color)).truncate())
                                .on_hover_text(net::redact(&item.link.url));
                        }
                        None => {
                            // Redacted: a signed URL's query is a credential.
                            let url = RichText::new(net::redact(&item.link.url))
                                .monospace()
                                .color(p.text);
                            ui.add(Label::new(url).truncate());
                        }
                    },
                );
                if item.from_browser.as_ref().is_some_and(|b| b.aside) {
                    widgets::badge(ui, t.maybe_advert, p.warning);
                }
                if item.link.private {
                    widgets::badge(ui, t.private_link, p.warning);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if item.busy {
                        ui.add(egui::Spinner::new().size(14.0));
                        return;
                    }
                    if widgets::icon_button(ui, Icon::Close, t.dismiss, None).clicked() {
                        actions.push(Action::Dismiss(i));
                    }
                    if widgets::icon_button(ui, Icon::Plus, t.add, Some(p.accent)).clicked() {
                        actions.push(Action::Grab(i));
                    }
                });
            });
        }
    });
}

fn job_card(
    t: &Text,
    animate: bool,
    job: &JobRow,
    now: f64,
    ui: &mut egui::Ui,
    p: &Palette,
    actions: &mut Vec<Action>,
) -> egui::Rect {
    let fade = if animate {
        ((now - job.born) / ENTER).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    if fade < 1.0 {
        ui.ctx().request_repaint();
    }
    ui.scope(|ui| {
        ui.set_opacity(fade);
        widgets::card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let id = ui.make_persistent_id(("job", job.id.0));
            let c = job.counts();
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
                .show_header(ui, |ui| {
                    let series = (job.episodes.len() > 1).then_some(job.items);
                    let told = super::note_text(t, job.note, series);
                    let done = (t.job_done)(c.done, c.total);
                    let failed = (c.failed > 0).then(|| (t.job_failed)(c.failed));
                    // The title gets what the rest leaves. A page's title is
                    // often longer than the window: with no limit it pushed
                    // the buttons, of every card, out past the edge.
                    let gap = ui.spacing().item_spacing.x;
                    let badge = |text: &str| widgets::badge_width(ui, text) + gap;
                    let buttons = 2
                        + usize::from(c.paused + c.failed > 0)
                        + usize::from(c.downloading + c.queued > 0);
                    let mut room = ui.available_width()
                        - buttons as f32 * (widgets::ICON_BUTTON + gap)
                        - failed.as_deref().map_or(0.0, badge);
                    // In the narrowest window the count of finished ones
                    // yields: the rows below say it.
                    let done_w = badge(&done);
                    let counted = room - done_w >= TITLE_MIN;
                    if counted {
                        room -= done_w;
                    }
                    let title = ui
                        .scope(|ui| {
                            ui.set_max_width(room.max(40.0));
                            let title = RichText::new(&job.title)
                                .font(theme::strong(15.0))
                                .color(p.text);
                            ui.add(Label::new(title).truncate())
                        })
                        .inner;
                    room -= title.rect.width();
                    if counted {
                        widgets::badge(ui, &done, p.weak);
                    }
                    // Only with room to spare; the title's tooltip still
                    // says it.
                    if let Some(told) = &told {
                        if room >= widgets::badge_width(ui, told) + gap {
                            widgets::badge(ui, told, p.weak);
                        }
                        title.on_hover_text(told);
                    }
                    if let Some(failed) = &failed {
                        widgets::badge(ui, failed, p.danger);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Trash, t.remove, Some(p.danger)).clicked()
                        {
                            actions.push(Action::Open(Dialog::Remove {
                                target: Target::Job(job.id),
                                label: job.title.clone(),
                                delete_files: false,
                            }));
                        }
                        if widgets::icon_button(ui, Icon::Folder, t.open_folder, None).clicked() {
                            actions.push(Action::Reveal(job.out_dir.clone()));
                        }
                        if c.paused + c.failed > 0
                            && widgets::icon_button(ui, Icon::Play, t.resume, None).clicked()
                        {
                            actions.push(Action::Engine(Command::Resume(Target::Job(job.id))));
                        }
                        if c.downloading + c.queued > 0
                            && widgets::icon_button(ui, Icon::Pause, t.pause, None).clicked()
                        {
                            actions.push(Action::Engine(Command::Pause(Target::Job(job.id))));
                        }
                    });
                })
                .body(|ui| {
                    if c.total > 1 {
                        let partial: f32 = job.episodes.iter().filter_map(EpRow::fraction).sum();
                        let fraction = (c.done as f32 + partial) / c.total as f32;
                        widgets::progress(
                            ui,
                            fraction,
                            ui.available_width(),
                            p.accent.gamma_multiply(0.7),
                        );
                    }
                    let rows = in_sight(ui, job.episodes.len());
                    let stride = ROW_H + ui.spacing().item_spacing.y;
                    let below = job.episodes.len() - rows.end;
                    ui.add_space(rows.start as f32 * stride);
                    for ep in &job.episodes[rows] {
                        episode_row(t, animate, ep, now, ui, p, actions);
                    }
                    if below > 0 {
                        let space = below as f32 * stride - ui.spacing().item_spacing.y;
                        ui.allocate_space(vec2(0.0, space));
                    }
                });
        });
    })
    .response
    .rect
}

/// Which of `n` rows, the first of them next in `ui`, are in sight: a few
/// more at each end, so that Tab finds the next one to move to, and never
/// none, as space alone does not make the card higher.
fn in_sight(ui: &egui::Ui, n: usize) -> std::ops::Range<usize> {
    let stride = ROW_H + ui.spacing().item_spacing.y;
    let (top, clip) = (ui.cursor().top(), ui.clip_rect());
    let rows_to = |y: f32| ((y - top) / stride).max(0.0);
    let end = ((rows_to(clip.bottom()) + OVERSCAN).ceil() as usize).min(n);
    let start = (rows_to(clip.top()) - OVERSCAN).max(0.0) as usize;
    start.min(end.saturating_sub(1))..end
}

fn episode_row(
    t: &Text,
    animate: bool,
    ep: &EpRow,
    now: f64,
    ui: &mut egui::Ui,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    // Painted behind the row once its size is known: a hover highlight.
    let background = ui.painter().add(Shape::Noop);
    let row = ui.horizontal(|ui| {
        ui.set_min_height(ROW_H);
        let cell = |ui: &mut egui::Ui, width: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
            ui.allocate_ui_with_layout(
                vec2(width, ROW_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(width);
                    add(ui);
                },
            );
        };
        cell(ui, 26.0, &mut |ui| {
            ui.label(
                RichText::new(format!("{:02}", ep.index))
                    .monospace()
                    .color(p.weak),
            );
        });
        let room = ui.available_width() - ACTIONS_W;
        let status_w = (room - 110.0).clamp(150.0, STATUS_W);
        let title_w = (room - status_w).max(80.0);
        cell(ui, title_w, &mut |ui| {
            ui.add(Label::new(RichText::new(&ep.title).color(p.text)).truncate());
        });
        cell(ui, status_w, &mut |ui| {
            status_cell(t, animate, ep, now, ui, p)
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::icon_button(ui, Icon::Trash, t.remove, Some(p.danger)).clicked() {
                actions.push(Action::Open(Dialog::Remove {
                    target: Target::Episode(ep.id),
                    label: ep.title.clone(),
                    delete_files: false,
                }));
            }
            let target = Target::Episode(ep.id);
            match &ep.status {
                Status::Done { output } => {
                    if widgets::icon_button(ui, Icon::Folder, t.open_folder, None).clicked() {
                        actions.push(Action::Reveal(output.clone()));
                    }
                    if widgets::icon_button(ui, Icon::Rename, t.rename_title, None).clicked() {
                        actions.push(Action::OpenRename(ep.id, output.clone()));
                    }
                }
                Status::Paused => {
                    if widgets::icon_button(ui, Icon::Play, t.resume, None).clicked() {
                        actions.push(Action::Engine(Command::Resume(target)));
                    }
                }
                Status::Failed { .. } => {
                    if widgets::icon_button(ui, Icon::Retry, t.retry, None).clicked() {
                        actions.push(Action::Engine(Command::Resume(target)));
                    }
                }
                _ => {
                    if widgets::icon_button(ui, Icon::Pause, t.pause, None).clicked() {
                        actions.push(Action::Engine(Command::Pause(target)));
                    }
                }
            }
        });
    });
    let rect = row.response.rect.expand2(vec2(6.0, 1.0));
    if ui.rect_contains_pointer(rect) {
        let shape = RectShape::filled(rect, CornerRadius::same(7), p.raised);
        ui.painter().set(background, shape);
    }
}

fn status_cell(t: &Text, animate: bool, ep: &EpRow, now: f64, ui: &mut egui::Ui, p: &Palette) {
    match &ep.status {
        Status::Resolving | Status::Downloading | Status::Assembling => match ep.fraction() {
            Some(target) if matches!(ep.status, Status::Downloading) => {
                let shown = if animate {
                    ui.ctx()
                        .animate_value_with_time(ui.scope_id().with(ep.id.0), target, 0.3)
                } else {
                    target
                };
                widgets::progress(ui, shown, 110.0, p.accent);
                ui.label(
                    RichText::new(format!("{:.0}%", target * 100.0))
                        .color(p.text)
                        .size(13.0),
                );
                if let Some(progress) = ep.progress.as_ref().filter(|p| p.speed > 0.0) {
                    let mut line = format!("{}/s", format::bytes(progress.speed));
                    if let Some(eta) = ep.eta() {
                        line.push_str(" · ");
                        line.push_str(&(t.left)(&format::duration(eta)));
                    }
                    ui.add(Label::new(RichText::new(line).color(p.weak).size(12.0)).truncate());
                }
            }
            _ => {
                ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                ui.label(RichText::new(t.status(&ep.status)).color(p.weak));
            }
        },
        Status::Done { .. } => {
            // A short pop when it has just finished.
            let age = ((now - ep.changed) / ENTER).clamp(0.0, 1.0) as f32;
            let size = if animate && age < 1.0 {
                ui.ctx().request_repaint();
                16.0 + 6.0 * (1.0 - age)
            } else {
                16.0
            };
            widgets::icon(ui, Icon::Check, size, p.success);
            ui.label(RichText::new(t.done).color(p.success));
        }
        Status::Failed { error } => {
            let full = t.failure_full(error);
            widgets::badge(ui, t.failed, p.danger).on_hover_text(&full);
            let why = RichText::new(t.failure(error)).color(p.weak).size(12.0);
            ui.add(Label::new(why).truncate()).on_hover_text(full);
        }
        Status::Paused => {
            widgets::badge(ui, t.paused, p.warning);
        }
        Status::Waiting { error, .. } => {
            widgets::badge(ui, &t.status(&ep.status), p.warning)
                .on_hover_text(t.failure_full(error));
        }
        Status::Queued => {
            widgets::badge(ui, t.queued, p.weak);
        }
    }
    if let Some(notice) = &ep.notice {
        widgets::icon(ui, Icon::Info, 15.0, p.weak).on_hover_text(t.notice(notice));
    }
}

fn status_bar(g: &Gui, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let t = g.t;
    let frame = Frame::new()
        .fill(p.card)
        .inner_margin(Margin::symmetric(16, 7));
    egui::Panel::bottom("status").frame(frame).show(ui, |ui| {
        ui.horizontal(|ui| {
            let c = g.model.counts();
            if c.downloading > 0 {
                widgets::icon(ui, Icon::Download, 14.0, p.accent);
                ui.label(
                    RichText::new(format!("{}/s", format::bytes(c.speed)))
                        .font(theme::strong(13.0))
                        .color(p.text),
                );
                ui.add_space(6.0);
            }
            // The badges on the right first: they say what needs doing.
            let gap = ui.spacing().item_spacing.x;
            let held = g.model.held.then_some(g.settings.schedule).flatten();
            let badges = [
                g.ffmpeg().is_none().then(|| t.no_ffmpeg.to_owned()),
                g.restart_note.then(|| t.restart_needed.to_owned()),
                held.map(|[from, to]| (t.held)(from, to)),
            ];
            let taken: f32 = badges
                .iter()
                .flatten()
                .map(|text| widgets::badge_width(ui, text) + gap)
                .sum();
            let room = ui.available_width() - taken;
            let counts = |text: String| RichText::new(text).color(p.weak).size(13.0);
            let full = (t.counts)(c.downloading, c.queued, c.done, c.failed);
            let fits = |text: &str| {
                let font = egui::FontId::proportional(13.0);
                let galley = ui.painter().layout_no_wrap(text.to_owned(), font, p.weak);
                galley.size().x <= room
            };
            if fits(&full) {
                ui.label(counts(full));
            } else {
                let short = (t.counts_short)(c.downloading, c.queued, c.failed);
                ui.scope(|ui| {
                    ui.set_max_width(room.max(40.0));
                    ui.add(Label::new(counts(short)).truncate())
                        .on_hover_text(full);
                });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match g.ffmpeg() {
                    Some(v) => {
                        ui.label(RichText::new(v).color(p.weak).size(12.0));
                    }
                    None => {
                        if widgets::badge_button(ui, t.no_ffmpeg, p.warning)
                            .on_hover_text(t.no_ffmpeg_help)
                            .clicked()
                        {
                            actions.push(Action::OpenSettings(dialogs::Tab::Tools));
                        }
                    }
                }
                if g.restart_note {
                    widgets::badge(ui, t.restart_needed, p.warning);
                }
                if let Some([from, to]) = held {
                    widgets::badge(ui, &(t.held)(from, to), p.accent);
                }
                // The counts say more than this when there is no room for both.
                if ui.available_width() >= widgets::badge_width(ui, t.tutorial)
                    && widgets::badge_button(ui, t.tutorial, p.accent).clicked()
                {
                    actions.push(Action::Tutorial);
                }
            });
        });
    });
}

fn toasts(g: &Gui, ctx: &egui::Context, p: &Palette) {
    if g.toasts.is_empty() {
        return;
    }
    let now = ctx.input(|i| i.time);
    egui::Area::new(egui::Id::unique("toasts"))
        .anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -46.0])
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            for toast in &g.toasts {
                let fade = if g.animate {
                    ((toast.until - now) / 0.4).clamp(0.0, 1.0) as f32
                } else {
                    1.0
                };
                if fade < 1.0 {
                    ctx.request_repaint();
                }
                Frame::popup(ui.style())
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_opacity(fade);
                        ui.set_max_width(380.0);
                        ui.horizontal(|ui| {
                            let (icon, color) = if toast.error {
                                (Icon::Warning, p.danger)
                            } else {
                                (Icon::Check, p.success)
                            };
                            widgets::icon(ui, icon, 16.0, color);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                // Under a failure, its detail: for a report.
                                let (text, detail) = toast
                                    .text
                                    .split_once('\n')
                                    .map_or((toast.text.as_str(), None), |(t, d)| (t, Some(d)));
                                ui.add(Label::new(RichText::new(text).color(p.text)).wrap());
                                if let Some(detail) = detail {
                                    let detail = RichText::new(detail).color(p.weak).size(12.0);
                                    ui.add(Label::new(detail).wrap());
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            }
        });
}
