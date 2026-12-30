use std::collections::HashMap;
use std::path::PathBuf;

use hydra_core::achievement_store::{definition_key, game_achievement_data, memory};
use hydra_core::achievement_watcher::is_rare;
use hydra_core::local_profile::{self, Souvenir};
use hydra_db::keys;
use serde_json::{Value, json};

use super::souvenirs::{millis_of, primary};
use super::{ProfilePage, text};
use crate::app::{self, tr};
use crate::ui_thread;

fn achievement(name: &str, definitions: &[Value], unlocked_at: i64) -> Value {
    let definition = definitions.iter().find(|d| {
        definition_key(d) == name.to_uppercase()
            || d.get("displayName").and_then(Value::as_str) == Some(name)
    });
    let field = |key| definition.and_then(|d| d.get(key));
    let points = field("points").and_then(Value::as_f64).unwrap_or(0.0) as i64;
    json!({
        "name": name,
        "displayName": field("displayName").and_then(Value::as_str).unwrap_or(name),
        "description": field("description"),
        "achievementIcon": field("icon"),
        "points": points,
        "isRare": points != 0 && is_rare(points),
        "unlockTime": unlocked_at,
    })
}

fn item(souvenir: &Souvenir, definitions: &[Value], game_icon: Option<&str>) -> Value {
    let (shop, object_id) = souvenir.game.split_once(':').unwrap_or_default();
    let path = souvenir.path.to_string_lossy();
    let achievements: Vec<Value> = souvenir
        .achievements
        .iter()
        .map(|name| achievement(name, definitions, souvenir.captured_at))
        .collect();
    json!({
        "id": path,
        "imageUrl": path,
        "shop": shop,
        "objectId": object_id,
        "gameId": souvenir.game,
        "gameTitle": souvenir.title,
        "gameIconUrl": game_icon,
        "primaryAchievementName": souvenir.achievements.first(),
        "achievements": achievements,
    })
}

fn order(items: &mut [Value], sort: &str) {
    let time = |item: &Value| millis_of(primary(item).get("unlockTime"));
    match sort {
        "oldest" => items.sort_by_key(time),
        "rare" => items
            .sort_by_key(|item| std::cmp::Reverse((primary(item)["points"].as_i64(), time(item)))),
        _ => items.sort_by_key(|item| std::cmp::Reverse(time(item))),
    }
}

fn items(sort: &str) -> Vec<Value> {
    let (api, db) = (app::api(), app::db());
    let mut catalogues: HashMap<String, Vec<Value>> = HashMap::new();
    let mut items: Vec<Value> = local_profile::souvenirs(&db)
        .iter()
        .map(|souvenir| {
            let definitions = catalogues.entry(souvenir.game.clone()).or_insert_with(|| {
                let (shop, object_id) = souvenir.game.split_once(':').unwrap_or_default();
                game_achievement_data(&api, &db, memory(), shop, object_id, true)
                    .unwrap_or_default()
            });
            let game = db.get_in::<Value>(keys::GAMES, &souvenir.game);
            let icon = game.as_ref().and_then(|game| {
                ["customIconUrl", "iconUrl"]
                    .iter()
                    .filter_map(|key| game.get(key)?.as_str())
                    .find(|url| !url.is_empty())
            });
            item(souvenir, definitions, icon)
        })
        .collect();
    order(&mut items, sort);
    items
}

impl ProfilePage {
    pub(super) fn load_local_souvenirs(&mut self, cx: &mut gpui::Context<Self>) {
        let (sort, request) = (self.souvenirs.sort, self.souvenirs.request);
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "local-souvenirs",
            move || items(sort),
            move |items, cx| {
                let _ = weak.update(cx, |page, cx| {
                    let s = &mut page.souvenirs;
                    if s.request != request {
                        return;
                    }
                    s.loading = false;
                    s.total = items.len() as i64;
                    s.items = items;
                    page.open_requested_souvenir(cx);
                    cx.notify();
                });
            },
        );
    }

    pub(super) fn confirm_delete_local(&mut self, id: String, cx: &mut gpui::Context<Self>) {
        let weak = cx.entity().downgrade();
        crate::components::modal::confirm(
            crate::components::modal::Confirm::new(
                tr("user_profile.delete_souvenir_modal_title"),
                tr("user_profile.delete_souvenir_modal_description"),
                tr("user_profile.delete_souvenir_modal_delete_button"),
                tr("user_profile.delete_souvenir_modal_cancel_button"),
                true,
                move |_, cx| {
                    let _ = weak.update(cx, |page, cx| {
                        local_profile::remove_souvenir(&app::db(), &PathBuf::from(&id));
                        page.souvenirs.items.retain(|i| text(i, "id") != id);
                        page.souvenirs.total = page.souvenirs.items.len() as i64;
                        page.close_souvenir(cx);
                    });
                },
            ),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn souvenir(name: &str, captured_at: i64) -> Souvenir {
        Souvenir {
            game: keys::game("steam", "1"),
            title: "Game".into(),
            achievements: vec![name.into()],
            path: PathBuf::from(format!("/shots/{captured_at}.png")),
            captured_at,
        }
    }

    proptest! {
        #[test]
        fn a_kept_name_finds_its_icon(
            name in "[A-Z_]{1,16}",
            display in "[a-z ]{1,24}",
            points in 0i64..500,
            by_display_name in any::<bool>(),
        ) {
            let definitions = [json!({
                "name": name, "displayName": display, "icon": "i.png", "points": points,
            })];
            let kept = if by_display_name { &display } else { &name };
            let item = item(&souvenir(kept, 5), &definitions, None);
            let shown = primary(&item);
            prop_assert_eq!(&shown["achievementIcon"], "i.png");
            prop_assert_eq!(&shown["displayName"], &display);
            prop_assert_eq!(millis_of(shown.get("unlockTime")), 5);
        }

        #[test]
        fn sorting_keeps_every_souvenir(times in prop::collection::vec(0i64..1000, 0..20)) {
            let mut items: Vec<Value> =
                times.iter().map(|t| item(&souvenir("A", *t), &[], None)).collect();
            let mut expected = times.clone();
            expected.sort_unstable();
            for sort in ["oldest", "recent"] {
                order(&mut items, sort);
                let got: Vec<i64> = items
                    .iter()
                    .map(|i| millis_of(primary(i).get("unlockTime")))
                    .collect();
                prop_assert_eq!(&got, &expected);
                expected.reverse();
            }
        }
    }
}
