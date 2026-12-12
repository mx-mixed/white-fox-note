use crate::{App, Panel, notes, with_app};
use image::{ImageDecoder, ImageReader};
use serde::{Deserialize, Serialize};
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

fn color_hex(color: Color) -> slint::SharedString {
    format!(
        "#{:02X}{:02X}{:02X}",
        color.red(),
        color.green(),
        color.blue()
    )
    .into()
}

fn parse_hex(text: &str) -> Option<Color> {
    let trimmed = text.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some(Color::from_rgb_u8(r, g, b))
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Fit {
    Cover,
    #[default]
    Contain,
    ScaleDown,
    Stretch,
    Center,
    Tile,
    Width,
}

impl Fit {
    // Matches the order of choices in background.slint.
    const ALL: [Self; 7] = [
        Self::Cover,
        Self::Contain,
        Self::ScaleDown,
        Self::Stretch,
        Self::Center,
        Self::Tile,
        Self::Width,
    ];
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Background {
    color: [u8; 3],
    image: bool,
    path: Option<PathBuf>,
    fit: Fit,
    anchor_x: i32,
    anchor_y: i32,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            color: [222, 221, 215],
            image: false,
            path: None,
            fit: Fit::default(),
            anchor_x: 50,
            anchor_y: 50,
        }
    }
}

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

pub(super) struct Pending {
    path: PathBuf,
    result: Receiver<Result<Pixels, &'static str>>,
}

fn decode(path: &Path) -> Result<Pixels, &'static str> {
    const INVALID: &str = "无法读取图片，请检查格式或尝试较小的图片";
    let file = File::open(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => "找不到原图，请重新选择图片",
        io::ErrorKind::PermissionDenied => "没有权限读取这张图片",
        _ => INVALID,
    })?;
    if file.metadata().map_err(|_| INVALID)?.len() > 32 * 1024 * 1024 {
        return Err("请选择不超过 32 MB 的图片");
    }
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|_| INVALID)?;
    reader.limits(notes::image_limits());
    let mut decoder = reader.into_decoder().map_err(|_| INVALID)?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32 * 1024 * 1024 {
        return Err("图片尺寸超出限制");
    }
    let orientation = decoder.orientation().map_err(|_| INVALID)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
    image.apply_orientation(orientation);
    let pixels = image.into_rgba8();
    Ok(Pixels::clone_from_slice(
        pixels.as_raw(),
        pixels.width(),
        pixels.height(),
    ))
}

pub(super) fn connect(panel: &Panel) {
    panel.on_background_source(|image| {
        with_app(|app| {
            if app.prefs.background.image != image {
                app.prefs.background.image = image;
                app.load_background();
                app.save_background();
            }
        })
    });
    panel.on_background_preset(|color| {
        with_app(|app| {
            app.prefs.background.color = [color.red(), color.green(), color.blue()];
            app.save_background();
        })
    });
    // These callbacks run while editing a local draft, without borrowing App
    // or starting a nested native dialog loop on Slint's event thread.
    panel.on_format_color(color_hex);
    panel.on_parse_color(|text| parse_hex(&text).unwrap_or_default());
    panel.on_background_browse(|| with_app(App::pick_photo));
    panel.on_preview_anchor(|x, y| with_app(|app| app.position_wallpaper(x, y)));
    panel.on_cancel_anchor(|| with_app(App::cancel_anchor_preview));
    panel.on_save_anchor(|x, y| {
        with_app(|app| {
            app.prefs.background.anchor_x = x.clamp(0, 100);
            app.prefs.background.anchor_y = y.clamp(0, 100);
            app.panel.set_picking_anchor(false);
            app.save_background();
        })
    });
    panel.on_background_mode(|index| {
        with_app(|app| {
            if let Some(fit) = Fit::ALL.get(index as usize) {
                app.prefs.background.fit = *fit;
                app.save_background();
            }
        })
    });
    panel.on_background_reset(|| {
        with_app(|app| {
            app.prefs.background = Background::default();
            app.load_background();
            app.save_background();
        })
    });
}

impl App {
    fn position_wallpaper(&self, x: i32, y: i32) {
        self.sidebar.set_wallpaper_anchor_x(x.clamp(0, 100));
        self.sidebar.set_wallpaper_anchor_y(y.clamp(0, 100));
    }

    pub(super) fn cancel_anchor_preview(&mut self) {
        if self.panel.get_picking_anchor() {
            let bg = &self.prefs.background;
            self.position_wallpaper(bg.anchor_x, bg.anchor_y);
            self.panel.set_picking_anchor(false);
        }
    }

    fn set_photo(&self, image: Image) {
        // Slint images share the decoded pixels between the two windows.
        self.panel.set_background_photo(image.clone());
        self.sidebar.set_wallpaper(image);
    }

    fn sync_background(&self) {
        let bg = &self.prefs.background;
        let [r, g, b] = bg.color;
        let color = Color::from_rgb_u8(r, g, b);
        let dark = 299 * r as u32 + 587 * g as u32 + 114 * (b as u32) < 135000;
        self.sidebar.set_wallpaper_color(color);
        self.sidebar.set_wallpaper_dark(dark);
        self.sidebar.set_wallpaper_fit(bg.fit as i32);
        self.position_wallpaper(bg.anchor_x, bg.anchor_y);
        self.panel
            .set_background_anchor_x(bg.anchor_x.clamp(0, 100));
        self.panel
            .set_background_anchor_y(bg.anchor_y.clamp(0, 100));
        self.panel.set_background_color_value(color);
        self.panel.set_background_hex(color_hex(color));
        self.panel.set_background_dark(dark);
        self.panel.set_background_image(bg.image);
        self.panel.set_background_fit(bg.fit as i32);
        let name = bg
            .path
            .as_deref()
            .and_then(Path::file_name)
            .unwrap_or_default();
        self.panel
            .set_background_name(name.to_string_lossy().as_ref().into());
    }

    fn save_background(&self) {
        self.sync_background();
        if self.write_preferences().is_err() {
            self.panel
                .set_background_error("无法保存背景设置，请检查配置目录权限".into());
        }
    }

    pub(super) fn load_background(&mut self) {
        self.sync_background();
        self.background_load = None;
        self.panel.set_background_loading(false);
        self.panel.set_background_error(Default::default());
        self.set_photo(Image::default());
        if self.prefs.background.image
            && let Some(path) = self.prefs.background.path.clone()
        {
            self.start_photo(path);
        }
    }

    fn start_photo(&mut self, path: PathBuf) {
        // Dropping the old receiver prevents a late result undoing a reset or newer choice.
        let (send, result) = mpsc::channel();
        let file = path.clone();
        self.panel.set_background_error(Default::default());
        self.panel.set_background_loading(true);
        self.background_load = Some(Pending { path, result });
        std::thread::spawn(move || {
            let _ = send.send(decode(&file));
        });
    }

    pub(super) fn poll_background(&mut self) {
        let Some(pending) = &self.background_load else {
            return;
        };
        let result = match pending.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("图片加载失败"),
            Ok(result) => result,
        };
        let pending = self.background_load.take().unwrap();
        self.panel.set_background_loading(false);
        match result {
            Ok(pixels) => {
                self.set_photo(Image::from_rgba8(pixels));
                if self.prefs.background.path.as_ref() != Some(&pending.path) {
                    self.prefs.background.path = Some(pending.path);
                    self.save_background();
                }
            }
            Err(message) => self.panel.set_background_error(message.into()),
        }
    }

    fn pick_photo(&mut self) {
        let result = notes::choose_image(self.panel_handle);
        if let Some(click) = &self.click_away {
            click.take_dismissal();
        }
        match result {
            Ok(Some(path)) => self.start_photo(path),
            Ok(None) => (),
            Err(_) => self
                .panel
                .set_background_error("无法打开图片选择窗口".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        APP, Preferences,
        tests::{click, test_app},
    };
    use slint::{ComponentHandle, PhysicalSize};

    #[test]
    fn hex_input_only_accepts_opaque_rgb() {
        for (input, canonical) in [
            ("  #00aAfF ", "#00AAFF"),
            ("123456", "#123456"),
            ("#000000", "#000000"),
            ("ffffff", "#FFFFFF"),
        ] {
            assert_eq!(color_hex(parse_hex(input).unwrap()), canonical);
        }
        for invalid in [
            "",
            "#",
            "#bbb",
            "12345g",
            "+12345",
            "##112233",
            "#fff000ff",
            "汉字",
        ] {
            assert_eq!(parse_hex(invalid), None);
        }
    }

    #[test]
    fn inline_color_editor_cancels_and_commits_in_both_background_modes() {
        use slint::platform::{Key, WindowEvent};
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        app.load_background();
        connect(&app.panel);
        app.open_settings();
        let panel = app.panel.clone_strong();
        let win = panel.window();
        win.set_size(PhysicalSize::new(368, crate::SETTINGS_HEIGHT as u32));
        APP.set(Some(app));
        let key = |text: slint::SharedString| {
            win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            win.dispatch_event(WindowEvent::KeyReleased { text });
        };
        click(win, 80., 151.);
        click(win, 298., 318.);
        assert!(panel.get_picking_color());
        click(win, 184., 269.);
        click(win, 184., 162.);
        assert_eq!(panel.get_background_hex(), "#DEDDD7");
        click(win, 85., 380.);
        assert!(!panel.get_picking_color());
        assert!(!dir.path().join("preferences.json").exists());
        click(win, 110., 165.);
        assert!(panel.get_picking_color());
        click(win, 184., 269.);
        click(win, 184., 162.);
        click(win, 280., 380.);
        assert!(!panel.get_picking_color());
        let saved = || -> Preferences {
            serde_json::from_slice(&std::fs::read(dir.path().join("preferences.json")).unwrap())
                .unwrap()
        };
        let [r, g, b] = saved().background.color;
        assert!((63..=64).contains(&r) && (127..=128).contains(&g) && g == b);

        click(win, 199., 94.);
        click(win, 288., 236.);
        click(win, 298., 318.);
        assert!(panel.get_picking_color());
        click(win, 241., 317.);
        key(Key::End.into());
        for _ in 0..7 {
            key(Key::Backspace.into());
        }
        for c in ["1", "2", "a", "b"] {
            key(c.into());
        }
        click(win, 280., 380.);
        assert!(panel.get_picking_color());
        assert_eq!(saved().background.color, [r, g, b]);
        key("c".into());
        key("d".into());
        let preview = win.take_snapshot().unwrap().as_slice()[317 * 368 + 46];
        assert_eq!([preview.r, preview.g, preview.b], [18, 171, 205]);
        key(Key::Return.into());
        assert!(!panel.get_picking_color());
        assert_eq!(panel.get_background_hex(), "#12ABCD");
        assert_eq!(saved().background.color, [18, 171, 205]);
        assert!(saved().background.image);
        assert_eq!(saved().background.fit, Fit::Tile);
        click(win, 298., 318.);
        click(win, 26., 29.);
        assert!(!panel.get_picking_color() && panel.get_background_open());
        click(win, 298., 318.);
        win.take_snapshot().unwrap();
        click(win, 205., 317.);
        key(Key::Backspace.into());
        key(Key::Escape.into());
        assert!(!panel.get_picking_color() && panel.get_background_open());
        assert_eq!(panel.get_background_hex(), "#12ABCD");
        click(win, 298., 318.);
        click(win, 184., 162.);
        with_app(App::close_panel);
        with_app(App::open_settings);
        assert!(!panel.get_picking_color() && !panel.get_background_open());
        assert_eq!(saved().background.color, [18, 171, 205]);
        APP.set(None);
    }

    #[test]
    fn tall_wallpaper_keeps_the_anchor_when_the_sidebar_changes_height() {
        let directory = tempfile::tempdir().unwrap();
        let app = test_app(directory.path(), serde_json::json!({"labels":[]}));
        app.sidebar.show().unwrap();
        let bar = app.sidebar.window();
        let mut pixels = Pixels::new(216, 800);
        for (i, p) in pixels.make_mut_slice().iter_mut().enumerate() {
            *p = Rgba8Pixel {
                r: (i / 216 / 4) as u8,
                g: 0,
                b: 0,
                a: 255,
            };
        }
        app.set_photo(Image::from_rgba8(pixels));
        let sample = |fit: Fit, height: u32, anchor: i32, expected_row: u32| {
            bar.set_size(PhysicalSize::new(216, height + 65));
            app.sidebar.set_wallpaper_fit(fit as i32);
            app.position_wallpaper(50, anchor);
            let pixel = bar.take_snapshot().unwrap().as_slice()[150 * 216 + 108];
            assert!(
                pixel.r.abs_diff((expected_row / 4) as u8) <= 1 && pixel.g == 0,
                "{fit:?} height={height} y={anchor}%: {pixel:?}"
            );
        };
        for fit in [Fit::Width, Fit::Center, Fit::Cover] {
            for height in [300, 500] {
                sample(fit, height, 0, 150);
                sample(fit, height, 25, 150 + (800 - height) / 4);
                sample(fit, height, 50, 150 + (800 - height) / 2);
                sample(fit, height, 100, 150 + 800 - height);
            }
        }
        // When the whole image fits, top and bottom control the spare space.
        sample(Fit::Width, 900, 0, 150);
        sample(Fit::Width, 900, 100, 50);
        // Width determines scale, even for a very tall source.
        bar.set_size(PhysicalSize::new(108, 365));
        app.position_wallpaper(50, 100);
        let p = bar.take_snapshot().unwrap().as_slice()[150 * 108 + 55];
        assert!(p.r.abs_diff(125) <= 1 && p.g == 0, "{p:?}");
    }

    #[test]
    fn anchor_preview_and_save_are_independent_of_the_photo_file() {
        use slint::platform::{Key, WindowEvent};
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        app.prefs =
            serde_json::from_str(r#"{"background":{"image":true,"fit":"center"}}"#).unwrap();
        app.load_background();
        app.set_photo(Image::from_rgba8(Pixels::new(200, 800)));
        connect(&app.panel);
        app.open_settings();
        let sidebar = app.sidebar.clone_strong();
        let panel = app.panel.clone_strong();
        let window = panel.window();
        window.set_size(PhysicalSize::new(368, crate::SETTINGS_HEIGHT as u32));
        APP.set(Some(app));
        let at = || {
            (
                sidebar.get_wallpaper_anchor_x(),
                sidebar.get_wallpaper_anchor_y(),
            )
        };
        let saved = || -> Background {
            serde_json::from_slice::<Preferences>(
                &std::fs::read(dir.path().join("preferences.json")).unwrap(),
            )
            .unwrap()
            .background
        };
        let edit = || {
            click(window, 252., 281.);
            assert!(panel.get_picking_anchor());
        };
        click(window, 80., 151.);
        assert_eq!(at(), (50, 50));
        click(window, 70., 281.);
        assert_eq!(saved().fit, Fit::Width);
        edit();
        click(window, 305., 105.);
        assert_eq!(at(), (50, 0));
        click(window, 305., 232.);
        assert_eq!(at(), (50, 100));
        assert_eq!(saved().anchor_y, 50);
        click(window, 80., 380.);
        assert_eq!(at(), (50, 50));
        edit();
        click(window, 138., 128.);
        assert_eq!(at(), (50, 25));
        click(window, 262., 380.);
        assert!(!panel.get_picking_anchor());
        assert_eq!(saved().anchor_y, 25);
        edit();
        click(window, 305., 165.);
        assert_eq!(at(), (50, 50));
        click(window, 26., 29.);
        assert_eq!(at(), (50, 25));
        edit();
        click(window, 240., 290.);
        click(window, 118., 328.);
        assert_eq!(at(), (75, 25));
        click(window, 179., 328.);
        assert_eq!(at(), (75, 50));
        click(window, 148., 210.);
        assert_ne!(at(), (75, 50));
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Escape.into(),
        });
        assert_eq!(at(), (50, 25));
        edit();
        click(window, 305., 232.);
        with_app(App::close_panel);
        assert_eq!(at(), (50, 25));
        assert!(!panel.get_picking_anchor());
        panel.invoke_background_reset();
        assert_eq!(at(), (50, 50));
        assert_eq!(saved().anchor_y, 50);
        assert_eq!(panel.get_background_photo().size().width, 0);
        APP.set(None);
    }

    #[test]
    fn sidebar_fit_modes_preserve_crop_stretch_and_tile() {
        let directory = tempfile::tempdir().unwrap();
        let app = test_app(directory.path(), serde_json::json!({"labels":[]}));
        app.sidebar.show().unwrap();
        let bar = app.sidebar.window();
        bar.set_size(PhysicalSize::new(216, 515));
        let gray = [222, 221, 215];
        let red = [255, 0, 0];
        let blue = [0, 0, 255];
        let picture = |width, height| {
            let mut buf = Pixels::new(width, height);
            for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
                let x = i as u32 % width;
                let [r, g, b] = if (width / 4..3 * width / 4).contains(&x) {
                    blue
                } else {
                    red
                };
                *p = Rgba8Pixel { r, g, b, a: 255 };
            }
            app.sidebar.set_wallpaper(Image::from_rgba8(buf));
        };
        let sample = |mode: Fit, x: usize, y: usize, expected| {
            app.sidebar.set_wallpaper_fit(mode as i32);
            let pixel = bar.take_snapshot().unwrap().as_slice()[y * 216 + x];
            assert_eq!([pixel.r, pixel.g, pixel.b], expected, "{mode:?} at {x},{y}");
        };
        picture(40, 20);
        sample(Fit::Cover, 35, 105, blue);
        sample(Fit::Contain, 35, 105, gray);
        sample(Fit::Contain, 35, 225, red);
        sample(Fit::ScaleDown, 35, 225, gray);
        sample(Fit::ScaleDown, 108, 225, blue);
        sample(Fit::Stretch, 35, 105, red);
        sample(Fit::Center, 35, 225, gray);
        sample(Fit::Center, 108, 225, blue);
        sample(Fit::Tile, 5, 105, red);
        sample(Fit::Tile, 180, 405, blue);
        picture(432, 216);
        sample(Fit::ScaleDown, 35, 225, red);
        sample(Fit::Center, 35, 225, blue);
        app.position_wallpaper(0, 0);
        sample(Fit::Center, 35, 125, red);
        sample(Fit::Contain, 35, 105, red);
        sample(Fit::Cover, 35, 125, red);
        app.position_wallpaper(100, 100);
        sample(Fit::Center, 35, 125, gray);
        sample(Fit::Contain, 35, 105, gray);
        sample(Fit::Cover, 180, 125, red);
        sample(Fit::Stretch, 35, 105, red);
        sample(Fit::Tile, 35, 105, red);
    }

    #[test]
    fn background_settings_change_save_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        app.prefs = serde_json::from_str(r#"{"auto_hide":true}"#).unwrap();
        app.load_background();
        connect(&app.panel);
        app.open_settings();
        let panel = app.panel.clone_strong();
        let window = panel.window();
        window.set_size(PhysicalSize::new(368, crate::SETTINGS_HEIGHT as u32));
        APP.set(Some(app));
        click(window, 80., 151.);
        assert!(panel.get_background_open());
        assert_eq!(panel.get_background_hex(), "#DEDDD7");
        click(window, 323., 356.);
        assert_eq!(panel.get_background_hex(), "#33353B");
        click(window, 199., 94.);
        assert!(panel.get_background_image());
        assert_eq!(panel.get_background_fit(), Fit::Contain as i32);
        click(window, 288., 236.);
        let saved = || -> Preferences {
            serde_json::from_slice(&std::fs::read(dir.path().join("preferences.json")).unwrap())
                .unwrap()
        };
        assert_eq!(saved().background.fit, Fit::Tile);
        assert_eq!(saved().background.color, [51, 53, 59]);
        click(window, 301., 94.);
        assert!(!panel.get_background_image());
        assert_eq!(saved().background.color, [222, 221, 215]);
        assert!(saved().auto_hide);
        click(window, 26., 29.);
        assert!(!panel.get_background_open());
        APP.set(None);
    }

    #[test]
    fn invalid_or_late_photos_do_not_replace_the_current_choice() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        let photo = dir.path().join("横图.png");
        image::RgbImage::new(11, 7).save(&photo).unwrap();
        let wait = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while app.background_load.is_some() {
                app.poll_background();
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        app.prefs.background.image = true;
        app.start_photo(photo.clone());
        wait(&mut app);
        assert_eq!(app.sidebar.get_wallpaper().size().width, 11);
        let bad = dir.path().join("invalid.jpg");
        std::fs::write(&bad, b"broken").unwrap();
        app.start_photo(bad);
        wait(&mut app);
        assert!(!app.panel.get_background_error().is_empty());
        assert_eq!(app.prefs.background.path.as_ref(), Some(&photo));
        assert_eq!(app.sidebar.get_wallpaper().size().width, 11);
        std::fs::remove_file(&photo).unwrap();
        app.load_background();
        wait(&mut app);
        assert_eq!(app.sidebar.get_wallpaper().size().width, 0);
        assert!(!app.panel.get_background_error().is_empty());
        app.start_photo(photo);
        app.prefs.background = Background::default();
        app.load_background();
        assert!(app.background_load.is_none());
        assert!(app.panel.get_background_error().is_empty());
    }
}
