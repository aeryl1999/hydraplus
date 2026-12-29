use gpui::SharedString;
use hydra_cloud_save::local::{GameSettings, Keep, Settings};

use super::keep::{self, ALL, CUSTOM, PRESETS};
use super::panel::{TIMERS, timer_label};
use crate::app::tr;

fn with_current(values: &[u32], current: u32) -> Vec<u32> {
    let mut values = values.to_vec();
    if !values.contains(&current) {
        values.push(current);
        values.sort_unstable();
    }
    values
}

pub fn timers(current: u32) -> Vec<(String, SharedString)> {
    with_current(&TIMERS, current)
        .into_iter()
        .map(|n| (n.to_string(), timer_label(n)))
        .collect()
}

pub fn keeps(keep: &Keep) -> (&'static str, Vec<(String, SharedString)>) {
    let current = keep::preset(keep);
    let names = PRESETS
        .iter()
        .map(|(name, _)| *name)
        .chain([ALL])
        .chain((current == CUSTOM).then_some(CUSTOM))
        .map(|name| (name.to_string(), keep::preset_name(name)))
        .collect();
    (current, names)
}

pub fn keep_named(name: &str) -> Option<Keep> {
    if name == ALL {
        return Some(Keep::ALL);
    }
    PRESETS.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

pub const GLOBAL: &str = "";

fn global(name: SharedString) -> (String, SharedString) {
    let label = format!("{name} {}", tr("saves.global_default"));
    (GLOBAL.to_string(), label.into())
}

pub fn game_timers(
    settings: &Settings,
    own: &GameSettings,
) -> (String, Vec<(String, SharedString)>) {
    let mut choices = vec![global(timer_label(settings.timer))];
    choices.extend(timers(own.timer.unwrap_or(settings.timer)));
    let value = own
        .timer
        .map_or_else(|| GLOBAL.to_string(), |n| n.to_string());
    (value, choices)
}

pub fn game_keeps(
    settings: &Settings,
    own: &GameSettings,
) -> (String, Vec<(String, SharedString)>) {
    let general = settings.keep();
    let mut choices = vec![global(keep::preset_name(keep::preset(&general)))];
    let Some(keep) = own.keep(settings) else {
        choices.extend(keeps(&Keep::STANDARD).1);
        return (GLOBAL.to_string(), choices);
    };
    let (value, own) = keeps(&keep);
    choices.extend(own);
    (value.to_string(), choices)
}

pub fn volumes(current: u32) -> Vec<u32> {
    let steps: Vec<u32> = (0..=100).step_by(10).collect();
    with_current(&steps, current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn the_current_value_is_always_a_choice(current in 0u32..=1440) {
            let volumes = volumes(current);
            prop_assert!(volumes.contains(&current));
            prop_assert!(volumes.is_sorted());
            prop_assert!(with_current(&TIMERS, current).contains(&current));
        }
    }

    #[test]
    fn a_chosen_preset_is_the_current_one() {
        for name in PRESETS.iter().map(|(n, _)| *n).chain([ALL]) {
            let keep = keep_named(name).unwrap();
            assert_eq!(keep::preset(&keep), name);
        }
        assert!(keep_named(CUSTOM).is_none());
    }
}
