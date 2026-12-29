use gpui::{
    AnyElement, App, AppContext, Context, Entity, Focusable, IntoElement, KeyDownEvent,
    ParentElement, Render, SharedString, Styled, Subscription, Window, div, prelude::*, px,
};
use gpui_elements::editable_text::{EditableTextState, TextChanged};
use hydra_cloud_save::local::{Keep, Period, Settings};
use hydra_cloud_save::model::GameId;

use super::panel::{FIT, column, small, update_game, update_general};
use crate::app::{tr, tr_with};
use crate::components::select::{Select, SelectOption};
use crate::components::text_field::{FieldTheme, text_field, text_state};
use crate::theme::{self, hex};

pub(super) const PRESETS: [(&str, Keep); 3] = [
    ("less", Keep::LESS),
    ("standard", Keep::STANDARD),
    ("more", Keep::MORE),
];
const ALL: &str = "all";
const CUSTOM: &str = "custom";
const MOST: u32 = 999;

pub(super) fn period_name(period: Period) -> SharedString {
    tr(match period {
        Period::Hourly => "saves.keep_hourly",
        Period::Daily => "saves.keep_daily",
        Period::Weekly => "saves.keep_weekly",
        Period::Monthly => "saves.keep_monthly",
        Period::Yearly => "saves.keep_yearly",
    })
}

pub(super) fn numbers(keep: &Keep) -> Vec<(SharedString, u32)> {
    std::iter::once((tr("saves.keep_recent"), keep.recent))
        .chain(Period::ALL.map(period_name).into_iter().zip(keep.periods))
        .collect()
}

fn preset(keep: &Keep) -> &'static str {
    if keep.recent == 0 {
        return ALL;
    }
    PRESETS
        .iter()
        .find(|(_, k)| k == keep)
        .map_or(CUSTOM, |(name, _)| name)
}

fn preset_name(name: &str) -> SharedString {
    tr(&format!("saves.keep_{name}"))
}

fn typed(texts: &[String; 6], before: &Keep) -> Keep {
    let number = |i: usize, old: u32| texts[i].trim().parse::<u32>().map_or(old, |n| n.min(MOST));
    Keep {
        recent: number(0, before.recent).max(1),
        periods: std::array::from_fn(|i| number(i + 1, before.periods[i])),
    }
}

pub(super) struct KeepBox {
    game: Option<GameId>,
    general: Keep,
    own: Option<Keep>,
    custom: bool,
    select: Select,
    fields: [Entity<EditableTextState>; 6],
    _digits: Vec<Subscription>,
    blurs: Vec<Subscription>,
}

impl KeepBox {
    pub(super) fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let fields: [_; 6] = std::array::from_fn(|_| text_state(cx));
            let digits = fields
                .iter()
                .map(|field| {
                    cx.subscribe(field, |_: &mut Self, field, _: &TextChanged, cx| {
                        let text = field.read(cx).as_str().to_string();
                        let digits: String =
                            text.chars().filter(char::is_ascii_digit).take(3).collect();
                        if digits != text {
                            field.update(cx, |t, cx| t.emplace(&digits, cx));
                        }
                    })
                })
                .collect();
            let mut keep = KeepBox {
                game: None,
                general: Keep::STANDARD,
                own: None,
                custom: false,
                select: Select::default(),
                fields,
                _digits: digits,
                blurs: Vec::new(),
            };
            keep.fill(cx);
            keep
        })
    }

    pub(super) fn close(&mut self) {
        self.select.close();
    }

    pub(super) fn set(
        &mut self,
        settings: &Settings,
        game: Option<&GameId>,
        cx: &mut Context<Self>,
    ) {
        let own = game.and_then(|id| settings.game(id).keep(settings));
        let general = settings.keep();
        let other_game = self.game.as_ref() != game;
        if !other_game && (self.general, self.own) == (general, own) {
            return;
        }
        if other_game {
            self.custom = false;
            self.select.close();
        }
        (self.game, self.general, self.own) = (game.cloned(), general, own);
        self.fill(cx);
        cx.notify();
    }

    fn keep(&self) -> Keep {
        self.own.unwrap_or(self.general)
    }

    fn fill(&mut self, cx: &mut Context<Self>) {
        for (field, (_, n)) in self.fields.iter().zip(numbers(&self.keep())) {
            let text = n.to_string();
            if field.read(cx).as_str() != text {
                field.update(cx, |t, cx| t.emplace(&text, cx));
            }
        }
    }

    fn save(&mut self, keep: Option<Keep>, cx: &mut Context<Self>) {
        match &self.game {
            Some(game) => {
                self.own = keep;
                update_game(game.clone(), move |g| g.set_keep(keep));
            }
            None => {
                let Some(keep) = keep else { return };
                self.general = keep;
                update_general(move |s| s.set_keep(keep));
            }
        }
        self.fill(cx);
        cx.notify();
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let texts = std::array::from_fn(|i| self.fields[i].read(cx).as_str().to_string());
        let keep = typed(&texts, &self.keep());
        if keep == self.keep() {
            self.fill(cx);
        } else {
            self.custom = true;
            self.save(Some(keep), cx);
        }
    }

    fn picked(&mut self, value: &str, cx: &mut Context<Self>) {
        self.custom = value == CUSTOM;
        let keep = match value {
            "" => None,
            ALL => Some(Keep::ALL),
            CUSTOM if self.keep().recent == 0 => Some(Keep::STANDARD),
            CUSTOM => Some(self.keep()),
            name => PRESETS.iter().find(|(n, _)| *n == name).map(|(_, k)| *k),
        };
        self.save(keep, cx);
    }

    fn numbers_shown(&self) -> bool {
        self.keep().recent != 0 && (self.game.is_none() || self.own.is_some())
    }

    fn grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let names: Vec<_> = numbers(&self.keep()).into_iter().map(|(n, _)| n).collect();
        let id = if self.game.is_some() { "game" } else { "all" };
        let cell = |i: usize| {
            column(4.)
                .flex_1()
                .min_w_0()
                .child(small(names[i].clone()))
                .child(text_field(
                    SharedString::from(format!("saves-keep-{id}-{i}")),
                    &self.fields[i],
                    "0",
                    FieldTheme::Primary,
                ))
        };
        column(12.)
            .w_full()
            .max_w(px(528.))
            .on_key_down(cx.listener(|s: &mut Self, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "enter" {
                    s.commit(cx);
                }
            }))
            .children([0, 3].map(|row| {
                div()
                    .flex()
                    .gap(px(12.))
                    .children((row..row + 3).map(&cell))
            }))
            .into_any_element()
    }
}

impl Render for KeepBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.blurs.is_empty() {
            let handles = self.fields.each_ref().map(|f| f.read(cx).focus_handle(cx));
            self.blurs = handles
                .iter()
                .map(|h| cx.on_blur(h, window, |s: &mut Self, _, cx| s.commit(cx)))
                .collect();
        }
        let keep = self.keep();
        let mut options = Vec::new();
        if self.game.is_some() {
            options.push(
                SelectOption::new("", preset_name(preset(&self.general)))
                    .note(tr("saves.global_default")),
            );
        }
        options.extend(
            PRESETS
                .iter()
                .map(|(name, _)| *name)
                .chain([ALL, CUSTOM])
                .map(|name| SelectOption::new(name, preset_name(name))),
        );
        let value = if self.game.is_some() && self.own.is_none() {
            ""
        } else if self.custom {
            CUSTOM
        } else {
            preset(&keep)
        };
        let id = if self.game.is_some() {
            "saves-game-limit"
        } else {
            "saves-limit"
        };
        let select = self.select.render_with(
            id,
            &options,
            value,
            false,
            FIT,
            window,
            cx,
            |s: &mut Self| &mut s.select,
            |s: &mut Self, value, _, cx| s.picked(&value, cx),
        );
        let most = match keep.most() {
            Some(most) => tr_with(
                "saves.keep_most",
                &[("count", most.to_string().as_str().into())],
            ),
            None => tr("saves.keep_all_text"),
        };
        column(8.)
            .text_color(hex(theme::BODY))
            .child(div().flex().child(select))
            .when(self.numbers_shown(), |d| d.child(self.grid(cx)))
            .child(small(most))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_preset_is_known_by_its_numbers() {
        for (name, keep) in PRESETS {
            assert_eq!(preset(&keep), name);
        }
        assert_eq!(preset(&Keep::ALL), ALL);
        let mut keep = Keep::STANDARD;
        keep.recent = 50;
        assert_eq!(preset(&keep), CUSTOM);
    }

    proptest! {
        #[test]
        fn typed_numbers_are_limits(texts in prop::array::uniform6("[0-9]{0,5}|[ -~]{0,4}")) {
            let keep = typed(&texts, &Keep::STANDARD);
            prop_assert!((1..=MOST).contains(&keep.recent));
            prop_assert!(keep.periods.iter().all(|n| *n <= MOST));
            for (i, text) in texts.iter().skip(1).enumerate() {
                if text.is_empty() {
                    prop_assert_eq!(keep.periods[i], Keep::STANDARD.periods[i]);
                }
            }
        }
    }
}
