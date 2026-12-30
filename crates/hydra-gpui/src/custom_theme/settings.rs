use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    App, AppContext, Context, Entity, Global, IntoElement, ParentElement, Render, RenderImage,
    SharedString, Styled, Window, div, prelude::*, px,
};
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::background;
use crate::app::tr;
use crate::components::checkbox::checkbox;
use crate::components::compact::{
    SliderState, bar, glyph, heading, hint, lead, mini, name, rule, slider,
};
use crate::components::modal::{self, Confirm};
use crate::components::{ButtonTheme, button};
use crate::services::{hydra_toast as toast, prefs};

const PREF: &str = "hydraPlusTheme";
const VOLUME_PREF: &str = "achievementSoundVolume";
const DIM: u32 = 45;
const BLUR: u32 = 6;
const VOLUME: u32 = 15;
const MAX_DIM: u32 = 90;
const MAX_BLUR: u32 = 30;
const PREVIEW_WIDTH: u32 = 288;
const PICTURES: [&str; 7] = ["png", "jpg", "jpeg", "webp", "avif", "gif", "bmp"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Media {
    file: PathBuf,
    name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Look {
    picture: Option<Media>,
    dim: u32,
    blur: u32,
    see_through: bool,
    sound: Option<Media>,
    #[serde(skip)]
    volume: u32,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            picture: None,
            dim: DIM,
            blur: BLUR,
            see_through: true,
            sound: None,
            volume: VOLUME,
        }
    }
}

impl Look {
    fn read(prefs: &Map<String, Value>) -> Self {
        let mut look: Look = prefs
            .get(PREF)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        look.dim = look.dim.min(MAX_DIM);
        look.blur = look.blur.min(MAX_BLUR);
        look.volume = prefs
            .get(VOLUME_PREF)
            .and_then(Value::as_f64)
            .map_or(VOLUME, |v| (v * 100.0).round().clamp(0.0, 100.0) as u32);
        look
    }

    fn write(&self) -> Map<String, Value> {
        Map::from_iter([
            (PREF.to_string(), json!(self)),
            (VOLUME_PREF.to_string(), json!(self.volume as f64 / 100.0)),
        ])
    }

    fn show(&self, cx: &mut App) {
        background::apply(
            self.picture.as_ref().map(|p| p.file.clone()),
            self.blur,
            self.dim,
            self.see_through,
            cx,
        );
    }
}

pub fn init(cx: &mut App) {
    let look = Look::read(&prefs::get());
    if look.picture.is_some() {
        look.show(cx);
    }
}

pub fn sound() -> Option<PathBuf> {
    Look::read(&prefs::get())
        .sound
        .map(|s| s.file)
        .filter(|f| f.is_file())
}

pub const SOUNDS: &[&str] = &hydra_theme::store::SOUND_FORMATS;

pub fn sound_name() -> Option<String> {
    Look::read(&prefs::get()).sound.map(|s| s.name)
}

pub fn volume() -> u32 {
    Look::read(&prefs::get()).volume
}

pub fn set_volume(volume: u32, cx: &mut App) {
    let patch = Map::from_iter([(VOLUME_PREF.to_string(), json!(volume as f64 / 100.0))]);
    saved_elsewhere(patch, cx);
}

pub fn set_sound(file: Option<PathBuf>, cx: &mut App) {
    let Some(folder) = folder() else { return };
    let media = file.map(|file| Media {
        name: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        file,
    });
    let kept_in = folder.clone();
    crate::ui_thread::spawn_local(
        cx,
        move || {
            if let Some(media) = &media
                && hydra_media::sound::load(&media.file).is_err()
            {
                return Err("custom_theme.open_failed");
            }
            keep(media, "sound", &kept_in).map_err(|error| {
                log::warn!("custom theme: couldn't save: {error}");
                "custom_theme.save_failed"
            })
        },
        move |sound, cx| match sound {
            Ok(sound) => {
                let mut look = Look::read(&prefs::get());
                look.sound = sound;
                saved_elsewhere(look.write(), cx);
                std::thread::spawn(move || tidy(&look, &folder));
            }
            Err(key) => toast::error(tr(key), cx),
        },
    );
}

fn saved_elsewhere(patch: Map<String, Value>, cx: &mut App) {
    prefs::update(patch, cx);
    if !is_dirty(cx) {
        opened(cx);
    }
    cx.refresh_windows();
}

fn folder() -> Option<PathBuf> {
    hydra_db::paths::native_user_data().map(|d| d.join("custom-theme"))
}

fn keep(media: Option<Media>, kind: &str, folder: &Path) -> std::io::Result<Option<Media>> {
    let Some(media) = media else { return Ok(None) };
    if media.file.starts_with(folder) {
        return Ok(Some(media));
    }
    std::fs::create_dir_all(folder)?;
    let extension = media
        .file
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let stamp = chrono::Utc::now().timestamp_millis();
    let file = folder.join(format!("{kind}-{stamp}.{extension}"));
    std::fs::copy(&media.file, &file)?;
    Ok(Some(Media { file, ..media }))
}

fn tidy(look: &Look, folder: &Path) {
    let used = |file: &Path| {
        [&look.picture, &look.sound]
            .into_iter()
            .flatten()
            .any(|m| m.file == file)
    };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if !used(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[derive(Default)]
pub struct CustomTheme {
    saved: Look,
    draft: Look,
    saving: bool,
    small: Option<(PathBuf, RgbaImage)>,
    preview: Option<(PathBuf, u32, Arc<RenderImage>)>,
    dim: SliderState,
    blur: SliderState,
    volume: SliderState,
}

struct PageGlobal(Entity<CustomTheme>);
impl Global for PageGlobal {}

pub fn entity(cx: &mut App) -> Entity<CustomTheme> {
    if let Some(page) = cx.try_global::<PageGlobal>() {
        return page.0.clone();
    }
    let page = cx.new(|_| CustomTheme::default());
    cx.set_global(PageGlobal(page.clone()));
    page
}

pub fn opened(cx: &mut App) {
    entity(cx).update(cx, |page, cx| {
        if !page.saving {
            page.saved = Look::read(&prefs::get());
            page.draft = page.saved.clone();
            page.load_small(cx);
        }
        cx.notify();
    });
}

pub fn is_dirty(cx: &App) -> bool {
    cx.try_global::<PageGlobal>()
        .is_some_and(|p| p.0.read(cx).dirty())
}

pub fn discard(cx: &mut App) {
    if is_dirty(cx) {
        entity(cx).update(cx, |page, cx| page.cancel(cx));
    }
}

pub fn ask_to_keep(then: impl FnOnce(&mut Window, &mut App) + 'static, cx: &mut App) {
    let then = std::rc::Rc::new(std::cell::RefCell::new(Some(then)));
    let leave = move |window: &mut Window, cx: &mut App| {
        if let Some(then) = then.borrow_mut().take() {
            then(window, cx);
        }
    };
    let after_save = leave.clone();
    let mut question = Confirm::new(
        tr("custom_theme.keep_title"),
        tr("custom_theme.keep_text"),
        tr("custom_theme.save"),
        tr("custom_theme.go_back"),
        false,
        move |window, cx| {
            let window = window.window_handle();
            entity(cx).update(cx, |page, cx| {
                page.save(
                    move |cx| {
                        let _ = window.update(cx, |_, window, cx| after_save(window, cx));
                    },
                    cx,
                )
            });
        },
    );
    question.other = Some((
        tr("custom_theme.discard"),
        Box::new(move |window, cx| {
            entity(cx).update(cx, |page, cx| page.cancel(cx));
            leave(window, cx);
        }),
    ));
    modal::confirm(question, cx);
}

enum Slot {
    Picture,
    Sound,
}

impl CustomTheme {
    fn dirty(&self) -> bool {
        self.draft != self.saved
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.load_small(cx);
        cx.notify();
    }

    fn save(&mut self, then: impl FnOnce(&mut App) + 'static, cx: &mut Context<Self>) {
        let Some(folder) = folder().filter(|_| !self.saving) else {
            return;
        };
        self.saving = true;
        cx.notify();
        let mut look = self.draft.clone();
        let page = cx.entity().downgrade();
        let kept_in = folder.clone();
        crate::ui_thread::spawn_local(
            cx,
            move || -> std::io::Result<Look> {
                look.picture = keep(look.picture, "background", &kept_in)?;
                look.sound = keep(look.sound, "sound", &kept_in)?;
                Ok(look)
            },
            move |look, cx| {
                let saved = page.update(cx, |page, cx| {
                    page.saving = false;
                    cx.notify();
                    match look {
                        Ok(look) => {
                            page.saved = look.clone();
                            page.draft = look.clone();
                            page.load_small(cx);
                            Some(look)
                        }
                        Err(error) => {
                            log::warn!("custom theme: couldn't save: {error}");
                            None
                        }
                    }
                });
                let Ok(Some(look)) = saved else {
                    toast::error(tr("custom_theme.save_failed"), cx);
                    return;
                };
                prefs::update(look.write(), cx);
                look.show(cx);
                std::thread::spawn(move || tidy(&look, &folder));
                then(cx);
            },
        );
    }

    fn change(&mut self, change: impl FnOnce(&mut Look), cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let before = self.draft.clone();
        change(&mut self.draft);
        if self.draft != before {
            cx.notify();
        }
    }

    fn load_small(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.draft.picture.as_ref().map(|p| p.file.clone()) else {
            self.small = None;
            return;
        };
        if self.small.as_ref().is_some_and(|(f, _)| *f == file) {
            return;
        }
        let page = cx.entity().downgrade();
        let read = file.clone();
        crate::ui_thread::spawn_local(
            cx,
            move || background::open(&read, PREVIEW_WIDTH),
            move |small, cx| {
                let _ = page.update(cx, |page, cx| {
                    if page.draft.picture.as_ref().is_some_and(|p| p.file == file) {
                        page.small = small.map(|s| (file, s));
                        cx.notify();
                    }
                });
            },
        );
    }

    fn pick(&mut self, slot: Slot, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let formats: Vec<&str> = match slot {
            Slot::Picture => PICTURES.to_vec(),
            Slot::Sound => hydra_theme::store::SOUND_FORMATS.to_vec(),
        };
        let kind = tr(match slot {
            Slot::Picture => "custom_theme.picture",
            Slot::Sound => "custom_theme.sound",
        });
        let is_picture = matches!(slot, Slot::Picture);
        crate::ui_thread::spawn_local(
            cx,
            move || {
                let file =
                    crate::saves::picker(None, |d| d.add_filter(kind, &formats).pick_file())?;
                let small = is_picture
                    .then(|| background::open(&file, PREVIEW_WIDTH))
                    .flatten();
                let works =
                    small.is_some() || (!is_picture && hydra_media::sound::load(&file).is_ok());
                Some((file, small, works))
            },
            move |picked, cx| {
                let Some((file, small, works)) = picked else {
                    return;
                };
                if !works {
                    toast::error(tr("custom_theme.open_failed"), cx);
                    return;
                }
                let name = file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let _ = page.update(cx, |page, cx| {
                    if let Some(small) = small {
                        page.small = Some((file.clone(), small));
                    }
                    let media = Some(Media { file, name });
                    page.change(
                        |look| match slot {
                            Slot::Picture => look.picture = media,
                            Slot::Sound => look.sound = media,
                        },
                        cx,
                    );
                });
            },
        );
    }

    fn preview_image(&mut self, window: &mut Window) -> Option<Arc<RenderImage>> {
        let blur = self.draft.blur;
        let wanted = self.small.as_ref().map(|(file, _)| file);
        if self
            .preview
            .as_ref()
            .is_some_and(|(file, b, _)| Some(file) != wanted || *b != blur)
            && let Some((_, _, old)) = self.preview.take()
        {
            let _ = window.drop_image(old);
        }
        if self.preview.is_none()
            && let Some((file, small)) = &self.small
        {
            let image = crate::images::render_image(background::blurred(small, blur));
            self.preview = Some((file.clone(), blur, image));
        }
        self.preview.as_ref().map(|(_, _, image)| image.clone())
    }

    pub fn title_buttons(&self, cx: &mut App) -> Option<gpui::Div> {
        if !self.dirty() {
            return None;
        }
        let page = entity(cx);
        let cancel = page.clone();
        Some(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    button("custom-theme-cancel", ButtonTheme::Outline)
                        .small(true)
                        .glyph("x", 14.)
                        .label(tr("custom_theme.cancel"))
                        .disabled(self.saving)
                        .on_click(move |_, _, cx| cancel.update(cx, |p, cx| p.cancel(cx))),
                )
                .child(
                    button("custom-theme-save", ButtonTheme::Primary)
                        .small(true)
                        .glyph("check", 14.)
                        .label(tr("custom_theme.save"))
                        .disabled(self.saving)
                        .on_click(move |_, _, cx| page.update(cx, |p, cx| p.save(|_| {}, cx))),
                ),
        )
    }
}

impl Render for CustomTheme {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let image = self.preview_image(window);
        let look = self.draft.clone();
        let page = cx.entity();
        let act = |f: fn(&mut Self, &mut Context<Self>)| {
            let page = page.clone();
            move |_: &mut Window, cx: &mut App| page.update(cx, f)
        };
        let slide = |f: fn(&mut Look, f32)| {
            let page = page.clone();
            move |at: f32, cx: &mut App| page.update(cx, |p, cx| p.change(|look| f(look, at), cx))
        };
        let reset = |id: &'static str, title, moved: bool, f| {
            div()
                .size(px(28.))
                .flex_none()
                .when(moved, |d| d.child(mini(id, "undo", title, act(f))))
        };
        let number = |text: String| div().w(px(34.)).flex_none().text_size(px(12.)).child(text);
        let choose = || {
            let pick = act(|p, cx| p.pick(Slot::Picture, cx));
            button("custom-theme-picture", ButtonTheme::Outline)
                .small(true)
                .glyph("file-directory", 14.)
                .label(tr("custom_theme.choose_picture"))
                .on_click(move |_, window, cx| pick(window, cx))
        };
        let pick_sound = act(|p, cx| p.pick(Slot::Sound, cx));
        let picture = match &look.picture {
            None => bar()
                .child(lead("image"))
                .child(name(tr("custom_theme.no_picture")))
                .child(choose()),
            Some(media) => {
                let panel = background::preview_panel(look.see_through);
                let preview = div()
                    .relative()
                    .w(px(144.))
                    .h(px(81.))
                    .flex_none()
                    .rounded(px(5.))
                    .overflow_hidden()
                    .children(image.map(|image| background::picture(image, look.dim)))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(5.))
                            .bg(panel),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(5.))
                            .left_0()
                            .bottom_0()
                            .w(px(28.))
                            .bg(panel),
                    );
                let sliders = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(tr("custom_theme.dim"))
                    .child(slider(
                        "custom-theme-dim",
                        &self.dim,
                        look.dim as f32 / MAX_DIM as f32,
                        100.,
                        slide(|look, at| look.dim = (at * MAX_DIM as f32).round() as u32),
                    ))
                    .child(number(format!("{}%", look.dim)))
                    .child(tr("custom_theme.blur"))
                    .child(slider(
                        "custom-theme-blur",
                        &self.blur,
                        look.blur as f32 / MAX_BLUR as f32,
                        100.,
                        slide(|look, at| look.blur = (at * MAX_BLUR as f32).round() as u32),
                    ))
                    .child(number(format!("{} px", look.blur)))
                    .child(reset(
                        "custom-theme-reset-look",
                        tr("custom_theme.reset_look"),
                        (look.dim, look.blur) != (DIM, BLUR),
                        |p, cx| p.change(|look| (look.dim, look.blur) = (DIM, BLUR), cx),
                    ))
                    .child(div().flex_1())
                    .child(crate::components::title_tip::title(
                        checkbox(
                            "custom-theme-see-through",
                            look.see_through,
                            tr("custom_theme.see_through"),
                            false,
                        )
                        .on_click(cx.listener(|p: &mut Self, _, _, cx| {
                            p.change(|look| look.see_through = !look.see_through, cx)
                        })),
                        tr("custom_theme.see_through_title"),
                    ));
                bar().py(px(4.)).gap(px(12.)).child(preview).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pr(px(4.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(name(media.name.clone()))
                                .child(choose())
                                .child(mini(
                                    "custom-theme-picture-remove",
                                    "trash-14",
                                    tr("custom_theme.remove"),
                                    act(|p, cx| {
                                        p.small = None;
                                        p.change(|look| look.picture = None, cx)
                                    }),
                                )),
                        )
                        .child(sliders),
                )
            }
        };
        let sound_name: SharedString = match &look.sound {
            Some(sound) => sound.name.clone().into(),
            None => tr("custom_theme.default_sound"),
        };
        let sound = bar()
            .flex_wrap()
            .py(px(4.))
            .child(mini(
                "custom-theme-play",
                "play-fill",
                tr("custom_theme.play"),
                act(|p, _| {
                    let look = &p.draft;
                    crate::services::achievements::play_sound_as(
                        look.sound.as_ref().map(|s| s.file.clone()),
                        look.volume as f32 / 100.0,
                    )
                }),
            ))
            .child(name(sound_name).min_w(px(90.)))
            .child(glyph("unmute"))
            .child(slider(
                "custom-theme-volume",
                &self.volume,
                look.volume as f32 / 100.0,
                56.,
                slide(|look, at| look.volume = (at * 100.0).round() as u32),
            ))
            .child(number(format!("{}%", look.volume)))
            .child(reset(
                "custom-theme-reset-volume",
                tr("custom_theme.reset_volume"),
                look.volume != VOLUME,
                |p, cx| p.change(|look| look.volume = VOLUME, cx),
            ))
            .child(
                button("custom-theme-sound", ButtonTheme::Outline)
                    .small(true)
                    .glyph("file-directory", 14.)
                    .label(tr("custom_theme.choose_sound"))
                    .on_click(move |_, window, cx| pick_sound(window, cx)),
            )
            .when(look.sound.is_some(), |d| {
                d.child(mini(
                    "custom-theme-sound-remove",
                    "trash-14",
                    tr("custom_theme.remove"),
                    act(|p, cx| p.change(|look| look.sound = None, cx)),
                ))
            });
        div()
            .flex()
            .flex_col()
            .child(heading(tr("custom_theme.background")))
            .child(picture)
            .child(hint(tr("custom_theme.background_text")))
            .child(rule())
            .child(heading(tr("custom_theme.sound")))
            .child(sound)
            .child(hint(tr("custom_theme.sound_text")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn media() -> impl Strategy<Value = Option<Media>> {
        prop::option::of(
            ("[a-z]{1,8}", "[ -~]{0,20}").prop_map(|(file, name)| Media {
                file: file.into(),
                name,
            }),
        )
    }

    proptest! {
        #[test]
        fn a_saved_look_reads_back(
            picture in media(), sound in media(), dim in 0..=MAX_DIM, blur in 0..=MAX_BLUR,
            see_through: bool, volume in 0u32..=100,
        ) {
            let look = Look { picture, dim, blur, see_through, sound, volume };
            prop_assert_eq!(Look::read(&look.write()), look);
        }
    }

    #[test]
    fn saving_keeps_a_copy_and_drops_the_old_one() {
        let dir = std::env::temp_dir().join(format!("hydra-custom-theme-{}", std::process::id()));
        let (from, folder) = (dir.join("from"), dir.join("kept"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("background-1.png"), "old").unwrap();
        std::fs::write(from.join("Lake.PNG"), "new").unwrap();
        let picked = Media {
            file: from.join("Lake.PNG"),
            name: "Lake.PNG".into(),
        };
        let kept = keep(Some(picked), "background", &folder).unwrap().unwrap();
        assert_eq!(kept.name, "Lake.PNG");
        assert_eq!(std::fs::read(&kept.file).unwrap(), b"new");
        assert_eq!(
            keep(Some(kept.clone()), "background", &folder).unwrap(),
            Some(kept.clone())
        );
        tidy(
            &Look {
                picture: Some(kept.clone()),
                ..Look::default()
            },
            &folder,
        );
        let left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(left, [kept.file]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
