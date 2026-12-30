use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Key {
    line: String,
    id: String,
    meta: Vec<String>,
    values: Vec<(String, String)>,
    names: HashMap<String, usize>,
}

impl Key {
    fn new(line: &str) -> Self {
        let path = line.rfind(']').map_or(line, |end| &line[..end]);
        Key {
            line: line.to_string(),
            id: path.to_lowercase(),
            ..Key::default()
        }
    }

    fn set(&mut self, name: String, raw: String) {
        match self.names.get(&name) {
            Some(&at) => self.values[at].1 = raw,
            None => {
                self.names.insert(name.clone(), self.values.len());
                self.values.push((name, raw));
            }
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.names.get(name).map(|&at| self.values[at].1.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    header: String,
    keys: Vec<Key>,
    ids: HashMap<String, usize>,
}

fn name_of(line: &str) -> String {
    if line.starts_with('@') {
        return "@".into();
    }
    let mut escaped = false;
    for (at, character) in line.char_indices().skip(1) {
        match character {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return line[..=at].to_lowercase(),
            _ => {}
        }
    }
    line.to_lowercase()
}

fn data(raw: &str, name: &str) -> String {
    let skip = if name == "@" { 1 } else { name.len() };
    raw.get(skip..).unwrap_or(raw).to_string()
}

impl Registry {
    pub fn parse(text: &str) -> Self {
        let mut registry = Registry::default();
        let mut current = None;
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line.starts_with('[') {
                current = Some(registry.key(Key::new(line)));
                continue;
            }
            let Some(at) = current else {
                registry.header.push_str(line);
                registry.header.push('\n');
                continue;
            };
            let key = &mut registry.keys[at];
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                key.meta.push(line.to_string());
                continue;
            }
            let mut raw = line.to_string();
            while raw.ends_with('\\') {
                let Some(next) = lines.next() else { break };
                raw.push('\n');
                raw.push_str(next);
            }
            key.set(name_of(line), raw);
        }
        registry
    }

    fn key(&mut self, key: Key) -> usize {
        if let Some(&at) = self.ids.get(&key.id) {
            return at;
        }
        self.ids.insert(key.id.clone(), self.keys.len());
        self.keys.push(key);
        self.keys.len() - 1
    }

    fn find(&self, id: &str) -> Option<&Key> {
        self.ids.get(id).map(|&at| &self.keys[at])
    }

    pub fn diff(&self, base: &Registry) -> Registry {
        let mut patch = Registry {
            header: self.header.clone(),
            ..Registry::default()
        };
        for key in &self.keys {
            let original = base.find(&key.id);
            let mut changed = Key {
                values: Vec::new(),
                names: HashMap::new(),
                ..key.clone()
            };
            for (name, raw) in &key.values {
                let before = original.and_then(|original| original.get(name));
                if before.map(|before| data(before, name)) != Some(data(raw, name)) {
                    changed.set(name.clone(), raw.clone());
                }
            }
            if original.is_none() || !changed.values.is_empty() {
                patch.key(changed);
            }
        }
        patch
    }

    pub fn merge(&mut self, patch: &Registry) {
        if self.header.is_empty() {
            self.header = patch.header.clone();
        }
        for key in &patch.keys {
            let at = self.key(Key {
                values: Vec::new(),
                names: HashMap::new(),
                ..key.clone()
            });
            for (name, raw) in &key.values {
                self.keys[at].set(name.clone(), raw.clone());
            }
        }
    }

    pub fn values(&self) -> usize {
        self.keys.iter().map(|key| key.values.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn to_text(&self) -> String {
        let mut text = self.header.clone();
        for (at, key) in self.keys.iter().enumerate() {
            if at > 0 {
                text.push('\n');
            }
            let lines = std::iter::once(&key.line)
                .chain(&key.meta)
                .chain(key.values.iter().map(|(_, raw)| raw));
            for line in lines {
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const BASE: &str = r#"WINE REGISTRY Version 2
;; All keys relative to \\User\\S-1-5-21-0-0-0-1000

#arch=win64

[Control Panel\\Desktop] 1700000000
#time=1d9aaaaaaaaaaaa
"Wallpaper"=""
"Blob"=hex:01,02,\
  03,04

[Software\\Wine] 1700000000
@="default"
"Version"="win10"
"#;

    const USED: &str = r#"WINE REGISTRY Version 2
;; All keys relative to \\User\\S-1-5-21-0-0-0-1000

#arch=win64

[control panel\\Desktop] 1800000000
#time=1d9bbbbbbbbbbbb
"wallpaper"=""
"Blob"=hex:01,02,\
  03,05

[Software\\Wine] 1800000000
@="changed"
"Version"="win10"

[Software\\Game [Deluxe]] 1800000000
#time=1d9bbbbbbbbbbbb
"a=\"b\""=dword:00000001
"Text"="line]\n[not a key"

[Software\\Empty] 1800000000
"#;

    #[test]
    fn a_file_reads_back_as_it_was_written() {
        for text in [BASE, USED] {
            assert_eq!(Registry::parse(text).to_text(), text);
        }
        assert_eq!(Registry::parse(BASE).values(), 4);
    }

    #[test]
    fn only_what_differs_from_a_fresh_prefix_is_kept() {
        let patch = Registry::parse(USED).diff(&Registry::parse(BASE));
        let text = patch.to_text();
        assert_eq!(patch.values(), 4, "{text}");
        assert!(text.contains("\"Blob\"=hex:01,02,\\\n  03,05"), "{text}");
        assert!(text.contains("@=\"changed\""));
        assert!(text.contains("\"a=\\\"b\\\"\"=dword:00000001"));
        assert!(text.contains("[Software\\\\Empty]"));
        assert!(!text.contains("Wallpaper") && !text.contains("\"wallpaper\""));
        assert!(!text.contains("Version\"=\"win10"));
        assert!(
            Registry::parse(BASE)
                .diff(&Registry::parse(BASE))
                .is_empty()
        );
    }

    #[test]
    fn a_patch_lands_on_a_fresh_prefix_without_duplicates() {
        let base = Registry::parse(BASE);
        let patch = Registry::parse(&Registry::parse(USED).diff(&base).to_text());
        let mut fresh = base.clone();
        fresh.merge(&patch);
        let text = fresh.to_text();
        assert_eq!(text.matches("Desktop]").count(), 1, "{text}");
        assert_eq!(text.matches("\"Blob\"").count(), 1);
        assert!(text.contains("03,05"));
        assert!(text.contains("@=\"changed\""));
        assert!(text.contains("\"Wallpaper\"=\"\""));
        assert!(text.starts_with("WINE REGISTRY Version 2\n"));
        assert!(
            Registry::parse(USED)
                .diff(&Registry::parse(&text))
                .is_empty()
        );
    }

    fn hive() -> impl Strategy<Value = String> {
        let value = ("[a-cA-C\\]=]{1,3}", "[a-z\\[ ]{0,4}");
        let key = ("[a-cA-C]{1,2}", proptest::collection::vec(value, 0..5));
        proptest::collection::vec(key, 0..6).prop_map(|keys| {
            let mut text = String::from("WINE REGISTRY Version 2\n");
            for (key, values) in keys {
                text.push_str(&format!("\n[Software\\\\{key}] 1\n"));
                for (name, data) in values {
                    text.push_str(&format!("\"{name}\"=\"{data}\"\n"));
                }
            }
            text
        })
    }

    proptest! {
        #[test]
        fn restoring_a_diff_leaves_nothing_of_the_used_prefix_missing(used in hive(), base in hive()) {
            let used = Registry::parse(&used);
            let base = Registry::parse(&base);
            let patch = Registry::parse(&used.diff(&base).to_text());
            let mut fresh = base.clone();
            fresh.merge(&patch);
            let restored = Registry::parse(&fresh.to_text());
            prop_assert!(used.diff(&restored).is_empty(), "{}", fresh.to_text());
        }
    }
}
