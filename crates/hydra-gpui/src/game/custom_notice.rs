//! A custom game's notice, above the page's content: the save folder Hydra
//! still needs.

use gpui::{
    AnyElement, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window, div, px, svg,
};

use super::GamePage;
use crate::app::tr;
use crate::assets::icon;
use crate::theme::{self, hex, white};

fn notice(
    glyph: &str,
    title: SharedString,
    description: Option<SharedString>,
    action: Option<AnyElement>,
) -> AnyElement {
    div()
        .w_full()
        .p(px(16.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme::border())
        .bg(white(0.03))
        .flex()
        .items_center()
        .gap(px(16.))
        .child(
            svg()
                .path(icon(glyph))
                .size(px(20.))
                .flex_none()
                .text_color(hex(theme::MUTED)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(theme::BODY_SIZE))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(hex(theme::MUTED))
                        .child(title),
                )
                .children(description.map(|description| {
                    div()
                        .text_size(px(theme::HINT_SIZE))
                        .line_height(px(20.))
                        .text_color(hex(0xa6a8b2))
                        .child(description)
                })),
        )
        .children(action)
        .into_any_element()
}

impl GamePage {
    /// The notice of a custom game's page.
    pub(super) fn render_custom_notices(&mut self, window: &mut Window) -> Option<AnyElement> {
        if self.route.shop != "custom" || !self.loaded {
            return None;
        }
        crate::cloud_save::panel::needs_save_folder().then(|| {
            notice(
                "ph-folder-open",
                tr("game_details.custom_game_save_folder_title"),
                Some(tr("game_details.custom_game_save_folder_description")),
                Some(crate::cloud_save::panel::choose_save_folder_button(
                    "custom-game-choose-save-folder",
                    tr("game_details.custom_game_choose_folder").to_string(),
                    window,
                )),
            )
        })
    }
}
