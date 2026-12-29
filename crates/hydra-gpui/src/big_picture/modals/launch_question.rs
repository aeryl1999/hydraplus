use std::time::Instant;

use gpui::{
    AnyElement, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, Window, div, px,
};
use hydra_bp_nav::{FocusDirection, FocusOverrideTarget, FocusOverrides};
use hydra_cloud_save::local::{Launch, Side};
use hydra_cloud_save::model::GameId;

use crate::app::tr;
use crate::big_picture::components::button::{Button, Variant};
use crate::big_picture::components::icon;
use crate::big_picture::components::modal::{Modal, ModalMotion, layer_portal};
use crate::big_picture::modals::confirmation;
use crate::big_picture::nav::{
    self, Handler,
    elements::{FocusItem, Group},
};
use crate::big_picture::theme;
use crate::saves::{self, Answer, HeldLaunch};

const CONTENT_REGION: &str = "launch-question-content";
const LIST_REGION: &str = "launch-question-list";
const ACTIONS_REGION: &str = "launch-question-actions";
const DONT_START_ID: &str = "launch-question-dont-start";

struct Asked {
    game: GameId,
    title: String,
    launch: Launch,
    picked: usize,
    from: Option<String>,
}

pub struct LaunchQuestion {
    asked: Option<Asked>,
    motion: ModalMotion,
}

fn handler(f: impl Fn(&mut LaunchQuestion, &mut Window, &mut gpui::App) + 'static) -> Handler {
    Handler::new(move |window, cx| {
        if let Some(root) = crate::big_picture::root() {
            root.update(cx, |root, cx| {
                f(&mut root.launch_question, window, cx);
                cx.notify();
            });
        }
    })
}

fn side_id(index: usize) -> String {
    format!("launch-question-side-{index}")
}

fn answer_id(index: usize) -> String {
    format!("launch-question-answer-{index}")
}

impl LaunchQuestion {
    pub fn new() -> Self {
        LaunchQuestion {
            asked: None,
            motion: ModalMotion::new(),
        }
    }

    pub fn open(&mut self, game: GameId, title: String, launch: Launch) {
        let from = match self.asked.take() {
            Some(before) => before.from,
            None => nav::current_focus_id(),
        };
        self.asked = Some(Asked {
            game,
            title,
            launch,
            picked: 0,
            from,
        });
        self.motion = ModalMotion::new();
        self.motion.set_visible(true, Instant::now());
    }

    fn close(&mut self, window: &mut Window) -> Option<GameId> {
        let asked = self.asked.take()?;
        self.motion.hide_now();
        if let Some(from) = asked.from {
            nav::request_focus_when_available(&from, window);
        }
        Some(asked.game)
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut gpui::App) {
        if let Some(game) = self.close(window) {
            cx.defer(move |cx| saves::play_with(&game, answer, cx));
        }
    }

    pub fn render(&self, window: &mut Window) {
        let Some(asked) = &self.asked else {
            return;
        };
        let picked = asked.picked;
        let Some(held) = saves::held_launch(&asked.title, &asked.launch, picked) else {
            return;
        };
        let main = answer_id(held.answers.len() - 1);
        let focus = match &asked.launch {
            Launch::Choose(_) => side_id(0),
            Launch::Arriving(_) => DONT_START_ID.to_string(),
            _ => main.clone(),
        };
        let close = handler(|question, window, _| {
            question.close(window);
        });
        let modal = Modal {
            layer_id: "launch-question".into(),
            title: held.title.clone(),
            description: Some(held.text.clone()),
            initial_focus_id: Some(focus),
            on_close: close.clone(),
            close_on_backdrop: false,
            close_on_b: true,
            busy: false,
            style: confirmation::style(window),
            cover_image: None,
        }
        .render(&self.motion, window, move |window| {
            Group::vertical(CONTENT_REGION).scope(|| {
                let sides = sides(&held, picked, &main);
                let actions = actions(held, picked, close, window);
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(theme::spacing(4.)))
                    .child(nav::elements::region_probe(CONTENT_REGION))
                    .child(sides)
                    .child(actions)
                    .into_any_element()
            })
        });
        if let Some(modal) = modal {
            layer_portal(modal);
        }
    }
}

fn sides(held: &HeldLaunch, picked: usize, main: &str) -> AnyElement {
    Group::vertical(LIST_REGION).scope(|| {
        let rows: Vec<AnyElement> = held
            .sides
            .iter()
            .enumerate()
            .map(|(index, side)| {
                if !held.choose {
                    return side_row(side, "monitor", false).into_any_element();
                }
                let id = side_id(index);
                let main = main.to_string();
                let up = match index.checked_sub(1) {
                    Some(above) => FocusOverrideTarget::item(side_id(above)),
                    None => FocusOverrideTarget::Block,
                };
                let down = if index + 1 < held.sides.len() {
                    FocusOverrideTarget::item(side_id(index + 1))
                } else {
                    FocusOverrideTarget::item(&main)
                };
                let pick = handler(move |question, window, _| {
                    if let Some(asked) = &mut question.asked {
                        asked.picked = index;
                        nav::set_focus(&main, window);
                    }
                });
                let mark = if index == picked {
                    "check-circle-fill"
                } else {
                    "circle"
                };
                FocusItem::new(id.clone())
                    .label(side.device_name.clone())
                    .navigation_overrides(
                        FocusOverrides::new()
                            .with(FocusDirection::Up, up)
                            .with(FocusDirection::Down, down)
                            .with(FocusDirection::Left, FocusOverrideTarget::Block)
                            .with(FocusDirection::Right, FocusOverrideTarget::Block),
                    )
                    .primary(pick.clone())
                    .on_click(pick)
                    .wrap(
                        side_row(side, mark, nav::is_focus_visible(&id))
                            .id(ElementId::from(SharedString::from(id))),
                    )
                    .into_any_element()
            })
            .collect();
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(theme::spacing(2.)))
            .child(nav::elements::region_probe(LIST_REGION))
            .children(rows)
            .into_any_element()
    })
}

fn side_row(side: &Side, mark: &'static str, focused: bool) -> gpui::Div {
    div()
        .relative()
        .flex()
        .items_center()
        .gap(px(theme::spacing(4.)))
        .px(px(theme::spacing(4.)))
        .py(px(theme::spacing(3.)))
        .rounded(px(theme::spacing(2.)))
        .border_1()
        .border_color(if focused {
            theme::text()
        } else {
            theme::secondary_border()
        })
        .bg(if focused {
            theme::secondary()
        } else {
            theme::surface()
        })
        .child(icon(mark, 22., theme::text()))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(theme::spacing(1.)))
                .child(
                    div()
                        .text_size(px(16.))
                        .line_height(theme::normal_line_height(16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(side.device_name.clone()),
                )
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(theme::normal_line_height(14.))
                        .text_color(theme::text_secondary())
                        .child(saves::side_details(side)),
                ),
        )
}

fn actions(held: HeldLaunch, picked: usize, close: Handler, window: &mut Window) -> AnyElement {
    let up = if held.choose {
        FocusOverrideTarget::item(side_id(picked))
    } else {
        FocusOverrideTarget::Block
    };
    let overrides = FocusOverrides::new()
        .with(FocusDirection::Up, up)
        .with(FocusDirection::Down, FocusOverrideTarget::Block);
    let last = held.answers.len() - 1;
    Group::horizontal(ACTIONS_REGION).scope(|| {
        let mut buttons = vec![
            Button::new(DONT_START_ID, tr("saves.dont_start"))
                .variant(Variant::Secondary)
                .navigation_overrides(overrides.clone())
                .on_click(close)
                .render(window)
                .into_any_element(),
        ];
        for (index, (label, answer)) in held.answers.into_iter().enumerate() {
            buttons.push(
                Button::new(answer_id(index), label)
                    .variant(if index == last {
                        Variant::Primary
                    } else {
                        Variant::Secondary
                    })
                    .navigation_overrides(overrides.clone())
                    .on_click(handler(move |question, window, cx| {
                        question.answer(answer.clone(), window, cx)
                    }))
                    .render(window)
                    .into_any_element(),
            );
        }
        div()
            .relative()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap(px(theme::spacing(4.)))
            .child(nav::elements::region_probe(ACTIONS_REGION))
            .children(buttons)
            .into_any_element()
    })
}
