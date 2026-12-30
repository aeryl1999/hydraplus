//! What is asked over the main window: where saves are kept (the first run,
//! and "Change" in the settings), and which save to continue when a launch
//! can't tell.

use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, FontWeight, Global,
    InteractiveElement, IntoElement, KeyDownEvent, MotionDurationExt, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, millis, prelude::*, px, svg,
};
use gpui_elements::editable_text::EditableTextState;
use hydra_cloud_save::local::{self, Launch, Side};
use hydra_cloud_save::model::GameId;

use super::Answer;
use super::keep::{self, PRESETS};
use super::panel::GameSaves;
use crate::app::{tr, tr_with};
use crate::assets::icon;
use crate::components::modal::{ModalAnim, ModalSpec, modal_frame_sized};
use crate::components::text_field::{FieldTheme, text_field, text_state};
use crate::components::{ButtonTheme, button, toast};
use crate::services::wine_manager::MissingBackup;
use crate::theme::{self, ease, hex, white};
use crate::ui_thread;

const WIDTH: f32 = 560.;
const STANDARD: usize = 1;

enum Question {
    /// A game's own save settings, from the Saves page.
    Settings {
        title: String,
        panel: Entity<GameSaves>,
    },
    Folder {
        /// "Create new" was pressed: its name and place.
        creating: bool,
        location: PathBuf,
        error: Option<SharedString>,
    },
    Keep {
        picked: usize,
    },
    Save {
        game: GameId,
        title: String,
        held: Held,
        picked: usize,
    },
}

pub struct Questions {
    open: Option<(Question, ModalAnim)>,
    name: Entity<EditableTextState>,
    focus: FocusHandle,
    opener: crate::components::focus::Opener,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Held {
    Save(Launch),
    Backup { missing: MissingBackup, again: bool },
}

impl Held {
    pub fn backup(missing: MissingBackup) -> Self {
        Held::Backup {
            missing,
            again: false,
        }
    }

    pub fn still_missing(&mut self, tried: &MissingBackup) {
        if let Held::Backup { missing, again } = self
            && missing == tried
        {
            *again = true;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reply {
    Play(Answer),
    TryAgain(MissingBackup),
    StartFresh(MissingBackup),
}

impl Reply {
    pub fn keeps_open(&self) -> bool {
        matches!(self, Reply::TryAgain(_))
    }

    pub fn act(
        self,
        game: GameId,
        still_missing: impl FnOnce(&MissingBackup, &mut App) + Send + 'static,
        found: impl FnOnce(&mut App) -> bool + Send + 'static,
        cx: &mut App,
    ) {
        let play = |game: &GameId, cx: &mut App| {
            crate::services::games::play(&game.shop, &game.object_id, cx)
        };
        match self {
            Reply::Play(answer) => super::play_with(&game, answer, cx),
            Reply::TryAgain(missing) => ui_thread::spawn(
                "prefix-backup-again",
                move || (missing.is_back(), missing),
                move |(back, missing), cx| {
                    if !back {
                        still_missing(&missing, cx);
                    } else if found(cx) {
                        play(&game, cx);
                    }
                },
            ),
            Reply::StartFresh(missing) => ui_thread::spawn(
                "prefix-start-fresh",
                move || missing.start_fresh(),
                move |done, cx| match done {
                    Ok(()) => play(&game, cx),
                    Err(error) => toast::error_with(
                        tr("wine_manager.prefix_failed"),
                        error,
                        toast::DEFAULT_MS,
                        cx,
                    ),
                },
            ),
        }
    }
}

pub(crate) struct HeldSide {
    pub title: SharedString,
    pub details: SharedString,
}

pub(crate) struct HeldLaunch {
    pub title: SharedString,
    pub text: SharedString,
    pub sides: Vec<HeldSide>,
    pub choose: bool,
    pub drive: bool,
    pub note: Option<SharedString>,
    pub answers: Vec<(SharedString, Reply)>,
}

fn answers_to(held: &Held, picked: usize) -> Option<Vec<Reply>> {
    let launch = match held {
        Held::Save(launch) => launch,
        Held::Backup { missing, .. } => {
            return Some(vec![
                Reply::StartFresh(missing.clone()),
                Reply::TryAgain(missing.clone()),
            ]);
        }
    };
    let answers = match launch {
        Launch::Ready => return None,
        Launch::Missing(side) => vec![Answer::From(None), Answer::From(side.id.clone())],
        Launch::Arriving(_) => vec![Answer::GoAhead],
        Launch::Choose(sides) => vec![Answer::From(sides.get(picked)?.id.clone())],
    };
    Some(answers.into_iter().map(Reply::Play).collect())
}

fn backup_side(missing: &MissingBackup) -> HeldSide {
    let taken = hydra_launch::wine_manager::backup::taken_ms(&missing.archive)
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
        .map(|time| super::when(&time.to_rfc3339()))
        .unwrap_or_default();
    let folder = missing.archive.parent().unwrap_or(&missing.archive);
    HeldSide {
        title: tr_with(
            "wine_manager.missing_backup_date",
            &[("date", taken.as_ref().into())],
        ),
        details: folder.to_string_lossy().into_owned().into(),
    }
}

pub(crate) fn held_launch(title: &str, held: &Held, picked: usize) -> Option<HeldLaunch> {
    let answers = answers_to(held, picked)?;
    let save = |side: &Side| HeldSide {
        title: side.device_name.clone().into(),
        details: super::side_details(side),
    };
    let (key, sides, labels) = match held {
        Held::Backup { missing, .. } => (
            "wine_manager.missing_backup",
            vec![backup_side(missing)],
            vec![tr("wine_manager.start_fresh"), tr("wine_manager.try_again")],
        ),
        Held::Save(Launch::Ready) => return None,
        Held::Save(Launch::Missing(side)) => (
            "saves.missing",
            vec![save(side)],
            vec![tr("saves.start_over"), tr("saves.restore")],
        ),
        Held::Save(Launch::Arriving(side)) => (
            "saves.arriving",
            vec![save(side)],
            vec![tr("saves.start_anyway")],
        ),
        Held::Save(Launch::Choose(sides)) => {
            let device = sides.get(picked)?.device_name.as_str().into();
            let label = tr_with("saves.continue_with", &[("device", device)]);
            ("saves.which", sides.iter().map(save).collect(), vec![label])
        }
    };
    Some(HeldLaunch {
        title: tr_with(key, &[("game", title.into())]),
        text: tr(&format!("{key}_text")),
        sides,
        choose: matches!(held, Held::Save(Launch::Choose(_))),
        drive: matches!(held, Held::Backup { .. }),
        note: matches!(held, Held::Backup { again: true, .. })
            .then(|| tr("wine_manager.still_missing")),
        answers: labels.into_iter().zip(answers).collect(),
    })
}

struct QuestionsGlobal(Entity<Questions>);

impl Global for QuestionsGlobal {}

pub fn entity(cx: &App) -> Option<Entity<Questions>> {
    cx.try_global::<QuestionsGlobal>().map(|g| g.0.clone())
}

/// The first run asks where saves go once the window is up.
pub fn install(cx: &mut App) {
    let entity = cx.new(|cx| Questions {
        open: None,
        name: text_state(cx),
        focus: cx.focus_handle(),
        opener: Default::default(),
    });
    cx.set_global(QuestionsGlobal(entity));
    ui_thread::spawn(
        "saves-first-run",
        || {
            // the service starts after this (`cloud_saves::init`)
            std::thread::sleep(std::time::Duration::from_secs(1));
            hydra_cloud_save::ctx::try_ctx().is_some_and(|ctx| !local::settings(&ctx).asked)
        },
        |ask, cx| {
            if ask {
                ask_folder(cx);
            }
        },
    );
}

fn show(question: Question, cx: &mut App) {
    if let Some(entity) = entity(cx) {
        entity.update(cx, |q, cx| {
            q.open = Some((question, ModalAnim::opening()));
            cx.notify();
        });
    }
}

pub(super) fn show_settings(game: GameId, title: String, cx: &mut App) {
    if let Some(panel) = super::panel::settings_view(&game, cx) {
        show(Question::Settings { title, panel }, cx);
    }
}

pub fn ask_folder(cx: &mut App) {
    let location = dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default();
    if let Some(entity) = entity(cx) {
        let name = entity.read(cx).name.clone();
        let default = tr("saves.folder_name");
        name.update(cx, |n, cx| n.emplace(&default, cx));
    }
    show(
        Question::Folder {
            creating: false,
            location,
            error: None,
        },
        cx,
    );
}

pub(super) fn ask_launch(game: GameId, title: String, held: Held, cx: &mut App) {
    show(
        Question::Save {
            game,
            title,
            held,
            picked: 0,
        },
        cx,
    );
}

impl Questions {
    /// Closing is an answer too: not now, don't start the game.
    fn close(&mut self, cx: &mut Context<Self>) {
        let Some((question, anim)) = self.open.as_mut() else {
            return;
        };
        if anim.closing {
            return;
        }
        anim.close();
        if matches!(question, Question::Folder { .. }) {
            std::thread::spawn(|| {
                if let Some(ctx) = hydra_cloud_save::ctx::try_ctx()
                    && let Err(error) = local::update_settings(&ctx, |s| s.asked = true)
                {
                    log::error!("[Saves] {error}");
                }
            });
        }
        cx.notify();
    }

    fn folder_error(&mut self, message: SharedString, cx: &mut Context<Self>) {
        if let Some((Question::Folder { error, .. }, _)) = self.open.as_mut() {
            *error = Some(message);
            cx.notify();
        }
    }

    fn use_folder(&mut self, folder: PathBuf, create: bool, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "saves-folder",
            move || match hydra_cloud_save::ctx::try_ctx() {
                Some(ctx) => {
                    let first = local::settings(&ctx).folder.is_none();
                    local::use_folder(&ctx, &folder, create).map(|()| (folder, first))
                }
                None => Err("local_saves_no_context".into()),
            },
            move |result, cx| {
                match result {
                    Ok((folder, first)) => {
                        std::thread::spawn(crate::screenshots::input::restart);
                        let _ = weak.update(cx, |q, cx| {
                            if first {
                                let question = Question::Keep { picked: STANDARD };
                                q.open = Some((question, ModalAnim::opening()));
                                cx.notify();
                            } else {
                                q.close(cx);
                            }
                        });
                        if !first {
                            toast::success(
                                tr_with(
                                    "saves.folder_set",
                                    &[("folder", folder.to_string_lossy().as_ref().into())],
                                ),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        let _ = weak.update(cx, |q, cx| q.folder_error(super::message(&error), cx));
                    }
                }
                super::panel::changed(cx);
            },
        );
    }

    /// The system's folder picker, then `then` with the folder.
    fn pick(
        &mut self,
        then: impl FnOnce(&mut Questions, PathBuf, &mut Context<Questions>) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "pick-saves-folder",
            super::panel::pick_folder,
            move |picked, cx| {
                if let Some(folder) = picked {
                    let _ = weak.update(cx, |q, cx| then(q, folder, cx));
                }
            },
        );
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).as_str().trim().to_string();
        let Some((Question::Folder { location, .. }, _)) = self.open.as_ref() else {
            return;
        };
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            self.folder_error(tr("saves.error_name"), cx);
            return;
        }
        self.use_folder(location.join(name), true, cx);
    }

    fn answer(&mut self, reply: Reply, cx: &mut Context<Self>) {
        let Some((Question::Save { game, .. }, _)) = self.open.as_ref() else {
            return;
        };
        let game = game.clone();
        if !reply.keeps_open() {
            self.close(cx);
        }
        let (weak, asked) = (cx.entity().downgrade(), game.clone());
        let entity = weak.clone();
        cx.defer(move |cx| {
            reply.act(
                game,
                move |missing, cx| {
                    let _ = weak.update(cx, |q, cx| {
                        if let Some((Question::Save { held, .. }, _)) = q.open.as_mut() {
                            held.still_missing(missing);
                            cx.notify();
                        }
                    });
                },
                move |cx| {
                    entity
                        .update(cx, |q, cx| {
                            let waiting = matches!(
                                &q.open,
                                Some((Question::Save { game, .. }, anim))
                                    if *game == asked && !anim.closing
                            );
                            if waiting {
                                q.close(cx);
                            }
                            waiting
                        })
                        .unwrap_or(false)
                },
                cx,
            )
        });
    }

    fn folder(
        &self,
        creating: bool,
        location: &std::path::Path,
        error: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let error = error.map(|e| {
            div()
                .text_size(px(theme::SMALL_SIZE))
                .text_color(hex(theme::ERROR))
                .child(e)
        });
        if creating {
            let label = |text: SharedString| div().text_color(hex(theme::BODY)).child(text);
            return column(16.)
                .child(
                    column(8.)
                        .child(label(tr("saves.create_name")))
                        .child(text_field(
                            "saves-folder-name",
                            &self.name,
                            tr("saves.folder_name"),
                            FieldTheme::Dark,
                        )),
                )
                .child(
                    column(8.).child(label(tr("saves.create_location"))).child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(path_box(location.to_string_lossy().into_owned()))
                            .child(
                                button("saves-location", ButtonTheme::Outline)
                                    .label(tr("saves.browse"))
                                    .on_click(cx.listener(|q: &mut Questions, _, _, cx| {
                                        q.pick(
                                            |q, folder, cx| {
                                                if let Some((
                                                    Question::Folder {
                                                        location, error, ..
                                                    },
                                                    _,
                                                )) = q.open.as_mut()
                                                {
                                                    *location = folder;
                                                    *error = None;
                                                    cx.notify();
                                                }
                                            },
                                            cx,
                                        )
                                    })),
                            ),
                    ),
                )
                .children(error)
                .child(
                    actions()
                        .child(
                            button("saves-create-back", ButtonTheme::Outline)
                                .label(tr("saves.back"))
                                .on_click(cx.listener(|q: &mut Questions, _, _, cx| {
                                    q.set_creating(false, cx)
                                })),
                        )
                        .child(
                            button("saves-create", ButtonTheme::Primary)
                                .label(tr("saves.create"))
                                .on_click(cx.listener(|q: &mut Questions, _, _, cx| q.create(cx))),
                        ),
                )
                .into_any_element();
        }
        let row = |title: SharedString, text: SharedString, action: gpui::Stateful<gpui::Div>| {
            div()
                .py(px(14.))
                .border_t_1()
                .border_color(theme::border())
                .flex()
                .items_center()
                .gap(px(16.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(hex(theme::MUTED))
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(theme::HINT_SIZE))
                                .text_color(hex(theme::BODY))
                                .child(text),
                        ),
                )
                .child(action)
        };
        column(0.)
            .child(row(
                tr("saves.create_title"),
                tr("saves.create_text"),
                button("saves-new", ButtonTheme::Primary)
                    .label(tr("saves.create"))
                    .on_click(cx.listener(|q: &mut Questions, _, _, cx| q.set_creating(true, cx))),
            ))
            .child(row(
                tr("saves.open_title"),
                tr("saves.open_text"),
                button("saves-open", ButtonTheme::Outline)
                    .label(tr("saves.open"))
                    .on_click(cx.listener(|q: &mut Questions, _, _, cx| {
                        q.pick(|q, folder, cx| q.use_folder(folder, false, cx), cx)
                    })),
            ))
            .child(row(
                tr("saves.not_now"),
                tr("saves.not_now_text"),
                button("saves-skip", ButtonTheme::Outline)
                    .label(tr("saves.skip"))
                    .on_click(cx.listener(|q: &mut Questions, _, _, cx| q.close(cx))),
            ))
            .children(error)
            .into_any_element()
    }

    fn set_creating(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some((
            Question::Folder {
                creating, error, ..
            },
            _,
        )) = self.open.as_mut()
        {
            *creating = on;
            *error = None;
            cx.notify();
        }
    }

    fn held(&self, held: HeldLaunch, picked: usize, cx: &mut Context<Self>) -> AnyElement {
        let choose = held.choose;
        let last = held.answers.len() - 1;
        column(16.)
            .child(div().text_color(hex(theme::BODY)).child(held.text))
            .child(
                column(8.).children(held.sides.iter().enumerate().map(|(i, side)| {
                    let on = choose && i == picked;
                    div()
                        .id(SharedString::from(format!("saves-side-{i}")))
                        .p(px(14.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if on {
                            hex(theme::MUTED)
                        } else {
                            theme::border()
                        })
                        .flex()
                        .items_center()
                        .gap(px(14.))
                        .when(choose, |d| {
                            d.bg(white(if on { 0.06 } else { 0.02 }))
                                .transitions(|t| {
                                    t.bg(millis(200).with_easing(ease))
                                        .border_color(millis(200).with_easing(ease))
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |q: &mut Questions, _, _, cx| {
                                    if let Some((Question::Save { picked, .. }, _)) =
                                        q.open.as_mut()
                                    {
                                        *picked = i;
                                        cx.notify();
                                    }
                                }))
                                .map(crate::components::focus::keyboard_button)
                                .child(
                                    svg()
                                        .path(icon("ph-monitor"))
                                        .size(px(20.))
                                        .flex_none()
                                        .text_color(hex(theme::MUTED)),
                                )
                        })
                        .when(held.drive, |d| {
                            d.child(
                                svg()
                                    .path(icon("hard-drive-18"))
                                    .size(px(20.))
                                    .flex_none()
                                    .text_color(hex(theme::MUTED)),
                            )
                        })
                        .child(side_text(side))
                })),
            )
            .child(
                actions()
                    .child(
                        button("saves-dont-start", ButtonTheme::Outline)
                            .label(tr("saves.dont_start"))
                            .on_click(cx.listener(|q: &mut Questions, _, _, cx| q.close(cx))),
                    )
                    .children(
                        held.answers
                            .into_iter()
                            .enumerate()
                            .map(|(i, (label, answer))| {
                                let theme = if i == last {
                                    ButtonTheme::Primary
                                } else {
                                    ButtonTheme::Outline
                                };
                                button(SharedString::from(format!("saves-answer-{i}")), theme)
                                    .label(label)
                                    .on_click(cx.listener(move |q: &mut Questions, _, _, cx| {
                                        q.answer(answer.clone(), cx)
                                    }))
                            }),
                    ),
            )
            .children(held.note.map(|note| {
                div()
                    .text_right()
                    .text_size(px(theme::HINT_SIZE))
                    .text_color(hex(theme::WARNING))
                    .child(note)
            }))
            .into_any_element()
    }

    fn keep(&self, picked: usize, cx: &mut Context<Self>) -> AnyElement {
        let chosen = PRESETS[picked].1;
        column(16.)
            .child(
                column(8.).children(PRESETS.iter().enumerate().map(|(i, (name, _))| {
                    let on = i == picked;
                    div()
                        .id(SharedString::from(format!("saves-keep-{name}")))
                        .px(px(16.))
                        .py(px(14.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if on {
                            hex(theme::MUTED)
                        } else {
                            theme::border()
                        })
                        .bg(white(if on { 0.06 } else { 0.02 }))
                        .transitions(|t| {
                            t.bg(millis(200).with_easing(ease))
                                .border_color(millis(200).with_easing(ease))
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |q: &mut Questions, _, _, cx| {
                            if let Some((Question::Keep { picked }, _)) = q.open.as_mut() {
                                *picked = i;
                                cx.notify();
                            }
                        }))
                        .map(crate::components::focus::keyboard_button)
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .size(px(18.))
                                .flex_none()
                                .rounded_full()
                                .border(px(if on { 5. } else { 1. }))
                                .border_color(if on { hex(0xffffff) } else { white(0.5) }),
                        )
                        .child(
                            column(2.)
                                .child(
                                    div()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(hex(theme::MUTED))
                                        .child(tr(&if i == STANDARD {
                                            "saves.keep_recommended".to_string()
                                        } else {
                                            format!("saves.keep_{name}")
                                        })),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme::HINT_SIZE))
                                        .text_color(hex(theme::BODY))
                                        .child(tr(&format!("saves.keep_{name}_text"))),
                                ),
                        )
                })),
            )
            .child(
                div()
                    .p(px(12.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(hex(theme::DARK_BACKGROUND))
                    .flex()
                    .children(keep::numbers(&chosen).into_iter().map(|(name, n)| {
                        column(2.)
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(hex(theme::MUTED))
                                    .child(if n == 0 {
                                        tr("saves.timer_off")
                                    } else {
                                        n.to_string().into()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::SMALL_SIZE))
                                    .text_color(hex(theme::BODY))
                                    .child(name),
                            )
                    })),
            )
            .child(
                div()
                    .text_size(px(theme::SMALL_SIZE))
                    .text_color(hex(theme::BODY))
                    .child(tr("saves.keep_note")),
            )
            .child(
                actions().child(
                    button("saves-keep-done", ButtonTheme::Primary)
                        .label(tr("saves.done"))
                        .on_click(cx.listener(move |q: &mut Questions, _, _, cx| {
                            super::panel::update_general(move |s| s.set_keep(chosen));
                            q.close(cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

fn column(gap: f32) -> gpui::Div {
    div().flex().flex_col().gap(px(gap))
}

fn actions() -> gpui::Div {
    div().flex().justify_end().gap(px(8.))
}

fn side_text(side: &HeldSide) -> gpui::Div {
    column(2.)
        .flex_1()
        .min_w_0()
        .child(
            div()
                .font_weight(FontWeight::BOLD)
                .text_color(hex(theme::MUTED))
                .child(side.title.clone()),
        )
        .child(
            div()
                .text_size(px(theme::HINT_SIZE))
                .text_color(hex(theme::BODY))
                .child(side.details.clone()),
        )
}

pub(super) fn path_box(text: String) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .h(px(40.))
        .px(px(9.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme::border())
        .bg(hex(theme::DARK_BACKGROUND))
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(px(theme::BUTTON_SIZE))
        .text_color(hex(0xdadbe1))
        .child(text)
}

impl Render for Questions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if self.open.as_ref().is_some_and(|(_, anim)| anim.done(now)) {
            self.open = None;
        }
        let name_focus = gpui::Focusable::focus_handle(self.name.read(cx), cx);
        let Some((question, anim)) = self.open.as_ref() else {
            let own = self.focus.clone();
            self.opener.give_back(&[&own, &name_focus], window, cx);
            return div().into_any_element();
        };
        if anim.running(now) {
            window.request_animation_frame();
        }
        if !anim.closing && !self.focus.contains_focused(window, cx) {
            self.opener.take(&self.focus, window, cx);
            window.focus(&self.focus, cx);
        }
        let (title, description, body) = match question {
            Question::Settings { title, panel } => (
                tr("saves.window_title"),
                Some(title.clone().into()),
                panel.clone().into_any_element(),
            ),
            Question::Folder {
                creating,
                location,
                error,
            } => (
                tr("saves.where"),
                Some(tr("saves.where_text")),
                self.folder(*creating, location, error.clone(), cx),
            ),
            Question::Keep { picked } => (
                tr("saves.keep_question"),
                Some(tr("saves.keep_question_text")),
                self.keep(*picked, cx),
            ),
            Question::Save {
                title,
                held,
                picked,
                ..
            } => {
                let Some(held) = held_launch(title, held, *picked) else {
                    return div().into_any_element();
                };
                (held.title.clone(), None, self.held(held, *picked, cx))
            }
        };
        let weak = cx.entity().downgrade();
        let frame = modal_frame_sized(
            "saves-question",
            ModalSpec {
                title,
                description,
                large: false,
                no_padding: false,
                count: None,
            },
            Some(WIDTH),
            anim,
            now,
            body,
            move |_, cx| {
                let _ = weak.update(cx, |q, cx| q.close(cx));
            },
        );
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|q: &mut Questions, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    q.close(cx);
                }
            }))
            .child(frame)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn the_answer_is_the_save_on_screen(
            ids in prop::collection::vec(prop::option::of("[a-z0-9]{1,8}"), 1..5),
            picked in 0usize..6,
        ) {
            let sides: Vec<Side> = ids.iter().map(|id| Side {
                id: id.clone(),
                device_name: "pc".into(),
                at: String::new(),
                files: 1,
                size: 1,
            }).collect();
            let choose = answers_to(&Held::Save(Launch::Choose(sides.clone())), picked);
            let expected = ids.get(picked).map(|id| vec![Reply::Play(Answer::From(id.clone()))]);
            prop_assert_eq!(choose, expected);
            let missing = answers_to(&Held::Save(Launch::Missing(sides[0].clone())), picked).unwrap();
            prop_assert_eq!(missing.last(), Some(&Reply::Play(Answer::From(ids[0].clone()))));
            let arriving = answers_to(&Held::Save(Launch::Arriving(sides[0].clone())), picked).unwrap();
            prop_assert_eq!(arriving, vec![Reply::Play(Answer::GoAhead)]);
        }

        #[test]
        fn only_the_backup_that_was_tried_is_said_to_be_missing(a in "[a-z]{1,6}", b in "[a-z]{1,6}") {
            let missing = |name: &str| MissingBackup {
                prefix: "/prefix".into(),
                archive: PathBuf::from(format!("/usb/{name}/1.tar.zst")),
            };
            let mut held = Held::backup(missing(&a));
            held.still_missing(&missing(&b));
            prop_assert_eq!(held == Held::backup(missing(&a)), a != b);
            let replies = answers_to(&held, 0).unwrap();
            prop_assert_eq!(replies.last(), Some(&Reply::TryAgain(missing(&a))));
            prop_assert!(replies.iter().filter(|reply| reply.keeps_open()).count() == 1);
        }
    }
}
