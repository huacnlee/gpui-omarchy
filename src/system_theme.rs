//! Omarchy's current theme is a directory (or symlink), not an OS identity flag.
use crate::Theme;
use gpui_kit::base::ThemeAppearance;
use gpui_kit::{Hsla, Rgba, rgb};
use std::{fmt, fs, path::Path};

#[cfg(not(target_family = "wasm"))]
mod watch;

#[derive(Debug)]
pub struct ThemeLoadError(String);
impl fmt::Display for ThemeLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ThemeLoadError {}

#[cfg(not(target_family = "wasm"))]
struct SystemThemeWatcher {
    _task: gpui_kit::Task<()>,
}
#[cfg(not(target_family = "wasm"))]
impl gpui_kit::Global for SystemThemeWatcher {}

pub(crate) fn stop_following(cx: &mut gpui_kit::App) {
    #[cfg(not(target_family = "wasm"))]
    if cx.try_global::<SystemThemeWatcher>().is_some() {
        cx.remove_global::<SystemThemeWatcher>();
    }
    #[cfg(target_family = "wasm")]
    let _ = cx;
}

impl Theme {
    /// Apply the system palette and follow changes until an explicit theme is applied.
    /// Native apps reload on filesystem events off the UI thread, following replaced symlinks.
    /// Does nothing in browsers, where the Omarchy filesystem is unavailable.
    pub fn follow_system(cx: &mut gpui_kit::App) {
        #[cfg(not(target_family = "wasm"))]
        Self::follow_system_from_home(std::env::var_os("HOME").map(Into::into), cx);
        #[cfg(target_family = "wasm")]
        let _ = cx;
    }

    #[cfg(not(target_family = "wasm"))]
    fn follow_system_from_home(home: Option<std::path::PathBuf>, cx: &mut gpui_kit::App) {
        stop_following(cx);
        let Some(home) = home.filter(|home| !home.as_os_str().is_empty()) else {
            Self::tokyo_night().apply(cx);
            return;
        };
        // Register before reading so a change during startup is not missed.
        let watcher = watch::PaletteWatcher::new(&home);
        let mut previous = Self::system_from_home(Some(&home));
        previous.clone().apply(cx);
        let (mut watcher, events) = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                eprintln!("Cannot watch Omarchy theme: {error}");
                return;
            }
        };
        let task = cx.spawn(async move |cx| {
            while events.recv().await.is_ok() {
                let home = home.clone();
                let (next_watcher, theme) = cx
                    .background_executor()
                    .spawn(async move {
                        watcher.refresh(&home);
                        let theme = Self::system_from_home(Some(&home));
                        (watcher, theme)
                    })
                    .await;
                watcher = next_watcher;
                if theme != previous {
                    previous = theme.clone();
                    cx.update(|cx| theme.apply_palette(cx));
                }
            }
        });
        cx.set_global(SystemThemeWatcher { _task: task });
    }

    /// Read `$HOME/.local/state/omarchy/current/theme/colors.toml`.
    /// Older installations fall back to `.config/omarchy/current` when the
    /// current state directory is absent.
    /// Missing HOME, unreadable files, and invalid palettes fall back atomically.
    pub fn system_or_default() -> Self {
        let home = std::env::var_os("HOME");
        Self::system_from_home(home.as_deref().map(Path::new))
    }

    fn system_from_home(home: Option<&Path>) -> Self {
        home.filter(|home| !home.as_os_str().is_empty())
            .and_then(|home| {
                let current = home.join(".local/state/omarchy/current");
                // An existing but unreadable/broken current theme must not revive
                // a stale legacy theme left over from an upgrade.
                let path = match fs::symlink_metadata(&current) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        home.join(".config/omarchy/current")
                    }
                    _ => current,
                };
                Self::from_current_dir(path).ok()
            })
            .unwrap_or_else(Self::tokyo_night)
    }

    /// Read an Omarchy `current` directory, including optional `theme.name`.
    pub fn from_current_dir(path: impl AsRef<Path>) -> Result<Self, ThemeLoadError> {
        let path = path.as_ref();
        let file = path.join("theme/colors.toml");
        let contents = fs::read_to_string(&file)
            .map_err(|error| ThemeLoadError(format!("{}: {error}", file.display())))?;
        let name = fs::read_to_string(path.join("theme.name"))
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Omarchy".into());
        Self::from_colors_toml(name.trim(), &contents)
    }

    /// Supports both ANSI `color0..15` and semantic Omarchy palettes.
    /// Required roles must be present. Optional surfaces derive from this palette.
    pub fn from_colors_toml(name: &str, contents: &str) -> Result<Self, ThemeLoadError> {
        let values: toml::Table =
            toml::from_str(contents).map_err(|error| ThemeLoadError(error.to_string()))?;
        let color = |keys: &[&str]| -> Result<Option<Hsla>, ThemeLoadError> {
            for key in keys {
                if let Some(value) = values.get(*key) {
                    let text = value
                        .as_str()
                        .ok_or_else(|| ThemeLoadError(format!("{key} must be a hex color")))?;
                    let hex = text
                        .strip_prefix('#')
                        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or_else(|| ThemeLoadError(format!("{key} must use #RRGGBB")))?;
                    return Ok(Some(
                        rgb(u32::from_str_radix(hex, 16)
                            .map_err(|e| ThemeLoadError(e.to_string()))?)
                        .into(),
                    ));
                }
            }
            Ok(None)
        };
        let required = |keys: &[&str]| {
            color(keys)?.ok_or_else(|| ThemeLoadError(format!("missing {}", keys[0])))
        };
        let background = required(&["background"])?;
        let foreground = required(&["foreground"])?;
        let accent = required(&["accent"])?;
        let appearance = match values.get("mode") {
            Some(toml::Value::String(mode)) if mode == "light" => ThemeAppearance::Light,
            Some(toml::Value::String(mode)) if mode == "dark" => ThemeAppearance::Dark,
            Some(_) => return Err(ThemeLoadError("mode must be dark or light".into())),
            None => {
                if luminance(background) > luminance(foreground) {
                    ThemeAppearance::Light
                } else {
                    ThemeAppearance::Dark
                }
            }
        };
        // Derive neutral layers from the user's colors, never another theme.
        // A shared ink must work on every neutral layer that carries it.
        // If a layer reverses polarity, use the canvas for that layer alone.
        let limit = contrasting_ink(background);
        let layer = |fill| {
            if contrast(fill, limit) >= MIN_CONTRAST {
                fill
            } else {
                background
            }
        };
        let surface = layer(
            color(&["lighter_background"])?.unwrap_or_else(|| mix(background, foreground, 0.05)),
        );
        let inset = layer(
            color(&["dark_background"])?.unwrap_or_else(|| mix(background, foreground, 0.08)),
        );
        let panels = [background, surface];
        let neutrals = [background, surface, inset];
        let foreground = readable(foreground, limit, &neutrals);
        let secondary = readable(mix(background, foreground, 0.75), limit, &neutrals);
        // Selection ink may be the canvas itself (inverted terminal selections).
        // Headings need the strongest emphasis when that fallback is unusable.
        let bright =
            color(&["bright_foreground", "selection_foreground", "cursor"])?.unwrap_or(foreground);
        let bright = if panels
            .iter()
            .all(|&bg| contrast(bg, bright) >= MIN_CONTRAST)
        {
            bright
        } else {
            limit
        };
        let accent = readable(accent, limit, &panels);
        let danger = readable(required(&["red", "color1"])?, limit, &panels);
        let warning = readable(required(&["yellow", "color3"])?, limit, &panels);
        let success = readable(required(&["green", "color2"])?, limit, &panels);
        let chart = chart_palette(
            accent,
            &[
                color(&["magenta", "color5"])?,
                color(&["cyan", "color6"])?,
                Some(warning),
                Some(success),
                color(&["orange"])?,
                color(&["blue", "color4"])?,
                Some(danger),
            ],
            background,
        );
        Ok(Self {
            name: name.to_owned().into(),
            appearance,
            background,
            foreground,
            accent,
            on_accent: contrasting_ink(accent),
            surface,
            inset,
            bright,
            secondary,
            selection: color(&["selection", "selection_background"])?
                .unwrap_or_else(|| mix(background, accent, 0.2)),
            border: color(&["muted", "color8"])?
                .unwrap_or_else(|| mix(background, foreground, 0.25)),
            danger,
            warning,
            success,
            chart,
            font: ".SystemUIFont".into(),
            mono_font: crate::theme::default_mono_font(),
        })
    }
    // Inverted selections often use the canvas itself as the text color.
    pub(crate) fn selection_ink(&self, preferred: Hsla) -> Hsla {
        [preferred, self.background]
            .into_iter()
            .find(|&ink| contrast(self.selection, ink) >= MIN_CONTRAST)
            .unwrap_or_else(|| contrasting_ink(self.selection))
    }
}

const MIN_CONTRAST: f32 = 4.5;

fn contrasting_ink(background: Hsla) -> Hsla {
    let black = rgb(0x000000).into();
    let white = rgb(0xffffff).into();
    if contrast(background, black) > contrast(background, white) {
        black
    } else {
        white
    }
}

// Keep readable theme colors exact. For the others, tint or shade just
// enough to pass on every relevant surface, to one 8-bit channel step.
fn readable(ink: Hsla, limit: Hsla, surfaces: &[Hsla]) -> Hsla {
    let passes = |color| {
        surfaces
            .iter()
            .all(|&bg| contrast(bg, color) >= MIN_CONTRAST)
    };
    if passes(ink) {
        return ink;
    }
    let (mut low, mut high) = (0., 1.);
    for _ in 0..8 {
        let mid = (low + high) / 2.;
        if passes(mix(ink, limit, mid)) {
            high = mid;
        } else {
            low = mid;
        }
    }
    mix(ink, limit, high)
}

/// Series colors start from the accent and take the palette's hues in order,
/// skipping any too close to one already chosen to tell apart. A palette short
/// of distinct hues fills the rest with accent tints over the background.
fn chart_palette(accent: Hsla, candidates: &[Option<Hsla>], background: Hsla) -> [Hsla; 5] {
    let distinct = |a: Hsla, b: Hsla| {
        let (a, b): (Rgba, Rgba) = (a.into(), b.into());
        let (r, g, bl) = (a.r - b.r, a.g - b.g, a.b - b.b);
        (r * r + g * g + bl * bl).sqrt() > 0.2
    };
    let mut chosen = vec![accent];
    for candidate in candidates.iter().flatten() {
        if chosen.len() == 5 {
            break;
        }
        if chosen.iter().all(|color| distinct(*color, *candidate)) {
            chosen.push(*candidate);
        }
    }
    let mut tint = 0.75;
    while chosen.len() < 5 {
        chosen.push(mix(background, accent, tint));
        tint -= 0.2;
    }
    [chosen[0], chosen[1], chosen[2], chosen[3], chosen[4]]
}

fn mix(a: Hsla, b: Hsla, amount: f32) -> Hsla {
    let a: Rgba = a.into();
    let b: Rgba = b.into();
    Rgba {
        r: a.r + (b.r - a.r) * amount,
        g: a.g + (b.g - a.g) * amount,
        b: a.b + (b.b - a.b) * amount,
        a: 1.,
    }
    .into()
}
fn luminance(color: Hsla) -> f32 {
    let color: Rgba = color.into();
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}
fn contrast(a: Hsla, b: Hsla) -> f32 {
    let a = luminance(a);
    let b = luminance(b);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ANSI: &str = "background = '#fffcf0'\nforeground = '#100f0f'\naccent = '#205ea6'\ncolor1 = '#af3029'\ncolor2 = '#526600'\ncolor3 = '#855b00'\n";
    #[cfg(not(target_family = "wasm"))]
    fn wait_for_theme(cx: &mut gpui_kit::TestAppContext, expected: impl Fn(&Theme) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if cx.update(|cx| expected(cx.global::<Theme>())) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "filesystem event did not update theme"
            );
            // Native watcher callbacks use real time; leave GPUI's timer clock frozen.
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn following_system_tracks_symlink_replacement_edits_and_recovery(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let home = tempfile::tempdir().unwrap();
        let current = home.path().join(".local/state/omarchy/current");
        let first = home.path().join("first");
        let external = tempfile::tempdir().unwrap();
        let second = external.path().join("second");
        fs::create_dir_all(&current).unwrap();
        for path in [&first, &second] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("colors.toml"), ANSI).unwrap();
        }
        std::os::unix::fs::symlink(&first, current.join("theme")).unwrap();
        cx.update(|cx| {
            gpui_kit::base::init(cx);
            Theme::follow_system_from_home(Some(home.path().into()), cx);
        });
        cx.run_until_parked();
        fs::write(
            second.join("colors.toml"),
            ANSI.replace("#205ea6", "#204080"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&second, current.join("next")).unwrap();
        fs::rename(current.join("next"), current.join("theme")).unwrap();
        wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x204080)));

        fs::write(second.join("colors.toml"), "broken").unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Tokyo Night");

        fs::write(second.join("colors.toml"), ANSI).unwrap();
        fs::write(current.join("theme.name"), "Recovered").unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Recovered");
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().name.as_ref(), "Recovered");
            assert_eq!(cx.global::<Theme>().accent, Hsla::from(rgb(0x205ea6)));
            assert_eq!(
                gpui_kit::base::Theme::global(cx).tokens.colors.primary,
                Hsla::from(rgb(0x205ea6))
            );
            stop_following(cx);
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn following_system_tracks_external_palette_and_name_files(cx: &mut gpui_kit::TestAppContext) {
        cx.background_executor.allow_parking();
        for location in [".local/state/omarchy/current", ".config/omarchy/current"] {
            let home = tempfile::tempdir().unwrap();
            let palette_dir = tempfile::tempdir().unwrap();
            let name_dir = tempfile::tempdir().unwrap();
            let current = home.path().join(location);
            let palette = palette_dir.path().join("palette.toml");
            let name = name_dir.path().join("name");
            fs::create_dir_all(current.join("theme")).unwrap();
            fs::write(&palette, ANSI).unwrap();
            fs::write(&name, "External").unwrap();
            std::os::unix::fs::symlink(&palette, current.join("theme/colors.toml")).unwrap();
            std::os::unix::fs::symlink(&name, current.join("theme.name")).unwrap();
            cx.update(|cx| {
                gpui_kit::base::init(cx);
                Theme::follow_system_from_home(Some(home.path().into()), cx);
                assert_eq!(cx.global::<Theme>().name.as_ref(), "External");
            });
            cx.run_until_parked();

            fs::write(&palette, ANSI.replace("#205ea6", "#123456")).unwrap();
            wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x123456)));
            fs::write(&name, "Edited").unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Edited");

            let replacement = palette_dir.path().join("replacement.toml");
            fs::write(&replacement, ANSI).unwrap();
            fs::rename(replacement, &palette).unwrap();
            wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x205ea6)));
            let replacement = name_dir.path().join("replacement");
            fs::write(&replacement, "Replaced").unwrap();
            fs::rename(replacement, &name).unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Replaced");

            // Retarget to a missing file in a missing directory, then recover.
            let future = tempfile::tempdir().unwrap();
            let target = future.path().join("later/palette.toml");
            std::os::unix::fs::symlink(&target, current.join("theme/next")).unwrap();
            fs::rename(
                current.join("theme/next"),
                current.join("theme/colors.toml"),
            )
            .unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Tokyo Night");
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, ANSI).unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Replaced");
            fs::write(&target, ANSI.replace("#205ea6", "#654321")).unwrap();
            wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x654321)));

            fs::remove_file(&name).unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Omarchy");
            fs::write(&name, "Recovered").unwrap();
            wait_for_theme(cx, |theme| theme.name.as_ref() == "Recovered");
            cx.update(stop_following);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[gpui_kit::test]
    fn following_system_handles_creation_atomic_saves_and_directory_recreation(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let home = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_kit::base::init(cx);
            Theme::follow_system_from_home(Some(home.path().into()), cx);
            assert_eq!(cx.global::<Theme>().name.as_ref(), "Tokyo Night");
        });
        cx.run_until_parked();
        let legacy = home.path().join(".config/omarchy/current");
        fs::create_dir_all(legacy.join("theme")).unwrap();
        fs::write(legacy.join("theme/colors.toml"), ANSI).unwrap();
        fs::write(legacy.join("theme.name"), "Legacy").unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Legacy");

        let current = home.path().join(".local/state/omarchy/current");
        fs::create_dir_all(current.join("theme")).unwrap();
        fs::write(current.join("theme/colors.toml"), ANSI).unwrap();
        fs::write(current.join("theme.name"), "Current").unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Current");

        fs::write(
            current.join("theme/next.toml"),
            ANSI.replace("#205ea6", "#123456"),
        )
        .unwrap();
        fs::rename(
            current.join("theme/next.toml"),
            current.join("theme/colors.toml"),
        )
        .unwrap();
        wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x123456)));

        fs::remove_dir_all(&current).unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Legacy");
        fs::create_dir_all(current.join("theme")).unwrap();
        fs::write(current.join("theme/colors.toml"), ANSI).unwrap();
        fs::write(current.join("theme.name"), "Recreated").unwrap();
        wait_for_theme(cx, |theme| theme.name.as_ref() == "Recreated");
        fs::write(
            current.join("theme/colors.toml"),
            ANSI.replace("#205ea6", "#654321"),
        )
        .unwrap();
        wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x654321)));
        cx.update(stop_following);
    }

    #[cfg(not(target_family = "wasm"))]
    #[gpui_kit::test]
    fn explicit_theme_stops_following_and_system_can_be_selected_again(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let home = tempfile::tempdir().unwrap();
        let current = home.path().join(".local/state/omarchy/current/theme");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("colors.toml"), ANSI).unwrap();
        cx.update(|cx| {
            gpui_kit::base::init(cx);
            Theme::follow_system_from_home(Some(home.path().into()), cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            Theme::tokyo_night().apply(cx);
            assert!(cx.try_global::<SystemThemeWatcher>().is_none());
        });
        fs::write(
            current.join("colors.toml"),
            ANSI.replace("#205ea6", "#112233"),
        )
        .unwrap();
        cx.dispatcher
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().accent, Hsla::from(rgb(0x7aa2f7)));
            Theme::follow_system_from_home(Some(home.path().into()), cx);
            assert_eq!(cx.global::<Theme>().accent, Hsla::from(rgb(0x112233)));
        });
        fs::write(current.join("colors.toml"), ANSI).unwrap();
        wait_for_theme(cx, |theme| theme.accent == Hsla::from(rgb(0x205ea6)));
        cx.update(stop_following);
    }

    #[test]
    fn system_loader_reads_current_theme_and_falls_back_after_corruption() {
        let home = tempfile::tempdir().unwrap();
        let current = home.path().join(".config/omarchy/current");
        fs::create_dir_all(current.join("theme")).unwrap();
        fs::write(current.join("theme/colors.toml"), ANSI).unwrap();
        fs::write(current.join("theme.name"), "Custom Light\n").unwrap();
        let theme = Theme::system_from_home(Some(home.path()));
        assert_eq!(theme.name.as_ref(), "Custom Light");
        assert_eq!(theme.accent, Hsla::from(rgb(0x205ea6)));
        fs::write(current.join("theme/colors.toml"), "invalid").unwrap();
        assert_eq!(
            Theme::system_from_home(Some(home.path())).tokens(),
            Theme::tokyo_night().tokens()
        );
        fs::remove_file(current.join("theme/colors.toml")).unwrap();
        assert_eq!(
            Theme::system_from_home(Some(home.path())).tokens(),
            Theme::tokyo_night().tokens()
        );
        assert_eq!(
            Theme::system_from_home(None).tokens(),
            Theme::tokyo_night().tokens()
        );
    }

    #[test]
    fn state_directory_takes_precedence_over_legacy_and_does_not_revive_stale_theme() {
        let home = tempfile::tempdir().unwrap();
        for (relative, name) in [
            (".config/omarchy/current", "Legacy"),
            (".local/state/omarchy/current", "Current"),
        ] {
            let path = home.path().join(relative);
            fs::create_dir_all(path.join("theme")).unwrap();
            fs::write(path.join("theme/colors.toml"), ANSI).unwrap();
            fs::write(path.join("theme.name"), name).unwrap();
        }
        assert_eq!(
            Theme::system_from_home(Some(home.path())).name.as_ref(),
            "Current"
        );
        let current = home.path().join(".local/state/omarchy/current");
        fs::write(current.join("theme/colors.toml"), "broken").unwrap();
        assert_eq!(
            Theme::system_from_home(Some(home.path())).name.as_ref(),
            "Tokyo Night"
        );
        fs::remove_dir_all(current).unwrap();
        assert_eq!(
            Theme::system_from_home(Some(home.path())).name.as_ref(),
            "Legacy"
        );
    }

    #[cfg(unix)]
    #[test]
    fn system_loader_follows_current_theme_symlink() {
        let home = tempfile::tempdir().unwrap();
        let current = home.path().join(".config/omarchy/current");
        let target = home.path().join("custom-theme");
        fs::create_dir_all(&current).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("colors.toml"), ANSI).unwrap();
        std::os::unix::fs::symlink(target, current.join("theme")).unwrap();
        assert_eq!(
            Theme::system_from_home(Some(home.path())).appearance,
            ThemeAppearance::Light
        );
    }

    #[test]
    fn legacy_light_palette_infers_mode_and_derives_its_own_surfaces() {
        let theme = Theme::from_colors_toml("Test", ANSI).unwrap();
        assert_eq!(theme.appearance, ThemeAppearance::Light);
        assert!(luminance(theme.surface) > 0.7);
        assert!(contrast(theme.accent, theme.on_accent) >= 4.5);
    }
    #[test]
    fn semantic_palette_preserves_explicit_roles() {
        let source = "mode = 'dark'\nbackground = '#1a1b26'\nforeground = '#a9b1d6'\naccent = '#7aa2f7'\nred = '#f7768e'\ngreen = '#9ece6a'\nyellow = '#e0af68'\nlighter_background = '#24283b'\nselection = '#292e42'\n";
        let theme = Theme::from_colors_toml("Custom", source).unwrap();
        assert_eq!(theme.foreground, Hsla::from(rgb(0xa9b1d6)));
        assert_eq!(theme.accent, Hsla::from(rgb(0x7aa2f7)));
        assert_eq!(theme.surface, Hsla::from(rgb(0x24283b)));
        assert_eq!(theme.selection, Hsla::from(rgb(0x292e42)));
        assert_eq!(theme.tokens().accent_foreground, theme.bright);
        assert_eq!(theme.danger, Hsla::from(rgb(0xf7768e)));
        assert_eq!(theme.warning, Hsla::from(rgb(0xe0af68)));
        assert_eq!(theme.success, Hsla::from(rgb(0x9ece6a)));
    }
    #[test]
    fn chart_series_start_at_accent_and_skip_indistinct_hues() {
        let source = "background = '#000000'\nforeground = '#efefef'\naccent = '#8a9fbe'\nred = '#d35f5f'\ngreen = '#8a9a7b'\nyellow = '#ffc107'\nblue = '#8a9fbe'\ncyan = '#88aabb'\nmagenta = '#c1a1c1'\n";
        let theme = Theme::from_colors_toml("Test", source).unwrap();
        assert_eq!(theme.chart[0], theme.accent);
        // Cyan and blue sit on the accent, so the next distinct hues follow.
        assert_eq!(theme.chart[1], Hsla::from(rgb(0xc1a1c1)));
        assert_eq!(theme.chart[2], theme.warning);
        assert_eq!(theme.chart[3], theme.success);
        assert_eq!(theme.chart[4], theme.danger);
    }
    #[test]
    fn short_palettes_fill_chart_series_from_the_accent() {
        let theme = Theme::from_colors_toml("Test", ANSI).unwrap();
        assert_eq!(theme.chart[0], theme.accent);
        for (index, color) in theme.chart.iter().enumerate() {
            for other in &theme.chart[index + 1..] {
                assert_ne!(color, other);
            }
        }
    }
    #[test]
    fn invalid_palettes_are_rejected_without_partial_defaults() {
        for source in [
            "",
            "background = 42",
            "broken toml",
            &ANSI.replace("#205ea6", "#nope!!"),
            &format!("{ANSI}mode = 'automatic'\n"),
        ] {
            assert!(Theme::from_colors_toml("Bad", source).is_err());
        }
    }
    #[test]
    fn missing_current_directory_is_an_error() {
        assert!(Theme::from_current_dir("/nonexistent-omarchy-theme-test/current").is_err());
    }

    fn assert_readable(theme: &Theme) {
        for ink in [theme.foreground, theme.secondary] {
            assert!(
                contrast(theme.inset, ink) >= 4.5,
                "{} inset {ink:?}",
                theme.name
            );
        }
        for surface in [theme.background, theme.surface] {
            for ink in [
                theme.foreground,
                theme.bright,
                theme.secondary,
                theme.accent,
                theme.danger,
                theme.warning,
                theme.success,
            ] {
                assert!(contrast(surface, ink) >= 4.5, "{} {:?}", theme.name, ink);
            }
        }
        assert!(contrast(theme.accent, theme.on_accent) >= 4.5);
        let tokens = theme.tokens();
        assert!(contrast(tokens.accent, tokens.accent_foreground) >= 4.5);
        assert!(contrast(tokens.destructive, tokens.destructive_foreground) >= 4.5);
    }

    #[test]
    fn bundled_themes_have_readable_text_and_statuses() {
        for theme in [Theme::tokyo_night(), Theme::flexoki_light()] {
            assert_readable(&theme);
        }
    }

    #[test]
    fn inverted_selection_ink_does_not_hide_headings() {
        // Aetheria uses the canvas color for text on a teal selection.
        let source = "background = '#0e091d'
foreground = '#14b9b5'
selection_foreground = '#0e091d'
selection_background = '#14b9b5'
cursor = '#ff7f41'
accent = '#be3f50'
color1 = '#c8e967'
color2 = '#e20342'
color3 = '#7cd699'";
        let theme = Theme::from_colors_toml("Aetheria", source).unwrap();
        assert_eq!(theme.selection, theme.foreground);
        assert_eq!(theme.selection_ink(theme.foreground), theme.background);
        assert_eq!(theme.tokens().accent_foreground, theme.background);
        assert_eq!(theme.foreground, Hsla::from(rgb(0x14b9b5)));
        assert_readable(&theme);
    }

    #[test]
    fn midtone_canvas_and_selection_keep_readable_inks() {
        let source = ANSI.replace("#fffcf0", "#777777") + "selection = '#999999'\n";
        let theme = Theme::from_colors_toml("Midtone", &source).unwrap();
        assert_readable(&theme);
        assert!(contrast(theme.selection, theme.selection_ink(theme.background)) >= 4.5);
    }

    #[test]
    fn unreadable_cursor_and_inverted_layers_keep_the_canvas() {
        let source = format!(
            "{ANSI}cursor = '#fffcf0'\nlighter_background = '#000000'\ndark_background = '#111111'"
        );
        let theme = Theme::from_colors_toml("Inverted", &source).unwrap();
        assert_eq!(theme.background, Hsla::from(rgb(0xfffcf0)));
        assert_readable(&theme);
    }

    #[test]
    fn light_palette_checks_raised_surfaces_and_status_text() {
        // Gray passes on the canvas but falls below 4.5 on the panel.
        let source = "background = '#ffffff'
foreground = '#757575'
lighter_background = '#cccccc'
dark_background = '#dddddd'
bright_foreground = '#ffffff'
accent = '#ffff00'
red = '#ff9999'
green = '#99ff99'
yellow = '#ffee99'";
        let theme = Theme::from_colors_toml("Light", source).unwrap();
        assert_eq!(theme.surface, Hsla::from(rgb(0xcccccc)));
        // Darkening pale yellow should keep its hue instead of turning it black.
        let accent: Rgba = theme.accent.into();
        assert!(accent.r > accent.b && accent.g > accent.b);
        assert_readable(&theme);
    }
}
