use hydra_bp_nav::{FocusDirection, FocusOverrideTarget, FocusOverrides};

pub struct FocusRows {
    rows: Vec<Vec<String>>,
    top: FocusOverrideTarget,
}

impl FocusRows {
    pub fn new<T: Into<String>>(rows: Vec<Vec<T>>, top: FocusOverrideTarget) -> Self {
        let rows = rows
            .into_iter()
            .filter(|row| !row.is_empty())
            .map(|row| row.into_iter().map(Into::into).collect())
            .collect();
        FocusRows { rows, top }
    }

    pub fn overrides(&self, id: &str) -> FocusOverrides {
        let at = |row: usize, column: usize| {
            let row = &self.rows[row];
            FocusOverrideTarget::item(&row[column.min(row.len() - 1)])
        };
        let Some((row, column)) = self
            .rows
            .iter()
            .enumerate()
            .find_map(|(r, ids)| Some((r, ids.iter().position(|i| i == id)?)))
        else {
            return FocusOverrides::new();
        };
        let up = match row {
            0 => self.top.clone(),
            _ => at(row - 1, column),
        };
        let down = if row + 1 < self.rows.len() {
            at(row + 1, column)
        } else {
            FocusOverrideTarget::Block
        };
        let mut overrides = FocusOverrides::new()
            .with(FocusDirection::Up, up)
            .with(FocusDirection::Down, down);
        if column > 0 {
            overrides = overrides.with(FocusDirection::Left, at(row, column - 1));
        }
        if column + 1 < self.rows[row].len() {
            overrides = overrides.with(FocusDirection::Right, at(row, column + 1));
        }
        overrides
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn target(overrides: &FocusOverrides, direction: FocusDirection) -> Option<String> {
        match overrides.get(direction)? {
            FocusOverrideTarget::Item { item_id, .. } => Some(item_id.clone()),
            _ => None,
        }
    }

    proptest! {
        #[test]
        fn every_row_can_be_left_up_and_down(
            sizes in prop::collection::vec(0usize..4, 1..9), row in 0usize..9, column in 0usize..4,
        ) {
            let ids: Vec<Vec<String>> = sizes.iter().enumerate()
                .map(|(r, n)| (0..*n).map(|c| format!("{r}-{c}")).collect())
                .collect();
            let full: Vec<&Vec<String>> = ids.iter().filter(|r| !r.is_empty()).collect();
            prop_assume!(!full.is_empty());
            let start = full[row % full.len()];
            let start = &start[column % start.len()];
            let rows = FocusRows::new(ids.clone(), FocusOverrideTarget::item("top"));
            for (direction, end) in [
                (FocusDirection::Down, full.last().unwrap().as_slice()),
                (FocusDirection::Up, &["top".to_string()]),
            ] {
                let mut at = start.clone();
                for _ in 0..=sizes.len() {
                    match target(&rows.overrides(&at), direction) {
                        Some(next) => at = next,
                        None => break,
                    }
                }
                prop_assert!(end.contains(&at), "{:?} from {} ends at {}", direction, start, at);
            }
        }
    }
}
